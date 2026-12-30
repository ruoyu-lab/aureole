//! 静态结构与语义校验：对照单一事实来源表 [`crate::schema`] 检验 [`ViewIr`] 与 [`SheetIr`]，
//! 在编译期与调试期热重载阶段拦截拼写错误、非法属性、未知令牌与不支持的子节点结构。

use std::collections::HashSet;

use crate::ir::{ClassIr, DeclIr, ElementIr, ExprIr, InterpPart, LiteralIr, NodeIr, RuleIr, SelectorIr, SheetIr, ViewIr};
use crate::parser_aur::is_valid_component_alias;
use crate::parser_aurs::parse_aurs_in;
use crate::schema::{self, PropKind, TokenKindSpec};
use crate::span::Diagnostic;

/// 校验一份 `.aur` 视图 IR，返回发现的全部错误（空表示通过）。
pub fn validate_view(ir: &ViewIr) -> Vec<Diagnostic> {
    let mut errors = validate_view_structure(ir);
    let mut vars = crate::StyleScope::default();
    for inline in &ir.inline_styles {
        let offset = inline.content_span.start;
        match parse_aurs_in(&inline.source, &vars) {
            Err(err) => errors.push(err.shift(offset)),
            Ok(sheet) => {
                let strict = ir.styles.is_empty() && sheet.imports.is_empty();
                vars = sheet.scope;
                for rule in &sheet.rules {
                    let mut issues = Vec::new();
                    validate_rule_inner(rule, strict, &mut issues);
                    errors.extend(issues.into_iter().map(|e| e.shift(offset)));
                }
            }
        }
    }
    errors
}

/// 校验组件引入、元素和属性。拥有文件解析器的调用方在解析完各内联块的导入后再校验样式。
pub fn validate_view_structure(ir: &ViewIr) -> Vec<Diagnostic> {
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
    crate::slots::validate(ir, &mut errors);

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
    let mut axes = HashSet::new();
    for class in &el.classes {
        if let ClassIr::Variant(axis, expr) = class {
            if !axes.insert(axis) {
                errors.push(Diagnostic::new(format!("重复指定变体 {axis}"), expr.span()));
            }
            if matches!(expr, ExprIr::Literal(LiteralIr::Str(v), _) if !v.chars().all(crate::lexer::is_class_char))
                || matches!(expr, ExprIr::Literal(v, _) if !matches!(v, LiteralIr::Str(_)))
            {
                errors.push(Diagnostic::new("变体需要单个类名片段", expr.span()));
            }
        }
    }
    for expr in el.classes.iter().filter_map(ClassIr::expression) {
        validate_expr(expr, errors);
    }
    validate_declarations(&el.style, true, errors);
    if el.tag == "span" {
        let check = |name: &str, value: &str| name == "letter_spacing" && value.contains("var(");
        let attr = el.attrs.iter().any(|a| matches!(&a.value, ExprIr::Literal(LiteralIr::Str(v), _) if check(&a.name, v)));
        if attr || el.style.iter().any(|d| check(&d.prop, &d.value)) {
            errors.push(Diagnostic::new("富文本片段的 letter_spacing 仅支持静态字距，请在富文本父元素上绑定动态字距", el.span));
        }
    }

    for attr in &el.attrs {
        validate_expr(&attr.value, errors);
        if is_custom_component {
            continue;
        }
        if let ExprIr::Ident(word, _) | ExprIr::Literal(LiteralIr::Str(word), _) = &attr.value
            && (attr.name == "placement" || matches!(attr.value, ExprIr::Ident(..)))
            && let Some(problem) = keyword_problem(&attr.name, word)
        {
            errors.push(Diagnostic::new(problem, attr.value.span()));
        }
        let allowed_extra = spec.is_some_and(|s| s.extra_attrs.contains(&attr.name.as_str()));
        if !allowed_extra {
            let problem = match &attr.value {
                ExprIr::Literal(LiteralIr::Str(text), span) if attr.name == "exit" || schema::prop_spec(&attr.name).is_some() || takes_several_values(&attr.name) => {
                    if !schema::prop_spec(&attr.name).is_some_and(|p| p.kind == PropKind::String) {
                        validate_value_tokens(text, *span, errors);
                    }
                    style_value_problem(&attr.name, text)
                }
                _ => match crate::values::expand_attr(attr) {
                    Err(problem) => Some(problem),
                    Ok(fields) if fields.is_empty() => attribute_problem(&attr.name, &attr.value),
                    Ok(fields) => fields.iter().find_map(|field| attribute_problem(&field.name, &field.value)),
                },
            };
            if let Some(problem) = problem {
                errors.push(Diagnostic::new(format!("`{}` 的值不对：{problem}", attr.name), attr.value.span()));
            }
        }
        if !allowed_extra
            && (!schema::allows_core_property(&el.tag, &attr.name) || schema::prop_spec(&attr.name).is_none())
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
                .chain(spec.into_iter().flat_map(|s| s.extra_attrs.iter().copied()))
                .filter(|name| schema::allows_core_property(&el.tag, name));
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
        if el.tag == "rich_text" && let NodeIr::Element(span) = child && span.tag == "span" {
            if !span.classes.is_empty() {
                errors.push(Diagnostic::new("富文本片段没有独立的元素节点，请直接写文字属性或行内 style", span.span));
            }
            for decl in &span.style {
                let allowed = match decl.prop.as_str() {
                    "color" => !decl.value.contains("linear(") && !decl.value.contains("radial(") && !decl.value.contains("conic("),
                    "font_size" | "font_weight" | "font_family" | "italic" | "underline" | "strikethrough" => true,
                    "letter_spacing" => !decl.value.contains('$'),
                    _ => false,
                };
                if !allowed {
                    errors.push(Diagnostic::new(format!("富文本片段不支持这项样式 `{}`，请使用文字属性或内联元素", decl.prop), decl.span));
                }
            }
        }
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
        Ok(v) if v.is_finite() => None,
        _ => Some(format!("“{t}”不是长度。{HINT}")),
    }
}

fn attribute_problem(prop: &str, expr: &ExprIr) -> Option<String> {
    match expr {
        ExprIr::Token(token, _) => token_problem(prop, token, true),
        ExprIr::Literal(LiteralIr::Dimension(_, unit), _) => {
            let valid = match schema::prop_spec(prop)?.kind {
                PropKind::Float => unit == "px",
                PropKind::Angle => matches!(unit.as_str(), "deg" | "rad" | "turn"),
                PropKind::Length => matches!(unit.as_str(), "px" | "%" | "em" | "rem" | "vw" | "vh" | "fr"),
                _ => true,
            };
            (!valid).then(|| format!("`{prop}` 不支持单位 `{unit}`"))
        }
        _ => None,
    }
}

fn token_problem(prop: &str, name: &str, single: bool) -> Option<String> {
    let kind = schema::prop_spec(prop)?.kind;
    let valid = match schema::theme_token_kind(name)? {
        TokenKindSpec::Color => matches!(kind, PropKind::Fill | PropKind::Color)
            || (!single && matches!(prop, "shadow" | "focus_ring" | "stroke" | "filter")),
        TokenKindSpec::Metric => matches!(kind, PropKind::Float | PropKind::Length)
            || (!single && matches!(prop, "shadow" | "focus_ring" | "stroke" | "filter" | "background" | "border_color" | "color")),
    };
    (!valid).then(|| format!("主题令牌 `${name}` 不能用于 `{prop}`"))
}

fn keyword_problem(name: &str, word: &str) -> Option<String> {
    if name == "placement" && !schema::OVERLAY_PLACEMENTS.contains(&word) {
        return Some(format!("浮层位置 `{word}` 无效，请使用 {}", schema::OVERLAY_PLACEMENTS.join("、")));
    }
    if matches!(name, "justify" | "align_content") {
        let canonical = if word.contains('-') { word.replace('-', "_") } else { format!("space_{word}") };
        if schema::layout_variant(name, &canonical).is_some() {
            return Some(format!("`{name}` 的值 `{word}` 无效，请用 `{canonical}`"));
        }
    }
    None
}

/// 能写几个值、由生成代码拆开再设的属性（`padding: 4px 10px`、`radius: 12 12 0 0`、`border: 1px $line`），不按一个值查
fn takes_several_values(prop: &str) -> bool {
    matches!(prop, "padding" | "gap" | "radius") || schema::is_shorthand_prop(prop)
}

/// 检查静态样式值、主题令牌类型与过渡目标。复杂结构再由核心解析器核对。
pub fn style_value_problem(prop: &str, value: &str) -> Option<String> {
    let v = value.trim();
    if let Some(error) = keyword_problem(prop, v) {
        return Some(error);
    }
    if prop == "grid_area" { return crate::grid::area(v); }
    if prop == "animation" && v != "none" {
        return Some("命名动画请写在定义 @keyframes 的样式表规则里".into());
    }
    if prop == "exit" {
        let mut parts = crate::values::motion_segments(v).peekable();
        if parts.peek().is_none() { return Some("退场需要属性名和目标值".into()); }
        return parts.find_map(|part| crate::values::exit_segment(part).err());
    }
    if prop == "transition" {
        if crate::values::motion_segments(v).next().is_none() {
            return Some("过渡需要属性名".into());
        }
        for seg in crate::values::motion_segments(v) {
            let parts = crate::values::split_value_items(seg);
            if let Some((name, args)) = parts.split_first() {
                if schema::prop_spec(name).is_none() {
                    return Some(format!("`transition` 里的 `{name}` 不是属性"));
                }
                if !schema::is_animatable(name) {
                    return Some(format!("属性 `{name}` 不支持过渡动画"));
                }
                if let Err(error) = crate::values::curve(args) {
                    return Some(error);
                }
            }
        }
        return None;
    }
    if takes_several_values(prop) {
        match crate::values::expand_text(prop, v) {
            Err(error) => return Some(error),
            Ok(fields) if !fields.is_empty() => {
                return fields.into_iter().find_map(|(name, part)| style_value_problem(name, part));
            }
            _ => {}
        }
    }
    let kind = schema::prop_spec(prop)?.kind;
    if kind == PropKind::String {
        return None;
    }
    if v.contains("var(") {
        let refs = match crate::values::variables(v) {
            Ok(refs) => refs,
            Err(problem) => return Some(problem),
        };
        if !refs.is_empty() {
            let mut sample = String::new();
            let mut offset = 0;
            for var in refs {
                sample.push_str(&v[offset..var.range.start]);
                sample.push_str(var.fallback);
                offset = var.range.end;
            }
            sample.push_str(&v[offset..]);
            return style_value_problem(prop, &sample);
        }
    }
    if v.contains('$') {
        let mut start = 0;
        let mut sample = String::new();
        for (range, name) in crate::values::tokens(v) {
            if let Some(problem) = token_problem(prop, name, range.len() == v.len()) {
                return Some(problem);
            }
            sample.push_str(&v[start..range.start]);
            sample.push_str(match schema::theme_token_kind(name)? {
                TokenKindSpec::Metric => "1",
                TokenKindSpec::Color => "#123456",
            });
            start = range.end;
        }
        if start != 0 {
            sample.push_str(&v[start..]);
            return style_value_problem(prop, &sample);
        }
    }
    match kind {
        PropKind::Length => length_text_problem(v),
        PropKind::Float => {
            let number = crate::values::scalar(prop, v);
            (!number.parse::<f32>().is_ok_and(f32::is_finite)).then(|| format!("“{v}”不是数"))
        }
        PropKind::Int => v.parse::<i32>().is_err().then(|| format!("“{v}”不是整数")),
        PropKind::Usize => v.parse::<usize>().is_err().then(|| format!("“{v}”不是非负整数")),
        PropKind::Color => color_text_problem(v),
        PropKind::Fill => fill_text_problem(v),
        PropKind::Bool => (!matches!(v, "true" | "false")).then(|| format!("“{v}”要写 true 或 false")),
        PropKind::Angle => angle_problem(v),
        PropKind::Structured if prop == "grid_areas" => crate::grid::areas(v).err(),
        PropKind::Structured if matches!(prop, "grid_row" | "grid_column") => crate::grid::place(v),
        PropKind::Structured if matches!(prop, "columns" | "rows" | "auto_columns" | "auto_rows") => crate::grid::tracks(v, false).err(),
        PropKind::Structured if matches!(prop, "grid_flow" | "reading_direction" | "direction" | "focus_arrows" | "drag_preview_axis" | "align" | "align_self"
            | "justify_items" | "justify_self" | "justify" | "align_content") =>
        {
            schema::layout_variant(prop, v).is_none().then(|| format!("`{prop}` 不支持 `{v}`"))
        }
        PropKind::Structured if prop == "shadow" && v != "none" => {
            crate::values::motion_segments(v).find_map(|layer| {
                let parts = crate::values::split_value_items(layer);
                let parts = parts.strip_prefix(&["inset"]).unwrap_or(&parts);
                let Some((color, lengths)) = parts.split_last() else { return Some("投影需要颜色".into()) };
                if !(2..=4).contains(&lengths.len()) || lengths.iter().any(|p| !is_number(p)) {
                    return Some(format!("投影 `{layer}` 需要 x、y、可选的模糊与扩展半径，最后写颜色"));
                }
                color_text_problem(color)
            })
        }
        _ => None,
    }
}

fn is_number(s: &str) -> bool {
    s.strip_suffix("px").unwrap_or(s).trim().parse::<f32>().is_ok_and(f32::is_finite)
}

pub(crate) fn angle_problem(v: &str) -> Option<String> {
    let valid = ["deg", "rad", "turn", "turns"].iter().any(|unit| {
        v.strip_suffix(unit).is_some_and(|n| n.trim().parse::<f32>().is_ok_and(f32::is_finite))
    });
    (!valid).then(|| format!("“{v}”需要带单位的角度（deg、rad、turn）"))
}

/// 渐变的顶层逗号分隔参数，颜色函数中的逗号不分段。
fn fill_text_problem(v: &str) -> Option<String> {
    if v.starts_with('#') || v.eq_ignore_ascii_case("transparent") || v.get(..3).is_some_and(|s| s.eq_ignore_ascii_case("rgb")) {
        return color_text_problem(v);
    }
    let Some(inner) = ["linear(", "radial(", "conic("].iter().find_map(|prefix| v.strip_prefix(prefix)).and_then(|s| s.strip_suffix(')')) else {
        return Some(format!("“{v}”不是颜色也不是渐变，请写颜色或 linear(..)、radial(..)、conic(..)"));
    };
    let mut stops = 0;
    for part in crate::values::motion_segments(inner) {
        let items = crate::values::split_value_items(part);
        match items.as_slice() {
            ["at", x, y] if is_number(x) && is_number(y) => {}
            ["in", "oklab" | "srgb" | "linear"] => {}
            ["radius", r] if is_number(r) => {}
            [angle] if angle_problem(angle).is_none() => {}
            [color, rest @ ..] => {
                if let Some(problem) = color_text_problem(color) {
                    return Some(problem);
                }
                if rest.len() > 1 || rest.first().is_some_and(|n| !is_number(n.strip_suffix('%').unwrap_or(n))) {
                    return Some(format!("渐变色标位置无效 `{part}`"));
                }
                stops += 1;
            }
            [] => return Some("渐变参数为空".into()),
        }
    }
    (stops == 0).then(|| "渐变至少要一个色标".into())
}

pub(crate) fn color_text_problem(v: &str) -> Option<String> {
    let lower = v.to_ascii_lowercase();
    let ok = if lower == "transparent" {
        true
    } else if let Some(hex) = v.strip_prefix('#') {
        matches!(hex.len(), 3 | 4 | 6 | 8) && hex.bytes().all(|b| b.is_ascii_hexdigit())
    } else if let Some(inner) = lower.strip_prefix("rgb(").or_else(|| lower.strip_prefix("rgba(")).and_then(|s| s.strip_suffix(')')) {
        let channels: Vec<_> = inner.split(|c: char| c == ',' || c == '/' || c.is_whitespace()).filter(|c| !c.is_empty()).collect();
        (3..=4).contains(&channels.len()) && channels.iter().enumerate().all(|(i, c)| {
            let (value, limit) = c.strip_suffix('%').map_or((*c, if i == 3 { 1. } else { 255. }), |n| (n, 100.));
            value.parse::<f32>().is_ok_and(|v| (0.0..=limit).contains(&v))
        })
    } else {
        false
    };
    (!ok).then(|| format!("“{v}”不是颜色，请写 #rgb、#rgba、#rrggbb、#rrggbbaa、rgb(..)、rgba(..)、transparent 或主题颜色"))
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
    validate_declarations(&rule.decls, check_tokens, errors);
}

fn validate_declarations(decls: &[DeclIr], check_tokens: bool, errors: &mut Vec<Diagnostic>) {
    for decl in decls {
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
        if decl.animation.is_none() && schema::is_style_prop(&decl.prop)
            && let Some(problem) = style_value_problem(&decl.prop, &decl.value)
        {
            errors.push(Diagnostic::new(format!("`{}` 的值不对：{problem}", decl.prop), decl.span));
        }
    }
}

fn validate_selector(sel: &SelectorIr, span: crate::span::Span, errors: &mut Vec<Diagnostic>) {
    for compound in std::iter::once(&sel.head).chain(sel.rest.iter().map(|(_, c)| c)) {
        compound.visit(&mut |compound| {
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
        });
    }
}

fn validate_value_tokens(value: &str, span: crate::span::Span, errors: &mut Vec<Diagnostic>) {
    for (_, name) in crate::values::tokens(value) {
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
    }
}
