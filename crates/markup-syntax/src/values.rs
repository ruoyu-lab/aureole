//! 样式表、视图属性和过程宏共用的值语法。这里不依赖 UI 运行时。
use crate::schema::{PropKind, prop_spec};
use std::time::Duration;

fn split_outside_parens(input: &str, whitespace: bool) -> impl Iterator<Item = &str> {
    let mut depth = 0usize;
    input
        .split(move |c: char| {
            match c {
                '(' => depth += 1,
                ')' => depth = depth.saturating_sub(1),
                _ => {}
            }
            depth == 0 && (c == ',' || whitespace && c.is_whitespace())
        })
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

/// 按顶层空白或逗号拆分，保留 calc、颜色和弹簧函数中的参数。
pub fn split_value_items(input: &str) -> Vec<&str> {
    split_outside_parens(input, true).collect()
}

/// 依次返回带美元符号的范围及不带美元符号的名字。跳过引号内的文字和转义字符。
pub fn tokens(input: &str) -> impl Iterator<Item = (std::ops::Range<usize>, &str)> {
    let mut chars = input.char_indices().peekable();
    let mut quote = None;
    std::iter::from_fn(move || {
        while let Some((i, ch)) = chars.next() {
            if let Some(q) = quote {
                if ch == '\\' {
                    chars.next();
                } else if ch == q {
                    quote = None;
                }
            } else if matches!(ch, '"' | '\'') {
                quote = Some(ch);
            } else if ch == '$' {
                while chars.next_if(|&(_, c)| crate::lexer::is_ident_continue(c)).is_some() {}
                let end = chars.peek().map_or(input.len(), |p| p.0);
                return Some((i..end, &input[i + 1..end]));
            }
        }
        None
    })
}

/// 只有顶层逗号能结束一条过渡或退场声明。
pub fn motion_segments(input: &str) -> impl Iterator<Item = &str> {
    split_outside_parens(input, false)
}

/// 字重关键字或带像素单位的浮点值使用和属性注册表相同的数值。
pub fn scalar<'a>(prop: &str, value: &'a str) -> &'a str {
    if prop == "font_family" {
        for quote in ['"', '\''] {
            if let Some(inner) = value.strip_prefix(quote).and_then(|s| s.strip_suffix(quote)) {
                return inner;
            }
        }
    }
    if prop == "font_weight" {
        return match value {
            "thin" => "100",
            "light" => "300",
            "normal" => "400",
            "medium" => "500",
            "semibold" => "600",
            "bold" => "700",
            "black" => "900",
            _ => value,
        };
    }
    if prop_spec(prop).is_some_and(|s| s.kind == PropKind::Float) {
        value.strip_suffix("px").unwrap_or(value).trim()
    } else {
        value
    }
}

/// 视图和样式表都按同一顺序展开，保留表达式（包括信号）和来源范围。
/// 空列表表示交给普通单值属性处理，例如单值 padding 保留共享求值。
fn expand<T: Clone>(name: &str, parts: &[T]) -> Result<Vec<(&'static str, T)>, String> {
    let pair = |a, b| match parts {
        [x, y] => Ok(vec![(a, x.clone()), (b, y.clone())]),
        _ => Err(format!("`{name}` 需要 2 个值，实际 {} 个", parts.len())),
    };
    let both = |a, b| match parts {
        [x] => Ok(vec![(a, x.clone()), (b, x.clone())]),
        _ => Err(format!("`{name}` 需要 1 个值，实际 {} 个", parts.len())),
    };
    match name {
        "padding" | "gap" | "radius" if parts.len() == 1 => Ok(Vec::new()),
        "padding" | "margin" | "inset" | "radius" | "radii" => {
            let edges = match name {
                "padding" => ["padding_top", "padding_right", "padding_bottom", "padding_left"],
                "margin" => ["margin_top", "margin_right", "margin_bottom", "margin_left"],
                "inset" => ["inset_top", "inset_right", "inset_bottom", "inset_left"],
                _ => ["radius_top_left", "radius_top_right", "radius_bottom_right", "radius_bottom_left"],
            };
            let values = match parts {
                [a] => [a, a, a, a],
                [y, x] => [y, x, y, x],
                [t, x, b] => [t, x, b, x],
                [t, r, b, l] => [t, r, b, l],
                _ => return Err(format!("`{name}` 需要 1～4 个值，实际 {} 个", parts.len())),
            };
            Ok(edges.into_iter().zip(values.into_iter().cloned()).collect())
        }
        "margin_x" => both("margin_left", "margin_right"),
        "margin_y" => both("margin_top", "margin_bottom"),
        "inset_x" => both("inset_left", "inset_right"),
        "inset_y" => both("inset_top", "inset_bottom"),
        "gap" if parts.len() == 2 => pair("gap_y", "gap_x"),
        "size" if parts.len() == 1 => both("width", "height"),
        "size" if parts.len() == 2 => pair("width", "height"),
        "gap" | "size" => Err(format!("`{name}` 需要 1 或 2 个值，实际 {} 个", parts.len())),
        "grid_area" => both("grid_column", "grid_row"),
        "position" => pair("inset_left", "inset_top"),
        "border" => pair("border_width", "border_color"),
        "translation" => pair("translation_x", "translation_y"),
        "transform_origin" => pair("transform_origin_x", "transform_origin_y"),
        "image_position" => pair("image_position_x", "image_position_y"),
        "stroke_range" => pair("stroke_start", "stroke_end"),
        _ => Ok(Vec::new()),
    }
}

/// 将样式简写或视图里的字符串简写拆为普通属性。空列表表示单值属性。
pub fn expand_text<'a>(name: &str, text: &'a str) -> Result<Vec<(&'static str, &'a str)>, String> {
    if !matches!(name, "padding" | "gap" | "radius") && !crate::schema::is_shorthand_prop(name) {
        return Ok(Vec::new());
    }
    if matches!(name, "full_width" | "full_height" | "full_size") {
        let value = match text.trim() {
            "true" => "100%",
            "false" => "auto",
            _ => return Err(format!("`{name}` 需要 true 或 false")),
        };
        return Ok(match name {
            "full_width" => vec![("width", value)],
            "full_height" => vec![("height", value)],
            _ => vec![("width", value), ("height", value)],
        });
    }
    let mut parts = split_value_items(text);
    if name == "border" {
        if text.eq_ignore_ascii_case("none") || text == "0" {
            return Ok(vec![("border_width", "0"), ("border_color", "transparent")]);
        }
        parts.retain(|p| !p.eq_ignore_ascii_case("solid"));
    }
    expand(name, &parts)
}

/// 将视图简写的元组或字符串展开为相同的字段，编译和热重载使用同一结果。
pub fn expand_attr(attr: &crate::AttrIr) -> Result<Vec<crate::AttrIr>, String> {
    use crate::{AttrIr, ExprIr, LiteralIr};
    let name = attr.name.as_str();
    if !matches!(name, "padding" | "gap" | "radius") && !crate::schema::is_shorthand_prop(name) {
        return Ok(Vec::new());
    }
    if name == "grid_area" {
        return Ok(Vec::new());
    }
    let make = |name: &str, value| AttrIr { name: name.to_owned(), value, span: attr.span };
    if let ExprIr::Literal(LiteralIr::Str(text), span) = &attr.value {
        return expand_text(name, text.trim())?.into_iter().map(|(field, raw)| {
            let expr = if let Some(token) = raw.strip_prefix('$') {
                ExprIr::Token(token.to_owned(), *span)
            } else if !raw.contains("var(") && prop_spec(field).is_some_and(|p| p.kind == PropKind::Float) {
                let n = scalar(field, raw).parse().map_err(|_| format!("`{field}` 需要数值"))?;
                ExprIr::Literal(LiteralIr::Float(n), *span)
            } else {
                ExprIr::Literal(LiteralIr::Str(raw.to_owned()), *span)
            };
            Ok(make(field, expr))
        }).collect();
    }
    let parts = match &attr.value {
        ExprIr::Tuple(items, _) => items.as_slice(),
        single => std::slice::from_ref(single),
    };
    Ok(expand(name, parts)?.into_iter().map(|(field, expr)| make(field, expr)).collect())
}

/// 宏生成器和运行时共用的已校验曲线种类。
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum CurveKind {
    /// 匀速补间。
    Linear(Duration),
    /// 缓入补间。
    EaseIn(Duration),
    /// 缓出补间。
    EaseOut(Duration),
    /// 缓入缓出补间。
    EaseInOut(Duration),
    /// 三次贝塞尔，两个控制点的横坐标在 [0, 1] 内。
    CubicBezier(Duration, [f32; 4]),
    /// 平滑弹簧。
    Smooth,
    /// 快速弹簧。
    Snappy,
    /// 回弹弹簧。
    Bouncy,
    /// 自定义弹簧的响应时长和阻尼比。
    Spring(Duration, f32),
}

/// 宏生成器和运行时共用的已校验曲线参数（含可选延迟）。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CurveSpec {
    /// 曲线种类
    pub kind: CurveKind,
    /// 开始前的延迟时长
    pub delay: Duration,
}

impl CurveSpec {
    /// 不带延迟的曲线参数
    pub const fn new(kind: CurveKind) -> Self {
        Self { kind, delay: Duration::ZERO }
    }

    /// 格式化成样式表里的曲线写法（支持往返解析）
    pub fn format(self) -> String {
        let dur = |d: Duration| format!("{}ms", (d.as_secs_f64() * 1000.0));
        let base = match self.kind {
            CurveKind::Linear(d) => format!("{} linear", dur(d)),
            CurveKind::EaseIn(d) => format!("{} ease_in", dur(d)),
            CurveKind::EaseOut(d) => format!("{} ease_out", dur(d)),
            CurveKind::EaseInOut(d) => format!("{} ease_in_out", dur(d)),
            CurveKind::CubicBezier(d, [a, b, c, e]) => format!("{} cubic_bezier({a}, {b}, {c}, {e})", dur(d)),
            CurveKind::Smooth => "smooth".into(),
            CurveKind::Snappy => "snappy".into(),
            CurveKind::Bouncy => "bouncy".into(),
            CurveKind::Spring(d, ratio) => format!("spring({}, {ratio})", dur(d)),
        };
        if self.delay.is_zero() { base } else { format!("{base} delay {}", dur(self.delay)) }
    }
}

fn duration(raw: &str) -> Result<Duration, String> {
    let raw = raw.trim();
    let (number, scale) = if let Some(ms) = raw.strip_suffix("ms") {
        (ms, 1000.)
    } else if let Some(sec) = raw.strip_suffix('s') {
        (sec, 1.)
    } else {
        return Err(format!("过渡时长 `{raw}` 需要 ms 或 s 单位"));
    };
    let invalid = || format!("过渡时长 `{raw}` 必须是非负有限值");
    let v = number.parse::<f64>().map_err(|_| invalid())?;
    Duration::try_from_secs_f64(v / scale).map_err(|_| invalid())
}

/// 默认补间为 160ms ease_out。弹簧只使用预设名或显式的响应时长和阻尼比；末尾可附带 `delay 80ms` 或 `delay(80ms)`。
pub fn curve(parts: &[&str]) -> Result<CurveSpec, String> {
    use CurveKind::*;
    let mut delay = None;
    let mut rest = Vec::with_capacity(parts.len());
    let mut i = 0;
    while i < parts.len() {
        let token = parts[i];
        if token == "delay" {
            if delay.is_some() || i + 1 >= parts.len() {
                return Err("delay 需要一个带单位的时长且不能重复".into());
            }
            delay = Some(duration(parts[i + 1])?);
            i += 2;
        } else if let Some(inner) = token.strip_prefix("delay(").and_then(|s| s.strip_suffix(')')) {
            if delay.is_some() {
                return Err("delay 不能重复".into());
            }
            delay = Some(duration(inner)?);
            i += 1;
        } else {
            rest.push(token);
            i += 1;
        }
    }
    let kind = match rest.as_slice() {
        [] => EaseOut(Duration::from_millis(160)),
        ["smooth"] => Smooth,
        ["snappy"] => Snappy,
        ["bouncy"] => Bouncy,
        [item] if item.starts_with("spring(") => {
            let (time, ratio) = item
                .strip_prefix("spring(")
                .and_then(|s| s.strip_suffix(')'))
                .and_then(|s| s.split_once(','))
                .ok_or("弹簧写法为 spring(时长, 阻尼比)")?;
            let ratio = ratio
                .trim()
                .parse::<f32>()
                .ok()
                .filter(|n| n.is_finite() && *n >= 0.)
                .ok_or("阻尼比必须是非负有限值")?;
            Spring(duration(time)?, ratio)
        }
        [time, spec] if spec.starts_with("cubic_bezier(") => {
            let invalid = "cubic_bezier(x1, y1, x2, y2) 需要四个有限数，横坐标在 0 到 1 之间";
            let mut values = spec.strip_prefix("cubic_bezier(").and_then(|s| s.strip_suffix(')')).ok_or(invalid)?.split(',');
            let mut points = [0.; 4];
            for p in &mut points {
                *p = values.next().and_then(|v| v.trim().parse::<f32>().ok()).filter(|v| v.is_finite()).ok_or(invalid)?;
            }
            if values.next().is_some() || !(0.0..=1.0).contains(&points[0]) || !(0.0..=1.0).contains(&points[2]) {
                return Err(invalid.into());
            }
            CubicBezier(duration(time)?, points)
        }
        [time] | [time, "ease_out"] => EaseOut(duration(time)?),
        [time, "linear"] => Linear(duration(time)?),
        [time, "ease_in"] => EaseIn(duration(time)?),
        [time, "ease_in_out"] => EaseInOut(duration(time)?),
        _ => return Err(format!(
            "无效的过渡曲线 `{}`，请使用带单位的补间、弹簧预设或 spring(时长, 阻尼比)",
            parts.join(" ")
        )),
    };
    Ok(CurveSpec { kind, delay: delay.unwrap_or(Duration::ZERO) })
}

/// 一条关键帧轨道。位置已归一化，首尾分别是 0、1。
#[derive(Clone, Debug, PartialEq)]
pub struct FrameTrack {
    /// 属性名
    pub property: String,
    /// 按相对时间排列的值
    pub keys: Vec<(f32, String)>,
}

/// 将动画调用与同一份样式表内的轨道链接后的结果。
#[derive(Clone, Debug, PartialEq)]
pub struct AnimationIr {
    /// 全部属性共享播放头
    pub tracks: std::sync::Arc<[FrameTrack]>,
    /// 一轮的时间
    pub duration: Duration,
    /// 每一段的曲线
    pub curve: CurveSpec,
    /// 第一轮之前的延迟
    pub delay: Duration,
    /// None 表示无限次
    pub iterations: Option<u32>,
    /// 偶数轮倒放
    pub alternate: bool,
}

impl AnimationIr {
    pub(crate) fn link(raw: &str, defs: &std::collections::HashMap<String, std::sync::Arc<[FrameTrack]>>) -> Result<Self, String> {
        let parts = split_value_items(raw);
        let [name, time, options @ ..] = parts.as_slice() else { return Err("animation 需要关键帧名和时长".into()) };
        let tracks = defs.get(*name).ok_or_else(|| format!("本样式表没有定义 @keyframes {name}"))?.clone();
        let length = duration(time)?;
        if length.is_zero() { return Err("动画时长必须大于零".into()); }
        let mut delay = None;
        let mut iterations = None;
        let mut alternate = false;
        let mut easing = None;
        let mut idx = 0;
        while idx < options.len() {
            let option = options[idx];
            let call = |prefix| option.strip_prefix(prefix).and_then(|v| v.strip_suffix(')'));
            if option == "delay" && delay.is_none() && idx + 1 < options.len() {
                delay = Some(duration(options[idx + 1])?);
                idx += 2;
                continue;
            }
            if let Some(raw) = call("delay(") && delay.is_none() {
                delay = Some(duration(raw)?);
            } else if let Some(raw) = call("times(") && iterations.is_none() {
                let n = raw.trim().parse::<u32>().ok().filter(|&n| n > 0).ok_or("times 需要正整数")?;
                iterations = Some(Some(n));
            } else if option == "forever" && iterations.is_none() {
                iterations = Some(None);
            } else if option == "alternate" && !alternate {
                alternate = true;
            } else if easing.is_none() {
                easing = Some(match option {
                    "smooth" | "bouncy" | "snappy" => curve(&[option])?,
                    v if v.starts_with("spring(") => curve(&[v])?,
                    _ => curve(&[time, option])?,
                });
            } else {
                return Err(format!("动画选项重复或未知 `{option}`"));
            }
            idx += 1;
        }
        Ok(Self { tracks, duration: length, curve: easing.unwrap_or(CurveSpec::new(CurveKind::EaseOut(length))),
            delay: delay.unwrap_or_default(), iterations: iterations.unwrap_or(Some(1)), alternate })
    }
}

/// 关键帧和退场声明共享同一组可插值的字面量。
pub fn check_frame_value(name: &str, raw: &str) -> Result<(), String> {
    let kind = prop_spec(name).filter(|_| crate::schema::is_animatable(name)).map(|p| p.kind);
    let problem = match kind {
        Some(PropKind::Angle) => crate::validate::angle_problem(raw),
        Some(PropKind::Fill) => crate::validate::color_text_problem(raw),
        Some(PropKind::Length | PropKind::Float) => {
            let v = raw.strip_suffix("px").unwrap_or(raw);
            (!v.parse::<f32>().is_ok_and(f32::is_finite)).then(|| format!("`{name}` 需要有限数值或像素"))
        }
        _ => Some(format!("`{name}` 不支持关键帧或退场值")),
    };
    problem.map_or(Ok(()), Err)
}

/// 解析一项退场声明。未写曲线时沿用属性的过渡。
pub fn exit_segment(seg: &str) -> Result<(&str, &str, Option<CurveSpec>), String> {
    let parts = split_value_items(seg);
    let [name, value, args @ ..] = parts.as_slice() else { return Err("退场需要属性名和目标值".into()) };
    check_frame_value(name, value)?;
    let curve = (!args.is_empty()).then(|| curve(args)).transpose()?;
    Ok((name, value, curve))
}

/// 应用定义的设计变量。备用值只能是颜色、有限的像素数值或同类主题令牌。
pub struct Variable<'a> {
    /// 包含整个 var(...) 的 UTF-8 字节范围。
    pub range: std::ops::Range<usize>,
    /// 不含双连字符的名称。
    pub name: &'a str,
    /// 设计变量不存在时要使用的值。
    pub fallback: &'a str,
}

/// 保留渐变、阴影和简写内部每个变量的位置。字符串字面量不进行替换。
pub fn variables(input: &str) -> Result<Vec<Variable<'_>>, String> {
    let mut out = Vec::new();
    if !input.contains("var(") { return Ok(out); }
    let mut it = input.char_indices();
    let mut quote = None;
    while let Some((start, c)) = it.next() {
        if let Some(q) = quote {
            if c == '\\' { it.next(); } else if c == q { quote = None; }
            continue;
        }
        if matches!(c, '\'' | '"') {
            quote = Some(c);
            continue;
        }
        if c != 'v' || !input[start..].starts_with("var(")
            || input[..start].ends_with(crate::lexer::is_ident_continue)
        {
            continue;
        }
        let mut depth = 0;
        let mut close = None;
        for (pos, ch) in it.by_ref() {
            match ch {
                '(' => depth += 1,
                ')' => {
                    depth -= 1;
                    if depth == 0 {
                        close = Some(pos);
                        break;
                    }
                }
                _ => {}
            }
        }
        let end = close.ok_or("设计变量缺少右括号")?;
        let (key, val) = input[start+4..end].split_once(',').ok_or("设计变量需要备用值，例如 var(--gap, 8px)")?;
        let name = key.trim().strip_prefix("--").ok_or("设计变量名称应以 -- 开头")?;
        if !name.starts_with(|c:char| c.is_alphabetic() || c == '_')
            || !name.chars().all(|c| c.is_alphanumeric() || matches!(c,'_'|'-'))
        {
            return Err(format!("无效的设计变量名称 `--{name}`"));
        }
        let fallback = val.trim();
        let valid = if let Some(key) = fallback.strip_prefix('$') {
            crate::schema::theme_token_kind(key).is_some()
        } else {
            fallback.strip_suffix("px").unwrap_or(fallback).parse::<f32>().is_ok_and(f32::is_finite)
                || crate::validate::color_text_problem(fallback).is_none()
        };
        if !valid { return Err(format!("设计变量 `--{name}` 需要颜色、像素数值或主题令牌作为备用值")); }
        out.push(Variable { range: start..end+1, name, fallback });
    }
    Ok(out)
}
