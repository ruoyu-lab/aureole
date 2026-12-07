//! 编译期 `.aurs` 代码生成：将校验过的 [`SheetIr`] 直接展开为静态零解析开销的 Rust [`StyleSheet`] 构造代码。

use markup_syntax::{CombinatorIr, CompoundSelectorIr, DeclIr, MediaCondIr, RuleIr, SelectorIr, SheetIr, schema};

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

fn gen_rule(rule: &RuleIr, out: &mut Vec<String>) -> Result<(), String> {
    let mut style_code = "::aureole::Style::new()".to_owned();
    for decl in &rule.decls {
        style_code = gen_decl(style_code, decl)?;
    }
    let media_suffix = if rule.media.is_empty() {
        String::new()
    } else {
        format!(".when(move || {})", gen_media_conds(&rule.media))
    };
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

fn gen_media_conds(conds: &[MediaCondIr]) -> String {
    let parts: Vec<String> = conds
        .iter()
        .map(|c| match *c {
            MediaCondIr::MinWidth(w) => format!("(::aureole::window_size()[0] >= {w:?}f32)"),
            MediaCondIr::MaxWidth(w) => format!("(::aureole::window_size()[0] <= {w:?}f32)"),
            MediaCondIr::MinHeight(h) => format!("(::aureole::window_size()[1] >= {h:?}f32)"),
            MediaCondIr::MaxHeight(h) => format!("(::aureole::window_size()[1] <= {h:?}f32)"),
            MediaCondIr::Compact => "(::aureole::window_size_class() == ::aureole::SizeClass::Compact)".to_owned(),
            MediaCondIr::Regular => "(::aureole::window_size_class() == ::aureole::SizeClass::Regular)".to_owned(),
            MediaCondIr::Wide => "(::aureole::window_size_class() == ::aureole::SizeClass::Wide)".to_owned(),
            MediaCondIr::Dark => "::aureole::appearance().is_dark()".to_owned(),
            MediaCondIr::Light => "!::aureole::appearance().is_dark()".to_owned(),
            MediaCondIr::ReducedMotion => "::aureole::is_motion_reduced()".to_owned(),
        })
        .collect();
    parts.join(" && ")
}

fn gen_selector(sel: &SelectorIr) -> String {
    let mut code = format!("::aureole::Selector::simple({})", gen_compound(&sel.head));
    for (comb, next) in &sel.rest {
        let c = match comb {
            CombinatorIr::Descendant => "::aureole::Combinator::Descendant",
            CombinatorIr::Child => "::aureole::Combinator::Child",
            CombinatorIr::NextSibling => "::aureole::Combinator::NextSibling",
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
    for st in &c.states {
        code.push_str(&format!(".with_state(::aureole::State::{})", st.variant_name()));
    }
    code
}

fn gen_decl(mut style: String, decl: &DeclIr) -> Result<String, String> {
    let prop = decl.prop.as_str();
    let val = decl.value.trim();

    match prop {
        "size" => {
            let parts = split_items(val);
            match parts.as_slice() {
                [a] => {
                    style = gen_length_prop(style, "WIDTH", a)?;
                    return gen_length_prop(style, "HEIGHT", a);
                }
                [w, h] => {
                    style = gen_length_prop(style, "WIDTH", w)?;
                    return gen_length_prop(style, "HEIGHT", h);
                }
                _ => return Err(format!("`size` 需要 1 或 2 个长度值，实际 `{val}`")),
            }
        }
        "full_width" => return gen_full_axis(style, "WIDTH", val),
        "full_height" => return gen_full_axis(style, "HEIGHT", val),
        "full_size" => {
            style = gen_full_axis(style, "WIDTH", val)?;
            return gen_full_axis(style, "HEIGHT", val);
        }
        "border" => return gen_border(style, val),
        "padding" => {
            let parts = split_items(val);
            match parts.as_slice() {
                [all] => return gen_length_prop(style, "PADDING", all),
                [vy, vx] => {
                    style = gen_length_prop(style, "PADDING_Y", vy)?;
                    return gen_length_prop(style, "PADDING_X", vx);
                }
                [t, r, b, l] => {
                    style = gen_length_prop(style, "PADDING_TOP", t)?;
                    style = gen_length_prop(style, "PADDING_RIGHT", r)?;
                    style = gen_length_prop(style, "PADDING_BOTTOM", b)?;
                    return gen_length_prop(style, "PADDING_LEFT", l);
                }
                _ => return Err(format!("`padding` 需要 1、2 或 4 个长度值，实际 `{val}`")),
            }
        }
        "margin" => {
            let parts = split_items(val);
            match parts.as_slice() {
                [all] => {
                    for edge in ["MARGIN_TOP", "MARGIN_RIGHT", "MARGIN_BOTTOM", "MARGIN_LEFT"] {
                        style = gen_length_prop(style, edge, all)?;
                    }
                    return Ok(style);
                }
                [vy, vx] => {
                    style = gen_length_prop(style, "MARGIN_TOP", vy)?;
                    style = gen_length_prop(style, "MARGIN_BOTTOM", vy)?;
                    style = gen_length_prop(style, "MARGIN_LEFT", vx)?;
                    return gen_length_prop(style, "MARGIN_RIGHT", vx);
                }
                [t, r, b, l] => {
                    style = gen_length_prop(style, "MARGIN_TOP", t)?;
                    style = gen_length_prop(style, "MARGIN_RIGHT", r)?;
                    style = gen_length_prop(style, "MARGIN_BOTTOM", b)?;
                    return gen_length_prop(style, "MARGIN_LEFT", l);
                }
                _ => return Err(format!("`margin` 需要 1、2 或 4 个长度值，实际 `{val}`")),
            }
        }
        "margin_x" => {
            style = gen_length_prop(style, "MARGIN_LEFT", val)?;
            return gen_length_prop(style, "MARGIN_RIGHT", val);
        }
        "margin_y" => {
            style = gen_length_prop(style, "MARGIN_TOP", val)?;
            return gen_length_prop(style, "MARGIN_BOTTOM", val);
        }
        "inset" => {
            let parts = split_items(val);
            match parts.as_slice() {
                [all] => {
                    for edge in ["INSET_TOP", "INSET_RIGHT", "INSET_BOTTOM", "INSET_LEFT"] {
                        style = gen_length_prop(style, edge, all)?;
                    }
                    return Ok(style);
                }
                [vy, vx] => {
                    style = gen_length_prop(style, "INSET_TOP", vy)?;
                    style = gen_length_prop(style, "INSET_BOTTOM", vy)?;
                    style = gen_length_prop(style, "INSET_LEFT", vx)?;
                    return gen_length_prop(style, "INSET_RIGHT", vx);
                }
                [t, r, b, l] => {
                    style = gen_length_prop(style, "INSET_TOP", t)?;
                    style = gen_length_prop(style, "INSET_RIGHT", r)?;
                    style = gen_length_prop(style, "INSET_BOTTOM", b)?;
                    return gen_length_prop(style, "INSET_LEFT", l);
                }
                _ => return Err(format!("`inset` 需要 1、2 或 4 个长度值，实际 `{val}`")),
            }
        }
        "inset_x" => {
            style = gen_length_prop(style, "INSET_LEFT", val)?;
            return gen_length_prop(style, "INSET_RIGHT", val);
        }
        "inset_y" => {
            style = gen_length_prop(style, "INSET_TOP", val)?;
            return gen_length_prop(style, "INSET_BOTTOM", val);
        }
        "translation" => return gen_pair_f32(style, val, "TRANSLATION_X", "TRANSLATION_Y"),
        "transform_origin" => return gen_pair_f32(style, val, "TRANSFORM_ORIGIN_X", "TRANSFORM_ORIGIN_Y"),
        "stroke_range" => return gen_pair_f32(style, val, "STROKE_START", "STROKE_END"),
        "transition" => return gen_transitions(style, val),
        _ => {}
    }

    let Some(spec) = schema::prop_spec(prop) else {
        return Err(format!("未知样式属性 `{prop}`"));
    };
    let upper = prop.to_ascii_uppercase();

    // 动态主题令牌 `$token`
    if let Some(tok) = val.strip_prefix('$')
        && !tok.contains(char::is_whitespace)
    {
        return gen_token_prop(style, &upper, spec.kind, tok);
    }

    // 标量 `f32` 支持 `px` 后缀与常见字重名
    let normalized = normalize_scalar(prop, spec.kind, val);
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

fn gen_length_prop(style: String, upper: &str, val: &str) -> Result<String, String> {
    let v = val.trim();
    if let Some(tok) = v.strip_prefix('$') {
        return gen_token_prop(style, upper, schema::PropKind::Length, tok);
    }
    Ok(format!(
        "::aureole::markup::__private::style_parsed({style}, ::aureole::property::{upper}.id(), {v:?}, ::std::concat!(::std::file!(), \":\", ::std::line!()))"
    ))
}

fn gen_full_axis(style: String, upper: &str, val: &str) -> Result<String, String> {
    let target = match val.trim() {
        "true" => "100%",
        "false" => "auto",
        _ => return Err(format!("期望 `true` 或 `false`，实际 `{val}`")),
    };
    Ok(format!(
        "::aureole::markup::__private::style_parsed({style}, ::aureole::property::{upper}.id(), {target:?}, ::std::concat!(::std::file!(), \":\", ::std::line!()))"
    ))
}

fn gen_border(style: String, val: &str) -> Result<String, String> {
    if val.eq_ignore_ascii_case("none") || val == "0" {
        return Ok(format!("{style}.border(0.0f32, ::aureole::Color::TRANSPARENT)"));
    }
    let parts: Vec<&str> = split_items(val)
        .into_iter()
        .filter(|p| !p.eq_ignore_ascii_case("solid"))
        .collect();
    if parts.len() != 2 {
        return Err(format!("`border` 期望 `宽度 颜色`（例如 `1px $border`），实际 `{val}`"));
    }
    let w_str = parts[0].strip_suffix("px").unwrap_or(parts[0]);
    let w: f32 = w_str.parse().map_err(|_| format!("`border` 宽度无效 `{}`", parts[0]))?;
    let s = format!("{style}.border_width({w:?}f32)");
    if let Some(tok) = parts[1].strip_prefix('$') {
        gen_token_prop(s, "BORDER_COLOR", schema::PropKind::Fill, tok)
    } else {
        Ok(format!(
            "::aureole::markup::__private::style_parsed({s}, ::aureole::property::BORDER_COLOR.id(), {:?}, ::std::concat!(::std::file!(), \":\", ::std::line!()))",
            parts[1]
        ))
    }
}

fn gen_pair_f32(style: String, val: &str, a: &str, b: &str) -> Result<String, String> {
    let parts = split_items(val);
    let [x, y] = parts.as_slice() else {
        return Err(format!("期望 2 个数值，实际 `{val}`"));
    };
    let xs = x.strip_suffix("px").unwrap_or(x);
    let ys = y.strip_suffix("px").unwrap_or(y);
    Ok(format!(
        "::aureole::markup::__private::style_parsed(::aureole::markup::__private::style_parsed({style}, ::aureole::property::{a}.id(), {xs:?}, ::std::concat!(::std::file!(), \":\", ::std::line!())), ::aureole::property::{b}.id(), {ys:?}, ::std::concat!(::std::file!(), \":\", ::std::line!()))"
    ))
}

fn gen_transitions(mut style: String, val: &str) -> Result<String, String> {
    for seg in val.split(',') {
        let seg = seg.trim();
        if seg.is_empty() {
            continue;
        }
        let parts: Vec<&str> = seg.split_whitespace().collect();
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
    if parts.is_empty() {
        return Ok("::aureole::Curve::from(::aureole::Tween::new(::std::time::Duration::from_millis(160)).ease_out())".to_owned());
    }
    if parts.len() == 1 {
        match parts[0] {
            "spring" | "smooth" | "gentle" => return Ok("::aureole::Curve::from(::aureole::Spring::smooth())".to_owned()),
            "snappy" => return Ok("::aureole::Curve::from(::aureole::Spring::snappy())".to_owned()),
            "bouncy" => return Ok("::aureole::Curve::from(::aureole::Spring::bouncy())".to_owned()),
            _ => {}
        }
    }
    let secs = parse_duration_secs(parts[0])?;
    let kind = parts.get(1).copied().unwrap_or("ease_out");
    let dur = format!("::std::time::Duration::from_secs_f64({secs:?})");
    Ok(match kind {
        "linear" => format!("::aureole::Curve::from(::aureole::Tween::new({dur}).linear())"),
        "ease_in" | "ease-in" => format!("::aureole::Curve::from(::aureole::Tween::new({dur}).ease_in())"),
        "ease_out" | "ease-out" => format!("::aureole::Curve::from(::aureole::Tween::new({dur}).ease_out())"),
        "ease_in_out" | "ease-in-out" | "ease" => format!("::aureole::Curve::from(::aureole::Tween::new({dur}).ease_in_out())"),
        "spring" => format!("::aureole::Curve::from(::aureole::Spring::new({dur}, 0.85))"),
        "snappy" => format!("::aureole::Curve::from(::aureole::Spring::new({dur}, 1.0))"),
        "bouncy" => format!("::aureole::Curve::from(::aureole::Spring::new({dur}, 0.65))"),
        other => return Err(format!("未知的过渡曲线 `{other}`")),
    })
}

fn parse_duration_secs(s: &str) -> Result<f64, String> {
    let s = s.trim();
    if let Some(ms) = s.strip_suffix("ms") {
        let v: f64 = ms.parse().map_err(|_| format!("无效的毫秒时长 `{s}`"))?;
        Ok((v / 1000.0).max(0.0))
    } else if let Some(sec) = s.strip_suffix('s') {
        let v: f64 = sec.parse().map_err(|_| format!("无效的秒时长 `{s}`"))?;
        Ok(v.max(0.0))
    } else {
        let v: f64 = s.parse().map_err(|_| format!("无效的时长 `{s}`"))?;
        Ok((v / 1000.0).max(0.0))
    }
}

fn normalize_scalar(prop: &str, kind: schema::PropKind, val: &str) -> String {
    if prop == "font_weight" {
        return match val {
            "thin" => "100".to_owned(),
            "light" => "300".to_owned(),
            "normal" | "regular" => "400".to_owned(),
            "medium" => "500".to_owned(),
            "semibold" => "600".to_owned(),
            "bold" => "700".to_owned(),
            "black" => "900".to_owned(),
            _ => val.to_owned(),
        };
    }
    if kind == schema::PropKind::Float
        && let Some(s) = val.strip_suffix("px")
    {
        return s.trim().to_owned();
    }
    val.to_owned()
}

fn split_items(val: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let bytes = val.as_bytes();
    let mut start = None;
    let mut depth = 0usize;
    for (i, &b) in bytes.iter().enumerate() {
        match b {
            b'(' => {
                if start.is_none() {
                    start = Some(i);
                }
                depth += 1;
            }
            b')' => depth = depth.saturating_sub(1),
            b' ' | b'\t' | b'\n' | b'\r' | b',' if depth == 0 => {
                if let Some(s) = start.take() {
                    out.push(&val[s..i]);
                }
            }
            _ => {
                if start.is_none() {
                    start = Some(i);
                }
            }
        }
    }
    if let Some(s) = start {
        out.push(&val[s..]);
    }
    out
}
