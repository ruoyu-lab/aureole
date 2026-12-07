//! 结构化的值按文字写（颜色、渐变、几层投影、滤镜）：开发工具现场改、按名字设属性时用。
//!
//! 写法：
//! - 颜色 `#2563eb`、`#2563eb80`（带透明度）、`#26e`、`#26e8`（简写），`rgb(37, 99, 235)`、`rgba(37, 99, 235, 0.5)`
//!   （分量 0 到 255 或者百分比，透明度 0 到 1 或者百分比；逗号、空格都能隔开）。写出来一律是十六进制
//! - 渐变 `linear(90deg, #ff5f6d 0%, #ffc371 100%)`、`radial(at 0.3 0.2, radius 1.2, #64d2ff 0%, #0a84ff00 100%)`、
//!   `conic(0deg, at 0.5 0.5, #ff375f 0%, #5e5ce6 50%, #ff375f 100%)`；不在默认的 OKLab 里插值时加 `in srgb`、`in linear`
//! - 投影 `0 2 8 #00000033`（x、y、模糊、颜色），带扩展 `0 4 12 2 #0000001a`，内阴影前面加 `inset`，几层用逗号隔开，没有是 `none`
//! - 滤镜 `brightness(1.2) blur(4) hue_rotation(30deg)`，没有是 `none`
//!
//! 广色域、HDR 的色标写成 sRGB 的颜色（读回来时超出色域的部分截断）。

use scene::Color;

/// 按最外层的逗号分开（括号里的不算），去掉两边的空白
pub(crate) fn split_top(text: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let (mut depth, mut start) = (0i32, 0);
    for (i, c) in text.char_indices() {
        match c {
            '(' => depth += 1,
            ')' => depth -= 1,
            ',' if depth == 0 => {
                parts.push(text[start..i].trim());
                start = i + 1;
            }
            _ => {}
        }
    }
    parts.push(text[start..].trim());
    parts.retain(|p| !p.is_empty());
    parts
}

/// 数写成文字：最多三位小数，去掉多余的零
pub(crate) fn number(v: f32) -> String {
    let rounded = (v * 1000.0).round() / 1000.0;
    if rounded == 0.0 { "0".to_owned() } else { format!("{rounded}") }
}

pub(crate) fn parse_number(text: &str) -> Result<f32, String> {
    text.trim().trim_end_matches("px").parse::<f32>().map_err(|_| format!("“{text}”不是数"))
}

/// 颜色：`#rrggbb`、`#rrggbbaa`、`#rgb`、`#rgba`，`rgb(r, g, b)`、`rgba(r, g, b, a)`
pub(crate) fn parse_color(text: &str) -> Result<Color, String> {
    let wrong = || format!("“{}”不是颜色（#rrggbb、rgb(r, g, b)、rgba(r, g, b, a)）", text.trim());
    let t = text.trim();
    if t.eq_ignore_ascii_case("transparent") {
        return Ok(Color::TRANSPARENT);
    }
    if t.starts_with('#') {
        return Color::parse_hex(t).ok_or_else(wrong);
    }
    let (name, inner) = call(t).ok_or_else(wrong)?;
    if !matches!(name.to_ascii_lowercase().as_str(), "rgb" | "rgba") {
        return Err(wrong());
    }
    let parts: Vec<&str> = inner.split(|c: char| c == ',' || c == '/' || c.is_whitespace()).filter(|p| !p.is_empty()).collect();
    // 分量：0 到 255，或者百分比；透明度：0 到 1，或者百分比
    let ratio = |p: &str, full: f32| -> Option<f32> {
        let v = match p.strip_suffix('%') {
            Some(pct) => pct.trim().parse::<f32>().ok()? / 100.0,
            None => p.parse::<f32>().ok()? / full,
        };
        (0.0..=1.0).contains(&v).then_some(v)
    };
    let byte = |v: f32| (v * 255.0).round() as u8;
    let channel = |p: &str| ratio(p, 255.0).map(byte).ok_or_else(|| format!("“{p}”不是 0 到 255 的分量"));
    match parts[..] {
        [r, g, b] => Ok(Color([channel(r)?, channel(g)?, channel(b)?, 255])),
        [r, g, b, a] => Ok(Color([channel(r)?, channel(g)?, channel(b)?, ratio(a, 1.0).map(byte).ok_or_else(|| format!("“{a}”不是 0 到 1 的透明度"))?])),
        _ => Err(wrong()),
    }
}

/// 一段文字里的颜色（`#…` 一个词，或者 `rgb(…)`、`rgba(…)` 连同括号，里面可以有空格）和它前面、后面的部分
pub(crate) fn find_color(text: &str) -> Option<(&str, &str, &str)> {
    // 只改 ASCII 的大小写，字节的位置不变
    if let Some(start) = text.to_ascii_lowercase().find("rgb") {
        let end = start + text[start..].find(')')? + 1;
        return Some((&text[start..end], &text[..start], &text[end..]));
    }
    let start = text.find('#')?;
    let end = text[start..].find(char::is_whitespace).map_or(text.len(), |e| start + e);
    Some((&text[start..end], &text[..start], &text[end..]))
}

pub(crate) fn color(color: Color) -> String {
    let [r, g, b, a] = color.0;
    if a == 255 { format!("#{r:02x}{g:02x}{b:02x}") } else { format!("#{r:02x}{g:02x}{b:02x}{a:02x}") }
}

/// `名字(参数)`：返回名字和括号里的
pub(crate) fn call(text: &str) -> Option<(&str, &str)> {
    let text = text.trim();
    let open = text.find('(')?;
    let inner = text.strip_suffix(')')?;
    Some((text[..open].trim(), &inner[open + 1..]))
}

/// 角度：`90deg`、`1.5rad`、`0.25turn`，写成度
pub(crate) fn parse_degrees(text: &str) -> Result<f32, String> {
    let t = text.trim();
    let n = |s: &str| s.trim().parse::<f32>().map_err(|_| format!("“{text}”不是角度"));
    if let Some(v) = t.strip_suffix("deg") {
        n(v)
    } else if let Some(v) = t.strip_suffix("rad") {
        Ok(n(v)?.to_degrees())
    } else if let Some(v) = t.strip_suffix("turns").or_else(|| t.strip_suffix("turn")) {
        Ok(n(v)? * 360.0)
    } else {
        Err(format!("“{text}”不是带单位的角度（deg、rad、turn）"))
    }
}
