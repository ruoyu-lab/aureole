//! 颜色的写法：应用发来的颜色是十六进制（`#2563eb`、带透明度的 `#2563eb80`），工具按选的写法显示
//! （十六进制、`rgb(37, 99, 235)`、`rgba(37, 99, 235, 0.5)`），改了按这个写法发回去（应用都认得）。
//! 还有颜色选择器用的色相、饱和度、明度和它们的换算。

/// 一个颜色：红、绿、蓝（0 到 255）、透明度（0 到 1）
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rgba {
    /// 红、绿、蓝
    pub rgb: [u8; 3],
    /// 透明度
    pub alpha: f32,
}

/// 颜色显示成什么写法
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ColorFormat {
    /// `#2563eb`，有透明度时 `#2563eb80`
    #[default]
    Hex,
    /// `rgb(37, 99, 235)`，有透明度时 `rgba(37, 99, 235, 0.5)`
    Rgb,
    /// 一律 `rgba(37, 99, 235, 1)`
    Rgba,
}

/// 透明度写成文字：最多两位小数
fn alpha_text(a: f32) -> String {
    let rounded = (a * 100.0).round() / 100.0;
    let text = format!("{rounded:.2}");
    text.trim_end_matches('0').trim_end_matches('.').to_owned()
}

/// 透明度换成 0 到 255
fn alpha_byte(a: f32) -> u8 {
    (a.clamp(0.0, 1.0) * 255.0).round() as u8
}

impl Rgba {
    /// 不透明的颜色
    pub fn opaque(rgb: [u8; 3]) -> Self {
        Self { rgb, alpha: 1.0 }
    }

    /// 读一个颜色的写法：`#2563eb`、`#2563eb80`、`#26e`、`#26e8`、`rgb(37, 99, 235)`、`rgba(37, 99, 235, 0.5)`
    /// （分量、透明度也能写百分比）。不是一个颜色时是 `None`
    pub fn parse(text: &str) -> Option<Self> {
        let t = text.trim();
        if let Some(hex) = t.strip_prefix('#') {
            if !hex.is_ascii() || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
                return None;
            }
            let pair = |i: usize| u8::from_str_radix(&hex[i..i + 2], 16).ok();
            let single = |i: usize| u8::from_str_radix(&hex[i..i + 1], 16).ok().map(|n| n * 17);
            return match hex.len() {
                3 => Some(Self::opaque([single(0)?, single(1)?, single(2)?])),
                4 => Some(Self { rgb: [single(0)?, single(1)?, single(2)?], alpha: f32::from(single(3)?) / 255.0 }),
                6 => Some(Self::opaque([pair(0)?, pair(2)?, pair(4)?])),
                8 => Some(Self { rgb: [pair(0)?, pair(2)?, pair(4)?], alpha: f32::from(pair(6)?) / 255.0 }),
                _ => None,
            };
        }
        let open = t.find('(')?;
        let name = t[..open].trim().to_ascii_lowercase();
        if name != "rgb" && name != "rgba" {
            return None;
        }
        let inner = t.strip_suffix(')')?.get(open + 1..)?;
        let parts: Vec<&str> = inner.split(|c: char| c == ',' || c == '/' || c.is_whitespace()).filter(|p| !p.is_empty()).collect();
        let ratio = |p: &str, full: f32| -> Option<f32> {
            let v = match p.strip_suffix('%') {
                Some(pct) => pct.trim().parse::<f32>().ok()? / 100.0,
                None => p.parse::<f32>().ok()? / full,
            };
            (0.0..=1.0).contains(&v).then_some(v)
        };
        let channel = |p: &str| ratio(p, 255.0).map(|v| (v * 255.0).round() as u8);
        match parts[..] {
            [r, g, b] => Some(Self::opaque([channel(r)?, channel(g)?, channel(b)?])),
            [r, g, b, a] => Some(Self { rgb: [channel(r)?, channel(g)?, channel(b)?], alpha: ratio(a, 1.0)? }),
            _ => None,
        }
    }

    /// 按写法写成文字
    pub fn write(self, format: ColorFormat) -> String {
        let [r, g, b] = self.rgb;
        let a = alpha_byte(self.alpha);
        match format {
            ColorFormat::Hex if a == 255 => format!("#{r:02x}{g:02x}{b:02x}"),
            ColorFormat::Hex => format!("#{r:02x}{g:02x}{b:02x}{a:02x}"),
            ColorFormat::Rgb if a == 255 => format!("rgb({r}, {g}, {b})"),
            ColorFormat::Rgb | ColorFormat::Rgba => format!("rgba({r}, {g}, {b}, {})", alpha_text(self.alpha)),
        }
    }

    /// 画出来用的颜色
    pub fn color(self) -> aureole::Color {
        let [r, g, b] = self.rgb;
        aureole::Color([r, g, b, alpha_byte(self.alpha)])
    }

    /// 色相（0 到 360）、饱和度、明度（0 到 1）
    pub fn hsv(self) -> [f32; 3] {
        let [r, g, b] = self.rgb.map(|c| f32::from(c) / 255.0);
        let (max, min) = (r.max(g).max(b), r.min(g).min(b));
        let d = max - min;
        let h = if d == 0.0 {
            0.0
        } else if max == r {
            60.0 * ((g - b) / d).rem_euclid(6.0)
        } else if max == g {
            60.0 * ((b - r) / d + 2.0)
        } else {
            60.0 * ((r - g) / d + 4.0)
        };
        [h, if max == 0.0 { 0.0 } else { d / max }, max]
    }

    /// 按色相、饱和度、明度（`alpha` 不变）
    pub fn from_hsv([h, s, v]: [f32; 3], alpha: f32) -> Self {
        let f = |n: f32| {
            let k = (n + h / 60.0).rem_euclid(6.0);
            v - v * s * k.min(4.0 - k).clamp(0.0, 1.0)
        };
        Self { rgb: [f(5.0), f(3.0), f(1.0)].map(|c| (c * 255.0).round() as u8), alpha }
    }
}

/// 一个值是一个纯色（`#…`、`rgb(…)`、`rgba(…)`）时按写法改写，别的原样
pub fn shown(value: &str, format: ColorFormat) -> String {
    match Rgba::parse(value) {
        Some(c) => c.write(format),
        None => value.to_owned(),
    }
}

/// 色相的纯色（饱和度、明度都是 1）
pub fn hue_color(h: f32) -> aureole::Color {
    Rgba::from_hsv([h, 1.0, 1.0], 1.0).color()
}
