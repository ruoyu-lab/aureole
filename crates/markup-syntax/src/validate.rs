//! 静态结构与语义校验：对照单一事实来源表 [`crate::schema`] 检验 [`ViewIr`] 与 [`SheetIr`]，
//! 在编译期与调试期热重载阶段拦截拼写错误、非法属性、未知令牌与不支持的子节点结构。

use std::collections::{HashMap, HashSet};

use crate::ir::{ElementIr, ExprIr, InterpPart, LiteralIr, NodeIr, RuleIr, SelectorIr, SheetIr, ViewIr};
use crate::lexer::is_ident_continue;
use crate::parser_aur::is_valid_component_alias;
use crate::parser_aurs::parse_aurs_with_vars;
use crate::schema;
use crate::span::Diagnostic;

/// 校验一份 `.aur` 视图 IR，返回发现的全部错误（空表示通过）。
pub fn validate_view(ir: &ViewIr) -> Vec<Diagnostic> {
    validate_view_inner(ir, None)
}

/// 在已知外部 `.aurs` 变量表的前提下校验 `.aur` 视图（同步严格校验内联样式块里的 `$var` 与 `$token`）。
pub fn validate_view_with_vars(ir: &ViewIr, external_vars: &HashMap<String, String>) -> Vec<Diagnostic> {
    validate_view_inner(ir, Some(external_vars))
}

fn validate_view_inner(ir: &ViewIr, external_vars: Option<&HashMap<String, String>>) -> Vec<Diagnostic> {
    let mut errors = Vec::new();

    // 1. 校验顶部组件引入
    let mut seen_aliases = HashSet::new();
    for imp in &ir.imports {
        if imp.source.trim().is_empty() {
            errors.push(Diagnostic::new("组件引入的来源路径不能为空", imp.source_span));
        }
        if !is_valid_component_alias(&imp.alias) {
            errors.push(Diagnostic::new(
                format!("组件别名 `{}` 必须以大写英文字母开头", imp.alias),
                imp.alias_span,
            ));
        } else if !seen_aliases.insert(imp.alias.clone()) {
            errors.push(Diagnostic::new(
                format!("重复引入的组件别名 `{}`", imp.alias),
                imp.alias_span,
            ));
        }
    }

    // 2. 校验视图节点树
    validate_node(&ir.root, &mut errors);

    // 3. 校验同文件内联样式块（并把诊断位置精确映射回原 `.aur` 字节偏移）
    let mut acc_vars = external_vars.cloned().unwrap_or_default();
    let strict_tokens = external_vars.is_some() || ir.styles.is_empty();
    for inline in &ir.inline_styles {
        let delta = inline.content_span.start;
        match parse_aurs_with_vars(&inline.source, &acc_vars) {
            Err(err) => errors.push(err.shift(delta)),
            Ok(sheet) => {
                for v in &sheet.vars {
                    acc_vars.insert(v.name.clone(), v.value.clone());
                }
                for rule in &sheet.rules {
                    let mut rule_errs = Vec::new();
                    validate_rule_inner(rule, strict_tokens, &mut rule_errs);
                    errors.extend(rule_errs.into_iter().map(|e| e.shift(delta)));
                }
            }
        }
    }

    errors
}

/// 校验一份 `.aurs` 样式表 IR，返回发现的全部错误（空表示通过）。
pub fn validate_sheet(ir: &SheetIr) -> Vec<Diagnostic> {
    let mut errors = Vec::new();
    for rule in &ir.rules {
        validate_rule_inner(rule, true, &mut errors);
    }
    errors
}

fn validate_node(node: &NodeIr, errors: &mut Vec<Diagnostic>) {
    match node {
        NodeIr::Element(el) => validate_element(el, errors),
        NodeIr::If { cond, then_branch, else_branch, .. } => {
            validate_expr(cond, errors);
            for child in then_branch {
                validate_node(child, errors);
            }
            for child in else_branch {
                validate_node(child, errors);
            }
        }
        NodeIr::For { iter, key, body, .. } => {
            validate_expr(iter, errors);
            if let Some(k) = key {
                validate_expr(k, errors);
            }
            for child in body {
                validate_node(child, errors);
            }
        }
    }
}

fn validate_element(el: &ElementIr, errors: &mut Vec<Diagnostic>) {
    // 大写开头或带路径限定（如 `MyCard`、`kit::badge`）的标签为开放自定义组件，小写裸标签严格对照内置表
    let is_custom_component = schema::is_custom_component(&el.tag);
    let spec = schema::element_spec(&el.tag);
    if !is_custom_component && spec.is_none() {
        let mut diag = Diagnostic::new(format!("未知的内置元素或控件 `{}`", el.tag), el.span);
        if let Some(hint) = schema::suggest(&el.tag, schema::ELEMENTS.iter().map(|e| e.tag)) {
            diag = diag.with_hint(format!("你是不是想写 `{hint}`？"));
        }
        errors.push(diag);
    }

    if let Some(spec) = spec
        && !spec.allows_children
        && !el.children.is_empty()
    {
        errors.push(
            Diagnostic::new(format!("`{}` 不能包含子节点", el.tag), el.span)
                .with_hint("如需并排放置多个元素，请使用 `row`、`column` 或 `grid`"),
        );
    }

    for arg in &el.args {
        validate_expr(arg, errors);
    }
    for (_, cond, _) in &el.dynamic_classes {
        validate_expr(cond, errors);
    }

    for attr in &el.attrs {
        validate_expr(&attr.value, errors);
        if is_custom_component {
            continue;
        }
        // 写成字符串的长度在编译时就查，运行时不会因为写错而丢掉这个属性
        if let ExprIr::Literal(LiteralIr::Str(text), span) = &attr.value
            && let Some(problem) = if takes_several_values(&attr.name) {
                several_values_problem(&attr.name, text)
            } else if schema::prop_spec(&attr.name).is_some_and(|p| p.kind == schema::PropKind::Length) {
                length_text_problem(text)
            } else {
                None
            }
        {
            errors.push(Diagnostic::new(format!("`{}` 的值不对：{problem}", attr.name), *span));
        }
        let allowed_extra = spec.is_some_and(|s| s.extra_attrs.contains(&attr.name.as_str()));
        if !allowed_extra
            && schema::prop_spec(&attr.name).is_none()
            && !schema::is_shorthand_prop(&attr.name)
            && !schema::is_element_special_attr(&attr.name)
        {
            let mut diag = Diagnostic::new(
                format!("元素 `{}` 上不支持属性 `{}`", el.tag, attr.name),
                attr.span,
            );
            let candidates = schema::CORE_PROPS
                .iter()
                .map(|p| p.name)
                .chain(schema::SHORTHAND_PROPS.iter().copied())
                .chain(schema::ELEMENT_SPECIAL_ATTRS.iter().copied())
                .chain(spec.into_iter().flat_map(|s| s.extra_attrs.iter().copied()));
            if let Some(hint) = schema::suggest(&attr.name, candidates) {
                diag = diag.with_hint(format!("你是不是想写 `{hint}`？"));
            }
            errors.push(diag);
        }
    }

    for ev in &el.events {
        validate_expr(&ev.handler, errors);
        if !is_custom_component && !schema::is_event(&ev.name) {
            let mut diag = Diagnostic::new(format!("未知的事件名 `{}`", ev.name), ev.span);
            if let Some(hint) = schema::suggest(&ev.name, schema::EVENTS.iter().copied()) {
                diag = diag.with_hint(format!("你是不是想写 `{hint}`？"));
            }
            errors.push(diag);
        }
    }

    for child in &el.children {
        validate_node(child, errors);
    }
}

/// 写成字符串的长度（`width: "50%"`、`"calc(100% - 24px)"`）不对时说哪里不对。
///
/// 不带 `calc` 的和核心的解析一模一样；`calc(..)`、`min`、`max`、`clamp` 只查结构（括号配对、函数名、单位、只有算式里的字符），
/// 算式本身留给运行时（核心再解析一遍，不对时记警告、不设这个属性，不会崩）。`aureole-markup` 的契约测试保证核心认的这里都认
pub fn length_text_problem(text: &str) -> Option<String> {
    const HINT: &str = "长度写数字（8、8px）、百分比（50%）、vw、vh、em、rem、fr，或者 auto、min-content、max-content、calc(..)";
    let t = text.trim();
    let lower = t.to_ascii_lowercase();
    if ["calc(", "min(", "max(", "clamp("].iter().any(|f| lower.starts_with(f)) {
        return calc_structure_problem(t);
    }
    if matches!(t, "auto" | "min-content" | "max-content") {
        return None;
    }
    let number = ["%", "fr", "px", "vw", "vh", "rem", "em"].iter().find_map(|unit| t.strip_suffix(unit)).unwrap_or(t);
    match number.trim().parse::<f32>() {
        Ok(_) => None,
        Err(_) => Some(format!("“{t}”不是长度。{HINT}")),
    }
}

/// 能写几个值、由生成代码拆开再设的属性（`padding: 4px 10px`、`border: 1px $line`），不按一个值查
fn takes_several_values(prop: &str) -> bool {
    prop == "padding" || schema::is_shorthand_prop(prop)
}

/// 能写几个值的（简写和 `padding`）：按空白拆开（`calc(..)` 里的空白不算），每一段按它的种类查
fn several_values_problem(prop: &str, v: &str) -> Option<String> {
    let parts = split_top_level(v);
    let each = |check: &dyn Fn(&str) -> Option<String>| parts.iter().filter(|p| !p.starts_with('$')).find_map(|p| check(p));
    let number = |p: &str| p.strip_suffix("px").unwrap_or(p).parse::<f32>().is_err().then(|| format!("“{p}”不是数"));
    match prop {
        "padding" | "margin" | "margin_x" | "margin_y" | "inset" | "inset_x" | "inset_y" | "size" => each(&length_text_problem),
        "translation" | "transform_origin" | "stroke_range" => each(&number),
        "full_width" | "full_height" | "full_size" => (!matches!(v, "true" | "false")).then(|| format!("“{v}”要写 true 或 false")),
        "border" => {
            let parts: Vec<&str> = parts.into_iter().filter(|p| !p.eq_ignore_ascii_case("solid")).collect();
            match parts.as_slice() {
                [] => None,
                [one] if one.eq_ignore_ascii_case("none") || *one == "0" => None,
                [width, color] => number(width).or_else(|| (!color.starts_with('$')).then(|| color_text_problem(color)).flatten()),
                _ => Some(format!("“{v}”要写成“宽度 颜色”，比如 1px $line")),
            }
        }
        _ => None,
    }
}

/// 按空白拆开，括号里的空白不算（`calc(100% - 8px) 12px` 是两段）
fn split_top_level(v: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let (mut depth, mut start) = (0i32, None);
    for (i, c) in v.char_indices() {
        match c {
            '(' => depth += 1,
            ')' => depth -= 1,
            c if c.is_whitespace() && depth == 0 => {
                if let Some(s) = start.take() {
                    parts.push(&v[s..i]);
                }
                continue;
            }
            _ => {}
        }
        start.get_or_insert(i);
    }
    if let Some(s) = start {
        parts.push(&v[s..]);
    }
    parts
}

/// 样式表里一条声明的值不对时说哪里不对：长度、数、颜色在编译时就查（和核心的解析一样，或者比它松）；
/// 带 `$` 主题令牌的、渐变、角度、枚举这些留给运行时（不对时记警告、不设这个属性）
pub fn style_value_problem(prop: &str, value: &str) -> Option<String> {
    let v = value.trim();
    if takes_several_values(prop) {
        return several_values_problem(prop, v);
    }
    if v.contains('$') {
        return None;
    }
    let kind = schema::prop_spec(prop)?.kind;
    match kind {
        schema::PropKind::Length => length_text_problem(v),
        schema::PropKind::Float => {
            let named_weight = prop == "font_weight" && matches!(v, "thin" | "light" | "normal" | "regular" | "medium" | "semibold" | "bold" | "black");
            let number = v.strip_suffix("px").unwrap_or(v).trim();
            (!named_weight && number.parse::<f32>().is_err()).then(|| format!("“{v}”不是数"))
        }
        schema::PropKind::Int => v.parse::<i32>().is_err().then(|| format!("“{v}”不是整数")),
        schema::PropKind::Usize => v.parse::<usize>().is_err().then(|| format!("“{v}”不是非负整数")),
        schema::PropKind::Color => color_text_problem(v),
        schema::PropKind::Fill => fill_text_problem(v),
        _ => None,
    }
}

/// 填充：颜色（和核心一样按开头认），或者 `linear(..)`、`radial(..)`、`conic(..)` 渐变（括号里的留给运行时）
fn fill_text_problem(v: &str) -> Option<String> {
    let lower = v.to_ascii_lowercase();
    if v.starts_with('#') || lower == "transparent" || lower.starts_with("rgb") {
        return color_text_problem(v);
    }
    let gradient = ["linear(", "radial(", "conic("].iter().any(|f| lower.starts_with(f)) && lower.ends_with(')');
    (!gradient).then(|| format!("“{v}”不是颜色也不是渐变：颜色写 #rrggbb、rgb(..)、transparent 或 $accent 这类，渐变写 linear(..)、radial(..)、conic(..)"))
}

/// 颜色：`transparent`、`#rgb`、`#rgba`、`#rrggbb`、`#rrggbbaa`、`rgb(..)`、`rgba(..)`（括号里的分量留给运行时）
fn color_text_problem(v: &str) -> Option<String> {
    let lower = v.to_ascii_lowercase();
    let ok = if lower == "transparent" {
        true
    } else if let Some(hex) = v.strip_prefix('#') {
        matches!(hex.len(), 3 | 4 | 6 | 8) && hex.bytes().all(|b| b.is_ascii_hexdigit())
    } else {
        (lower.starts_with("rgb(") || lower.starts_with("rgba(")) && lower.ends_with(')')
    };
    (!ok).then(|| format!("“{v}”不是颜色：写 #rgb、#rrggbb、#rrggbbaa、rgb(r, g, b)、rgba(r, g, b, a)、transparent，或者主题颜色 $accent 这类"))
}

/// `calc(..)` 这类的结构：括号配对、只有算式的字符、字母只能是函数名（后面跟括号）或者紧跟在数字后面的单位
fn calc_structure_problem(t: &str) -> Option<String> {
    let bytes = t.as_bytes();
    let mut depth = 0i32;
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        match b {
            b'(' => depth += 1,
            b')' => {
                depth -= 1;
                if depth < 0 {
                    return Some(format!("“{t}”里的右括号多了"));
                }
            }
            b'0'..=b'9' | b'.' | b'+' | b'-' | b'*' | b'/' | b'%' | b',' | b' ' | b'\t' => {}
            b'a'..=b'z' | b'A'..=b'Z' => {
                let start = i;
                while i < bytes.len() && bytes[i].is_ascii_alphabetic() {
                    i += 1;
                }
                let word = t[start..i].to_ascii_lowercase();
                let after_number = start > 0 && (bytes[start - 1].is_ascii_digit() || bytes[start - 1] == b'.');
                let ok = if after_number {
                    matches!(word.as_str(), "px" | "vw" | "vh" | "em" | "rem")
                } else {
                    matches!(word.as_str(), "calc" | "min" | "max" | "clamp") && bytes.get(i) == Some(&b'(')
                };
                if !ok {
                    return Some(format!("“{t}”里的“{word}”不认识：函数只有 calc、min、max、clamp，单位只有 px、%、vw、vh、em、rem"));
                }
                continue;
            }
            _ => return Some(format!("“{t}”里有算式用不到的字符“{}”", t[i..].chars().next().unwrap_or(' '))),
        }
        i += 1;
    }
    (depth != 0).then(|| format!("“{t}”的括号没有配对"))
}

fn validate_expr(expr: &ExprIr, errors: &mut Vec<Diagnostic>) {
    match expr {
        ExprIr::Ident(_, _) | ExprIr::Literal(_, _) => {}
        ExprIr::Token(name, span) => {
            if schema::theme_token_kind(name).is_none() {
                let mut diag = Diagnostic::new(format!("未知的主题令牌 `${name}`"), *span);
                let all = schema::PALETTE_TOKENS.iter().chain(schema::METRIC_TOKENS.iter()).copied();
                if let Some(hint) = schema::suggest(name, all) {
                    diag = diag.with_hint(format!("你是不是想写 `${hint}`？"));
                }
                errors.push(diag);
            }
        }
        ExprIr::Field { base, .. } => validate_expr(base, errors),
        ExprIr::Interp { parts, .. } => {
            for p in parts {
                if let InterpPart::Expr(e) = p {
                    validate_expr(e, errors);
                }
            }
        }
        ExprIr::Unary { expr, .. } => validate_expr(expr, errors),
        ExprIr::Binary { left, right, .. } => {
            validate_expr(left, errors);
            validate_expr(right, errors);
        }
        ExprIr::Ternary { cond, then_expr, else_expr, .. } => {
            validate_expr(cond, errors);
            validate_expr(then_expr, errors);
            validate_expr(else_expr, errors);
        }
        ExprIr::Call { callee, args, .. } => {
            validate_expr(callee, errors);
            for a in args {
                validate_expr(a, errors);
            }
        }
        ExprIr::Tuple(items, _) | ExprIr::List(items, _) => {
            for item in items {
                validate_expr(item, errors);
            }
        }
    }
}

fn validate_rule_inner(rule: &RuleIr, check_tokens: bool, errors: &mut Vec<Diagnostic>) {
    for sel in &rule.selectors {
        validate_selector(sel, rule.span, errors);
    }
    for decl in &rule.decls {
        if !schema::is_style_prop(&decl.prop) {
            if schema::prop_spec(&decl.prop).is_some() {
                errors.push(
                    Diagnostic::new(
                        format!("属性 `{}` 不能写在 `.aurs` 样式表中", decl.prop),
                        decl.span,
                    )
                    .with_hint("该属性属于节点标识、无障碍或控件行为，请直接写在 `.aur` 元素上"),
                );
            } else {
                let mut diag = Diagnostic::new(format!("样式表未知属性 `{}`", decl.prop), decl.span);
                let candidates = schema::CORE_PROPS
                    .iter()
                    .filter(|p| p.styleable)
                    .map(|p| p.name)
                    .chain(schema::SHORTHAND_PROPS.iter().copied());
                if let Some(hint) = schema::suggest(&decl.prop, candidates) {
                    diag = diag.with_hint(format!("你是不是想写 `{hint}`？"));
                }
                errors.push(diag);
            }
        }

        // 检查声明值里残留的 `$token`（局部变量已在解析期展开，剩余的必须是已知主题令牌）
        if check_tokens {
            validate_value_tokens(&decl.value, decl.span, errors);
        }
        if schema::is_style_prop(&decl.prop)
            && let Some(problem) = style_value_problem(&decl.prop, &decl.value)
        {
            errors.push(Diagnostic::new(format!("`{}` 的值不对：{problem}", decl.prop), decl.span));
        }
    }
}

fn validate_selector(sel: &SelectorIr, span: crate::span::Span, errors: &mut Vec<Diagnostic>) {
    for compound in std::iter::once(&sel.head).chain(sel.rest.iter().map(|(_, c)| c)) {
        if let Some(tag) = &compound.tag
            && schema::element_spec(tag).is_none()
            && !schema::is_custom_component(tag)
        {
            let mut diag = Diagnostic::new(format!("样式选择器中的未知元素 `{tag}`"), span);
            if let Some(hint) = schema::suggest(tag, schema::ELEMENTS.iter().map(|e| e.tag)) {
                diag = diag.with_hint(format!("你是不是想写 `{hint}`？"));
            }
            errors.push(diag);
        }
    }
}

fn validate_value_tokens(value: &str, span: crate::span::Span, errors: &mut Vec<Diagnostic>) {
    let bytes = value.as_bytes();
    let mut i = 0;
    let mut in_quote: Option<u8> = None;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = in_quote {
            if b == b'\\' && i + 1 < bytes.len() {
                i += 2;
                continue;
            }
            if b == q {
                in_quote = None;
            }
            i += 1;
            continue;
        }
        if b == b'"' || b == b'\'' {
            in_quote = Some(b);
            i += 1;
            continue;
        }
        if b == b'$' {
            let start = i + 1;
            let mut end = start;
            while end < bytes.len() {
                let ch = value[end..].chars().next().unwrap();
                if is_ident_continue(ch) {
                    end += ch.len_utf8();
                } else {
                    break;
                }
            }
            let name = &value[start..end];
            if schema::theme_token_kind(name).is_none() {
                let mut diag = Diagnostic::new(format!("样式表未知变量或主题令牌 `${name}`"), span);
                let all = schema::PALETTE_TOKENS.iter().chain(schema::METRIC_TOKENS.iter()).copied();
                if let Some(hint) = schema::suggest(name, all) {
                    diag = diag.with_hint(format!("你是不是想写 `${hint}`？（或在文件顶部先声明 `${name}: ...;`）"));
                } else {
                    diag = diag.with_hint(format!("请在 `.aurs` 顶部声明 `${name}: ...;`，或使用内置主题令牌如 `$surface`、`$text`、`$accent`"));
                }
                errors.push(diag);
            }
            i = end;
            continue;
        }
        i += 1;
    }
}
