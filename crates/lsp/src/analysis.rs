//! 语言智能分析核心：补全、悬停文档、跳转定义、文档大纲、色块预览与快速修复。
//!
//! 本模块纯内存、无 I/O 依赖，既供标准 LSP 服务器调用，也可被未来的桌面工作台以库形式零开销内嵌。

use std::collections::{HashMap, HashSet};

use aureole_core::property::PropId;
use markup_syntax::{
    NodeIr, SyntaxDialect, detect_dialect, parse_aur, parse_aurs_in, schema,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::catalog;
use crate::diagnostics::LspDiagnostic;
use crate::position::{Location, Position, Range, TextIndex, clamp_to_char_boundary};
use crate::workspace::{
    DocKind, Workspace, collect_single_aur_classes_and_parts,
    extract_aur_component_imports, file_start_location, find_inline_style_at, format_selector,
};

/// LSP 补全项。
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CompletionItem {
    /// 候选标签
    pub label: String,
    /// LSP CompletionItemKind 编码
    pub kind: u32,
    /// 简短类型/摘要
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    /// Markdown 详细文档
    #[serde(skip_serializing_if = "Option::is_none")]
    pub documentation: Option<MarkupContent>,
    /// 插入文本（可含片段占位符）
    #[serde(skip_serializing_if = "Option::is_none")]
    pub insert_text: Option<String>,
    /// 插入格式（1=PlainText, 2=Snippet）
    #[serde(skip_serializing_if = "Option::is_none")]
    pub insert_text_format: Option<u8>,
    /// 排序优先级键（越小越靠前）
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sort_text: Option<String>,
}

/// LSP Markdown 文档块。
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct MarkupContent {
    /// 格式（固定 `"markdown"`）
    pub kind: &'static str,
    /// Markdown 正文
    pub value: String,
}

impl MarkupContent {
    /// 构造 Markdown 内容。
    pub fn markdown(value: impl Into<String>) -> Self {
        Self { kind: "markdown", value: value.into() }
    }
}

/// LSP 悬停响应。
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Hover {
    /// 悬停 Markdown 内容
    pub contents: MarkupContent,
    /// 高亮范围
    #[serde(skip_serializing_if = "Option::is_none")]
    pub range: Option<Range>,
}

/// LSP 层级文档符号（大纲节点）。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DocumentSymbol {
    /// 符号名称
    pub name: String,
    /// 补充说明
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    /// LSP SymbolKind 编码
    pub kind: u32,
    /// 整个节点范围
    pub range: Range,
    /// 选中跳转范围
    pub selection_range: Range,
    /// 子符号
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub children: Vec<DocumentSymbol>,
}

/// LSP RGBA 颜色（0.0..=1.0）。
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct LspColor {
    /// 红通道
    pub red: f32,
    /// 绿通道
    pub green: f32,
    /// 蓝通道
    pub blue: f32,
    /// 透明通道
    pub alpha: f32,
}

/// LSP 内联色块位置信息。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ColorInformation {
    /// 颜色字面量或令牌范围
    pub range: Range,
    /// 显示色值
    pub color: LspColor,
}

/// LSP 颜色回写表现选项。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ColorPresentation {
    /// 展示文本
    pub label: String,
    /// 文本编辑替换
    pub text_edit: TextEdit,
}

/// LSP 单处文本替换编辑。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TextEdit {
    /// 被替换范围
    pub range: Range,
    /// 新文本
    pub new_text: String,
}

// LSP CompletionItemKind 常用编码
const KIND_METHOD: u32 = 2;
const KIND_FIELD: u32 = 5;
const KIND_VARIABLE: u32 = 6;
const KIND_CLASS: u32 = 7;
const KIND_PROPERTY: u32 = 10;
const KIND_VALUE: u32 = 12;
const KIND_ENUM: u32 = 13;
const KIND_KEYWORD: u32 = 14;
const KIND_SNIPPET: u32 = 15;
const KIND_COLOR: u32 = 16;
const KIND_FILE: u32 = 17;
const KIND_EVENT: u32 = 23;

// =========================================================================
// 1. Completion（上下文感知智能补全）
// =========================================================================

/// 在光标位置生成上下文感知补全列表。
pub fn complete(ws: &Workspace, uri: &str, kind: DocKind, text: &str, pos: Position) -> Vec<CompletionItem> {
    let idx = TextIndex::new(text);
    let offset = clamp_to_char_boundary(text, idx.offset_at(text, pos));
    match kind {
        DocKind::Aur => complete_aur(ws, uri, text, offset),
        DocKind::Aurs => complete_aurs(ws, uri, text, offset),
        DocKind::Other => Vec::new(),
    }
}

fn complete_aur(ws: &Workspace, uri: &str, text: &str, offset: usize) -> Vec<CompletionItem> {
    // 0. 光标位于同文件内联 `<style>` / `style { ... }` 正文内：直接提供完整 `.aurs` 样式补全
    if let Some((body_start, body_end, _)) = find_inline_style_at(text, offset) {
        let linked = ws.collect_linked_sheet_symbols(uri, text);
        let (self_classes, self_parts) = collect_single_aur_classes_and_parts(text);
        return complete_aurs_inner(
            ws,
            uri,
            &text[body_start..body_end],
            offset - body_start,
            Some(&linked.inherited_vars),
            Some((self_classes, self_parts)),
        );
    }

    let prefix = &text[..offset];
    let dialect = detect_dialect(text).unwrap_or(SyntaxDialect::Block);

    if let Some(start) = inline_declarations_start(prefix) {
        let body = &prefix[start..];
        let vars = scan_local_aurs_vars(body);
        if let Some(tok) = trailing_dollar_prefix(body) {
            return complete_theme_tokens(tok, None, Some(&vars));
        }
        return match declaration_value(body) {
            Some(prop) => complete_aurs_decl_value(prop, &vars),
            None => style_property_items(),
        };
    }

    if let Some(items) = complete_slot_names(ws, uri, text, prefix, dialect) {
        return items;
    }

    // 1a. 组件路径补全：`import Card from "./...` 或 `<import from="./...`
    if is_in_aur_import_path(prefix) {
        return ws
            .sibling_aur_files(uri)
            .into_iter()
            .map(|p| CompletionItem {
                label: p,
                kind: KIND_FILE,
                detail: Some("同目录 `.aur` 声明式组件".to_owned()),
                documentation: None,
                insert_text: None,
                insert_text_format: None,
                sort_text: Some("0".to_owned()),
            })
            .collect();
    }

    // 1b. 样式路径补全：`use "./...` 或 `<style src="./...`
    if is_in_aur_style_path(prefix) {
        return ws
            .sibling_aurs_files(uri)
            .into_iter()
            .map(|p| CompletionItem {
                label: p,
                kind: KIND_FILE,
                detail: Some("同目录 `.aurs` 样式表".to_owned()),
                documentation: None,
                insert_text: None,
                insert_text_format: None,
                sort_text: Some("0".to_owned()),
            })
            .collect();
    }

    // 2. 主题令牌补全：输入 `$...`
    if let Some(tok_prefix) = trailing_dollar_prefix(prefix) {
        return complete_theme_tokens(tok_prefix, None, None);
    }

    // 3. 类名补全：块语法 `row.card` / `class.done` 或标签语法 `class="card ..."` / `class:...`
    if is_in_aur_class_position(prefix, dialect) {
        let linked = ws.collect_linked_sheet_symbols(uri, text);
        let mut items: Vec<CompletionItem> = linked
            .class_defs
            .into_iter()
            .map(|(name, defs)| {
                let detail = defs.first().map(|d| d.detail.clone());
                CompletionItem {
                    label: name,
                    kind: KIND_CLASS,
                    detail,
                    documentation: None,
                    insert_text: None,
                    insert_text_format: None,
                    sort_text: Some("0".to_owned()),
                }
            })
            .collect();
        items.sort_by(|a, b| a.label.cmp(&b.label));
        return items;
    }

    // 4. 属性值或事件处理器补全（如 `align: |`、`align=|`、`on_click: |`、`placement: "|`）
    if let Some((tag, attr_name, in_event_or_expr)) = detect_aur_attr_value_context(prefix, dialect) {
        return complete_aur_attr_value(ws, uri, text, offset, tag.as_deref(), &attr_name, in_event_or_expr);
    }

    // 5. 字符串插值 `{...}` 或 `if ...` / `for ... in ...` / `slot(...)` 中的 Rust 绑定补全
    if is_in_aur_binding_expr(prefix, dialect) {
        return complete_rust_bindings(ws, uri, text, offset);
    }

    // 6. 元素属性名位置（块语法 `tag(...)` 内或标签语法 `<tag ...>` 尖括号内）
    if let Some(tag) = detect_aur_attr_name_context(prefix, dialect) {
        return complete_aur_attr_names(tag.as_deref(), dialect);
    }

    // 7. 节点位置：已引入组件、内置元素、基础控件、控制流片段与样式/组件声明
    complete_aur_nodes(text, dialect)
}

// 输入中的视图可能还没有闭合。先用完整语法树找直接宿主，必要时退到最近的组件起始处。
fn complete_slot_names(ws: &Workspace, uri: &str, text: &str, prefix: &str, dialect: SyntaxDialect) -> Option<Vec<CompletionItem>> {
    use markup_syntax::slots;
    let (before, raw) = match dialect {
        SyntaxDialect::Tag => prefix.rsplit_once("<fill")?,
        SyntaxDialect::Block => prefix.rsplit_once("fill(")?,
    };
    let raw = match dialect {
        SyntaxDialect::Tag => raw.trim_start().strip_prefix("name")?.trim_start().strip_prefix('=')?,
        SyntaxDialect::Block => raw,
    };
    let partial = raw.trim_start().strip_prefix('"')?;
    if !partial.chars().all(markup_syntax::lexer::is_ident_continue) { return None; }
    let imports = extract_aur_component_imports(text);
    let mut parent = None;
    let mut supplied = HashSet::new();
    if let Ok(view) = parse_aur(text) {
        view.root.visit_elements(&mut |el| {
            if el.children.iter().any(|n| matches!(n, NodeIr::Element(f) if f.tag == "fill" && f.span.start == before.len())) {
                parent = Some(el.tag.clone());
                supplied.extend(el.attrs.iter().map(|a| a.name.clone()));
                for n in &el.children {
                    if let NodeIr::Element(f) = n && f.tag == "fill" && f.span.start != before.len()
                        && let Some(name) = slots::fill_name(f)
                    {
                        supplied.insert(name.to_owned());
                    }
                }
            }
        });
    }
    let import = imports.iter().filter(|i| i.is_aur).filter_map(|i| {
        if let Some(parent) = &parent {
            return (parent == &i.alias).then_some((0, i));
        }
        let offset = match dialect {
            SyntaxDialect::Tag => before.rfind(&format!("<{}", i.alias)),
            SyntaxDialect::Block => before.rfind(&i.alias),
        }?;
        Some((offset, i))
    }).max_by_key(|(offset, _)| *offset)?.1;
    let (_, _, source) = ws.resolve_target(uri, &import.source)?;
    let component = parse_aur(&source?).ok()?;
    let mut items = Vec::new();
    component.root.visit_elements(&mut |el| {
        if el.tag == "slot" {
            let name = slots::outlet(el);
            if name != slots::DEFAULT_SLOT && name.starts_with(partial) && supplied.insert(name.to_owned()) {
                items.push(value_item(name, &format!("{} 的具名插槽", import.alias), "0"));
            }
        }
    });
    Some(items)
}

fn complete_aur_nodes(text: &str, dialect: SyntaxDialect) -> Vec<CompletionItem> {
    let mut items = Vec::new();
    // 顶部样式/组件引入与控制流
    match dialect {
        SyntaxDialect::Block => {
            items.push(snippet_item("use", "use \"./$1.aurs\"", "引入外部 `.aurs` 样式表", "00"));
            items.push(snippet_item("use scoped", "use scoped \"./$1.aurs\"", "引入作用域隔离的 `.aurs` 样式表", "01"));
            items.push(snippet_item("import", "import $1 from \"./$2.aur\"", "引入 `.aur` 声明式组件", "02"));
            items.push(snippet_item("style", "style {\n    $0\n}", "同文件内联样式块", "03"));
            items.push(snippet_item("style scoped", "style scoped {\n    $0\n}", "同文件作用域隔离内联样式块", "04"));
            items.push(snippet_item("if", "if $1 {\n    $0\n}", "条件分支块", "05"));
            items.push(snippet_item("for", "for $1 in $2 key $1.id {\n    $0\n}", "带稳定键的列表循环", "06"));
        }
        SyntaxDialect::Tag => {
            items.push(snippet_item("style", "style src=\"./$1.aurs\" />", "引入外部 `.aurs` 样式表", "00"));
            items.push(snippet_item("style scoped", "style scoped>\n    $0\n</style>", "同文件作用域隔离内联样式块", "01"));
            items.push(snippet_item("import", "import from=\"./$1.aur\" as=\"$2\" />", "引入 `.aur` 声明式组件", "02"));
            items.push(snippet_item("if", "if when={$1}>\n    $0\n</if>", "条件分支标签", "03"));
            items.push(snippet_item("else", "else>\n    $0\n</else>", "条件否分支标签", "04"));
            items.push(snippet_item("for", "for each={$1} as=\"$2\" key={$2.id}>\n    $0\n</for>", "带稳定键的列表循环标签", "05"));
        }
    }

    // 当前文件顶部已 `<import>` / `import` 引入的组件优先置顶推荐
    for imp in extract_aur_component_imports(text) {
        let snippet = match dialect {
            SyntaxDialect::Block => format!("{}($0)", imp.alias),
            SyntaxDialect::Tag => format!("{} $0/>", imp.alias),
        };
        items.push(CompletionItem {
            label: imp.alias.clone(),
            kind: KIND_CLASS,
            detail: Some(format!("引入的组件（{}）", imp.source)),
            documentation: Some(MarkupContent::markdown(format!(
                "**{}** — 来自 `{}`",
                imp.alias, imp.source
            ))),
            insert_text: Some(snippet),
            insert_text_format: Some(2),
            sort_text: Some(format!("09_{}", imp.alias)),
        });
    }

    for el in catalog::ELEMENT_DOCS {
        let spec = catalog::element_spec(el.tag);
        let allows_children = spec.is_some_and(|s| s.allows_children);
        let snippet = match (dialect, allows_children) {
            (SyntaxDialect::Block, _) if el.tag == "fill" => "fill(\"${1:header}\") {\n    $0\n}".to_owned(),
            (SyntaxDialect::Tag, _) if el.tag == "fill" => "fill name=\"${1:header}\">\n    $0\n</fill>".to_owned(),
            (SyntaxDialect::Block, true) => format!("{} {{\n    $0\n}}", el.tag),
            (SyntaxDialect::Block, false) if el.tag == "spacer" => "spacer".to_owned(),
            (SyntaxDialect::Block, false) => format!("{}($0)", el.tag),
            (SyntaxDialect::Tag, true) => format!("{0}>\n    $0\n</{0}>", el.tag),
            (SyntaxDialect::Tag, false) if spec.is_some_and(|s| s.text_as_arg) => format!("{0}>$0</{0}>", el.tag),
            (SyntaxDialect::Tag, false) => format!("{} $0/>", el.tag),
        };
        items.push(CompletionItem {
            label: el.tag.to_owned(),
            kind: KIND_CLASS,
            detail: Some(el.summary.to_owned()),
            documentation: Some(MarkupContent::markdown(format!("**{}** — {}\n\n{}", el.tag, el.summary, el.detail))),
            insert_text: Some(snippet),
            insert_text_format: Some(2),
            sort_text: Some(format!("1_{}", el.tag)),
        });
    }
    items
}

fn complete_aur_attr_names(tag: Option<&str>, dialect: SyntaxDialect) -> Vec<CompletionItem> {
    let mut items = Vec::new();
    let mut seen = HashSet::new();
    let sep = match dialect {
        SyntaxDialect::Block => ": ",
        SyntaxDialect::Tag => "=",
    };

    // 1. 当前元素的专属属性置顶
    if let Some(tag_name) = tag
        && let Some(spec) = catalog::element_spec(tag_name)
    {
        for &extra in spec.extra_attrs {
            seen.insert(extra);
            let summary = catalog::extra_attr_summary(tag_name, extra).unwrap_or("控件专属属性");
            items.push(CompletionItem {
                label: extra.to_owned(),
                kind: KIND_PROPERTY,
                detail: Some(format!("{tag_name} 专属属性")),
                documentation: Some(MarkupContent::markdown(summary)),
                insert_text: Some(format!("{extra}{sep}")),
                insert_text_format: Some(1),
                sort_text: Some(format!("0_{extra}")),
            });
        }
    }

    // 2. 通用元素指令（exit / focus_handle / part）与条件类名提示
    for sp in catalog::SPECIAL_ATTR_DOCS {
        if seen.insert(sp.name) {
            items.push(CompletionItem {
                label: sp.name.to_owned(),
                kind: KIND_KEYWORD,
                detail: Some(sp.value_hint.to_owned()),
                documentation: Some(MarkupContent::markdown(sp.summary)),
                insert_text: Some(format!("{}{sep}", sp.name)),
                insert_text_format: Some(1),
                sort_text: Some(format!("1_{}", sp.name)),
            });
        }
    }

    // 3. 简写属性
    for sh in catalog::SHORTHAND_DOCS {
        if seen.insert(sh.name) {
            items.push(CompletionItem {
                label: sh.name.to_owned(),
                kind: KIND_PROPERTY,
                detail: Some(sh.value_hint.to_owned()),
                documentation: Some(MarkupContent::markdown(sh.summary)),
                insert_text: Some(format!("{}{sep}", sh.name)),
                insert_text_format: Some(1),
                sort_text: Some(format!("2_{}", sh.name)),
            });
        }
    }

    // 4. 全部核心属性（从 aureole-core 读取文档与类型）
    for prop in schema::CORE_PROPS {
        if tag.is_none_or(|name| schema::allows_core_property(name, prop.name)) && seen.insert(prop.name) {
            let detail = PropId::from_name(prop.name).map(|id| id.metadata().value_type.to_owned());
            let doc = catalog::core_prop_markdown(prop.name).map(MarkupContent::markdown);
            items.push(CompletionItem {
                label: prop.name.to_owned(),
                kind: KIND_PROPERTY,
                detail,
                documentation: doc,
                insert_text: Some(format!("{}{sep}", prop.name)),
                insert_text_format: Some(1),
                sort_text: Some(format!("3_{}", prop.name)),
            });
        }
    }

    // 5. 全部内置事件
    for ev in catalog::EVENT_DOCS {
        if seen.insert(ev.name) {
            let insert = match dialect {
                SyntaxDialect::Block => format!("{}: ", ev.name),
                SyntaxDialect::Tag => format!("{}={{$0}}", ev.name),
            };
            let fmt = if dialect == SyntaxDialect::Tag { 2 } else { 1 };
            items.push(CompletionItem {
                label: ev.name.to_owned(),
                kind: KIND_EVENT,
                detail: Some(ev.signature.to_owned()),
                documentation: Some(MarkupContent::markdown(ev.summary)),
                insert_text: Some(insert),
                insert_text_format: Some(fmt),
                sort_text: Some(format!("4_{}", ev.name)),
            });
        }
    }

    items
}

fn complete_aur_attr_value(
    ws: &Workspace,
    uri: &str,
    text: &str,
    offset: usize,
    tag: Option<&str>,
    attr: &str,
    in_event_or_expr: bool,
) -> Vec<CompletionItem> {
    let mut items = Vec::new();

    if attr == "placement" && tag == Some("overlay") {
        for &p in schema::OVERLAY_PLACEMENTS {
            items.push(value_item(p, "浮层放置方向", "0"));
        }
        return items;
    }

    if schema::is_event(attr) || matches!(attr, "value" | "open" | "of" | "target" | "focus_handle" | "when" | "each") || in_event_or_expr {
        items.extend(complete_rust_bindings(ws, uri, text, offset));
    }

    // 从核心 PropMetadata 读取固定枚举选项
    if let Some(id) = PropId::from_name(attr) {
        let choices = id.metadata().choices();
        for &c in choices {
            items.push(value_item(c, &format!("`{attr}` 可选值"), "0"));
        }
    }
    if matches!(attr, "full_width" | "full_height" | "full_size" | "code" | "modal" | "auto_focus" | "passthrough") || schema::is_control_flag(attr) {
        items.push(value_item("true", "布尔值", "0"));
        items.push(value_item("false", "布尔值", "0"));
    }
    if catalog::prop_expects_color(attr) {
        items.extend(complete_theme_tokens("", Some(true), None));
    } else if catalog::prop_expects_length(attr) {
        items.extend(complete_theme_tokens("", Some(false), None));
    }

    items
}

fn complete_rust_bindings(ws: &Workspace, uri: &str, text: &str, offset: usize) -> Vec<CompletionItem> {
    let mut items = Vec::new();
    let mut seen = HashSet::new();

    // 1. 当前作用域内的 `for <item> in ...` 局部变量置顶
    for loop_var in collect_enclosing_for_vars(text, offset) {
        if seen.insert(loop_var.clone()) {
            items.push(CompletionItem {
                label: loop_var,
                kind: KIND_VARIABLE,
                detail: Some("`for` 循环项变量".to_owned()),
                documentation: None,
                insert_text: None,
                insert_text_format: None,
                sort_text: Some("00".to_owned()),
            });
        }
    }

    // 2. 同名/关联 `.rs` 中的字段与 `#[view_methods]` 方法
    for sym in ws.linked_rust_bindings(uri) {
        if seen.insert(sym.name.clone()) {
            let kind = if sym.kind == "method" { KIND_METHOD } else { KIND_FIELD };
            items.push(CompletionItem {
                label: sym.name,
                kind,
                detail: Some(sym.detail),
                documentation: None,
                insert_text: None,
                insert_text_format: None,
                sort_text: Some("01".to_owned()),
            });
        }
    }
    items
}

fn complete_aurs(ws: &Workspace, uri: &str, text: &str, offset: usize) -> Vec<CompletionItem> {
    complete_aurs_inner(ws, uri, text, offset, None, None)
}

fn complete_aurs_inner(
    ws: &Workspace,
    uri: &str,
    text: &str,
    offset: usize,
    extra_inherited_vars: Option<&markup_syntax::StyleScope>,
    override_aur_symbols: Option<(Vec<String>, Vec<String>)>,
) -> Vec<CompletionItem> {
    let prefix = &text[..offset];
    let resolved = ws.resolve_aurs_imports(uri, text);
    let local_vars = scan_local_aurs_vars(prefix);
    let mut base_vars = extra_inherited_vars.cloned().unwrap_or_default();
    base_vars.extend(resolved.inherited_vars);
    let inherited = base_vars;
    let base_vars = inherited.vars.clone();
    let aur_classes_and_parts = || {
        override_aur_symbols
            .clone()
            .unwrap_or_else(|| ws.sibling_aur_classes_and_parts(uri))
    };

    // 1. `@import "./...` 路径补全
    if is_in_aurs_import_path(prefix) {
        return ws
            .sibling_aurs_files(uri)
            .into_iter()
            .map(|p| CompletionItem {
                label: p,
                kind: KIND_FILE,
                detail: Some("同目录 `.aurs` 样式表".to_owned()),
                documentation: None,
                insert_text: None,
                insert_text_format: None,
                sort_text: Some("0".to_owned()),
            })
            .collect();
    }

    // 2. `@media (...)` 条件补全
    if is_in_aurs_media_parens(prefix) {
        let container = prefix.rfind("@container") > prefix.rfind("@media");
        return catalog::MEDIA_DOCS
            .iter()
            .filter(|m| !container || !matches!(m.name, "dark" | "light" | "min_scale" | "max_scale" | "reduced_motion"))
            .map(|m| CompletionItem {
                label: m.name.to_owned(),
                kind: KIND_KEYWORD,
                detail: Some(m.summary.to_owned()),
                documentation: Some(MarkupContent::markdown(format!("```aurs\n@media ({})\n```\n\n{}", m.snippet, m.summary))),
                insert_text: Some(m.snippet.to_owned()),
                insert_text_format: Some(1),
                sort_text: Some(format!("0_{}", m.name)),
            })
            .collect();
    }

    // 3. `$` 触发：局部变量 + `@import` 变量 + 主题令牌
    if let Some(tok_prefix) = trailing_dollar_prefix(prefix) {
        let mut combined_vars = base_vars.clone();
        combined_vars.extend(local_vars);
        return complete_theme_tokens(tok_prefix, None, Some(&combined_vars));
    }

    // 4. `::` 触发：开放 `::part` 部位补全（优先展示前面控件专属部位 + 同目录 `.aur` 自定义 `part`）
    if let Some(owner_tag) = trailing_double_colon_owner(prefix) {
        let mut items = Vec::new();
        let mut seen = HashSet::new();
        if let Some(tag) = owner_tag
            && let Some(el) = catalog::element_doc(&tag)
        {
            for &p in el.parts {
                if seen.insert(p.to_owned()) {
                    items.push(CompletionItem {
                        label: p.to_owned(),
                        kind: KIND_ENUM,
                        detail: Some(format!("`{tag}` 内置部位")),
                        documentation: None,
                        insert_text: None,
                        insert_text_format: None,
                        sort_text: Some(format!("0_{p}")),
                    });
                }
            }
        }
        let (_, custom_parts) = aur_classes_and_parts();
        for p in custom_parts {
            if seen.insert(p.clone()) {
                items.push(CompletionItem {
                    label: p,
                    kind: KIND_ENUM,
                    detail: Some("同文件/同目录 `.aur` 声明的自定义部位".to_owned()),
                    documentation: None,
                    insert_text: None,
                    insert_text_format: None,
                    sort_text: Some("1".to_owned()),
                });
            }
        }
        for p in catalog::all_builtin_parts() {
            if seen.insert(p.to_owned()) {
                let owners = catalog::builtin_part_owners(p).join(" / ");
                items.push(CompletionItem {
                    label: p.to_owned(),
                    kind: KIND_ENUM,
                    detail: Some(format!("内置控件部位（{owners}）")),
                    documentation: None,
                    insert_text: None,
                    insert_text_format: None,
                    sort_text: Some(format!("2_{p}")),
                });
            }
        }
        return items;
    }

    // 5. 处于属性声明的值位置（`prop: |`）
    if let Some(prop) = detect_aurs_decl_value_prop(prefix) {
        let mut combined_vars = base_vars.clone();
        combined_vars.extend(local_vars);
        let mut items = complete_aurs_decl_value(&prop, &combined_vars);
        if prop == "animation" {
            for name in inherited.animations() {
                items.push(snippet_item(name, &format!("{name} ${{1:180ms}} ${{2:ease_out}}"), "引入的关键帧", "0"));
            }
            for tail in text.split("@keyframes").skip(1) {
                let name = tail.trim_start().split(|c: char| c.is_whitespace() || c == '{').next().unwrap_or_default();
                if !name.is_empty() && name.chars().all(markup_syntax::lexer::is_ident_continue) {
                    items.push(snippet_item(name, &format!("{name} ${{1:180ms}} ${{2:ease_out}}"), "本样式表内的关键帧", "0"));
                }
            }
        }
        return items;
    }

    // 6. 单冒号状态伪类补全（在选择器位置输入 `:` 如 `&:hov` 或 `button:`）
    if is_in_aurs_state_pseudo(prefix) {
        return catalog::pseudo_docs().map(|st| {
            let argument = match st.name {
                "nth_child" | "nth_last_child" => Some("odd"),
                "is" | "where" | "not" => Some(".item"),
                _ => None,
            };
            CompletionItem {
                label: st.name.to_owned(),
                kind: KIND_ENUM,
                detail: Some("样式伪类".to_owned()),
                documentation: Some(MarkupContent::markdown(st.summary)),
                insert_text: argument.map(|default| format!("{}(${{1:{default}}})", st.name)),
                insert_text_format: argument.map(|_| 2),
                sort_text: Some(format!("0_{}", st.name)),
            }
        }).collect();
    }

    // 7. 点号类选择器补全（`.car` -> 从同文件/同目录 `.aur` 推荐）
    if is_after_selector_dot(prefix) {
        let (classes, _) = aur_classes_and_parts();
        return classes
            .into_iter()
            .map(|c| CompletionItem {
                label: c,
                kind: KIND_CLASS,
                detail: Some("视图中使用的样式类名".to_owned()),
                documentation: None,
                insert_text: None,
                insert_text_format: None,
                sort_text: Some("0".to_owned()),
            })
            .collect();
    }

    // 8. 规则块内部：推荐样式属性 + 简写 + 嵌套 `@media`
    if brace_depth_at(prefix) > 0 {
        let mut items = Vec::new();
        items.push(snippet_item("@include", "@include ${1:panel}($2);", "应用样式组合", "00"));
        for (name, params) in inherited.mixins() {
            let args = params.iter().enumerate().map(|(i, s)| format!("${{{}:{s}}}", i+1)).collect::<Vec<_>>().join(", ");
            items.push(snippet_item(name, &format!("@include {name}({args});"), "引入的样式组合", "00"));
        }
        items.push(snippet_item("@media", "@media ($1) {\n    $0\n}", "嵌套响应式条件块", "00"));
        items.push(snippet_item("@container", "@container ${1:panel} (${2:min_width: 400px}) {\n    $0\n}", "按祖先容器尺寸布局", "01"));
        items.extend(style_property_items());
        return items;
    }

    // 9. 文件顶层：推荐 `@import`、`@media`、同文件/同目录 `.aur` 类名、内置元素/控件标签
    let mut items = vec![
        snippet_item("@import", "@import \"./$1.aurs\";", "引入共享样式表（自动继承 `$var`）", "00"),
        snippet_item("@media", "@media ($1) {\n    $0\n}", "响应式条件规则块", "01"),
        snippet_item("@mixin", "@mixin ${1:panel}(\\$pad) {\n    padding: \\$pad;\n}", "定义可复用的样式组合", "01"),
        snippet_item("@keyframes", "@keyframes ${1:appear} {\n    0% { opacity: 0; }\n    100% { opacity: 1; }\n}", "定义关键帧", "01"),
        snippet_item("@container", "@container ${1:panel} (${2:min_width: 400px}) {\n    $0\n}", "按祖先容器尺寸布局", "01"),
    ];
    let (classes, _) = aur_classes_and_parts();
    for c in classes {
        items.push(CompletionItem {
            label: format!(".{c}"),
            kind: KIND_CLASS,
            detail: Some("视图中使用的样式类名".to_owned()),
            documentation: None,
            insert_text: Some(format!(".{c} {{\n    $0\n}}")),
            insert_text_format: Some(2),
            sort_text: Some(format!("1_{c}")),
        });
    }
    for el in catalog::ELEMENT_DOCS {
        items.push(CompletionItem {
            label: el.tag.to_owned(),
            kind: KIND_CLASS,
            detail: Some(el.summary.to_owned()),
            documentation: Some(MarkupContent::markdown(el.detail)),
            insert_text: Some(format!("{} {{\n    $0\n}}", el.tag)),
            insert_text_format: Some(2),
            sort_text: Some(format!("2_{}", el.tag)),
        });
    }
    items
}

fn style_property_items() -> Vec<CompletionItem> {
    let mut items = Vec::new();
    for sh in catalog::SHORTHAND_DOCS {
        items.push(CompletionItem {
            label: sh.name.to_owned(),
            kind: KIND_PROPERTY,
            detail: Some(sh.value_hint.to_owned()),
            documentation: Some(MarkupContent::markdown(sh.summary)),
            insert_text: Some(format!("{}: $0;", sh.name)),
            insert_text_format: Some(2),
            sort_text: Some(format!("1_{}", sh.name)),
        });
    }
    for prop in schema::CORE_PROPS.iter().filter(|p| p.styleable) {
        let detail = PropId::from_name(prop.name).map(|id| id.metadata().value_type.to_owned());
        let doc = catalog::core_prop_markdown(prop.name).map(MarkupContent::markdown);
        items.push(CompletionItem {
            label: prop.name.to_owned(),
            kind: KIND_PROPERTY,
            detail,
            documentation: doc,
            insert_text: Some(format!("{}: $0;", prop.name)),
            insert_text_format: Some(2),
            sort_text: Some(format!("2_{}", prop.name)),
        });
    }
    items
}

fn complete_aurs_decl_value(prop: &str, vars: &HashMap<String, String>) -> Vec<CompletionItem> {
    let mut items = Vec::new();

    if prop == "animation" {
        items.push(value_item("none", "取消动画，交还基础样式", "1"));
        items.push(snippet_item("delay", "delay(${1:80ms})", "首轮延迟", "1"));
        items.push(snippet_item("times", "times(${1:2})", "播放轮数", "1"));
        items.push(value_item("forever", "一直循环", "1"));
        items.push(value_item("alternate", "偶数轮倒放", "1"));
        for &(curve, desc) in catalog::TRANSITION_CURVES { items.push(value_item(curve, desc, "2")); }
        return items;
    }
    if matches!(prop, "columns" | "rows" | "auto_columns" | "auto_rows") {
        if matches!(prop, "columns" | "rows") { items.push(value_item("subgrid", "沿用父网格轨道和间距", "0")); }
        items.push(snippet_item("repeat", "repeat(${1:2}, ${2:1fr})", "重复轨道组", "0"));
        items.push(snippet_item("min_max", "min_max(${1:0}, ${2:1fr})", "轨道上下限", "0"));
        for group in ["auto_fit", "auto_fill"] {
            items.push(snippet_item(group, &format!("{group}(min_max(${{1:160px}}, 1fr))"), "按可用空间重复轨道组", "0"));
        }
    }
    if prop == "grid_areas" {
        items.push(snippet_item("grid_areas", "\"heading heading\" \"nav main\"", "等宽矩形命名区域", "0"));
    }
    if prop == "transition" {
        for p in schema::CORE_PROPS.iter().filter(|p| p.styleable) {
            if PropId::from_name(p.name).is_some_and(|id| id.metadata().animation.is_some()) {
                items.push(CompletionItem {
                    label: p.name.to_owned(),
                    kind: KIND_PROPERTY,
                    detail: Some("可过渡属性".to_owned()),
                    documentation: None,
                    insert_text: Some(format!("{} 150ms ease_out", p.name)),
                    insert_text_format: Some(1),
                    sort_text: Some(format!("0_{}", p.name)),
                });
            }
        }
        for &(curve, desc) in catalog::TRANSITION_CURVES {
            items.push(value_item(curve, desc, "1"));
        }
        return items;
    }

    if let Some(id) = PropId::from_name(prop) {
        for &c in id.metadata().choices() {
            items.push(value_item(c, &format!("`{prop}` 可选值"), "0"));
        }
    }
    if matches!(prop, "full_width" | "full_height" | "full_size") {
        items.push(value_item("true", "展开为 100%", "0"));
        items.push(value_item("false", "不展开", "0"));
    }

    if catalog::prop_expects_color(prop) {
        items.push(value_item("var(--brand, $accent)", "动态设计变量，缺失时使用主题强调色", "0"));
        items.push(value_item("transparent", "透明色", "0"));
        items.push(snippet_item("rgba", "rgba($1, $2, $3, $4)", "RGBA 颜色函数", "0"));
        items.push(snippet_item("linear", "linear(90deg, $1 0%, $2 100%)", "线性渐变填充", "0"));
        items.extend(complete_theme_tokens("", Some(true), Some(vars)));
    } else if catalog::prop_expects_length(prop) {
        items.push(value_item("var(--space, 8px)", "动态设计变量，缺失时使用 8px", "0"));
        items.push(snippet_item("calc", "calc(100% - $1px)", "混合单位长度表达式", "0"));
        items.push(value_item("auto", "自动尺寸", "0"));
        items.extend(complete_theme_tokens("", Some(false), Some(vars)));
    } else {
        for (name, val) in vars {
            items.push(CompletionItem {
                label: format!("${name}"),
                kind: KIND_VARIABLE,
                detail: Some(format!("样式变量 = `{val}`")),
                documentation: None,
                insert_text: None,
                insert_text_format: None,
                sort_text: Some(format!("1_{name}")),
            });
        }
    }

    items
}

fn complete_theme_tokens(
    typed_after_dollar: &str,
    color_only: Option<bool>,
    vars: Option<&HashMap<String, String>>,
) -> Vec<CompletionItem> {
    let mut items = Vec::new();
    let include_dollar = typed_after_dollar.is_empty() && color_only.is_some();

    if let Some(var_map) = vars {
        for (name, val) in var_map {
            if !typed_after_dollar.is_empty() && !name.starts_with(typed_after_dollar) {
                continue;
            }
            let label = format!("${name}");
            items.push(CompletionItem {
                label: label.clone(),
                kind: KIND_VARIABLE,
                detail: Some(format!("样式变量 = `{val}`")),
                documentation: Some(MarkupContent::markdown(format!("```aurs\n${name}: {val};\n```"))),
                insert_text: Some(if include_dollar { label } else { name.clone() }),
                insert_text_format: Some(1),
                sort_text: Some(format!("0_{name}")),
            });
        }
    }

    if color_only != Some(false) {
        for &tok in schema::PALETTE_TOKENS {
            if !typed_after_dollar.is_empty() && !tok.starts_with(typed_after_dollar) {
                continue;
            }
            let detail = catalog::palette_token_colors(tok).map(|(l, d, _)| format!("浅 {l} / 深 {d}"));
            items.push(CompletionItem {
                label: format!("${tok}"),
                kind: KIND_COLOR,
                detail,
                documentation: catalog::token_markdown(tok).map(MarkupContent::markdown),
                insert_text: Some(if include_dollar { format!("${tok}") } else { tok.to_owned() }),
                insert_text_format: Some(1),
                sort_text: Some(format!("1_{tok}")),
            });
        }
    }

    if color_only != Some(true) {
        for &tok in schema::METRIC_TOKENS {
            if !typed_after_dollar.is_empty() && !tok.starts_with(typed_after_dollar) {
                continue;
            }
            let detail = catalog::metric_token_default(tok).map(|v| format!("主题尺寸（默认 {v}）"));
            items.push(CompletionItem {
                label: format!("${tok}"),
                kind: KIND_VALUE,
                detail,
                documentation: catalog::token_markdown(tok).map(MarkupContent::markdown),
                insert_text: Some(if include_dollar { format!("${tok}") } else { tok.to_owned() }),
                insert_text_format: Some(1),
                sort_text: Some(format!("2_{tok}")),
            });
        }
    }

    items
}

fn value_item(label: &str, detail: &str, sort_prefix: &str) -> CompletionItem {
    CompletionItem {
        label: label.to_owned(),
        kind: KIND_VALUE,
        detail: Some(detail.to_owned()),
        documentation: None,
        insert_text: None,
        insert_text_format: None,
        sort_text: Some(format!("{sort_prefix}_{label}")),
    }
}

fn snippet_item(label: &str, snippet: &str, detail: &str, sort_prefix: &str) -> CompletionItem {
    CompletionItem {
        label: label.to_owned(),
        kind: KIND_SNIPPET,
        detail: Some(detail.to_owned()),
        documentation: None,
        insert_text: Some(snippet.to_owned()),
        insert_text_format: Some(2),
        sort_text: Some(format!("{sort_prefix}_{label}")),
    }
}

// =========================================================================
// 2. Hover（悬停文档）
// =========================================================================

/// 在光标位置生成悬停文档卡片。
pub fn hover(ws: &Workspace, uri: &str, kind: DocKind, text: &str, pos: Position) -> Option<Hover> {
    let idx = TextIndex::new(text);
    let offset = clamp_to_char_boundary(text, idx.offset_at(text, pos));
    let style_start = (kind == DocKind::Aur).then(|| style_body_start(text, offset)).flatten();
    let in_inline_style = style_start.is_some();
    let style_like = kind == DocKind::Aurs || in_inline_style;
    let (word, start, end) = word_at(text, offset)?;
    let range = Some(Range::new(idx.position_at(text, start), idx.position_at(text, end)));

    // 1. `$token` 或 `.aurs` / 内联 `<style>` 局部变量 `$var`
    if start > 0 && text.as_bytes()[start - 1] == b'$' {
        let full_range = Some(Range::new(idx.position_at(text, start - 1), idx.position_at(text, end)));
        if style_like {
            let local_vars = scan_local_aurs_vars(&text[style_start.unwrap_or(0)..offset]);
            if let Some(val) = local_vars.get(word) {
                return Some(Hover {
                    contents: MarkupContent::markdown(format!("```aurs\n${word}: {val};\n```\n\n当前样式块声明的样式变量。")),
                    range: full_range,
                });
            }
            let resolved = if in_inline_style {
                ws.collect_linked_sheet_symbols(uri, text)
            } else {
                ws.resolve_aurs_imports(uri, text)
            };
            if let Some(def) = resolved.var_defs.get(word) {
                return Some(Hover {
                    contents: MarkupContent::markdown(format!("```aurs\n${word}: {};\n```\n\n继承的样式变量。", def.detail)),
                    range: full_range,
                });
            }
        }
        if let Some(md) = catalog::token_markdown(word) {
            return Some(Hover { contents: MarkupContent::markdown(md), range: full_range });
        }
        return None;
    }

    // 2. `::part` 部位说明
    if start >= 2 && &text.as_bytes()[start - 2..start] == b"::" {
        let full_range = Some(Range::new(idx.position_at(text, start - 2), idx.position_at(text, end)));
        let owners = catalog::builtin_part_owners(word);
        let desc = if owners.is_empty() {
            format!("```aurs\n::{word}\n```\n\n开放部位选择器，匹配所有经 `.part(\"{word}\")`、`part: \"{word}\"` 或 `Part::style()` 标注的节点。")
        } else {
            format!(
                "```aurs\n::{word}\n```\n\n内置控件部位（属于：{}），亦匹配自定义 `.part(\"{word}\")`。",
                owners.iter().map(|o| format!("`{o}`")).collect::<Vec<_>>().join("、")
            )
        };
        return Some(Hover { contents: MarkupContent::markdown(desc), range: full_range });
    }

    // 3. `:state` 状态伪类说明（`.aurs` 或内联 `<style>`）
    if style_like
        && start >= 1
        && text.as_bytes()[start - 1] == b':'
        && let Some(st) = catalog::pseudo_docs().find(|s| s.name == word)
    {
        let full_range = Some(Range::new(idx.position_at(text, start - 1), idx.position_at(text, end)));
        return Some(Hover {
            contents: MarkupContent::markdown(format!("```aurs\n:{word}\n```\n\n{}", st.summary)),
            range: full_range,
        });
    }

    // 4. `@media` 条件关键字
    if style_like
        && let Some(m) = catalog::media_doc(word)
    {
        return Some(Hover {
            contents: MarkupContent::markdown(format!("```aurs\n@media ({})\n```\n\n{}", m.snippet, m.summary)),
            range,
        });
    }

    // 4b. `.aur` 中悬停在顶部 `<import>` / `import` 引入的组件名上
    if kind == DocKind::Aur && !in_inline_style {
        for imp in extract_aur_component_imports(text) {
            if imp.alias == word {
                let kind_label = if imp.is_aur { "声明式 `.aur` 组件" } else { "Rust 组件路径别名" };
                return Some(Hover {
                    contents: MarkupContent::markdown(format!(
                        "```aur\nimport {} from \"{}\"\n```\n\n引入的{kind_label}。",
                        imp.alias, imp.source
                    )),
                    range,
                });
            }
        }
    }

    // 5. `.aur` 类名 -> 展示关联 `.aurs` 与同文件内联 `<style>` 中的匹配选择器
    if kind == DocKind::Aur && !in_inline_style && start >= 1 && text.as_bytes()[start - 1] == b'.' {
        let linked = ws.collect_linked_sheet_symbols(uri, text);
        if let Some(defs) = linked.class_defs.get(word) {
            let list = defs.iter().take(5).map(|d| format!("- `{}`", d.detail)).collect::<Vec<_>>().join("\n");
            return Some(Hover {
                contents: MarkupContent::markdown(format!("样式类 `.{word}`，在引入的样式表中定义了 {} 条规则：\n\n{list}", defs.len())),
                range,
            });
        }
    }

    // 6. 内置事件
    if let Some(ev) = catalog::event_doc(word) {
        return Some(Hover {
            contents: MarkupContent::markdown(format!("```text\n{}: {}\n```\n\n{}", ev.name, ev.signature, ev.summary)),
            range,
        });
    }

    // 7. 简写属性或通用元素指令
    if let Some(ex) = catalog::extra_prop_doc(word) {
        return Some(Hover {
            contents: MarkupContent::markdown(format!("```text\n{}: {}\n```\n\n{}", ex.name, ex.value_hint, ex.summary)),
            range,
        });
    }

    // 8. 核心属性（实时取自 aureole-core）
    if let Some(md) = catalog::core_prop_markdown(word) {
        return Some(Hover { contents: MarkupContent::markdown(md), range });
    }

    // 9. 内置元素/基础控件
    if let Some(el) = catalog::element_doc(word) {
        let mut md = format!("```text\n<{}> — {}\n```\n\n{}", el.tag, el.summary, el.detail);
        if !el.parts.is_empty() {
            let parts = el.parts.iter().map(|p| format!("`::{p}`")).collect::<Vec<_>>().join("、");
            md.push_str(&format!("\n\n**可用部位**：{parts}"));
        }
        return Some(Hover { contents: MarkupContent::markdown(md), range });
    }

    // 10. `.aur` 中悬停在关联 `.rs` 的字段或方法上
    if kind == DocKind::Aur {
        for sym in ws.linked_rust_bindings(uri) {
            if sym.name == word {
                return Some(Hover {
                    contents: MarkupContent::markdown(format!("关联 Rust 绑定 `{}`\n\n{}", sym.name, sym.detail)),
                    range,
                });
            }
        }
    }

    None
}

// =========================================================================
// 3. Go to Definition（跨文件跳转定义）
// =========================================================================

/// 在光标位置解析跳转定义目标（支持跨文件跳转到 `.aurs`、规则行、`$var` 声明行或同名 `.rs` 字段/方法）。
pub fn goto_definition(ws: &Workspace, uri: &str, kind: DocKind, text: &str, pos: Position) -> Vec<Location> {
    let idx = TextIndex::new(text);
    let offset = clamp_to_char_boundary(text, idx.offset_at(text, pos));
    let style_start = (kind == DocKind::Aur).then(|| style_body_start(text, offset)).flatten();
    let in_inline_style = style_start.is_some();

    // 1. 引号内路径跳转（`use` / `<style src>` / `import ... from` / `<import from>` / `@import`）
    if let Some((quoted, q_start, _q_end)) = quoted_string_at(text, offset) {
        let before = text[..q_start].trim_end();
        let is_file_ref = (kind == DocKind::Aur
            && (before.ends_with("use")
                || before.ends_with("scoped")
                || before.ends_with("src=")
                || before.ends_with("from")
                || before.ends_with("from=")
                || before.ends_with("import")
                || (in_inline_style && before.ends_with("@import"))))
            || (kind == DocKind::Aurs && before.ends_with("@import"));
        if is_file_ref
            && let Some((_, target_uri, Some(_))) = ws.resolve_target(uri, quoted)
        {
            return vec![file_start_location(target_uri)];
        }
    }

    let Some((word, start, _end)) = word_at(text, offset) else {
        return Vec::new();
    };

    // 2. `.aurs` 或内联 `<style>` 中 `$var` 跳转到本文件或引入样式表的声明行
    if (kind == DocKind::Aurs || in_inline_style) && start > 0 && text.as_bytes()[start - 1] == b'$' {
        let delta = style_start.unwrap_or(0);
        if let Some(var) = markup_syntax::visible_variables(&text[delta..offset]).get(word) {
            return vec![Location { uri: uri.to_owned(), range: idx.span_to_range(text, var.span.offset(delta)) }];
        }
        let linked = if in_inline_style {
            ws.collect_linked_sheet_symbols(uri, text)
        } else {
            ws.resolve_aurs_imports(uri, text)
        };
        return linked.var_defs.get(word).map(|d| vec![d.location.clone()]).unwrap_or_default();
    }

    // 3. `.aur` 中：已引入组件名跳转到目标 `.aur` 文件、类名跳转到样式规则行、绑定名跳转到 `.rs`
    if kind == DocKind::Aur && !in_inline_style {
        for imp in extract_aur_component_imports(text) {
            if imp.alias == word
                && imp.is_aur
                && let Some((_, target_uri, Some(_))) = ws.resolve_target(uri, &imp.source)
            {
                return vec![file_start_location(target_uri)];
            }
        }

        let is_class_ref = (start > 0 && text.as_bytes()[start - 1] == b'.')
            || is_in_class_attr_quote(text, start);
        if is_class_ref {
            let linked = ws.collect_linked_sheet_symbols(uri, text);
            if let Some(defs) = linked.class_defs.get(word) {
                return defs.iter().map(|d| d.location.clone()).collect();
            }
        }

        // 4. `.aur` 中绑定名跳转到关联 `.rs` 字段或方法定义
        let mut locs = Vec::new();
        for sym in ws.linked_rust_bindings(uri) {
            if sym.name == word {
                locs.push(sym.location);
            }
        }
        if !locs.is_empty() {
            return locs;
        }
    }

    Vec::new()
}

// =========================================================================
// 4. Document Symbols（文档大纲）
// =========================================================================

/// 提取文档层级符号大纲（元素树或样式表规则树）。
pub fn document_symbols(kind: DocKind, text: &str) -> Vec<DocumentSymbol> {
    let idx = TextIndex::new(text);
    match kind {
        DocKind::Aur => {
            let Ok(ir) = parse_aur(text) else {
                return Vec::new();
            };
            let mut out = Vec::new();
            for st in &ir.styles {
                let r = idx.span_to_range(text, st.span);
                out.push(DocumentSymbol {
                    name: if st.scoped { format!("scoped {}", st.path) } else { st.path.clone() },
                    detail: Some("样式表引用".to_owned()),
                    kind: 2, // Module
                    range: r,
                    selection_range: r,
                    children: Vec::new(),
                });
            }
            for imp in &ir.imports {
                let r = idx.span_to_range(text, imp.span);
                out.push(DocumentSymbol {
                    name: format!("import {}", imp.alias),
                    detail: Some(imp.source.clone()),
                    kind: 2, // Module
                    range: r,
                    selection_range: r,
                    children: Vec::new(),
                });
            }
            out.push(node_to_symbol(&ir.root, text, &idx));
            for inline in &ir.inline_styles {
                let r = idx.span_to_range(text, inline.span);
                let mut children = Vec::new();
                if let Ok(sheet) = parse_aurs_in(&inline.source, &Default::default()) {
                    let delta = inline.content_span.start;
                    for rule in &sheet.rules {
                        let rr = idx.span_to_range(text, rule.span.offset(delta));
                        let rname = rule.selectors.iter().map(format_selector).collect::<Vec<_>>().join(", ");
                        children.push(DocumentSymbol {
                            name: rname,
                            detail: None,
                            kind: 5,
                            range: rr,
                            selection_range: rr,
                            children: Vec::new(),
                        });
                    }
                }
                out.push(DocumentSymbol {
                    name: if inline.scoped { "style scoped".to_owned() } else { "style".to_owned() },
                    detail: Some("内联样式块".to_owned()),
                    kind: 2,
                    range: r,
                    selection_range: r,
                    children,
                });
            }
            out
        }
        DocKind::Aurs => {
            let Ok(sheet) = parse_aurs_in(text, &Default::default()) else {
                return Vec::new();
            };
            let mut out = Vec::new();
            for imp in &sheet.imports {
                let r = idx.span_to_range(text, imp.span);
                out.push(DocumentSymbol {
                    name: format!("@import \"{}\"", imp.path),
                    detail: None,
                    kind: 2,
                    range: r,
                    selection_range: r,
                    children: Vec::new(),
                });
            }
            for var in &sheet.vars {
                let r = idx.span_to_range(text, var.span);
                out.push(DocumentSymbol {
                    name: format!("${}", var.name),
                    detail: Some(var.value.clone()),
                    kind: 13, // Variable
                    range: r,
                    selection_range: r,
                    children: Vec::new(),
                });
            }
            for rule in &sheet.rules {
                let r = idx.span_to_range(text, rule.span);
                let name = rule.selectors.iter().map(format_selector).collect::<Vec<_>>().join(", ");
                let detail = if rule.media.is_empty() {
                    None
                } else {
                    Some(format!("@media ({} 项条件)", rule.media.len()))
                };
                let children = rule
                    .decls
                    .iter()
                    .map(|d| {
                        let dr = idx.span_to_range(text, d.span);
                        DocumentSymbol {
                            name: d.prop.clone(),
                            detail: Some(d.value.clone()),
                            kind: 7, // Property
                            range: dr,
                            selection_range: dr,
                            children: Vec::new(),
                        }
                    })
                    .collect();
                out.push(DocumentSymbol {
                    name,
                    detail,
                    kind: 5, // Class
                    range: r,
                    selection_range: r,
                    children,
                });
            }
            out
        }
        DocKind::Other => Vec::new(),
    }
}

fn node_to_symbol(node: &NodeIr, text: &str, idx: &TextIndex) -> DocumentSymbol {
    match node {
        NodeIr::Element(el) => {
            let r = idx.span_to_range(text, el.span);
            let mut name = el.tag.clone();
            for class in &el.classes {
                if let markup_syntax::ClassIr::Static(c) = class {
                    name.push('.');
                    name.push_str(c);
                }
            }
            let detail = el
                .attrs
                .iter()
                .find(|a| a.name == "name")
                .and_then(|a| match &a.value {
                    markup_syntax::ExprIr::Literal(markup_syntax::LiteralIr::Str(s), _) => Some(format!("#{s}")),
                    _ => None,
                });
            let children = el.children.iter().map(|c| node_to_symbol(c, text, idx)).collect();
            DocumentSymbol {
                name,
                detail,
                kind: 5, // Class / Element
                range: r,
                selection_range: Range::new(r.start, r.start),
                children,
            }
        }
        NodeIr::If { then_branch, else_branch, span, .. } => {
            let r = idx.span_to_range(text, *span);
            let mut children: Vec<DocumentSymbol> = then_branch.iter().map(|c| node_to_symbol(c, text, idx)).collect();
            children.extend(else_branch.iter().map(|c| node_to_symbol(c, text, idx)));
            DocumentSymbol {
                name: "if".to_owned(),
                detail: Some("条件分支".to_owned()),
                kind: 17, // Boolean
                range: r,
                selection_range: Range::new(r.start, r.start),
                children,
            }
        }
        NodeIr::For { item, body, span, .. } => {
            let r = idx.span_to_range(text, *span);
            let children = body.iter().map(|c| node_to_symbol(c, text, idx)).collect();
            DocumentSymbol {
                name: format!("for {item}"),
                detail: Some("列表循环".to_owned()),
                kind: 18, // Array
                range: r,
                selection_range: Range::new(r.start, r.start),
                children,
            }
        }
    }
}

// =========================================================================
// 5. Document Color & Color Presentation（内联色块与取色器）
// =========================================================================

/// 扫描文档中的十六进制色值、`rgb(...)`/`rgba(...)` 与动态调色板 `$token`，提供内联色块显示。
pub fn document_colors(kind: DocKind, text: &str) -> Vec<ColorInformation> {
    if kind == DocKind::Other {
        return Vec::new();
    }
    let idx = TextIndex::new(text);
    let mut out = Vec::new();
    let bytes = text.as_bytes();
    let mut i = 0usize;

    while i < bytes.len() {
        // 跳过注释
        if bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'/') {
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'*') {
            i = text[i + 2..].find("*/").map_or(bytes.len(), |k| i + 2 + k + 2);
            continue;
        }
        // 1. 十六进制颜色 `#rgb` / `#rgba` / `#rrggbb` / `#rrggbbaa`
        if bytes[i] == b'#' {
            let start = i;
            i += 1;
            while i < bytes.len() && bytes[i].is_ascii_hexdigit() {
                i += 1;
            }
            let hex = &text[start + 1..i];
            if let Some(color) = parse_hex_color(hex) {
                out.push(ColorInformation {
                    range: Range::new(idx.position_at(text, start), idx.position_at(text, i)),
                    color,
                });
            }
            continue;
        }
        // 2. `rgb(...)` / `rgba(...)`
        if (bytes[i..].starts_with(b"rgba(") || bytes[i..].starts_with(b"rgb("))
            && (i == 0 || !bytes[i - 1].is_ascii_alphanumeric())
            && let Some(close_rel) = text[i..].find(')')
        {
            let start = i;
            let end = i + close_rel + 1;
            if let Some(color) = parse_rgb_func(&text[start..end]) {
                out.push(ColorInformation {
                    range: Range::new(idx.position_at(text, start), idx.position_at(text, end)),
                    color,
                });
            }
            i = end;
            continue;
        }
        // 3. 36 个内置调色板 `$token`（按浅色默认色展示色块）
        if bytes[i] == b'$' {
            let start = i;
            i += 1;
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            let tok = &text[start + 1..i];
            if let Some((_, _, [r, g, b, a])) = catalog::palette_token_colors(tok) {
                out.push(ColorInformation {
                    range: Range::new(idx.position_at(text, start), idx.position_at(text, i)),
                    color: LspColor { red: r, green: g, blue: b, alpha: a },
                });
            }
            continue;
        }
        i += 1;
    }

    out
}

/// 根据取色器选中的新颜色生成可写回的格式选项（十六进制与 `rgba(...)`）。
pub fn color_presentations(color: LspColor, range: Range) -> Vec<ColorPresentation> {
    let r = (color.red.clamp(0.0, 1.0) * 255.0).round() as u8;
    let g = (color.green.clamp(0.0, 1.0) * 255.0).round() as u8;
    let b = (color.blue.clamp(0.0, 1.0) * 255.0).round() as u8;
    let a = (color.alpha.clamp(0.0, 1.0) * 255.0).round() as u8;

    let hex = if a == 255 {
        format!("#{r:02x}{g:02x}{b:02x}")
    } else {
        format!("#{r:02x}{g:02x}{b:02x}{a:02x}")
    };
    let rgba = if a == 255 {
        format!("rgb({r}, {g}, {b})")
    } else {
        format!("rgba({r}, {g}, {b}, {:.2})", color.alpha.clamp(0.0, 1.0))
    };

    vec![
        ColorPresentation {
            label: hex.clone(),
            text_edit: TextEdit { range, new_text: hex },
        },
        ColorPresentation {
            label: rgba.clone(),
            text_edit: TextEdit { range, new_text: rgba },
        },
    ]
}

fn parse_hex_color(hex: &str) -> Option<LspColor> {
    let (r, g, b, a) = match hex.len() {
        3 => {
            let r = u8::from_str_radix(&hex[0..1], 16).ok()? * 17;
            let g = u8::from_str_radix(&hex[1..2], 16).ok()? * 17;
            let b = u8::from_str_radix(&hex[2..3], 16).ok()? * 17;
            (r, g, b, 255)
        }
        4 => {
            let r = u8::from_str_radix(&hex[0..1], 16).ok()? * 17;
            let g = u8::from_str_radix(&hex[1..2], 16).ok()? * 17;
            let b = u8::from_str_radix(&hex[2..3], 16).ok()? * 17;
            let a = u8::from_str_radix(&hex[3..4], 16).ok()? * 17;
            (r, g, b, a)
        }
        6 => (
            u8::from_str_radix(&hex[0..2], 16).ok()?,
            u8::from_str_radix(&hex[2..4], 16).ok()?,
            u8::from_str_radix(&hex[4..6], 16).ok()?,
            255,
        ),
        8 => (
            u8::from_str_radix(&hex[0..2], 16).ok()?,
            u8::from_str_radix(&hex[2..4], 16).ok()?,
            u8::from_str_radix(&hex[4..6], 16).ok()?,
            u8::from_str_radix(&hex[6..8], 16).ok()?,
        ),
        _ => return None,
    };
    Some(LspColor {
        red: f32::from(r) / 255.0,
        green: f32::from(g) / 255.0,
        blue: f32::from(b) / 255.0,
        alpha: f32::from(a) / 255.0,
    })
}

fn parse_rgb_func(raw: &str) -> Option<LspColor> {
    let inner = raw
        .strip_prefix("rgba(")
        .or_else(|| raw.strip_prefix("rgb("))?
        .strip_suffix(')')?;
    let parts: Vec<&str> = inner.split(',').map(str::trim).collect();
    if parts.len() != 3 && parts.len() != 4 {
        return None;
    }
    let parse_chan = |s: &str| -> Option<f32> {
        if let Some(p) = s.strip_suffix('%') {
            Some((p.trim().parse::<f32>().ok()? / 100.0).clamp(0.0, 1.0))
        } else {
            Some((s.parse::<f32>().ok()? / 255.0).clamp(0.0, 1.0))
        }
    };
    let red = parse_chan(parts[0])?;
    let green = parse_chan(parts[1])?;
    let blue = parse_chan(parts[2])?;
    let alpha = if parts.len() == 4 {
        let s = parts[3];
        if let Some(p) = s.strip_suffix('%') {
            (p.trim().parse::<f32>().ok()? / 100.0).clamp(0.0, 1.0)
        } else {
            s.parse::<f32>().ok()?.clamp(0.0, 1.0)
        }
    } else {
        1.0
    };
    Some(LspColor { red, green, blue, alpha })
}

// =========================================================================
// 6. Code Actions（拼写纠错一键快速修复）
// =========================================================================

/// 根据诊断信息生成一键快速修复（精确替换错拼的元素名、属性名、事件名或 `$token`）。
pub fn code_actions(
    uri: &str,
    text: &str,
    request_range: Range,
    diagnostics: &[LspDiagnostic],
) -> Vec<Value> {
    let idx = TextIndex::new(text);
    let mut actions = Vec::new();

    for diag in diagnostics {
        if !ranges_overlap(diag.range, request_range) {
            continue;
        }
        let Some(fix) = &diag.data else {
            continue;
        };
        // 精准定位诊断区间内需要替换的单个标识符/令牌，避免误替换整行或整个元素块
        let edit_range = narrow_fix_range(&idx, text, diag.range, &diag.message, &fix.replacement);
        actions.push(json!({
            "title": fix.title,
            "kind": "quickfix",
            "isPreferred": true,
            "edit": {
                "changes": {
                    uri: [{
                        "range": edit_range,
                        "newText": fix.replacement,
                    }]
                }
            }
        }));
    }

    actions
}

fn narrow_fix_range(idx: &TextIndex, text: &str, diag_range: Range, message: &str, replacement: &str) -> Range {
    let start_off = idx.offset_at(text, diag_range.start);
    let end_off = idx.offset_at(text, diag_range.end).max(start_off);
    let slice = text.get(start_off..end_off).unwrap_or("");

    // 从错误消息里的第一个反引号中提取出错的词（如 `colum`、`gapp`、`$acccent`）
    if let Some(bad_word) = first_backtick_word(message)
        && let Some(rel) = slice.find(bad_word)
    {
        let abs_start = start_off + rel;
        let abs_end = abs_start + bad_word.len();
        return Range::new(idx.position_at(text, abs_start), idx.position_at(text, abs_end));
    }

    // 兜底：若替换的是 `$token`，在区间里找 `$ident`；否则取起始标识符
    if replacement.starts_with('$')
        && let Some(rel) = slice.find('$')
    {
        let abs_start = start_off + rel;
        let mut abs_end = abs_start + 1;
        while abs_end < text.len() && (text.as_bytes()[abs_end].is_ascii_alphanumeric() || text.as_bytes()[abs_end] == b'_') {
            abs_end += 1;
        }
        return Range::new(idx.position_at(text, abs_start), idx.position_at(text, abs_end));
    }

    let mut ident_start = start_off;
    while ident_start < end_off && matches!(text.as_bytes()[ident_start], b'<' | b'/' | b' ' | b'\t') {
        ident_start += 1;
    }
    let mut ident_end = ident_start;
    while ident_end < end_off && (text.as_bytes()[ident_end].is_ascii_alphanumeric() || text.as_bytes()[ident_end] == b'_') {
        ident_end += 1;
    }
    if ident_end > ident_start {
        Range::new(idx.position_at(text, ident_start), idx.position_at(text, ident_end))
    } else {
        diag_range
    }
}

fn first_backtick_word(s: &str) -> Option<&str> {
    let a = s.find('`')?;
    let rest = &s[a + 1..];
    let b = rest.find('`')?;
    // 跳过“元素 `column` 上不支持属性 `gapp`”里的第一个元素名，优先找“属性 `...`”或最后一个非建议反引号词
    if s[..a].ends_with("元素 ")
        && let Some(c) = rest[b + 1..].find('`')
    {
        let rest2 = &rest[b + 1 + c + 1..];
        if let Some(d) = rest2.find('`') {
            return Some(&rest2[..d]);
        }
    }
    Some(&rest[..b])
}

fn ranges_overlap(a: Range, b: Range) -> bool {
    a.start <= b.end && b.start <= a.end
}

// =========================================================================
// 上下文识别辅助函数（对输入中半成品源码高度宽容）
// =========================================================================

fn word_at(text: &str, offset: usize) -> Option<(&str, usize, usize)> {
    let bytes = text.as_bytes();
    let is_word = |b: u8| b.is_ascii_alphanumeric() || b == b'_' || b == b'-';
    let mut pos = offset.min(bytes.len());
    if pos == bytes.len() || !is_word(bytes[pos]) {
        if pos > 0 && is_word(bytes[pos - 1]) {
            pos -= 1;
        } else {
            return None;
        }
    }
    let mut start = pos;
    while start > 0 && is_word(bytes[start - 1]) {
        start -= 1;
    }
    let mut end = pos;
    while end < bytes.len() && is_word(bytes[end]) {
        end += 1;
    }
    let slice = text.get(start..end)?;
    (!slice.is_empty()).then_some((slice, start, end))
}

fn quoted_string_at(text: &str, offset: usize) -> Option<(&str, usize, usize)> {
    let line_start = text[..offset].rfind('\n').map_or(0, |i| i + 1);
    let line_end = text[offset..].find('\n').map_or(text.len(), |i| offset + i);
    let line = &text[line_start..line_end];
    let rel = offset - line_start;
    let bytes = line.as_bytes();

    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'"' || bytes[i] == b'\'' {
            let q = bytes[i];
            let s = i;
            i += 1;
            while i < bytes.len() && bytes[i] != q {
                if bytes[i] == b'\\' && i + 1 < bytes.len() {
                    i += 2;
                    continue;
                }
                i += 1;
            }
            if i < bytes.len() && rel >= s && rel <= i {
                return Some((&line[s + 1..i], line_start + s, line_start + i + 1));
            }
        }
        i += 1;
    }
    None
}

fn trailing_dollar_prefix(prefix: &str) -> Option<&str> {
    let bytes = prefix.as_bytes();
    let mut i = bytes.len();
    while i > 0 && (bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'_') {
        i -= 1;
    }
    if i > 0 && bytes[i - 1] == b'$' {
        Some(&prefix[i..])
    } else {
        None
    }
}

fn is_in_aur_style_path(prefix: &str) -> bool {
    let line = prefix.rsplit('\n').next().unwrap_or("");
    let trimmed = line.trim_start();
    if (trimmed.starts_with("use ") || trimmed.starts_with("<style")) && line.matches('"').count() % 2 == 1 {
        return true;
    }
    false
}

fn is_in_aur_import_path(prefix: &str) -> bool {
    let line = prefix.rsplit('\n').next().unwrap_or("");
    let trimmed = line.trim_start();
    (trimmed.starts_with("import ") || trimmed.starts_with("<import")) && line.matches('"').count() % 2 == 1
}

fn is_in_aurs_import_path(prefix: &str) -> bool {
    let line = prefix.rsplit('\n').next().unwrap_or("");
    let trimmed = line.trim_start();
    trimmed.starts_with("@import") && line.matches('"').count() % 2 == 1
}

fn is_in_aurs_media_parens(prefix: &str) -> bool {
    let Some(last_media) = prefix.rfind("@media").max(prefix.rfind("@container")) else {
        return false;
    };
    let tail = &prefix[last_media..];
    if tail.contains('{') {
        return false;
    }
    let open = tail.matches('(').count();
    let close = tail.matches(')').count();
    open > close
}

fn trailing_double_colon_owner(prefix: &str) -> Option<Option<String>> {
    let bytes = prefix.as_bytes();
    let mut i = bytes.len();
    while i > 0 && (bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'_' || bytes[i - 1] == b'-') {
        i -= 1;
    }
    if i >= 2 && &bytes[i - 2..i] == b"::" {
        // 向前提取控件名（如 `slider::` -> Some("slider")）
        let mut j = i - 2;
        while j > 0 && (bytes[j - 1].is_ascii_alphanumeric() || bytes[j - 1] == b'_') {
            j -= 1;
        }
        let owner = &prefix[j..i - 2];
        if !owner.is_empty() && schema::element_spec(owner).is_some() {
            return Some(Some(owner.to_owned()));
        }
        return Some(None);
    }
    None
}

fn is_in_aur_class_position(prefix: &str, dialect: SyntaxDialect) -> bool {
    let line = prefix.rsplit('\n').next().unwrap_or("");
    let bytes = line.as_bytes();
    let mut i = bytes.len();
    while i > 0 && (bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'_' || bytes[i - 1] == b'-') {
        i -= 1;
    }
    match dialect {
        SyntaxDialect::Block => {
            if i > 0 && bytes[i - 1] == b'.' {
                // 排除数字小数点 `1.5` 与循环变量字段 `item.title`
                let before_dot = &line[..i - 1];
                let prev_word = last_ident(before_dot).unwrap_or("");
                if prev_word.chars().all(|c| c.is_ascii_digit()) {
                    return false;
                }
                if prev_word == "class" {
                    return true;
                }
                if schema::element_spec(prev_word).is_some() || before_dot.contains('.') {
                    return !inside_open_paren(line);
                }
            }
            false
        }
        SyntaxDialect::Tag => {
            if line[..i].ends_with("class:") {
                return true;
            }
            is_in_class_attr_quote(prefix, prefix.len())
        }
    }
}

fn is_in_class_attr_quote(text: &str, offset: usize) -> bool {
    let line_start = text[..offset].rfind('\n').map_or(0, |i| i + 1);
    let before = &text[line_start..offset];
    if let Some(pos) = before.rfind("class=\"") {
        let after = &before[pos + 7..];
        return !after.contains('"');
    }
    false
}

fn inside_open_paren(s: &str) -> bool {
    s.matches('(').count() > s.matches(')').count()
}

fn last_ident(s: &str) -> Option<&str> {
    let trimmed = s.trim_end();
    let bytes = trimmed.as_bytes();
    let mut i = bytes.len();
    while i > 0 && (bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'_') {
        i -= 1;
    }
    (i < bytes.len()).then_some(&trimmed[i..])
}

/// 检测 `.aur` 光标是否处于属性名位置，返回当前元素标签名。
fn detect_aur_attr_name_context(prefix: &str, dialect: SyntaxDialect) -> Option<Option<String>> {
    match dialect {
        SyntaxDialect::Block => {
            // 找到未闭合的 `(`
            let mut depth = 0i32;
            let mut open_pos = None;
            for (i, ch) in prefix.char_indices().rev() {
                match ch {
                    ')' => depth += 1,
                    '(' => {
                        if depth == 0 {
                            open_pos = Some(i);
                            break;
                        }
                        depth -= 1;
                    }
                    '{' | '}' => break,
                    _ => {}
                }
            }
            let open = open_pos?;
            let inside = &prefix[open + 1..];
            // 当前逗号分段内尚未出现冒号，说明正在输入属性名
            let current_arg = inside.rsplit(',').next().unwrap_or("");
            if current_arg.contains(':') {
                return None;
            }
            let before = prefix[..open].trim_end();
            // 剥掉 `.class1.class2` 拿到标签名
            let tag_head = before.rsplit(|c: char| c.is_whitespace() || c == '{' || c == '}').next().unwrap_or("");
            let tag = tag_head.split('.').next().unwrap_or("");
            if tag == "slot" {
                return None;
            }
            Some((!tag.is_empty()).then(|| tag.to_owned()))
        }
        SyntaxDialect::Tag => {
            let last_lt = prefix.rfind('<')?;
            let tail = &prefix[last_lt + 1..];
            if tail.contains('>') || tail.starts_with('/') || tail.starts_with('!') {
                return None;
            }
            let mut parts = tail.split_whitespace();
            let tag = parts.next()?;
            // 还在输入标签名本身（后面尚无空白）
            if tail.len() == tag.len() {
                return None;
            }
            // 不在 `=...` 属性值内
            let last_piece = tail.rsplit(|c: char| c.is_whitespace()).next().unwrap_or("");
            if last_piece.contains('=') {
                return None;
            }
            Some(Some(tag.to_owned()))
        }
    }
}

/// 检测 `.aur` 光标是否处于属性值位置，返回 `(tag, attr_name, in_braces_or_expr)`。
fn detect_aur_attr_value_context(prefix: &str, dialect: SyntaxDialect) -> Option<(Option<String>, String, bool)> {
    match dialect {
        SyntaxDialect::Block => {
            let mut depth = 0i32;
            let mut open_pos = None;
            for (i, ch) in prefix.char_indices().rev() {
                match ch {
                    ')' => depth += 1,
                    '(' => {
                        if depth == 0 {
                            open_pos = Some(i);
                            break;
                        }
                        depth -= 1;
                    }
                    '{' | '}' => break,
                    _ => {}
                }
            }
            let open = open_pos?;
            let inside = &prefix[open + 1..];
            let current_arg = inside.rsplit(',').next().unwrap_or("");
            let (lhs, _rhs) = current_arg.split_once(':')?;
            let attr = lhs.trim();
            if attr.is_empty() || attr.contains('.') {
                return None;
            }
            let before = prefix[..open].trim_end();
            let tag_head = before.rsplit(|c: char| c.is_whitespace() || c == '{' || c == '}').next().unwrap_or("");
            let tag = tag_head.split('.').next().unwrap_or("");
            Some(((!tag.is_empty()).then(|| tag.to_owned()), attr.to_owned(), false))
        }
        SyntaxDialect::Tag => {
            let last_lt = prefix.rfind('<')?;
            let tail = &prefix[last_lt + 1..];
            if tail.contains('>') || tail.starts_with('/') {
                return None;
            }
            let tag = tail.split_whitespace().next()?.to_owned();
            let last_eq = tail.rfind('=')?;
            let after_eq = &tail[last_eq + 1..];
            let in_braces = after_eq.starts_with('{') && !after_eq.contains('}');
            let in_quote = after_eq.starts_with('"') && after_eq[1..].matches('"').count() == 0;
            let bare_val = !after_eq.contains(char::is_whitespace);
            if !in_braces && !in_quote && !bare_val {
                return None;
            }
            let attr = last_ident(&tail[..last_eq])?.to_owned();
            Some((Some(tag), attr, in_braces))
        }
    }
}

fn is_in_aur_binding_expr(prefix: &str, dialect: SyntaxDialect) -> bool {
    let line = prefix.rsplit('\n').next().unwrap_or("");
    let trimmed = line.trim_start();
    if trimmed.starts_with("if ") || trimmed.starts_with("slot(") {
        return true;
    }
    if trimmed.starts_with("for ") && trimmed.contains(" in ") {
        return true;
    }
    // 插值字符串 `"{...` 或标签 `{...`
    if let Some(last_lbrace) = line.rfind('{')
        && !line[last_lbrace..].contains('}')
        && (dialect == SyntaxDialect::Tag || line[..last_lbrace].matches('"').count() % 2 == 1)
    {
        return true;
    }
    false
}

fn collect_enclosing_for_vars(text: &str, offset: usize) -> Vec<String> {
    let mut vars = Vec::new();
    for line in text[..offset].lines() {
        let t = line.trim();
        if let Some(rest) = t.strip_prefix("for ")
            && let Some(item) = rest.split_whitespace().next()
            && !item.is_empty()
        {
            vars.push(item.to_owned());
        } else if t.starts_with("<for ")
            && let Some(pos) = t.find("as=\"")
            && let Some(end) = t[pos + 4..].find('"')
        {
            vars.push(t[pos + 4..pos + 4 + end].to_owned());
        }
    }
    vars
}

fn brace_depth_at(prefix: &str) -> usize {
    let mut depth = 0usize;
    let mut quote: Option<u8> = None;
    let bytes = prefix.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if b == b'\\' && i + 1 < bytes.len() {
                i += 2;
                continue;
            }
            if b == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        if b == b'/' && bytes.get(i + 1) == Some(&b'/') {
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if b == b'/' && bytes.get(i + 1) == Some(&b'*') {
            i = prefix[i + 2..].find("*/").map_or(bytes.len(), |k| i + 2 + k + 2);
            continue;
        }
        if b == b'"' || b == b'\'' {
            quote = Some(b);
        } else if b == b'{' {
            depth += 1;
        } else if b == b'}' {
            depth = depth.saturating_sub(1);
        }
        i += 1;
    }
    depth
}

fn detect_aurs_decl_value_prop(prefix: &str) -> Option<String> {
    if brace_depth_at(prefix) == 0 {
        return None;
    }
    declaration_value(prefix).map(str::to_owned)
}

fn declaration_value(prefix: &str) -> Option<&str> {
    let seg = prefix.rsplit([';', '{', '}']).next()?;
    let (lhs, rhs) = seg.split_once(':')?;
    let prop = lhs.trim();
    (!rhs.starts_with(':') && schema::is_style_prop(prop)).then_some(prop)
}

fn is_in_aurs_state_pseudo(prefix: &str) -> bool {
    let bytes = prefix.as_bytes();
    let mut i = bytes.len();
    while i > 0 && (bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'_') {
        i -= 1;
    }
    if i == 0 || bytes[i - 1] != b':' {
        return false;
    }
    // 排除 `::`
    if i >= 2 && bytes[i - 2] == b':' {
        return false;
    }
    // 排除属性声明 `prop: val`
    detect_aurs_decl_value_prop(prefix).is_none()
}

fn is_after_selector_dot(prefix: &str) -> bool {
    let line = prefix.rsplit('\n').next().unwrap_or("");
    let bytes = line.as_bytes();
    let mut i = bytes.len();
    while i > 0 && (bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'_' || bytes[i - 1] == b'-') {
        i -= 1;
    }
    i > 0 && bytes[i - 1] == b'.' && detect_aurs_decl_value_prop(prefix).is_none()
}

fn scan_local_aurs_vars(prefix: &str) -> HashMap<String, String> {
    markup_syntax::visible_variables(prefix).into_iter().map(|(k, v)| (k, v.value)).collect()
}

fn style_body_start(text: &str, offset: usize) -> Option<usize> {
    find_inline_style_at(text, offset).map(|(start, _, _)| start)
        .or_else(|| inline_declarations_start(&text[..offset]))
}

/// 容忍属性和标签尚未闭合，供输入时的补全、悬停和跳转使用。
fn inline_declarations_start(prefix: &str) -> Option<usize> {
    for (index, _) in prefix.rmatch_indices("style") {
        if prefix[..index].chars().next_back().is_some_and(markup_syntax::lexer::is_ident_continue) {
            continue;
        }
        let rest = prefix[index + 5..].trim_start();
        let Some(value) = rest.strip_prefix([':', '=']) else { continue };
        let value = value.trim_start();
        let Some(quote @ ('"' | '\'')) = value.chars().next() else { continue };
        let mut chars = value[1..].chars();
        while let Some(ch) = chars.next() {
            if ch == quote {
                return None;
            }
            if ch == '\\' {
                chars.next();
            }
        }
        return Some(prefix.len() - value.len() + 1);
    }
    None
}
