//! 编译期 `.aurs` 代码生成：将校验过的 [`SheetIr`] 直接展开为静态零解析开销的 Rust [`StyleSheet`] 构造代码。

use markup_syntax::ir::SelectorGroupIr;
use markup_syntax::values::{self, CurveKind, CurveSpec, split_value_items};
use markup_syntax::{ChildPositionIr, CombinatorIr, CompoundSelectorIr, DeclIr, MediaCondIr, RuleIr, SelectorIr, SheetIr, schema};

/// 生成构造静态 `::aureole::StyleSheet` 的 Rust 表达式源码。
pub fn gen_static_sheet(ir: &SheetIr) -> Result<String, String> {
    if ir.rules.is_empty() {
        return Ok("::aureole::StyleSheet::new()".to_owned());
    }
    let count = ir.rules.iter().map(|r| r.selectors.len()).sum::<usize>();
    let mut code = format!("{{let mut __rules = ::std::vec::Vec::with_capacity({count});");
    let mut emitted_classes = false;
    for rule in &ir.rules {
        gen_rule(rule, &mut code, &mut emitted_classes)?;
    }
    code.push_str("::aureole::StyleSheet::from_rules(__rules)}");
    Ok(code)
}

pub(super) fn gen_style(decls: &[DeclIr]) -> Result<String, String> {
    // 不在每次追加时复制此前所有表达式，也避免让长样式表生成深层嵌套的调用。
    let mut code = String::from("{let __s = ::aureole::Style::new();");
    for decl in decls {
        code.push_str("let __s = ");
        code.push_str(&gen_decl("__s".into(), decl)?);
        code.push(';');
    }
    code.push_str("__s}");
    Ok(code)
}

fn gen_rule(rule: &RuleIr, out: &mut String, emitted_classes: &mut bool) -> Result<(), String> {
    // 同一组逗号分隔的选择器共享声明。状态和容器条件仍独立匹配。
    out.push_str("let __style = ");
    out.push_str(&gen_style(&rule.decls)?);
    out.push(';');
    // 同一表的简单类选择器共用一份构造代码，保留重复项和书写顺序。
    if rule.media.is_empty() && rule.containers.is_empty() && rule.selectors.len() > 1
        && rule.selectors.iter().all(|s| s.rest.is_empty() && s.head.single_class().is_some())
    {
        if !*emitted_classes {
            out.push_str("fn __classes(out: &mut ::std::vec::Vec<::aureole::StyleRule>, names: &[&str], style: &::aureole::Style) {
                for &name in names {
                    let sel = ::aureole::Selector::simple(::aureole::CompoundSelector::class(name));
                    out.push(::aureole::StyleRule::new(sel, style.clone()));
                }
            }");
            *emitted_classes = true;
        }
        out.push_str("__classes(&mut __rules,&[");
        for sel in &rule.selectors {
            out.push_str(&format!("{:?},", sel.head.classes[0]));
        }
        out.push_str("],&__style);");
        return Ok(());
    }
    let mut media_suffix = if rule.media.is_empty() {
        String::new()
    } else {
        format!(".when(move || {})", gen_media_conds(&rule.media, "None"))
    };
    for query in &rule.containers {
        let conds = gen_media_conds(&query.conditions, "Some(rect)");
        media_suffix.push_str(&format!(".in_container({:?}, move |rect| {conds})", query.name));
    }
    for (i, sel) in rule.selectors.iter().enumerate() {
        let selector = gen_selector(sel);
        let value = if i + 1 == rule.selectors.len() { "__style" } else { "__style.clone()" };
        let mut code = format!("::aureole::StyleRule::new({selector}, {value})");
        for (index, segment) in std::iter::once(&sel.head).chain(sel.rest.iter().map(|(_, s)| s)).enumerate() {
            for group in &segment.groups {
                code.push_str(&format!(".filter_at({index}, {})", gen_group(group)));
            }
        }
        code.push_str(&media_suffix);
        out.push_str("__rules.push(");
        out.push_str(&code);
        out.push_str(");");
    }
    Ok(())
}

fn gen_media_conds(conds: &[MediaCondIr], rect: &str) -> String {
    use MediaCondIr::*;
    let parts: Vec<_> = conds.iter().map(|cond| {
        let variant = match *cond {
            MinWidth(n) => format!("MinWidth({n:?}f32)"),
            MaxWidth(n) => format!("MaxWidth({n:?}f32)"),
            MinHeight(n) => format!("MinHeight({n:?}f32)"),
            MaxHeight(n) => format!("MaxHeight({n:?}f32)"),
            Compact => "Compact".to_owned(),
            Regular => "Regular".to_owned(),
            Wide => "Wide".to_owned(),
            Dark => "Dark".to_owned(),
            Light => "Light".to_owned(),
            ReducedMotion => "ReducedMotion".to_owned(),
            Short => "Short".to_owned(),
            MediumHeight => "MediumHeight".to_owned(),
            Tall => "Tall".to_owned(),
            Portrait => "Portrait".to_owned(),
            Square => "Square".to_owned(),
            Landscape => "Landscape".to_owned(),
            MinScale(n) => format!("MinScale({n:?}f32)"),
            MaxScale(n) => format!("MaxScale({n:?}f32)"),
            MinAspectRatio(n) => format!("MinAspectRatio({n:?}f32)"),
            MaxAspectRatio(n) => format!("MaxAspectRatio({n:?}f32)"),
        };
        format!("::aureole::markup::__private::MediaCondIr::{variant}")
    }).collect();
    format!("::aureole::markup::__private::matches_media(&[{}], {rect})", parts.join(", "))
}

fn gen_selector(sel: &SelectorIr) -> String {
    let mut code = format!("::aureole::Selector::simple({})", gen_compound(&sel.head));
    for (comb, next) in &sel.rest {
        let c = match comb {
            CombinatorIr::Descendant => "::aureole::Combinator::Descendant",
            CombinatorIr::Child => "::aureole::Combinator::Child",
            CombinatorIr::NextSibling => "::aureole::Combinator::NextSibling",
            CombinatorIr::FollowingSibling => "::aureole::Combinator::FollowingSibling",
        };
        code.push_str(&format!(".then({c}, {})", gen_compound(next)));
    }
    code
}

fn gen_group(group: &SelectorGroupIr) -> String {
    let branches = group.branches().iter().map(|branch| {
        let base = format!("::aureole::SelectorGroup::Compound({})", gen_compound(branch));
        if branch.groups.is_empty() { return base; }
        let nested = branch.groups.iter().map(gen_group).collect::<Vec<_>>().join(", ");
        format!("::aureole::SelectorGroup::All(::std::vec![{base}, {nested}])")
    }).collect::<Vec<_>>().join(", ");
    let variant = match group {
        SelectorGroupIr::Is(_) => "Is",
        SelectorGroupIr::Where(_) => "Where",
        SelectorGroupIr::Not(_) => "Not",
    };
    format!("::aureole::SelectorGroup::{variant}(::std::vec![{branches}])")
}

fn gen_compound(c: &CompoundSelectorIr) -> String {
    if let Some(name) = c.single_class() {
        return format!("::aureole::CompoundSelector::class({name:?})");
    }
    let mut code = match &c.tag {
        Some(tag) => format!("::aureole::CompoundSelector::tag({tag:?})"),
        None => "::aureole::CompoundSelector::any()".to_owned(),
    };
    if let Some(part) = &c.part {
        code.push_str(&format!(".with_part({part:?})"));
    }
    for cls in &c.classes {
        code.push_str(&format!(".with_class({cls:?})"));
    }
    for &position in &c.positions {
        let variant = match position {
            ChildPositionIr::First => "First".to_owned(),
            ChildPositionIr::Last => "Last".to_owned(),
            ChildPositionIr::Only => "Only".to_owned(),
            ChildPositionIr::Nth { step, offset } => format!("Nth {{ step: {step}, offset: {offset} }}"),
            ChildPositionIr::NthLast { step, offset } => format!("NthLast {{ step: {step}, offset: {offset} }}"),
        };
        code.push_str(&format!(".with_position(::aureole::ChildPosition::{variant})"));
    }
    for st in &c.states {
        code.push_str(&format!(".with_state(::aureole::State::{})", st.variant_name()));
    }
    code
}

fn gen_decl(mut style: String, decl: &DeclIr) -> Result<String, String> {
    let prop = decl.prop.as_str();
    let val = decl.value.trim();
    if let Some(anim) = &decl.animation {
        let mut code = String::from("::aureole::Animation::default()");
        let curve = curve_code(anim.curve);
        let duration = duration_code(anim.duration);
        for track in anim.tracks.iter() {
            let upper = track.property.to_ascii_uppercase();
            let keys = track.keys.iter().map(|(at, raw)| format!("({at:?}f32, {raw:?})")).collect::<Vec<_>>().join(", ");
            code = format!("::aureole::markup::__private::animation_track({code}, ::aureole::property::{upper}.id(), [{keys}], {duration}, {curve}).expect(\"已校验的关键帧\")");
        }
        let repeat = anim.iterations.map_or_else(|| ".forever()".to_owned(), |n| format!(".times({n})"));
        return Ok(format!("{style}.animation({code}{repeat}.delay({}).alternate({}))", duration_code(anim.delay), anim.alternate));
    }
    if prop == "transition" {
        return gen_transitions(style, val);
    }
    let fields = values::expand_text(prop, val)?;
    if fields.is_empty() {
        return gen_scalar(style, prop, val);
    }
    for (name, part) in fields {
        style = gen_scalar(style, name, part)?;
    }
    Ok(style)
}

fn gen_scalar(style: String, prop: &str, val: &str) -> Result<String, String> {
    let Some(spec) = schema::prop_spec(prop) else {
        return Err(format!("未知样式属性 `{prop}`"));
    };
    let upper = prop.to_ascii_uppercase();

    // 动态主题令牌 `$token`
    if let Some(tok) = val.strip_prefix('$')
        && tok.chars().all(markup_syntax::lexer::is_ident_continue)
    {
        return gen_token_prop(style, &upper, spec.kind, tok);
    }

    // 标量 `f32` 支持 `px` 后缀与常见字重名
    let normalized = values::scalar(prop, val);
    if let Some(literal) = literal_prop(spec.kind, normalized) {
        return Ok(format!("{style}.set(::aureole::property::{upper}, {literal})"));
    }
    Ok(format!(
        "::aureole::markup::__private::style_parsed({style}, ::aureole::property::{upper}.id(), {normalized:?}, ::std::concat!(::std::file!(), \":\", ::std::line!()))"
    ))
}

/// 对已校验的常用字面值直接生成类型化属性。复合值和动态变量只走共享解析器。
pub(super) fn literal_prop(kind: schema::PropKind, raw: &str) -> Option<String> {
    use schema::PropKind;
    let number = |s: &str| s.parse::<f32>().ok().filter(|n| n.is_finite());
    match kind {
        PropKind::Float => Some(format!("{:?}f32", number(raw)?)),
        PropKind::Length => Some(format!("::aureole::Length::Px({:?}f32)", number(raw.strip_suffix("px").unwrap_or(raw))?)),
        PropKind::Bool if matches!(raw, "true" | "false") => Some(raw.into()),
        PropKind::Fill | PropKind::Color => {
            let hex = raw.strip_prefix('#')?;
            if hex.len() != 6 || !hex.bytes().all(|c| c.is_ascii_hexdigit()) { return None; }
            Some(format!("::aureole::Color::hex(0x{hex})"))
        }
        _ => None,
    }
}

fn gen_token_prop(style: String, upper: &str, kind: schema::PropKind, tok: &str) -> Result<String, String> {
    if schema::PALETTE_TOKENS.contains(&tok) {
        if !matches!(kind, schema::PropKind::Color | schema::PropKind::Fill) {
            return Err(format!("颜色令牌 `${tok}` 不能用于非颜色属性 `{upper}`"));
        }
        return Ok(format!(
            "{style}.set(::aureole::property::{upper}, ::aureole::theme::tone(|__p| __p.{tok}))"
        ));
    }
    if schema::METRIC_TOKENS.contains(&tok) {
        return match kind {
            schema::PropKind::Float => Ok(format!(
                "{style}.set(::aureole::property::{upper}, move || ::aureole::theme::theme().current_metrics().{tok})"
            )),
            schema::PropKind::Length => Ok(format!(
                "{style}.set(::aureole::property::{upper}, move || ::aureole::Length::Px(::aureole::theme::theme().current_metrics().{tok}))"
            )),
            _ => Err(format!("尺寸令牌 `${tok}` 不能用于属性 `{upper}`")),
        };
    }
    Err(format!("未知主题令牌 `${tok}`"))
}

fn gen_transitions(mut style: String, val: &str) -> Result<String, String> {
    for seg in values::motion_segments(val) {
        let parts = split_value_items(seg);
        let Some(&prop_name) = parts.first() else { continue };
        if schema::prop_spec(prop_name).is_none() {
            return Err(format!("`transition` 里的 `{prop_name}` 不是属性"));
        }
        let upper = prop_name.to_ascii_uppercase();
        let curve = gen_curve(&parts[1..])?;
        style = format!("::aureole::markup::__private::style_transition({style}, ::aureole::property::{upper}.id(), {curve}, ::std::concat!(::std::file!(), \":\", ::std::line!()))");
    }
    Ok(style)
}

fn gen_curve(parts: &[&str]) -> Result<String, String> {
    values::curve(parts).map(curve_code)
}

fn duration_code(d: std::time::Duration) -> String {
    format!("::std::time::Duration::new({}, {})", d.as_secs(), d.subsec_nanos())
}

fn curve_code(spec: CurveSpec) -> String {
    let mut curve = match spec.kind {
        CurveKind::CubicBezier(d, [x, y, u, v]) => format!(
            "::aureole::Tween::new({}).easing(::aureole::Easing::CubicBezier({x:?}, {y:?}, {u:?}, {v:?}))", duration_code(d)),
        CurveKind::Linear(d) => format!("::aureole::Tween::new({}).linear()", duration_code(d)),
        CurveKind::EaseIn(d) => format!("::aureole::Tween::new({}).ease_in()", duration_code(d)),
        CurveKind::EaseOut(d) => format!("::aureole::Tween::new({}).ease_out()", duration_code(d)),
        CurveKind::EaseInOut(d) => format!("::aureole::Tween::new({}).ease_in_out()", duration_code(d)),
        CurveKind::Smooth => "::aureole::Spring::smooth()".into(),
        CurveKind::Snappy => "::aureole::Spring::snappy()".into(),
        CurveKind::Bouncy => "::aureole::Spring::bouncy()".into(),
        CurveKind::Spring(d, damping) => format!("::aureole::Spring::new({}, {damping:?})", duration_code(d)),
    };
    if !spec.delay.is_zero() {
        curve = format!("{curve}.delay({})", duration_code(spec.delay));
    }
    format!("::aureole::Curve::from({curve})")
}
