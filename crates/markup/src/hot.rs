//! 调试期热重载引擎：
//! - 仅改 `.aurs`：原地替换 `Signal<StyleSheet>`，不重建任何元素，输入焦点、光标与滚动位置完整保留；
//! - 修改 `.aur`（含同文件内联 `<style>` 与导入的 `.aur` 子组件）：后台解析校验后原子切换，`.rs` 中持有的全部 `Signal` 状态零丢失；
//! - 写错语法：保持上次可用的界面不崩溃，在底部浮现带 `file:line:col` 的错误提示条，保存修正后自动消失。

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
#[cfg(feature = "devtools")]
use std::path::Path;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

use aureole_core::{Align, Element, StyleSheet, column, text};
use markup_syntax::{ViewIr, format_diagnostics, parse_aur, validate_view_with_vars};
use reactive::{Signal, signal};
use scene::Color;

use crate::bindings::ViewBindings;
use crate::runtime::{CompiledAurComponent, render_node};
use crate::sheet::{
    ResolverRef, VarMap, compile_inline_style, compile_sheet_with_imports_and_vars,
    compile_sheet_with_resolver, merge_sheets,
};

/// 跨文件源解析器：给定 `(当前文件标识, 相对引用路径)`，返回 `Some((解析后规范标识, 文件文本))`。
///
/// 供多文件 `.aur` 组件引入与工作台纯内存热预览复用（磁盘热重载默认使用文件系统解析器）。
pub type SourceResolver = Rc<dyn Fn(&str, &str) -> Option<(String, String)>>;

struct ExternalSheetEntry {
    name: String,
    sheet: StyleSheet,
    vars: VarMap,
}

struct CompiledImports {
    aur_components: HashMap<String, CompiledAurComponent>,
    rust_aliases: HashMap<String, String>,
    deps: Vec<String>,
}

/// 可控的热重载视图会话（供集成测试与工作台预览驱动热更新，也作为磁盘监视器的底层状态机）。
#[derive(Clone)]
pub struct HotSession {
    aur_name: String,
    aur_src: Rc<RefCell<String>>,
    base_dir: Option<PathBuf>,
    resolver: Option<SourceResolver>,
    auto_resolve_styles: bool,
    scoped: Rc<Cell<bool>>,
    view: Signal<Arc<ViewIr>>,
    revision: Signal<u64>,
    /// 外部 `use` / `<style src=...>` 编译结果
    sheets: Rc<RefCell<Vec<ExternalSheetEntry>>>,
    /// 同文件内联 `<style [scoped]>` / `style [scoped] { ... }` 编译合并后的样式表
    inline_sheet: Rc<RefCell<StyleSheet>>,
    merged_sheet: Signal<StyleSheet>,
    /// 当前 `.aur` 顶部 `<import>` / `import` 引入的声明式 `.aur` 子组件
    aur_components: Rc<RefCell<HashMap<String, CompiledAurComponent>>>,
    /// 当前 `.aur` 顶部引入的 Rust 组件路径别名
    rust_aliases: Rc<RefCell<HashMap<String, String>>>,
    error: Signal<Option<String>>,
}

#[cfg_attr(not(feature = "devtools"), allow(dead_code))]
struct InitArtifacts {
    sheet_import_deps: Vec<Vec<PathBuf>>,
    extra_watch_deps: Vec<PathBuf>,
}

impl HotSession {
    /// 用初始 `.aur` 源码与初始 `.aurs` 源码列表创建热重载会话（自动支持同文件内联 `<style>`）。
    pub fn new(aur_name: &str, aur_src: &str, initial_sheets: &[(&str, &str)]) -> Result<Self, String> {
        Self::new_inner(aur_name, None, None, aur_src, initial_sheets).map(|(s, _)| s)
    }

    /// 使用自定义跨文件源解析器创建热重载会话（支持 `<import from="./child.aur" />`、子组件嵌套与纯内存多文件预览）。
    ///
    /// 当 `initial_sheets` 为空时，会话会自动经 `resolver` 解析 `.aur` 顶部引入的全部 `.aurs` 样式表。
    pub fn new_with_resolver(
        aur_name: &str,
        aur_src: &str,
        initial_sheets: &[(&str, &str)],
        resolver: SourceResolver,
    ) -> Result<Self, String> {
        Self::new_inner(aur_name, None, Some(resolver), aur_src, initial_sheets).map(|(s, _)| s)
    }

    /// 结合磁盘基准目录创建热重载会话，同时递归解析 `@import` 与 `.aur` 子组件并返回全部依赖路径。
    #[cfg(feature = "devtools")]
    fn new_with_base(
        aur_name: &str,
        base_dir: PathBuf,
        aur_src: &str,
        initial_sheets: &[(&str, &str)],
    ) -> Result<(Self, InitArtifacts), String> {
        let resolver = make_disk_resolver(base_dir.clone());
        Self::new_inner(aur_name, Some(base_dir), Some(resolver), aur_src, initial_sheets)
    }

    fn new_inner(
        aur_name: &str,
        base_dir: Option<PathBuf>,
        resolver: Option<SourceResolver>,
        aur_src: &str,
        initial_sheets: &[(&str, &str)],
    ) -> Result<(Self, InitArtifacts), String> {
        let ir = parse_aur(aur_src).map_err(|d| d.format_with(aur_name, aur_src))?;
        let auto_resolve_styles = initial_sheets.is_empty() && resolver.is_some();

        let mut compiled_sheets = Vec::new();
        let mut sheet_import_deps = Vec::new();
        let mut extra_watch_deps = Vec::new();
        let mut external_vars = HashMap::new();

        if auto_resolve_styles {
            let resolve = resolver.as_ref().expect("checked");
            for s_use in &ir.styles {
                let Some((resolved_key, sheet_src)) = resolve(aur_name, &s_use.path) else {
                    return Err(format!("无法读取 `.aur` 引用的样式表 `{}`", s_use.path));
                };
                record_dep_path(&mut extra_watch_deps, &resolved_key);
                let mut compiled =
                    compile_sheet_with_resolver(&sheet_src, &resolved_key, Some(resolve.as_ref()))?;
                for d in compiled.deps {
                    record_dep_path(&mut extra_watch_deps, &d);
                }
                if s_use.scoped {
                    compiled.sheet = compiled.sheet.scoped();
                }
                external_vars.extend(compiled.vars.clone());
                compiled_sheets.push(ExternalSheetEntry {
                    name: s_use.path.clone(),
                    sheet: compiled.sheet,
                    vars: compiled.vars,
                });
                sheet_import_deps.push(Vec::new());
            }
        } else {
            for (idx, &(name, src)) in initial_sheets.iter().enumerate() {
                let is_scoped = ir.styles.get(idx).is_some_and(|s| s.scoped);
                let (mut sheet, vars, deps) = if let Some(dir) = &base_dir {
                    let full = dir.join(name);
                    let c = compile_sheet_with_imports_and_vars(src, &full)?;
                    (c.sheet, c.vars, c.deps)
                } else {
                    let c = compile_sheet_with_resolver(src, name, resolver.as_deref())?;
                    (c.sheet, c.vars, Vec::new())
                };
                if is_scoped {
                    sheet = sheet.scoped();
                }
                external_vars.extend(vars.clone());
                compiled_sheets.push(ExternalSheetEntry { name: name.to_owned(), sheet, vars });
                sheet_import_deps.push(deps);
            }
        }

        let errs = validate_view_with_vars(&ir, &external_vars);
        if !errs.is_empty() {
            return Err(format_diagnostics(aur_name, aur_src, &errs));
        }

        let (inline_sheet, inline_deps) = compile_inline_styles(
            &ir,
            aur_name,
            aur_src,
            &external_vars,
            resolver.as_deref(),
        )?;
        for d in inline_deps {
            record_dep_path(&mut extra_watch_deps, &d);
        }

        let compiled_imports = compile_imported_components(&ir, aur_name, resolver.as_deref())?;
        for d in compiled_imports.deps {
            record_dep_path(&mut extra_watch_deps, &d);
        }

        let scoped = ir.styles.iter().any(|s| s.scoped) || ir.inline_styles.iter().any(|s| s.scoped);
        let merged = compose_merged_sheet(&compiled_sheets, &inline_sheet, scoped);

        Ok((
            Self {
                aur_name: aur_name.to_owned(),
                aur_src: Rc::new(RefCell::new(aur_src.to_owned())),
                base_dir,
                resolver,
                auto_resolve_styles,
                scoped: Rc::new(Cell::new(scoped)),
                view: signal(Arc::new(ir)),
                revision: signal(0),
                sheets: Rc::new(RefCell::new(compiled_sheets)),
                inline_sheet: Rc::new(RefCell::new(inline_sheet)),
                merged_sheet: signal(merged),
                aur_components: Rc::new(RefCell::new(compiled_imports.aur_components)),
                rust_aliases: Rc::new(RefCell::new(compiled_imports.rust_aliases)),
                error: signal(None),
            },
            InitArtifacts { sheet_import_deps, extra_watch_deps },
        ))
    }

    /// 热更新 `.aur` 视图源码（含内联 `<style>` 与组件引入）：成功则原子切换并清空错误；失败则保留旧画面并写入错误提示。
    pub fn reload_aur(&self, src: &str) -> Result<(), String> {
        let ir = match parse_aur(src) {
            Ok(ir) => ir,
            Err(d) => {
                let err = d.format_with(&self.aur_name, src);
                tracing::warn!(file = %self.aur_name, "`.aur` 热重载解析失败：\n{err}");
                self.error.set(Some(err.clone()));
                return Err(err);
            }
        };

        // 若采用自动解析模式（如工作台预览），同步重解外部 `.aurs`
        let next_external_sheets = if self.auto_resolve_styles
            && let Some(resolve) = &self.resolver
        {
            let mut list = Vec::with_capacity(ir.styles.len());
            for s_use in &ir.styles {
                let Some((resolved_key, sheet_src)) = resolve(&self.aur_name, &s_use.path) else {
                    let err = format!("无法读取 `.aur` 引用的样式表 `{}`", s_use.path);
                    self.error.set(Some(err.clone()));
                    return Err(err);
                };
                match compile_sheet_with_resolver(&sheet_src, &resolved_key, Some(resolve.as_ref())) {
                    Ok(mut c) => {
                        if s_use.scoped {
                            c.sheet = c.sheet.scoped();
                        }
                        list.push(ExternalSheetEntry {
                            name: s_use.path.clone(),
                            sheet: c.sheet,
                            vars: c.vars,
                        });
                    }
                    Err(err) => {
                        self.error.set(Some(err.clone()));
                        return Err(err);
                    }
                }
            }
            Some(list)
        } else {
            None
        };

        let ext_vars = match &next_external_sheets {
            Some(list) => collect_vars(list),
            None => collect_vars(&self.sheets.borrow()),
        };

        let errs = validate_view_with_vars(&ir, &ext_vars);
        if !errs.is_empty() {
            let err = format_diagnostics(&self.aur_name, src, &errs);
            tracing::warn!(file = %self.aur_name, "`.aur` 热重载校验失败：\n{err}");
            self.error.set(Some(err.clone()));
            return Err(err);
        }

        let inline_sheet = match compile_inline_styles(
            &ir,
            &self.aur_name,
            src,
            &ext_vars,
            self.resolver.as_deref(),
        ) {
            Ok((sheet, _)) => sheet,
            Err(err) => {
                tracing::warn!(file = %self.aur_name, "`.aur` 内联样式热重载失败：\n{err}");
                self.error.set(Some(err.clone()));
                return Err(err);
            }
        };

        let compiled_imports =
            match compile_imported_components(&ir, &self.aur_name, self.resolver.as_deref()) {
                Ok(ci) => ci,
                Err(err) => {
                    tracing::warn!(file = %self.aur_name, "`.aur` 子组件热重载失败：\n{err}");
                    self.error.set(Some(err.clone()));
                    return Err(err);
                }
            };

        if let Some(list) = next_external_sheets {
            *self.sheets.borrow_mut() = list;
        }
        let next_scoped = ir.styles.iter().any(|s| s.scoped) || ir.inline_styles.iter().any(|s| s.scoped);
        self.scoped.set(next_scoped);
        *self.inline_sheet.borrow_mut() = inline_sheet.clone();
        let merged = compose_merged_sheet(&self.sheets.borrow(), &inline_sheet, next_scoped);
        *self.aur_src.borrow_mut() = src.to_owned();
        *self.aur_components.borrow_mut() = compiled_imports.aur_components;
        *self.rust_aliases.borrow_mut() = compiled_imports.rust_aliases;
        self.merged_sheet.set(merged);
        self.view.set(Arc::new(ir));
        self.revision.update(|r| *r += 1);
        self.error.set(None);
        Ok(())
    }

    /// 当被 `<import>` 引入的子 `.aur` 文件或其样式表变动时，重新解析全部依赖并原子刷新（保留宿主 `Signal` 状态）。
    pub fn reload_dependencies(&self) -> Result<(), String> {
        let src = self.aur_src.borrow().clone();
        self.reload_aur(&src)
    }

    /// 原地热更新第 `index` 份 `.aurs` 样式表：只更新 `Signal<StyleSheet>`，**不递增视图修订号、不重建任何节点**。
    pub fn reload_sheet(&self, index: usize, src: &str) -> Result<(), String> {
        let name = self
            .sheets
            .borrow()
            .get(index)
            .map(|e| e.name.clone())
            .unwrap_or_else(|| format!("sheet[{index}].aurs"));
        let compiled = if let Some(dir) = &self.base_dir {
            compile_sheet_with_imports_and_vars(src, &dir.join(&name)).map(|c| (c.sheet, c.vars))
        } else {
            compile_sheet_with_resolver(src, &name, self.resolver.as_deref()).map(|c| (c.sheet, c.vars))
        };
        match compiled {
            Ok((mut sheet, vars)) => {
                let ir = reactive::untracked(|| self.view.get());
                if ir.styles.get(index).is_some_and(|s| s.scoped) {
                    sheet = sheet.scoped();
                }
                {
                    let mut list = self.sheets.borrow_mut();
                    if index < list.len() {
                        list[index].sheet = sheet;
                        list[index].vars = vars;
                    } else {
                        list.push(ExternalSheetEntry { name, sheet, vars });
                    }
                    // 若存在同文件内联样式，基于最新外部 `$var` 原地重编（仍不递增视图修订号）
                    let ext_vars = collect_vars(&list);
                    if !ir.inline_styles.is_empty() {
                        let aur_src = self.aur_src.borrow();
                        match compile_inline_styles(&ir, &self.aur_name, &aur_src, &ext_vars, self.resolver.as_deref()) {
                            Ok((next_inline, _)) => {
                                *self.inline_sheet.borrow_mut() = next_inline;
                            }
                            Err(err) => {
                                self.error.set(Some(err.clone()));
                                return Err(err);
                            }
                        }
                    }
                    let merged = compose_merged_sheet(&list, &self.inline_sheet.borrow(), self.scoped.get());
                    self.merged_sheet.set(merged);
                }
                self.error.set(None);
                Ok(())
            }
            Err(err) => {
                tracing::warn!(file = %name, "`.aurs` 热重载解析失败：\n{err}");
                self.error.set(Some(err.clone()));
                Err(err)
            }
        }
    }

    /// 当被 `@import` 引入的子样式表变化时，从磁盘重新编译第 `index` 份主样式表并原地热换。
    #[cfg(feature = "devtools")]
    pub fn reload_sheet_from_disk(&self, index: usize, main_path: &Path) -> Result<(), String> {
        let src = std::fs::read_to_string(main_path)
            .map_err(|e| format!("无法读取 `{}`：{e}", main_path.display()))?;
        self.reload_sheet(index, &src)
    }

    /// 当前最近一次热重载错误（无错误时为 `None`）。
    pub fn error_signal(&self) -> Signal<Option<String>> {
        self.error
    }

    /// 当前合并后的响应式样式表信号。
    pub fn sheet_signal(&self) -> Signal<StyleSheet> {
        self.merged_sheet
    }

    /// 当前 `.aur` 重建修订号（仅 `.aur` 结构或子组件热更新时递增；改 `.aurs` 不变）。
    pub fn revision(&self) -> u64 {
        self.revision.get()
    }

    /// 将热重载会话挂载为实时响应的 [`Element`]。
    pub fn into_element(self, bindings: ViewBindings) -> Element {
        let view_sig = self.view;
        let rev_sig = self.revision;
        let sheet_sig = self.merged_sheet;
        let err_sig = self.error;
        let comps_cell = self.aur_components;
        let aliases_cell = self.rust_aliases;

        column()
            .align(Align::Stretch)
            .stylesheet(sheet_sig)
            .each(
                move || vec![rev_sig.get()],
                |rev| *rev,
                move |_| {
                    let ir = reactive::untracked(|| view_sig.get());
                    let b = bindings.clone().with_declarative_imports(
                        Rc::new(comps_cell.borrow().clone()),
                        Rc::new(aliases_cell.borrow().clone()),
                        Some(sheet_sig),
                    );
                    render_node(&ir.root, &b)
                },
            )
            .child_when(
                move || err_sig.with(|e| e.is_some()),
                move || error_banner(err_sig),
            )
    }
}

fn collect_vars(sheets: &[ExternalSheetEntry]) -> VarMap {
    let mut out = HashMap::new();
    for entry in sheets {
        out.extend(entry.vars.clone());
    }
    out
}

fn compose_merged_sheet(
    sheets: &[ExternalSheetEntry],
    inline_sheet: &StyleSheet,
    scoped: bool,
) -> StyleSheet {
    let mut all: Vec<StyleSheet> = sheets.iter().map(|e| e.sheet.clone()).collect();
    if !inline_sheet.is_empty() || inline_sheet.is_scoped() {
        all.push(inline_sheet.clone());
    }
    let mut merged = merge_sheets(&all);
    if scoped {
        merged = merged.scoped();
    }
    merged
}

fn compile_inline_styles(
    ir: &ViewIr,
    aur_file: &str,
    aur_src: &str,
    external_vars: &VarMap,
    resolver: Option<ResolverRef<'_>>,
) -> Result<(StyleSheet, Vec<String>), String> {
    if ir.inline_styles.is_empty() {
        return Ok((StyleSheet::new(), Vec::new()));
    }
    let mut vars = external_vars.clone();
    let mut merged = StyleSheet::new();
    let mut deps = Vec::new();
    for inline in &ir.inline_styles {
        let (sheet, sub_deps) = compile_inline_style(inline, aur_file, aur_src, &mut vars, resolver)?;
        for d in sub_deps {
            if !deps.contains(&d) {
                deps.push(d);
            }
        }
        merged = merged.extend(&sheet);
    }
    Ok((merged, deps))
}

fn compile_imported_components(
    ir: &ViewIr,
    aur_key: &str,
    resolver: Option<ResolverRef<'_>>,
) -> Result<CompiledImports, String> {
    let mut visiting = vec![aur_key.to_owned()];
    let mut deps = Vec::new();
    compile_imports_inner(ir, aur_key, resolver, &mut visiting, &mut deps)
}

fn compile_imports_inner(
    ir: &ViewIr,
    parent_key: &str,
    resolver: Option<ResolverRef<'_>>,
    visiting: &mut Vec<String>,
    deps: &mut Vec<String>,
) -> Result<CompiledImports, String> {
    let mut aur_comps = HashMap::new();
    let mut rust_aliases = HashMap::new();

    for imp in &ir.imports {
        if !imp.is_aur {
            rust_aliases.insert(imp.alias.clone(), imp.source.clone());
            continue;
        }
        let Some(resolve) = resolver else {
            return Err(format!(
                "组件 `{}` 引入了声明式文件 `{}`，但当前会话未提供跨文件解析器（请使用 `HotSession::new_with_resolver` 或 `live_view`）",
                imp.alias, imp.source
            ));
        };
        let Some((child_key, child_src)) = resolve(parent_key, &imp.source) else {
            return Err(format!(
                "找不到引入的声明式组件 `{}`（别名 `{}`，自 `{parent_key}`）",
                imp.source, imp.alias
            ));
        };
        if let Some(pos) = visiting.iter().position(|k| k == &child_key) {
            let chain: Vec<&str> = visiting[pos..]
                .iter()
                .map(String::as_str)
                .chain(std::iter::once(child_key.as_str()))
                .collect();
            return Err(format!("检测到循环组件引入：{}", chain.join(" -> ")));
        }
        if !deps.contains(&child_key) {
            deps.push(child_key.clone());
        }

        visiting.push(child_key.clone());
        let child_ir = parse_aur(&child_src).map_err(|d| d.format_with(&child_key, &child_src))?;

        let mut ext_vars = HashMap::new();
        let mut child_sheet = StyleSheet::new();
        let mut child_scoped = child_ir.styles.iter().any(|s| s.scoped)
            || child_ir.inline_styles.iter().any(|s| s.scoped);
        for s_use in &child_ir.styles {
            let Some((s_key, s_src)) = resolve(&child_key, &s_use.path) else {
                visiting.pop();
                return Err(format!(
                    "找不到子组件 `{child_key}` 引用的样式表 `{}`",
                    s_use.path
                ));
            };
            if !deps.contains(&s_key) {
                deps.push(s_key.clone());
            }
            let mut compiled = compile_sheet_with_resolver(&s_src, &s_key, Some(resolve))?;
            for d in compiled.deps {
                if !deps.contains(&d) {
                    deps.push(d);
                }
            }
            if s_use.scoped {
                compiled.sheet = compiled.sheet.scoped();
            }
            ext_vars.extend(compiled.vars);
            child_sheet = child_sheet.extend(&compiled.sheet);
        }

        let errs = validate_view_with_vars(&child_ir, &ext_vars);
        if !errs.is_empty() {
            visiting.pop();
            return Err(format_diagnostics(&child_key, &child_src, &errs));
        }

        let (inline_sheet, inline_deps) =
            compile_inline_styles(&child_ir, &child_key, &child_src, &ext_vars, Some(resolve))?;
        for d in inline_deps {
            if !deps.contains(&d) {
                deps.push(d);
            }
        }
        if inline_sheet.is_scoped() {
            child_scoped = true;
        }
        child_sheet = child_sheet.extend(&inline_sheet);
        if child_scoped {
            child_sheet = child_sheet.scoped();
        }

        let sub = compile_imports_inner(&child_ir, &child_key, Some(resolve), visiting, deps)?;
        visiting.pop();

        aur_comps.insert(
            imp.alias.clone(),
            CompiledAurComponent::new(Arc::new(child_ir), child_sheet, sub.aur_components, sub.rust_aliases),
        );
    }

    Ok(CompiledImports { aur_components: aur_comps, rust_aliases, deps: deps.clone() })
}

fn record_dep_path(out: &mut Vec<PathBuf>, key: &str) {
    let p = PathBuf::from(key);
    if !out.contains(&p) {
        out.push(p);
    }
}

#[cfg(feature = "devtools")]
fn make_disk_resolver(fallback_dir: PathBuf) -> SourceResolver {
    Rc::new(move |from_file: &str, rel_path: &str| {
        let base = Path::new(from_file)
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(fallback_dir.as_path());
        let candidate = base.join(rel_path);
        let canonical = std::fs::canonicalize(&candidate).unwrap_or(candidate);
        let text = std::fs::read_to_string(&canonical).ok()?;
        Some((canonical.display().to_string(), text))
    })
}

fn error_banner(err_sig: Signal<Option<String>>) -> Element {
    column()
        .name("aureole_markup_error_banner")
        .margin_top(8.0)
        .padding_x(12.0)
        .padding_y(10.0)
        .radius(6.0)
        .background(Color::hex(0x2d1215))
        .border(1.0, Color::hex(0xe5534b))
        .gap(4.0)
        .child(text("标记热重载错误（已保留上次可用界面）").font_size(12.0).font_weight(600.0).color(Color::hex(0xff8a80)))
        .child(
            text(move || err_sig.get().unwrap_or_default())
                .font_size(12.0)
                .color(Color::hex(0xffd7d5)),
        )
}

/// 监视磁盘上的 `.aurs` 文件及其全部 `@import` 依赖，返回自动原地热更新的 `Signal<StyleSheet>`。
#[cfg(feature = "devtools")]
pub fn live_style_sheet(path: impl AsRef<std::path::Path>, fallback_src: &'static str) -> Signal<StyleSheet> {
    let path = path.as_ref().to_path_buf();
    let label = path.display().to_string();
    let (initial, initial_deps) = crate::sheet::compile_sheet_with_imports(fallback_src, &path)
        .unwrap_or_else(|_| (StyleSheet::new(), Vec::new()));
    let out = signal(initial);

    let main_watch = devtools::watch_file(&path);
    let mut first_main = true;
    let path_main = path.clone();
    let label_main = label.clone();
    reactive::effect(move || {
        let src = main_watch.get();
        if first_main {
            first_main = false;
            return;
        }
        if !src.is_empty() {
            match crate::sheet::compile_sheet_with_imports(&src, &path_main) {
                Ok((sheet, _)) => out.set(sheet),
                Err(err) => tracing::warn!(file = %label_main, "`.aurs` 热重载失败：\n{err}"),
            }
        }
    });

    for dep in initial_deps {
        let dep_watch = devtools::watch_file(&dep);
        let mut first_dep = true;
        let path_dep = path.clone();
        let label_dep = label.clone();
        reactive::effect(move || {
            let src = dep_watch.get();
            if first_dep {
                first_dep = false;
                return;
            }
            if !src.is_empty()
                && let Ok(main_src) = std::fs::read_to_string(&path_dep)
            {
                match crate::sheet::compile_sheet_with_imports(&main_src, &path_dep) {
                    Ok((sheet, _)) => out.set(sheet),
                    Err(err) => tracing::warn!(file = %label_dep, "`.aurs` @import 依赖热重载失败：\n{err}"),
                }
            }
        });
    }

    out
}

/// 监视磁盘上的 `.aur`、所有引入的声明式子 `.aur` 与 `.aurs` 样式表，构造热重载视图元素。
#[cfg(feature = "devtools")]
pub fn live_view(
    aur_path: impl AsRef<std::path::Path>,
    fallback_aur: &'static str,
    fallback_sheets: &'static [(&'static str, &'static str)],
    bindings: ViewBindings,
) -> Element {
    let aur_path = aur_path.as_ref().to_path_buf();
    let aur_label = aur_path.display().to_string();
    let base_dir = aur_path.parent().map(std::path::Path::to_path_buf).unwrap_or_default();

    let (session, arts) =
        match HotSession::new_with_base(&aur_label, base_dir.clone(), fallback_aur, fallback_sheets) {
            Ok(pair) => pair,
            Err(err) => {
                tracing::error!(file = %aur_label, "初始 `.aur` 视图加载失败：\n{err}");
                return column().child(text(err).color(Color::hex(0xe5534b)));
            }
        };
    let imported_deps = arts.sheet_import_deps;
    let extra_deps = arts.extra_watch_deps;

    // 监视 `.aur` 文件本身
    let watched_aur = devtools::watch_file(&aur_path);
    let mut first_aur = true;
    let s_aur = session.clone();
    reactive::effect(move || {
        let src = watched_aur.get();
        if first_aur {
            first_aur = false;
            return;
        }
        if !src.is_empty() {
            let _ = s_aur.reload_aur(&src);
        }
    });

    // 逐一监视直接关联的 `.aurs` 文件及其全部 `@import` 依赖（只换 StyleSheet，不重建视图节点）
    for (idx, &(rel_path, _)) in fallback_sheets.iter().enumerate() {
        let full = base_dir.join(rel_path);
        let watched_sheet = devtools::watch_file(&full);
        let mut first_sheet = true;
        let s_sheet = session.clone();
        reactive::effect(move || {
            let src = watched_sheet.get();
            if first_sheet {
                first_sheet = false;
                return;
            }
            if !src.is_empty() {
                let _ = s_sheet.reload_sheet(idx, &src);
            }
        });

        if let Some(deps) = imported_deps.get(idx) {
            for dep_path in deps {
                let watched_dep = devtools::watch_file(dep_path);
                let mut first_dep = true;
                let s_dep = session.clone();
                let main_full = full.clone();
                reactive::effect(move || {
                    let src = watched_dep.get();
                    if first_dep {
                        first_dep = false;
                        return;
                    }
                    if !src.is_empty() {
                        let _ = s_dep.reload_sheet_from_disk(idx, &main_full);
                    }
                });
            }
        }
    }

    // 监视全部引入的 `.aur` 子组件及其样式表（变动后实时热重载，保留宿主 `Signal` 状态）
    for dep_path in extra_deps {
        if !dep_path.exists() {
            continue;
        }
        let watched_dep = devtools::watch_file(&dep_path);
        let mut first_dep = true;
        let s_dep = session.clone();
        reactive::effect(move || {
            let src = watched_dep.get();
            if first_dep {
                first_dep = false;
                return;
            }
            if !src.is_empty() {
                let _ = s_dep.reload_dependencies();
            }
        });
    }

    session.into_element(bindings)
}
