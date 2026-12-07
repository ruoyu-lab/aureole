//! `.aur` 解析器入口：按首个有效记号锁定花括号块写法（`block`）或尖括号标签写法（`tag`），
//! 单文件不可混用，两者产出一致的 [`ViewIr`]。表达式解析放在 `expr` 子模块供两边共用。

mod block;
mod expr;
mod tag;

use crate::ir::{AttrIr, EventIr, ExprIr, LiteralIr, NodeIr, SyntaxDialect, ViewIr};
use crate::lexer::is_class_char;
use crate::span::{Diagnostic, Span};

pub use expr::parse_expr;

/// 解析一份 `.aur` 源码为统一中间表示 [`ViewIr`]。
pub fn parse_aur(src: &str) -> Result<ViewIr, Diagnostic> {
    let dialect = detect_dialect(src)?;
    match dialect {
        SyntaxDialect::Block => block::parse_block_aur(src),
        SyntaxDialect::Tag => tag::parse_tag_aur(src),
    }
}

/// 检测 `.aur` 文件的写法：跳过空白与注释后，首字符为 `<` 锁定为尖括号标签写法，否则为花括号块写法。
pub fn detect_dialect(src: &str) -> Result<SyntaxDialect, Diagnostic> {
    let mut i = 0;
    let bytes = src.as_bytes();
    while i < bytes.len() {
        if bytes[i].is_ascii_whitespace() {
            i += 1;
            continue;
        }
        if bytes[i..].starts_with(b"//") {
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if bytes[i..].starts_with(b"/*") {
            let start = i;
            i += 2;
            let Some(end) = src[i..].find("*/") else {
                return Err(Diagnostic::new("块注释未闭合（缺少 `*/`）", Span::new(start, src.len())));
            };
            i += end + 2;
            continue;
        }
        if bytes[i..].starts_with(b"<!--") {
            let start = i;
            i += 4;
            let Some(end) = src[i..].find("-->") else {
                return Err(Diagnostic::new("标签注释未闭合（缺少 `-->`）", Span::new(start, src.len())));
            };
            i += end + 3;
            continue;
        }
        return Ok(if bytes[i] == b'<' { SyntaxDialect::Tag } else { SyntaxDialect::Block });
    }
    Err(Diagnostic::new("`.aur` 文件为空，缺少根视图节点", Span::new(0, 0)))
}

pub(super) fn push_attr_or_event(
    name: &str,
    value: ExprIr,
    span: Span,
    classes: &mut Vec<String>,
    dynamic_classes: &mut Vec<(String, ExprIr, Span)>,
    attrs: &mut Vec<AttrIr>,
    events: &mut Vec<EventIr>,
) -> Result<(), Diagnostic> {
    if name == "class" {
        match value {
            ExprIr::Literal(LiteralIr::Str(s), _) => {
                for cls in s.split_whitespace() {
                    if !cls.chars().all(is_class_char) {
                        return Err(Diagnostic::new(format!("无效的样式类名 `{cls}`"), span));
                    }
                    classes.push(cls.to_owned());
                }
                return Ok(());
            }
            _ => {
                return Err(Diagnostic::new("`class` 需要类名字符串字面量", span)
                    .with_hint("动态切换类名请用 `class.active: cond`（块语法）或 `class:active={cond}`（标签语法）"));
            }
        }
    }
    if name == "class_when" {
        if let ExprIr::Tuple(mut items, _) = value
            && items.len() == 2
        {
            let cond = items.pop().unwrap();
            let cls_expr = items.pop().unwrap();
            if let ExprIr::Literal(LiteralIr::Str(cls), _) = cls_expr {
                dynamic_classes.push((cls, cond, span));
                return Ok(());
            }
        }
        return Err(Diagnostic::new("`class_when` 需要 `(\"类名\", 条件表达式)` 二元组", span));
    }
    if name.starts_with("on_") {
        events.push(EventIr { name: name.to_owned(), handler: value, span });
    } else {
        attrs.push(AttrIr { name: name.to_owned(), value, span });
    }
    Ok(())
}

pub(super) fn mixed_dialect_error(locked: SyntaxDialect, span: Span) -> Diagnostic {
    let other = match locked {
        SyntaxDialect::Block => SyntaxDialect::Tag,
        SyntaxDialect::Tag => SyntaxDialect::Block,
    };
    Diagnostic::new(
        format!("检测到{}，但本文件已锁定为{}（同一 `.aur` 文件内不可混用两种语法）", other.label(), locked.label()),
        span,
    )
    .with_hint(match locked {
        SyntaxDialect::Block => "请保持全文件使用花括号块语法，例如 `column.card(gap: 12) { ... }`；如需标签语法，请单独拆成另一个 `.aur` 文件",
        SyntaxDialect::Tag => "请保持全文件使用尖括号标签语法，例如 `<column class=\"card\" gap=12>...</column>`；如需块语法，请单独拆成另一个 `.aur` 文件",
    })
}

pub(super) fn node_span(node: &NodeIr) -> Span {
    match node {
        NodeIr::Element(e) => e.span,
        NodeIr::If { span, .. } | NodeIr::For { span, .. } => *span,
    }
}

/// 校验组件别名：必须以 ASCII 大写字母开头，且仅包含 ASCII 字母、数字或下划线。
pub(crate) fn is_valid_component_alias(s: &str) -> bool {
    let mut chars = s.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    first.is_ascii_uppercase() && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// 从引入来源推导大驼峰组件别名（如 `./user_card.aur` -> `UserCard`、`crate::widgets::Badge` -> `Badge`）。
pub(super) fn derive_component_alias(source: &str) -> Option<String> {
    if let Some(without_ext) = source.strip_suffix(".aur") {
        let stem = without_ext.rsplit(['/', '\\']).next().unwrap_or(without_ext);
        let mut out = String::new();
        for seg in stem.split(['_', '-', '.', ' ']) {
            let mut chars = seg.chars();
            if let Some(first) = chars.next() {
                out.push(first.to_ascii_uppercase());
                out.extend(chars);
            }
        }
        is_valid_component_alias(&out).then_some(out)
    } else {
        let tail = source.rsplit("::").next().unwrap_or(source).trim();
        is_valid_component_alias(tail).then(|| tail.to_owned())
    }
}
