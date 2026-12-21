//! 零外部依赖的轻量 Rust 记号流扫描：提取 `#[view]` 结构体字段、`#[view_methods]` 方法签名，
//! 以及 `aur!("./foo.aur", { a, b: expr })`、`style_sheet!("./foo.aurs")` 的宏参数。

use proc_macro::{Delimiter, TokenStream, TokenTree};

/// `struct` 定义的摘要（名字与具名字段列表）。
pub struct StructInfo {
    /// 结构体标识符
    pub name: String,
    /// 具名字段列表
    pub fields: Vec<String>,
    /// 字段的类型（去掉空白的记号文本，如 `Signal<bool>`、`aureole::Signal<String>`），和 `fields` 一一对应
    pub field_types: Vec<String>,
    /// 结构体带泛型参数（`struct Page<T>`）：这时不能直接写 `Page::常量`
    pub has_generics: bool,
}

/// `impl` 块里单个可导出方法的签名摘要。
pub struct MethodInfo {
    /// 方法名
    pub name: String,
    /// 是否带返回类型（`-> Ret`）
    pub has_return: bool,
    /// 返回类型是否是 `-> impl ...View`（Rust 2024 精确捕获规则下需在闭包内立即转成 `'static` 的 `Element`）
    pub returns_impl_view: bool,
    /// 除 `&self` 外的形参个数
    pub param_count: usize,
    /// 单个借用事件参数。
    pub event_ref: bool,
}

/// `impl Type { ... }` 摘要。
pub struct ImplInfo {
    /// 目标类型名（完整路径文本，如 `CounterPanel`）
    pub target_ty: String,
    /// 接收 `&self` 的方法列表
    pub methods: Vec<MethodInfo>,
}

/// `aur!("./foo.aur", { a, b: expr })` 的参数解析结果。
pub struct ViewMacroArgs {
    /// `.aur` 相对路径
    pub path: String,
    /// 绑定项：`(在 .aur 中的名字, Rust 表达式源码)`
    pub bindings: Vec<(String, String)>,
}

/// 解析可选的单个字符串字面量参数（如 `#[view]` 或 `#[view("./panel.aur")]`）。
pub fn parse_optional_string_arg(input: TokenStream) -> Result<Option<String>, String> {
    let trees: Vec<TokenTree> = input.into_iter().collect();
    if trees.is_empty() {
        return Ok(None);
    }
    if trees.len() == 1
        && let TokenTree::Literal(lit) = &trees[0]
        && let Some(s) = unquote_string(&lit.to_string())
    {
        return Ok(Some(s));
    }
    Err("属性参数仅支持可选的路径字符串，例如 `#[aureole::view]` 或 `#[aureole::view(\"./panel.aur\")]`".to_owned())
}

/// 解析必须的单个字符串字面量参数（如 `style_sheet!("./panel.aurs")`）。
pub fn parse_required_string_arg(input: TokenStream) -> Result<String, String> {
    parse_optional_string_arg(input)?.ok_or_else(|| "需要传入文件路径字符串，例如 `\"./panel.aurs\"`".to_owned())
}

/// 解析 `aur!("./foo.aur")` 或 `aur!("./foo.aur", { a, b: expr })`。
pub fn parse_view_macro_args(input: TokenStream) -> Result<ViewMacroArgs, String> {
    let trees: Vec<TokenTree> = input.into_iter().collect();
    if trees.is_empty() {
        return Err("`aur!` 至少需要传入 `.aur` 路径，例如 `aur!(\"./panel.aur\", { count })`".to_owned());
    }
    let TokenTree::Literal(lit) = &trees[0] else {
        return Err("`aur!` 的第一个参数必须是 `.aur` 路径字符串".to_owned());
    };
    let Some(path) = unquote_string(&lit.to_string()) else {
        return Err("`aur!` 的第一个参数必须是字符串字面量".to_owned());
    };
    if trees.len() == 1 {
        return Ok(ViewMacroArgs { path, bindings: Vec::new() });
    }
    if !matches!(&trees[1], TokenTree::Punct(p) if p.as_char() == ',') {
        return Err("`aur!` 路径后请用 `,` 分隔绑定表 `{ ... }`".to_owned());
    }
    if trees.len() == 2 {
        return Ok(ViewMacroArgs { path, bindings: Vec::new() });
    }
    let TokenTree::Group(group) = &trees[2] else {
        return Err("`aur!` 第二个参数应为 `{ 绑定1, 绑定2: 表达式 }` 绑定表".to_owned());
    };
    if group.delimiter() != Delimiter::Brace {
        return Err("`aur!` 绑定表必须用花括号 `{ ... }` 包裹".to_owned());
    }
    let bindings = parse_binding_entries(group.stream())?;
    Ok(ViewMacroArgs { path, bindings })
}

fn parse_binding_entries(stream: TokenStream) -> Result<Vec<(String, String)>, String> {
    let trees: Vec<TokenTree> = stream.into_iter().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < trees.len() {
        let TokenTree::Ident(name_ident) = &trees[i] else {
            return Err(format!("绑定表项期望标识符，实际遇到 `{}`", trees[i]));
        };
        let name = name_ident.to_string();
        i += 1;
        if i < trees.len() && matches!(&trees[i], TokenTree::Punct(p) if p.as_char() == ':') {
            i += 1;
            let expr_start = i;
            while i < trees.len() && !matches!(&trees[i], TokenTree::Punct(p) if p.as_char() == ',') {
                i += 1;
            }
            if expr_start == i {
                return Err(format!("绑定项 `{name}:` 后缺少表达式"));
            }
            let expr: TokenStream = trees[expr_start..i].iter().cloned().collect();
            out.push((name, expr.to_string()));
        } else {
            out.push((name.clone(), name));
        }
        if i < trees.len() && matches!(&trees[i], TokenTree::Punct(p) if p.as_char() == ',') {
            i += 1;
        }
    }
    Ok(out)
}

/// 提取结构体名与具名字段列表。
pub fn parse_struct_info(input: TokenStream) -> Result<StructInfo, String> {
    let trees: Vec<TokenTree> = input.into_iter().collect();
    let mut i = 0;
    // 跳过属性 `#[...]`、可见性 `pub(...)` 等，找到 `struct` 关键字
    while i < trees.len() {
        if let TokenTree::Ident(id) = &trees[i]
            && id.to_string() == "struct"
        {
            i += 1;
            break;
        }
        i += 1;
    }
    let Some(TokenTree::Ident(name_id)) = trees.get(i) else {
        return Err("`#[aureole::view]` 必须标注在具名结构体 `struct Name { ... }` 上".to_owned());
    };
    let name = name_id.to_string();
    i += 1;
    let has_generics = matches!(trees.get(i), Some(TokenTree::Punct(p)) if p.as_char() == '<');

    // 跳过泛型 / where 子句，寻找结构体字段体 `{ ... }`
    let mut fields = Vec::new();
    while i < trees.len() {
        if let TokenTree::Group(g) = &trees[i]
            && g.delimiter() == Delimiter::Brace
        {
            fields = parse_struct_fields(g.stream());
            break;
        }
        i += 1;
    }
    let (fields, field_types) = fields.into_iter().unzip();
    Ok(StructInfo { name, fields, field_types, has_generics })
}

/// 字段名和类型文本；类型里尖括号内的逗号不算字段分隔
fn parse_struct_fields(body: TokenStream) -> Vec<(String, String)> {
    let trees: Vec<TokenTree> = body.into_iter().collect();
    let mut fields = Vec::new();
    let mut i = 0;
    while i < trees.len() {
        // 跳过字段上的属性 `#[...]`
        while i + 1 < trees.len() && matches!(&trees[i], TokenTree::Punct(p) if p.as_char() == '#') {
            i += 2;
        }
        // 跳过可见性 `pub` / `pub(crate)`
        if let Some(TokenTree::Ident(id)) = trees.get(i)
            && id.to_string() == "pub"
        {
            i += 1;
            if matches!(trees.get(i), Some(TokenTree::Group(g)) if g.delimiter() == Delimiter::Parenthesis) {
                i += 1;
            }
        }
        let name = match (trees.get(i), trees.get(i + 1)) {
            (Some(TokenTree::Ident(fname)), Some(TokenTree::Punct(p))) if p.as_char() == ':' => {
                i += 2;
                Some(fname.to_string())
            }
            _ => None,
        };
        // 读到下一个顶层逗号（尖括号里的不算）
        let mut ty = String::new();
        let mut angle = 0i32;
        while i < trees.len() {
            if let TokenTree::Punct(p) = &trees[i] {
                match p.as_char() {
                    '<' => angle += 1,
                    '>' => angle -= 1,
                    ',' if angle <= 0 => {
                        i += 1;
                        break;
                    }
                    _ => {}
                }
            }
            ty.push_str(&trees[i].to_string());
            i += 1;
        }
        if let Some(name) = name {
            fields.push((name, ty.split_whitespace().collect()));
        }
    }
    fields
}

/// 提取 `impl Target { ... }` 的目标类型与 `&self` 方法摘要。
pub fn parse_impl_info(input: TokenStream) -> Result<ImplInfo, String> {
    let trees: Vec<TokenTree> = input.into_iter().collect();
    let mut i = 0;
    while i < trees.len() {
        if let TokenTree::Ident(id) = &trees[i]
            && id.to_string() == "impl"
        {
            i += 1;
            break;
        }
        i += 1;
    }
    if i >= trees.len() {
        return Err("`#[aureole::view_methods]` 必须标注在 `impl Type { ... }` 块上".to_owned());
    }
    let ty_start = i;
    let mut body_group = None;
    while i < trees.len() {
        if let TokenTree::Group(g) = &trees[i]
            && g.delimiter() == Delimiter::Brace
        {
            body_group = Some(g.stream());
            break;
        }
        i += 1;
    }
    let target_ty: TokenStream = trees[ty_start..i].iter().cloned().collect();
    let target_ty = target_ty.to_string();
    let Some(body) = body_group else {
        return Err("`impl` 块缺少 `{ ... }`".to_owned());
    };
    let methods = parse_impl_methods(body);
    Ok(ImplInfo { target_ty, methods })
}

fn parse_impl_methods(body: TokenStream) -> Vec<MethodInfo> {
    let trees: Vec<TokenTree> = body.into_iter().collect();
    let mut methods = Vec::new();
    let mut i = 0;
    while i < trees.len() {
        if let TokenTree::Ident(id) = &trees[i]
            && id.to_string() == "fn"
        {
            i += 1;
            let Some(TokenTree::Ident(name_id)) = trees.get(i) else {
                continue;
            };
            let name = name_id.to_string();
            i += 1;
            // 跳过可选泛型 `<...>`
            if matches!(trees.get(i), Some(TokenTree::Punct(p)) if p.as_char() == '<') {
                let mut depth = 0usize;
                while i < trees.len() {
                    if let TokenTree::Punct(p) = &trees[i] {
                        if p.as_char() == '<' {
                            depth += 1;
                        } else if p.as_char() == '>' {
                            depth = depth.saturating_sub(1);
                            if depth == 0 {
                                i += 1;
                                break;
                            }
                        }
                    }
                    i += 1;
                }
            }
            // 参数列表 `(...)`
            let mut takes_self = false;
            let mut param_count = 0usize;
            let mut event_ref = false;
            if let Some(TokenTree::Group(params)) = trees.get(i)
                && params.delimiter() == Delimiter::Parenthesis
            {
                let (has_s, cnt, borrowed) = analyze_params(params.stream());
                event_ref = borrowed;
                takes_self = has_s;
                param_count = cnt;
                i += 1;
            }
            // 判断是否有 `-> Ret` 返回类型（直到函数体 `{ ... }`）
            let mut has_return = false;
            let mut saw_impl = false;
            let mut saw_view = false;
            while i < trees.len() {
                if let TokenTree::Group(g) = &trees[i]
                    && g.delimiter() == Delimiter::Brace
                {
                    i += 1;
                    break;
                }
                if matches!(trees.get(i), Some(TokenTree::Punct(p)) if p.as_char() == '-')
                    && matches!(trees.get(i + 1), Some(TokenTree::Punct(p)) if p.as_char() == '>')
                {
                    has_return = true;
                } else if has_return
                    && let TokenTree::Ident(id) = &trees[i]
                {
                    let s = id.to_string();
                    if s == "impl" {
                        saw_impl = true;
                    } else if s == "View" {
                        saw_view = true;
                    }
                }
                i += 1;
            }
            if takes_self {
                methods.push(MethodInfo {
                    name,
                    has_return,
                    returns_impl_view: has_return && saw_impl && saw_view,
                    param_count,
                    event_ref,
                });
            }
            continue;
        }
        i += 1;
    }
    methods
}

fn analyze_params(stream: TokenStream) -> (bool, usize, bool) {
    let trees: Vec<TokenTree> = stream.into_iter().collect();
    if trees.is_empty() {
        return (false, 0, false);
    }
    // 按顶层逗号切分形参
    let mut parts: Vec<&[TokenTree]> = Vec::new();
    let mut start = 0;
    for (idx, t) in trees.iter().enumerate() {
        if matches!(t, TokenTree::Punct(p) if p.as_char() == ',') {
            if idx > start {
                parts.push(&trees[start..idx]);
            }
            start = idx + 1;
        }
    }
    if start < trees.len() {
        parts.push(&trees[start..]);
    }
    let Some(first) = parts.first() else {
        return (false, 0, false);
    };
    // 检查首个形参是否为 `&self`（非 `&mut self`）
    let mut is_ref_self = false;
    let first_str: String = first.iter().map(ToString::to_string).collect::<Vec<_>>().join(" ");
    let compact: String = first_str.chars().filter(|c| !c.is_whitespace()).collect();
    if compact == "&self" || compact == "self" {
        is_ref_self = true;
    }
    if !is_ref_self {
        return (false, 0, false);
    }
    let event_ref = parts.len() == 2 && parts[1].windows(2).any(|pair| {
        matches!(pair, [TokenTree::Punct(colon), TokenTree::Punct(amp)] if colon.as_char() == ':' && amp.as_char() == '&')
    });
    (true, parts.len().saturating_sub(1), event_ref)
}

/// 去掉 Rust 字符串字面量外层双引号并处理基础转义。
pub fn unquote_string(raw: &str) -> Option<String> {
    let inner = raw.strip_prefix('"')?.strip_suffix('"')?;
    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.next()? {
                'n' => out.push('\n'),
                'r' => out.push('\r'),
                't' => out.push('\t'),
                '\\' => out.push('\\'),
                '"' => out.push('"'),
                other => out.push(other),
            }
        } else {
            out.push(c);
        }
    }
    Some(out)
}
