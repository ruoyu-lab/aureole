//! Aureole 声明式视图（`.aur`）与样式表（`.aurs`）的编译期过程宏。
//!
//! - `#[aureole::view]` / `#[aureole::view("./panel.aur")]`：将结构体绑定到 `.aur` 文件并自动实现 `aureole::View`；
//! - `#[aureole::view_methods]`：标注在 `impl` 块上，将 `&self` 方法暴露给 `.aur` 与调试期热重载；
//! - `aureole::aur!("./panel.aur", { a, b, on_save })`：函数内轻量局部视图宏；
//! - `aureole::style_sheet!("./panel.aurs")`：按构建模式自动选择静态或热重载样式。

mod codegen_sheet;
mod codegen_view;
mod path;
mod bindings;
mod parse_rust;

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use markup_syntax::{
    format_diagnostics, parse_aur, parse_aurs_in, scan_aurs_imports, validate_sheet,
    validate_view_structure,
};
use proc_macro::TokenStream;

use crate::codegen_view::{BindingCtx, ViewGenEnv};

/// 将视图模型结构体关联到同名或指定路径的 `.aur` 文件，自动实现 `aureole::View`。
///
/// - 省略路径时自动查找同目录同名 `.aur`（如 `counter.rs` → `counter.aur`）；
/// - 编译期完成 `.aur` 与所引用 `.aurs` 的语法与结构校验，并注入文件依赖追踪；
/// - 发布构建展开为零开销静态链式 Rust；调试构建启用 `devtools` 时自动接入文件热重载。
#[proc_macro_attribute]
pub fn view(attr: TokenStream, item: TokenStream) -> TokenStream {
    match expand_view_attr(attr, item.clone()) {
        Ok(ts) => ts,
        Err(msg) => {
            let mut out = item;
            out.extend(compile_error(&msg));
            out
        }
    }
}

/// 标注在视图模型结构体的 `impl` 块上，把 `&self` 事件方法与派生取值方法暴露给 `.aur` 调试热重载。
#[proc_macro_attribute]
pub fn view_methods(_attr: TokenStream, item: TokenStream) -> TokenStream {
    match expand_view_methods(item.clone()) {
        Ok(ts) => ts,
        Err(msg) => {
            let mut out = item;
            out.extend(compile_error(&msg));
            out
        }
    }
}

/// 函数内轻量声明式视图宏：`aureole::aur!("./panel.aur", { count, draft, on_save })`。
#[proc_macro]
pub fn aur(input: TokenStream) -> TokenStream {
    match expand_view_fn_macro(input) {
        Ok(ts) => ts,
        Err(msg) => compile_error(&msg),
    }
}

/// 编译并校验样式表，返回可直接交给 `.stylesheet(...)` 的 `Prop<StyleSheet>`。
/// 开发模式监视整条导入链，静态构建不读取磁盘。
#[proc_macro]
pub fn style_sheet(input: TokenStream) -> TokenStream {
    expand_style_sheet(input).unwrap_or_else(|msg| compile_error(&msg))
}

/// 为具名业务结构体和无载荷枚举自动派生 `From<Self> for aureole::markup::Val`，免去 `for` 循环与热重载时的手写转换样板。
#[proc_macro_derive(ViewData)]
pub fn derive_view_data(input: TokenStream) -> TokenStream {
    match expand_derive_view_data(input) {
        Ok(ts) => ts,
        Err(msg) => compile_error(&msg),
    }
}

/// 只接受无载荷枚举，选项的身份来自 Rust 路径，不受顺序、文案或语言切换影响。
fn derive_enum(input: TokenStream) -> Result<Option<TokenStream>, String> {
    use proc_macro::{Delimiter, TokenTree};
    let mut tokens = input.into_iter();
    let Some(kind) = tokens.find(|t| matches!(t, TokenTree::Ident(i) if matches!(i.to_string().as_str(), "enum" | "struct" | "union"))) else {
        return Ok(None);
    };
    if kind.to_string() != "enum" {
        return Ok(None);
    }
    let Some(TokenTree::Ident(name)) = tokens.next() else { return Err("枚举缺少类型名".into()) };
    let Some(TokenTree::Group(body)) = tokens.next() else { return Err("ViewData 的枚举不能带泛型参数".into()) };
    let mut encode = Vec::new();
    let mut decode = Vec::new();
    let mut first = true;
    let mut discriminant = false;
    for token in body.stream() {
        match token {
            TokenTree::Punct(p) if p.as_char() == ',' => { first = true; discriminant = false; }
            TokenTree::Punct(p) if p.as_char() == '=' => discriminant = true,
            TokenTree::Ident(variant) if first => {
                first = false;
                let key = format!("{name}::{variant}");
                encode.push(format!("{name}::{variant} => {key:?}"));
                decode.push(format!("{key:?} => Some(Self::{variant})"));
            }
            TokenTree::Group(g) if g.delimiter() != Delimiter::Bracket && !discriminant => {
                return Err("ViewData 选项只支持无载荷枚举，带字段的数据请用具名结构体".into());
            }
            _ => {}
        }
    }
    if encode.is_empty() {
        return Err("ViewData 枚举至少需要一个选项".into());
    }
    let code = format!(r#"
impl ::aureole::markup::ViewChoice for {name} {{}}
impl ::core::convert::From<{name}> for ::aureole::markup::Val {{
    fn from(value: {name}) -> Self {{
        Self::Str(match value {{ {} }}.to_owned())
    }}
}}
impl ::aureole::markup::FromVal for {name} {{
    fn from_val(value: &::aureole::markup::Val) -> ::core::option::Option<Self> {{
        let ::aureole::markup::Val::Str(key) = value else {{ return None }};
        match key.as_str() {{ {}, _ => None }}
    }}
}}
"#, encode.join(","), decode.join(","));
    code.parse().map(Some).map_err(|e| format!("无法为 {name} 生成枚举绑定，{e:?}"))
}

fn expand_derive_view_data(input: TokenStream) -> Result<TokenStream, String> {
    if let Some(generated) = derive_enum(input.clone())? {
        return Ok(generated);
    }
    let info = parse_rust::parse_struct_info(input)?;
    let name = &info.name;
    let mut entries = Vec::with_capacity(info.fields.len());
    for f in &info.fields {
        entries.push(format!("(::std::string::String::from({f:?}), ::aureole::markup::Val::from(__v.{f}))"));
    }
    let code = format!(
        r#"
impl ::core::convert::From<{name}> for ::aureole::markup::Val {{
    fn from(__v: {name}) -> Self {{
        ::aureole::markup::Val::Record(::std::vec![{}])
    }}
}}
"#,
        entries.join(", ")
    );
    code.parse().map_err(|e| format!("`#[derive(ViewData)]` 生成失败：{e:?}"))
}

/// 编译期已加载并校验的声明式 `.aur` 子组件资产（支持任意层级嵌套引入）。
pub(crate) struct CompiledComponentAsset {
    pub ir: markup_syntax::ViewIr,
    /// 已合并好的静态 `StyleSheet` Rust 表达式（外部 `.aurs` + 同文件内联 `<style [scoped]>`）
    pub sheet_expr: Option<String>,
    /// 该子组件自身引入的下级 `.aur` 子组件（按局部别名索引）
    pub components: HashMap<String, CompiledComponentAsset>,
    /// 该子组件自身引入的 Rust 组件路径别名（局部别名 -> 完整 Rust 路径）
    pub rust_aliases: HashMap<String, String>,
}

struct LoadedAssets {
    aur_abs: String,
    aur_ir: markup_syntax::ViewIr,
    /// 热重载初始快照，包含所有视图和样式依赖。
    dependencies: Vec<String>,
    /// 合并外部 `.aurs` 与同文件内联 `<style>` 后的完整静态 `StyleSheet` Rust 表达式
    merged_sheet_expr: Option<String>,
    /// 顶部引入的声明式 `.aur` 子组件表
    components: HashMap<String, CompiledComponentAsset>,
    /// 顶部引入的 Rust 组件路径别名表
    rust_aliases: HashMap<String, String>,
    /// 用于 Cargo 重新编译依赖追踪的 `include_bytes!` 语句（涵盖全部递归子 `.aur` 与 `.aurs`）
    dep_includes: String,
}

fn load_aurs_recursive(
    file_path: &Path,
    visiting: &mut Vec<PathBuf>,
    dep_paths: &mut Vec<String>,
) -> Result<(String, markup_syntax::StyleScope), String> {
    let canon = std::fs::canonicalize(file_path).unwrap_or_else(|_| file_path.to_path_buf());
    if let Some(pos) = visiting.iter().position(|p| p == &canon) {
        let chain: Vec<String> = visiting[pos..]
            .iter()
            .chain(std::iter::once(&canon))
            .map(|p| p.display().to_string())
            .collect();
        return Err(format!("检测到循环 `@import`：{}", chain.join(" -> ")));
    }
    visiting.push(canon);

    let abs = file_path.display().to_string();
    let src = std::fs::read_to_string(file_path)
        .map_err(|e| format!("无法读取 `.aurs` 文件 `{abs}`：{e}"))?;
    if !dep_paths.contains(&abs) {
        dep_paths.push(abs.clone());
    }

    let imports = scan_aurs_imports(&src).map_err(|d| d.format_with(&abs, &src))?;
    let mut inherited_vars = markup_syntax::StyleScope::default();
    let mut sheet_exprs: Vec<String> = Vec::new();
    for imp in imports {
        let child_path = path::resolve_relative_to(file_path, &imp.path);
        let (child_code, child_vars) = load_aurs_recursive(&child_path, visiting, dep_paths)?;
        inherited_vars.extend(child_vars);
        sheet_exprs.push(child_code);
    }

    let ir = parse_aurs_in(&src, &inherited_vars).map_err(|d| d.format_with(&abs, &src))?;
    let errs = validate_sheet(&ir);
    if !errs.is_empty() {
        visiting.pop();
        return Err(format_diagnostics(&abs, &src, &errs));
    }
    inherited_vars = ir.scope.clone();
    let own_code = codegen_sheet::gen_static_sheet(&ir)?;
    sheet_exprs.push(own_code);
    visiting.pop();

    let mut iter = sheet_exprs.into_iter();
    let mut merged = iter.next().unwrap_or_else(|| "::aureole::StyleSheet::new()".to_owned());
    for next in iter {
        merged = format!("({merged}).extend(&({next}))");
    }
    Ok((merged, inherited_vars))
}

fn load_and_validate_aur(explicit: Option<&str>) -> Result<LoadedAssets, String> {
    let aur_path = path::resolve_asset_path(explicit, "aur")?;
    let mut visiting_aur = Vec::new();
    let mut dep_paths = Vec::new();
    let mut loaded = load_aur_recursive(&aur_path, &mut visiting_aur, &mut dep_paths)?;
    let mut dep_includes = String::new();
    for dep in &dep_paths {
        dep_includes.push_str(&format!("const _: &[u8] = ::core::include_bytes!({dep:?});"));
    }
    loaded.dependencies = dep_paths.into_iter().filter(|path| path != &loaded.aur_abs).collect();
    loaded.dep_includes = dep_includes;
    Ok(loaded)
}

fn load_aur_recursive(
    aur_path: &Path,
    visiting_aur: &mut Vec<PathBuf>,
    dep_paths: &mut Vec<String>,
) -> Result<LoadedAssets, String> {
    let canon = std::fs::canonicalize(aur_path).unwrap_or_else(|_| aur_path.to_path_buf());
    if let Some(pos) = visiting_aur.iter().position(|p| p == &canon) {
        let chain: Vec<String> = visiting_aur[pos..]
            .iter()
            .chain(std::iter::once(&canon))
            .map(|p| p.display().to_string())
            .collect();
        return Err(format!("检测到循环组件引入：{}", chain.join(" -> ")));
    }
    visiting_aur.push(canon);

    let aur_abs = aur_path.display().to_string();
    let aur_src = std::fs::read_to_string(aur_path)
        .map_err(|e| format!("无法读取 `.aur` 文件 `{aur_abs}`：{e}"))?;
    if !dep_paths.contains(&aur_abs) {
        dep_paths.push(aur_abs.clone());
    }

    let aur_ir = parse_aur(&aur_src).map_err(|d| d.format_with(&aur_abs, &aur_src))?;

    // 1. 加载外部 `.aurs` 样式表并收集其导出的 `$var`（供同文件内联 `<style>` 继承）
    let mut all_sheet_exprs = Vec::new();
    let mut external_vars = markup_syntax::StyleScope::default();
    for s_use in &aur_ir.styles {
        let s_path: PathBuf = path::resolve_relative_to(aur_path, &s_use.path);
        let mut visiting = Vec::new();
        let (mut static_sheet, vars) = load_aurs_recursive(&s_path, &mut visiting, dep_paths)
            .map_err(|e| format!("处理 `.aur` 引用的样式表 `{}` 失败：{e}", s_use.path))?;
        if s_use.scoped {
            static_sheet = format!("({static_sheet}).scoped()");
        }
        external_vars.extend(vars);
        all_sheet_exprs.push(static_sheet);
    }

    // 2. 结合外部样式变量严格校验 `.aur` 视图与内联样式
    let errs = validate_view_structure(&aur_ir);
    if !errs.is_empty() {
        visiting_aur.pop();
        return Err(format_diagnostics(&aur_abs, &aur_src, &errs));
    }

    // 3. 编译全部同文件内联 `<style [scoped]>` / `style [scoped] { ... }` 块
    let mut acc_vars = external_vars;
    for inline in &aur_ir.inline_styles {
        let delta = inline.content_span.start;
        let imports = scan_aurs_imports(&inline.source)
            .map_err(|d| d.shift(delta).format_with(&aur_abs, &aur_src))?;
        let mut inline_parts = Vec::new();
        for imp in imports {
            let child_path = path::resolve_relative_to(aur_path, &imp.path);
            let mut visiting = Vec::new();
            let (child_code, child_vars) = load_aurs_recursive(&child_path, &mut visiting, dep_paths)
                .map_err(|e| format!("处理内联样式 `@import` `{}` 失败：{e}", imp.path))?;
            acc_vars.extend(child_vars);
            inline_parts.push(child_code);
        }
        let sheet_ir = parse_aurs_in(&inline.source, &acc_vars)
            .map_err(|d| d.shift(delta).format_with(&aur_abs, &aur_src))?;
        let s_errs: Vec<_> = validate_sheet(&sheet_ir).into_iter().map(|d| d.shift(delta)).collect();
        if !s_errs.is_empty() {
            visiting_aur.pop();
            return Err(format_diagnostics(&aur_abs, &aur_src, &s_errs));
        }
        acc_vars = sheet_ir.scope.clone();
        let own_code = codegen_sheet::gen_static_sheet(&sheet_ir)?;
        inline_parts.push(own_code);
        let mut block_code = merge_expr_list(&inline_parts).unwrap_or_else(|| "::aureole::StyleSheet::new()".to_owned());
        if inline.scoped {
            block_code = format!("({block_code}).scoped()");
        }
        all_sheet_exprs.push(block_code);
    }

    let any_scoped = aur_ir.styles.iter().any(|s| s.scoped) || aur_ir.inline_styles.iter().any(|s| s.scoped);
    let merged_sheet_expr = merge_expr_list(&all_sheet_exprs).map(|mut s| {
        if any_scoped {
            s = format!("({s}).scoped()");
        }
        s
    });

    // 4. 递归加载 `<import>` / `import` 引入的声明式 `.aur` 子组件与 Rust 路径别名
    let mut components = HashMap::new();
    let mut rust_aliases = HashMap::new();
    for imp in &aur_ir.imports {
        if imp.is_aur {
            let child_path = path::resolve_relative_to(aur_path, &imp.source);
            let child = load_aur_recursive(&child_path, visiting_aur, dep_paths)
                .map_err(|e| format!("加载引入的组件 `{}` (`{}`) 失败：{e}", imp.alias, imp.source))?;
            let errors = markup_syntax::slots::validate_import(&aur_ir, &imp.alias, &child.aur_ir);
            if !errors.is_empty() { return Err(markup_syntax::format_diagnostics(&aur_abs, &aur_src, &errors)); }
            components.insert(
                imp.alias.clone(),
                CompiledComponentAsset {
                    ir: child.aur_ir,
                    sheet_expr: child.merged_sheet_expr,
                    components: child.components,
                    rust_aliases: child.rust_aliases,
                },
            );
        } else {
            rust_aliases.insert(imp.alias.clone(), imp.source.clone());
        }
    }

    visiting_aur.pop();
    Ok(LoadedAssets {
        aur_abs,
        aur_ir,
        dependencies: Vec::new(),
        merged_sheet_expr,
        components,
        rust_aliases,
        dep_includes: String::new(),
    })
}

fn merge_expr_list(exprs: &[String]) -> Option<String> {
    let mut iter = exprs.iter();
    let mut acc = iter.next()?.clone();
    for next in iter {
        acc = format!("({acc}).extend(&({next}))");
    }
    Some(acc)
}

/// 将编译期已知的简单 Rust 构造器登记到当前视图，不跨窗口共享。
/// 只为参数形状一致的无参或文本字面量构造器生成，复杂原生参数由局部工厂接管。
fn component_bindings(loaded: &LoadedAssets) -> String {
    fn collect(
        ir: &markup_syntax::ViewIr,
        children: &HashMap<String, CompiledComponentAsset>,
        aliases: &HashMap<String, String>,
        signatures: &mut std::collections::BTreeMap<String, Option<usize>>,
    ) {
        use markup_syntax::{ExprIr, LiteralIr, schema};
        ir.root.visit_elements(&mut |el| {
            if !schema::is_custom_component(&el.tag) || children.contains_key(&el.tag) {
                return;
            }
            let name = aliases.get(&el.tag).unwrap_or(&el.tag);
            let simple = el.args.iter().all(|v| matches!(v, ExprIr::Literal(LiteralIr::Str(_), _)))
                && el.attrs.iter().all(|a| schema::prop_spec(&a.name).is_some()
                    || schema::is_shorthand_prop(&a.name) || schema::is_element_special_attr(&a.name))
                && el.events.iter().all(|e| schema::is_event(&e.name));
            let arity = simple.then_some(el.args.len());
            signatures.entry(name.clone()).and_modify(|old| {
                if *old != arity { *old = None; }
            }).or_insert(arity);
        });
        for child in children.values() {
            collect(&child.ir, &child.components, &child.rust_aliases, signatures);
        }
    }

    let mut signatures = std::collections::BTreeMap::new();
    collect(&loaded.aur_ir, &loaded.components, &loaded.rust_aliases, &mut signatures);
    let mut code = String::new();
    for (name, arity) in signatures {
        let Some(n) = arity else { continue };
        let values = (0..n).map(|i| format!("__args[{i}].as_str()")).collect::<Vec<_>>().join(", ");
        code.push_str(&format!(r#"
            __bindings = __bindings.__component({name:?}, {n}, |__props| {{
                let __args: ::std::vec::Vec<_> = __props.args().iter().map(|v| v.to_display_string()).collect();
                ::aureole::View::into_element({name}({values})).children(__props.into_children())
            }});
        "#));
    }
    code
}

fn expand_view_attr(attr: TokenStream, item: TokenStream) -> Result<TokenStream, String> {
    let explicit = parse_rust::parse_optional_string_arg(attr)?;
    let info = parse_rust::parse_struct_info(item.clone())?;
    let loaded = load_and_validate_aur(explicit.as_deref())?;

    let struct_name = &info.name;
    let fields_set: HashSet<String> = info.fields.iter().cloned().collect();
    let ctx = BindingCtx::Struct { fields: fields_set, locals: HashSet::new(), has_sheet: false };
    let env = ViewGenEnv {
        components: &loaded.components,
        rust_aliases: &loaded.rust_aliases,
        slots: None,
    };
    let binding_checks = check_struct_bindings(&info, &loaded, &ctx)?;
    let static_body = codegen_view::gen_static_view(
        &loaded.aur_ir,
        &ctx,
        loaded.merged_sheet_expr.as_deref(),
        &env,
    )?;

    // 热重载分支：用三级自动解引用探针接入全部可绑定字段与插槽 + 调用 `#[view_methods]` 生成的固有方法
    let mut hot_binds = String::from("let mut __bindings = ::aureole::markup::ViewBindings::new();");
    hot_binds.push_str(&component_bindings(&loaded));
    for f in &info.fields {
        hot_binds.push_str(&format!(
            "let __probe = ::aureole::markup::BindProbe::new(self.{f}.clone());
             let __binding = (&&&__probe).probe_bind();
             __bindings = __bindings.__bind_field({f:?}.into(), __probe.0.take().unwrap_or_else(|| self.{f}.clone()), __binding);"
        ));
    }
    hot_binds.push_str("__bindings = self.__aureole_register_methods(__bindings);");

    let aur_abs = &loaded.aur_abs;
    let dep_includes = &loaded.dep_includes;

    let generated = format!(
        r#"
{binding_checks}
impl ::aureole::View for {struct_name} {{
    fn into_element(self) -> ::aureole::Element {{
        {dep_includes}
        ::aureole::markup::__dispatch_backend!(
            hot: {{
                #[allow(unused_imports)]
                use ::aureole::markup::{{BindProbeFallback as _, BindProbeHit as _, BindProbeSlot as _}};
                #[allow(dead_code)]
                trait __AureoleDefaultViewMethods {{
                    fn __aureole_register_methods(&self, b: ::aureole::markup::ViewBindings) -> ::aureole::markup::ViewBindings {{ b }}
                }}
                impl<__T> __AureoleDefaultViewMethods for __T {{}}
                {hot_binds}
                #[allow(unused_imports)]
                use ::aureole::markup::ViewMethodsBridge as _;
                #[allow(dead_code)]
                trait __DefaultViewBindings {{
                    fn register_view_methods(&self, b: ::aureole::markup::ViewBindings) -> ::aureole::markup::ViewBindings {{ b }}
                }}
                impl __DefaultViewBindings for &{struct_name} {{}}
                __bindings = (&self).register_view_methods(__bindings);
                ::aureole::markup::__private::watch_view(
                    {aur_abs:?},
                    ::core::include_str!({aur_abs:?}),
                    &[{sources}],
                    __bindings,
                )
            }},
            static: {{
                let __this = self.clone();
                {static_body}
            }}
        )
    }}
}}
"#,
        sources = embedded_sources(&loaded.dependencies)
    );

    let mut out = item;
    let extra: TokenStream = generated.parse().map_err(|e| format!("宏展开语法生成失败：{e:?}"))?;
    out.extend(extra);
    Ok(out)
}

/// `#[aureole::view]` 的 `.aur` 里用到的名字查完以后：读文件、拼常量检查
fn check_struct_bindings(info: &parse_rust::StructInfo, loaded: &LoadedAssets, ctx: &BindingCtx) -> Result<String, String> {
    let src = std::fs::read_to_string(&loaded.aur_abs).unwrap_or_default();
    let found = bindings::check_struct(&info.name, &info.fields, &info.field_types, info.has_generics, &loaded.aur_ir, ctx, &loaded.aur_abs, &src);
    if !found.wrong_types.is_empty() {
        return Err(markup_syntax::format_diagnostics(&loaded.aur_abs, &src, &found.wrong_types));
    }
    Ok(bindings::method_checks_code(&info.name, &found.maybe_methods))
}

fn action_call(target: &str, count: usize) -> String {
    let args = (0..count).map(|i| format!("__a{i}")).collect::<Vec<_>>();
    let pattern = args.iter().map(|a| format!("Some({a})")).collect::<Vec<_>>().join(", ");
    let values = (0..count).map(|i| format!("__args.get({i}).and_then(::aureole::markup::FromVal::from_val)"))
        .collect::<Vec<_>>().join(", ");
    let joined = args.join(", ");
    format!("move |__args| {{ if let ({pattern},) = ({values},) {{ {target}({joined}); }} }}")
}

fn expand_view_methods(item: TokenStream) -> Result<TokenStream, String> {
    let info = parse_rust::parse_impl_info(item.clone())?;
    let mut reg_lines = String::new();
    for m in &info.methods {
        let mname = &m.name;
        if !m.has_return && m.param_count == 0 {
            reg_lines.push_str(&format!(
                "let __m_this = self.clone(); __bindings = __bindings.bind_action({mname:?}, move || {{ __m_this.{mname}(); }});"
            ));
        } else if !m.has_return && m.event_ref {
            reg_lines.push_str(&format!(
                "let __m_this = self.clone(); __bindings = __bindings.bind_event({mname:?}, move |__event| __m_this.{mname}(__event));"
            ));
        } else if !m.has_return {
            let call = action_call(&format!("__m_this.{mname}"), m.param_count);
            reg_lines.push_str(&format!(
                "let __m_this = self.clone(); __bindings = __bindings.bind_action_args({mname:?}, {call});"
            ));
        } else if m.returns_impl_view && m.param_count == 0 {
            reg_lines.push_str(&format!(
                "let __m_this = self.clone(); __bindings = __bindings.bind_slot({mname:?}, move || ::aureole::View::into_element(__m_this.{mname}()));"
            ));
        } else if m.has_return && m.param_count == 0 {
            reg_lines.push_str(&format!(
                "let __m_this = self.clone(); if let ::core::option::Option::Some(__b) = (&&&::aureole::markup::BindProbe::new(move || __m_this.{mname}())).probe_bind() {{ __bindings = __bindings.bind({mname:?}, __b); }}"
            ));
        }
    }

    let target = &info.target_ty;
    let method_names = info.methods.iter().map(|m| format!("{:?}", m.name)).collect::<Vec<_>>().join(", ");
    let generated = format!(
        r#"
impl {target} {{
    /// `.aur` 能用的方法名（`#[aureole::view]` 编译时拿它查 `.aur` 里写的名字）
    #[doc(hidden)]
    pub const __AUREOLE_VIEW_METHODS: &'static [&'static str] = &[{method_names}];

    #[doc(hidden)]
    #[allow(dead_code, unused_mut)]
    pub fn __aureole_register_methods(&self, mut __bindings: ::aureole::markup::ViewBindings) -> ::aureole::markup::ViewBindings {{
        #[allow(unused_imports)]
        use ::aureole::markup::{{BindProbeFallback as _, BindProbeHit as _, BindProbeSlot as _}};
        {reg_lines}
        __bindings
    }}
}}
"#
    );

    let mut out = item;
    let extra: TokenStream = generated.parse().map_err(|e| format!("`#[view_methods]` 生成失败：{e:?}"))?;
    out.extend(extra);
    Ok(out)
}

fn expand_view_fn_macro(input: TokenStream) -> Result<TokenStream, String> {
    let args = parse_rust::parse_view_macro_args(input)?;
    let loaded = load_and_validate_aur(Some(&args.path))?;

    let names: HashSet<String> = args.bindings.iter().map(|(n, _)| n.clone()).collect();
    let ctx = BindingCtx::Locals { names: names.clone(), locals: HashSet::new(), has_sheet: false };
    // `aur!` 的绑定都写在参数里：`.aur` 里用了没传进来的名字直接报 `.aur` 的行列
    let missing = bindings::check_locals(&names, &loaded.aur_ir, &ctx);
    if !missing.is_empty() {
        let src = std::fs::read_to_string(&loaded.aur_abs).unwrap_or_default();
        return Err(markup_syntax::format_diagnostics(&loaded.aur_abs, &src, &missing));
    }
    let env = ViewGenEnv {
        components: &loaded.components,
        rust_aliases: &loaded.rust_aliases,
        slots: None,
    };
    let static_body = codegen_view::gen_static_view(
        &loaded.aur_ir,
        &ctx,
        loaded.merged_sheet_expr.as_deref(),
        &env,
    )?;

    let mut static_lets = String::new();
    for (name, expr) in &args.bindings {
        static_lets.push_str(&format!("let __b_{name} = ::std::rc::Rc::new({expr});"));
    }

    let arg_handlers = codegen_view::collect_arg_event_handlers(&loaded.aur_ir);
    let mut hot_binds = String::from("let mut __bindings = ::aureole::markup::ViewBindings::new();");
    hot_binds.push_str(&component_bindings(&loaded));
    for (name, expr) in &args.bindings {
        if let Some(kind) = arg_handlers.get(name) {
            let bind = match kind {
                codegen_view::Callback::Event(ty) => format!("bind_event::<::aureole::{ty}>({name:?}, __fn_{name})"),
                codegen_view::Callback::Values(count) => {
                    let call = action_call(&format!("(__fn_{name})"), *count);
                    format!("bind_action_args({name:?}, {call})")
                }
            };
            hot_binds.push_str(&format!("let __fn_{name} = {expr}; __bindings = __bindings.{bind};"));
        } else {
            hot_binds.push_str(&format!(
                "let __probe = ::aureole::markup::BindProbe::new({expr});
                 if let ::core::option::Option::Some(__b) = (&&&__probe).probe_bind() {{ __bindings = __bindings.bind({name:?}, __b); }}
                 else if let ::core::option::Option::Some(__v) = __probe.0.take() {{ __bindings = __bindings.bind_typed({name:?}, __v); }}"
            ));
        }
    }

    let aur_abs = &loaded.aur_abs;
    let dep_includes = &loaded.dep_includes;

    let generated = format!(
        r#"{{
    {dep_includes}
    ::aureole::markup::__dispatch_backend!(
        hot: {{
            #[allow(unused_imports)]
            use ::aureole::markup::{{BindProbeFallback as _, BindProbeHit as _, BindProbeSlot as _}};
            {hot_binds}
            ::aureole::markup::__private::watch_view(
                {aur_abs:?},
                ::core::include_str!({aur_abs:?}),
                &[{sources}],
                __bindings,
            )
        }},
        static: {{
            {static_lets}
            {static_body}
        }}
    )
}}"#,
        sources = embedded_sources(&loaded.dependencies)
    );

    generated.parse().map_err(|e| format!("`aur!` 展开失败：{e:?}"))
}

fn embedded_sources(paths: &[String]) -> String {
    paths.iter().map(|p| format!("({p:?}, ::core::include_str!({p:?}))")).collect::<Vec<_>>().join(", ")
}

fn expand_style_sheet(input: TokenStream) -> Result<TokenStream, String> {
    let rel = parse_rust::parse_required_string_arg(input)?;
    let s_path = path::resolve_asset_path(Some(&rel), "aurs")?;
    let s_abs = s_path.display().to_string();
    let mut visiting = Vec::new();
    let mut dep_paths = Vec::new();
    let (static_sheet, _) = load_aurs_recursive(&s_path, &mut visiting, &mut dep_paths)?;

    let mut dep_includes = String::new();
    for dep in &dep_paths {
        dep_includes.push_str(&format!("const _: &[u8] = ::core::include_bytes!({dep:?});"));
    }

    let generated = format!(
        r#"{{
    {dep_includes}
    ::aureole::markup::__dispatch_backend!(
        hot: {{ ::aureole::markup::__private::watch_sheet({s_abs:?}, {static_sheet}) }},
        static: {{ ::aureole::Prop::Static({static_sheet}) }}
    )
}}"#
    );
    generated.parse().map_err(|e| format!("`style_sheet!` 展开失败：{e:?}"))
}

fn compile_error(msg: &str) -> TokenStream {
    format!("::core::compile_error!({msg:?});").parse().expect("valid compile_error")
}
