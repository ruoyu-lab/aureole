//! 复制成代码：选中的元素设过的属性写成链式方法，动画的曲线写成 `.transition(..)`。
//! 值按属性表里的文字写法换成 Rust 的写法（`#2563eb` → `Color::hex(0x2563eb)`、`50%` → `pct(50)`）；
//! 换不了的（渐变、滤镜……）写成注释，照着改。

use devtools::protocol::{AnimationInfo, CurveInfo, ElementDetail, PropInfo, Source};

/// 元素设过的属性写成链式方法：元素上设的、跟着信号的（此刻的值）、样式对象设的、开发工具改过的。
/// `kind`、`summary` 是结构里显示的（基础控件按角色叫，文字是按钮上的字）
pub fn element_code(detail: &ElementDetail, kind: &str, summary: Option<&str>) -> String {
    let mut out = head(kind, summary);
    for prop in set_props(detail) {
        let value = rust_value(&prop.value_type, &prop.value);
        let note = match prop.source {
            Source::Bound => "  // 跟着信号，这是此刻的值",
            Source::Style => "  // 样式对象设的",
            Source::Animated => "  // 正在动画，这是此刻的值",
            _ => "",
        };
        out.push_str(&format!("\n    .{}({value}){note}", prop.name));
    }
    out
}

/// 设过的属性（元素上、样式对象、跟着信号、动画中、改过），按属性表的顺序：复制成代码用
pub fn set_props(detail: &ElementDetail) -> impl Iterator<Item = &PropInfo> {
    detail.props.iter().filter(move |p| p.has_method && matches!(p.source, Source::Static | Source::Bound | Source::Style | Source::Animated | Source::Edited) && !in_head(detail, p))
}

/// 元素上自己设的（链式方法、跟着信号、动画中、开发工具改的）：代码区"元素上"那一块
pub fn own_props(detail: &ElementDetail) -> impl Iterator<Item = &PropInfo> {
    detail.props.iter().filter(move |p| p.has_method && matches!(p.source, Source::Static | Source::Bound | Source::Animated | Source::Edited) && !in_head(detail, p))
}

/// 折起来的属性：继承的、默认的
pub fn other_props(detail: &ElementDetail) -> impl Iterator<Item = &PropInfo> {
    detail.props.iter().filter(move |p| p.has_method && matches!(p.source, Source::Inherited | Source::Default) && !in_head(detail, p))
}

/// 建元素的函数已经设了的（`row()` 的方向、`text("..")` 的文字）
fn in_head(detail: &ElementDetail, prop: &PropInfo) -> bool {
    (prop.name == "direction" && matches!(detail.kind.as_str(), "row" | "column")) || (prop.name == "text" && detail.kind == "text")
}

/// 建元素的那一句：`button("添加")`、`text("待办")`、`row()`
pub fn head(kind: &str, summary: Option<&str>) -> String {
    let quoted = |s: &str| format!("{:?}", crate::model::one_line(s, 40));
    match (kind, summary) {
        ("text" | "button" | "link" | "tab" | "image", Some(s)) => format!("{kind}({})", quoted(s)),
        ("text_field" | "text_area" | "checkbox" | "switch" | "slider" | "radio" | "select", _) => format!("{kind}(value)"),
        ("scroll", _) => "scroll_y(content)".to_owned(),
        ("each", _) => "each(items, key, row)".to_owned(),
        (other, _) => format!("{other}()"),
    }
}

/// 一段动画的曲线写成 `.transition(..)`
pub fn curve_code(animation: &AnimationInfo) -> String {
    format!(".transition(Property::{}, {})", camel(&animation.property), curve_value(&animation.curve))
}

/// 曲线的写法
pub fn curve_value(curve: &CurveInfo) -> String {
    match curve {
        CurveInfo::Spring { response_ms, damping_ratio } => match crate::ui::spring_preset(*response_ms, *damping_ratio) {
            Some(name) => format!("Spring::{name}()"),
            None => format!("Spring::new(ms({}), {})", number(*response_ms), number(f64::from(*damping_ratio))),
        },
        CurveInfo::Tween { duration_ms, easing, repeat } => {
            let easing = match easing.as_str() {
                "cubic_bezier(0.25, 0.1, 0.25, 1)" => String::new(),
                "cubic_bezier(0.42, 0, 1, 1)" => ".ease_in()".to_owned(),
                "cubic_bezier(0, 0, 0.58, 1)" => ".ease_out()".to_owned(),
                "cubic_bezier(0.42, 0, 0.58, 1)" => ".ease_in_out()".to_owned(),
                "linear" => ".linear()".to_owned(),
                other => format!(".easing(Easing::{})", bezier(other)),
            };
            let repeat = match repeat.as_str() {
                "forever" => ".repeat(Repeat::Forever)",
                "alternate" => ".repeat(Repeat::Alternate)",
                _ => "",
            };
            format!("Tween::new(ms({})){easing}{repeat}", number(*duration_ms))
        }
    }
}

/// 属性表里曲线的写法（`spring(400ms, 0.8)`、`tween(300ms, ease_out, forever)`）读成曲线
fn curve_text(text: &str) -> Option<CurveInfo> {
    let (name, inner) = text.split_once('(')?;
    let inner = inner.strip_suffix(')')?;
    let ms = |t: &str| t.trim().strip_suffix("ms")?.trim().parse::<f64>().ok();
    match name.trim() {
        "spring" => {
            let (response, damping) = inner.split_once(',')?;
            Some(CurveInfo::Spring { response_ms: ms(response)?, damping_ratio: damping.trim().parse().ok()? })
        }
        "tween" => {
            let (duration, rest) = inner.split_once(',')?;
            let rest = rest.trim();
            // 缓动里可能有括号和逗号：最后一个逗号后面是循环（不在括号里时）
            let (easing, repeat) = match rest.rsplit_once(',') {
                Some((e, r)) if !r.contains(')') => (e.trim(), r.trim()),
                _ => (rest, "once"),
            };
            let easing = match easing {
                "ease" => "cubic_bezier(0.25, 0.1, 0.25, 1)".to_owned(),
                "ease_in" => "cubic_bezier(0.42, 0, 1, 1)".to_owned(),
                "ease_out" => "cubic_bezier(0, 0, 0.58, 1)".to_owned(),
                "ease_in_out" => "cubic_bezier(0.42, 0, 0.58, 1)".to_owned(),
                other => other.to_owned(),
            };
            Some(CurveInfo::Tween { duration_ms: ms(duration)?, easing, repeat: repeat.to_owned() })
        }
        _ => None,
    }
}

fn bezier(text: &str) -> String {
    text.strip_prefix("cubic_bezier").map_or_else(|| text.to_owned(), |rest| format!("CubicBezier{rest}"))
}

fn number(v: f64) -> String {
    let rounded = (v * 1000.0).round() / 1000.0;
    format!("{rounded}")
}

/// 蛇形的名字写成大写开头的（`layout_position` → `LayoutPosition`）
pub fn camel(name: &str) -> String {
    name.split('_').map(|part| {
        let mut chars = part.chars();
        chars.next().map_or_else(String::new, |first| first.to_uppercase().chain(chars).collect())
    }).collect()
}

/// 属性表里的文字写法换成 Rust 的写法
pub fn rust_value(value_type: &str, text: &str) -> String {
    let text = text.trim();
    match value_type {
        "f32" | "usize" | "i32" => text.to_owned(),
        "bool" => text.to_owned(),
        "String" => format!("{text:?}"),
        "Length" => length(text),
        "Color" => color(text).unwrap_or_else(|| comment(text)),
        "Fill" => color(text).unwrap_or_else(|| comment(text)),
        "Angle" => angle(text).unwrap_or_else(|| comment(text)),
        "Align" | "Justify" | "Direction" | "TextAlign" | "InlineAlign" | "ImageFit" | "SubmitKey" | "Cursor" | "HitTest" | "BlendMode" | "DragPreview" => {
            let ty = value_type;
            if text.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') { format!("{ty}::{}", camel(text)) } else { comment(text) }
        }
        "Shadows" => shadows(text).unwrap_or_else(|| comment(text)),
        // `0 0` → `[0.0, 0.0]`
        "[f32; 2]" | "[f32; 4]" if text.split_whitespace().all(|w| w.parse::<f32>().is_ok()) => format!("[{}]", text.split_whitespace().map(float).collect::<Vec<_>>().join(", ")),
        "Curve" => curve_text(text).map_or_else(|| comment(text), |c| curve_value(&c)),
        _ => comment(text),
    }
}

/// 数写成 f32 的字面量（`2` → `2.0`）
fn float(text: &str) -> String {
    if text.contains('.') { text.to_owned() } else { format!("{text}.0") }
}

fn comment(text: &str) -> String {
    format!("/* {} */", text.replace("*/", "* /"))
}

fn length(text: &str) -> String {
    match text {
        "auto" => "Length::Auto".to_owned(),
        "min-content" => "Length::MinContent".to_owned(),
        "max-content" => "Length::MaxContent".to_owned(),
        _ if text.ends_with('%') => format!("pct({})", &text[..text.len() - 1]),
        _ if text.ends_with("fr") => format!("fr({})", &text[..text.len() - 2]),
        _ => text.trim_end_matches("px").to_owned(),
    }
}

fn color(text: &str) -> Option<String> {
    // 检查器里按 `rgb(…)` 写的也认：换回十六进制
    let converted;
    let text = if text.trim_start().starts_with('#') {
        text.trim()
    } else {
        converted = crate::color::Rgba::parse(text)?.write(crate::color::ColorFormat::Hex);
        converted.as_str()
    };
    let hex = text.strip_prefix('#')?;
    if !hex.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    match hex.len() {
        6 => Some(format!("Color::hex(0x{hex})")),
        8 => {
            let alpha = u8::from_str_radix(&hex[6..], 16).ok()?;
            Some(format!("Color::hex(0x{}).with_alpha({})", &hex[..6], number(f64::from(alpha) / 255.0)))
        }
        _ => None,
    }
}

fn angle(text: &str) -> Option<String> {
    let degrees = text.strip_suffix("deg")?.trim();
    degrees.parse::<f32>().ok()?;
    Some(format!("deg({degrees})"))
}

/// `0 2 8 #00000033, inset 0 1 2 #ffffff` → `Shadows::new([Shadow::new(..), Shadow::inner(..)])`
fn shadows(text: &str) -> Option<String> {
    if text == "none" {
        return Some("Shadows::default()".to_owned());
    }
    let mut layers = Vec::new();
    for layer in text.split(", ") {
        let mut words: Vec<&str> = layer.split_whitespace().collect();
        let inner = words.first() == Some(&"inset");
        if inner {
            words.remove(0);
        }
        let color = color(words.pop()?)?;
        let n: Vec<&str> = words;
        let (x, y, blur, spread) = match n[..] {
            [x, y] => (x, y, "0", None),
            [x, y, blur] => (x, y, blur, None),
            [x, y, blur, spread] => (x, y, blur, Some(spread)),
            _ => return None,
        };
        let make = if inner { "inner" } else { "new" };
        let spread = spread.map(|s| format!(".spread({})", float(s))).unwrap_or_default();
        layers.push(format!("Shadow::{make}({}, {}, {}, {color}){spread}", float(x), float(y), float(blur)));
    }
    Some(if layers.len() == 1 { layers.remove(0) } else { format!("Shadows::new([{}])", layers.join(", ")) })
}
