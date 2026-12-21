//! 组件的内容分配与跨文件检查。fill 是调用方的语法节点，不创建布局盒。
use crate::{Diagnostic, ElementIr, ExprIr, LiteralIr, NodeIr, ViewIr};
use std::borrow::Cow;
use std::collections::HashSet;

/// 默认插槽的内部键。不能用作具名插槽。
pub const DEFAULT_SLOT: &str = "__default_slot";

fn fill(node: &NodeIr) -> Option<&ElementIr> {
    match node {
        NodeIr::Element(el) if el.tag == "fill" => Some(el),
        _ => None,
    }
}

fn target<'a>(el: &'a ElementIr, attr: &str) -> Option<&'a ExprIr> {
    el.args.first().or_else(|| el.attrs.iter().find(|a| a.name == attr).map(|a| &a.value))
}

/// 取出已校验的插槽名。
pub fn outlet(el: &ElementIr) -> &str {
    match target(el, "of") {
        Some(ExprIr::Ident(name, _)) => name,
        _ => DEFAULT_SLOT,
    }
}

/// 读取 fill 的静态目标名称。
pub fn fill_name(el: &ElementIr) -> Option<&str> {
    let ExprIr::Literal(LiteralIr::Str(name), _) = target(el, "name")? else { return None };
    let mut chars = name.chars();
    (name != DEFAULT_SLOT && chars.next().is_some_and(crate::lexer::is_ident_start) && chars.all(crate::lexer::is_ident_continue))
        .then_some(name)
}

/// 按调用方书写顺序返回命名内容和默认内容，普通调用无需复制节点。
pub fn contents(el: &ElementIr) -> impl Iterator<Item = (&str, Cow<'_, [NodeIr]>)> {
    let named = el.children.iter().filter_map(fill).filter_map(|f| Some((fill_name(f)?, Cow::Borrowed(f.children.as_slice()))));
    let body = if el.children.iter().any(|n| fill(n).is_some()) {
        Cow::Owned(el.children.iter().filter(|n| fill(n).is_none()).cloned().collect::<Vec<_>>())
    } else {
        Cow::Borrowed(el.children.as_slice())
    };
    named.chain((!body.is_empty()).then_some((DEFAULT_SLOT, body)))
}

pub(crate) fn validate(view: &ViewIr, errors: &mut Vec<Diagnostic>) {
    let mut allowed = HashSet::new();
    view.root.visit_elements(&mut |el| {
        if el.tag == "slot" {
            let count = el.args.len() + el.attrs.iter().filter(|a| a.name == "of").count();
            if count > 1 || count == 1 && outlet(el) == DEFAULT_SLOT {
                errors.push(Diagnostic::new("具名插槽需要一个标识符，例如 slot(header)", el.span));
            }
        }
        if el.tag == "fill" && !allowed.remove(&el.span.start) {
            errors.push(Diagnostic::new("fill 只能直接放在引入的 .aur 组件下，条件和循环写在 fill 里面", el.span));
        }
        if !view.imports.iter().any(|i| i.is_aur && i.alias == el.tag) {
            return;
        }
        let mut names = HashSet::new();
        for f in el.children.iter().filter_map(fill) {
            allowed.insert(f.span.start);
            let Some(name) = fill_name(f) else {
                errors.push(Diagnostic::new("fill 需要固定的插槽名，例如 fill(\"header\")", f.span));
                continue;
            };
            if !names.insert(name) || el.attrs.iter().any(|a| a.name == name) {
                errors.push(Diagnostic::new(format!("插槽 `{name}` 重复传入"), f.span));
            }
            if f.children.is_empty()
                || f.attrs.len() + f.args.len() != 1
                || !f.events.is_empty()
                || !f.classes.is_empty()
                || !f.style.is_empty()
            {
                errors.push(Diagnostic::new("fill 只接受名称和非空的子内容，样式和事件写在内容上", f.span));
            }
        }
        if el.args.len() > 1 || !el.args.is_empty() && el.children.iter().any(|n| fill(n).is_none()) {
            errors.push(Diagnostic::new("默认插槽只能传一份内容", el.span));
        }
    });
}

/// 校验调用方提供的内容在被引入组件中有对应出口。
pub fn validate_import(view: &ViewIr, alias: &str, child: &ViewIr) -> Vec<Diagnostic> {
    let mut slots = HashSet::new();
    child.root.visit_elements(&mut |el| {
        if el.tag == "slot" {
            slots.insert(outlet(el).to_owned());
        }
    });
    let mut errors = Vec::new();
    view.root.visit_elements(&mut |el| {
        if el.tag != alias {
            return;
        }
        if (!el.args.is_empty() || el.children.iter().any(|n| fill(n).is_none())) && !slots.contains(DEFAULT_SLOT) {
            errors.push(Diagnostic::new(format!("组件 `{alias}` 没有默认插槽"), el.span));
        }
        for f in el.children.iter().filter_map(fill) {
            if let Some(name) = fill_name(f)
                && !slots.contains(name)
            {
                errors.push(Diagnostic::new(format!("组件 `{alias}` 没有插槽 `{name}`"), f.span));
            }
        }
    });
    errors
}
