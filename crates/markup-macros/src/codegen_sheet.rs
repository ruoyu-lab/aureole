//! 编译期 `.aurs` 代码生成：将校验过的 [`SheetIr`] 直接展开为静态零解析开销的 Rust [`StyleSheet`] 构造代码。

use markup_syntax::values::{self, CurveSpec, split_value_items};
use markup_syntax::{ChildPositionIr, CombinatorIr, CompoundSelectorIr, DeclIr, MediaCondIr, RuleIr, SelectorIr, SheetIr, schema};

/// 生成构造静态 `::aureole::StyleSheet` 的 Rust 表达式源码。
pub fn gen_static_sheet(ir: &SheetIr) -> Result<String, String> {
    if ir.rules.is_empty() {
        return Ok("::aureole::StyleSheet::new()".to_owned());
    }
    let mut rules_code = Vec::with_capacity(ir.rules.len());
    for rule in &ir.rules {
        gen_rule(rule, &mut rules_code)?;
    }
    Ok(format!(
        "::aureole::StyleSheet::from_rules(::std::vec![{}])",
        rules_code.join(", ")
    ))
}

pub(super) fn gen_style(decls: &[DeclIr]) -> Result<String, String> {
    let mut style_code = "::aureole::Style::new()".to_owned();
    for decl in decls {
        style_code = gen_decl(style_code, decl)?;
    }
    Ok(style_code)
}

fn gen_rule(rule: &RuleIr, out: &mut Vec<String>) -> Result<(), String> {
    let style_code = gen_style(&rule.decls)?;
    let mut media_suffix = if rule.media.is_empty() {
        String::new()
    } else {
        format!(".when(move || {})", gen_media_conds(&rule.media, "None"))
    };
    for query in &rule.containers {
        let conds = gen_media_conds(&query.conditions, "Some(rect)");
        media_suffix.push_str(&format!(".in_container({:?}, move |rect| {conds})", query.name));
    }
    if rule.selectors.len() == 1 {
        let sel = gen_selector(&rule.selectors[0]);
        out.push(format!("::aureole::StyleRule::new({sel}, {style_code}){media_suffix}"));
    } else {
        let mut items = Vec::with_capacity(rule.selectors.len());
        for sel in &rule.selectors {
            items.push(gen_selector(sel));
        }
        for sel_code in items {
            out.push(format!("::aureole::StyleRule::new({sel_code}, {style_code}){media_suffix}"));
        }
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

fn gen_compound(c: &CompoundSelectorIr) -> String {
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
    for cls in &c.excluded_classes { code.push_str(&format!(".without_class({cls:?})")); }
    for st in &c.excluded_states { code.push_str(&format!(".without_state(::aureole::State::{})", st.variant_name())); }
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
    Ok(format!(
        "::aureole::markup::__private::style_parsed({style}, ::aureole::property::{upper}.id(), {normalized:?}, ::std::concat!(::std::file!(), \":\", ::std::line!()))"
    ))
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
    let curve = match spec {
        CurveSpec::CubicBezier(d, [x, y, u, v]) => format!(
            "::aureole::Tween::new({}).easing(::aureole::Easing::CubicBezier({x:?}, {y:?}, {u:?}, {v:?}))", duration_code(d)),
        CurveSpec::Linear(d) => format!("::aureole::Tween::new({}).linear()", duration_code(d)),
        CurveSpec::EaseIn(d) => format!("::aureole::Tween::new({}).ease_in()", duration_code(d)),
        CurveSpec::EaseOut(d) => format!("::aureole::Tween::new({}).ease_out()", duration_code(d)),
        CurveSpec::EaseInOut(d) => format!("::aureole::Tween::new({}).ease_in_out()", duration_code(d)),
        CurveSpec::Smooth => "::aureole::Spring::smooth()".into(),
        CurveSpec::Snappy => "::aureole::Spring::snappy()".into(),
        CurveSpec::Bouncy => "::aureole::Spring::bouncy()".into(),
        CurveSpec::Spring(d, damping) => format!("::aureole::Spring::new({}, {damping:?})", duration_code(d)),
    };
    format!("::aureole::Curve::from({curve})")
}
