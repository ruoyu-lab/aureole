//! 终端颜色的转义码（`\x1b[32m`）：控制台里画成颜色，不出现乱码。认前景色（8 色、亮色、256 色、真彩色）、粗体、淡、下划线；
//! 别的转义码（光标移动、清屏）去掉。

/// 前景色
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Paint {
    /// 基本的 16 色：0 到 7 是黑红绿黄蓝紫青白，8 到 15 是亮的
    Basic(u8),
    /// 真彩色（256 色也换成它）
    Rgb(u8, u8, u8),
}

/// 一段字的样子
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Look {
    /// 前景色（没有是默认的颜色）
    pub paint: Option<Paint>,
    /// 粗体
    pub bold: bool,
    /// 淡
    pub dim: bool,
    /// 下划线
    pub underline: bool,
}

/// 有没有转义码
pub fn has_codes(text: &str) -> bool {
    text.contains('\u{1b}')
}

/// 拆成一段段：字和样子（相邻的同样子的合在一起）
pub fn segments(text: &str) -> Vec<(String, Look)> {
    let mut out: Vec<(String, Look)> = Vec::new();
    let mut look = Look::default();
    let mut rest = text;
    while let Some(start) = rest.find('\u{1b}') {
        push(&mut out, &rest[..start], look);
        let after = &rest[start + 1..];
        // CSI：ESC [ 参数 结尾的字母
        if let Some(csi) = after.strip_prefix('[') {
            let end = csi.find(|c: char| ('@'..='~').contains(&c)).unwrap_or(csi.len());
            if csi[end..].starts_with('m') {
                apply(&mut look, &csi[..end]);
            }
            rest = csi.get(end + 1..).unwrap_or("");
        } else {
            // 别的转义：跳过下一个字
            rest = after.get(after.chars().next().map_or(0, char::len_utf8)..).unwrap_or("");
        }
    }
    push(&mut out, rest, look);
    out
}

/// 去掉转义码，只留字
pub fn strip(text: &str) -> String {
    if !has_codes(text) {
        return text.to_owned();
    }
    segments(text).into_iter().map(|(t, _)| t).collect()
}

fn push(out: &mut Vec<(String, Look)>, text: &str, look: Look) {
    if text.is_empty() {
        return;
    }
    match out.last_mut() {
        Some((last, l)) if *l == look => last.push_str(text),
        _ => out.push((text.to_owned(), look)),
    }
}

/// 换算 256 色
fn color256(n: u8) -> Paint {
    match n {
        0..=15 => Paint::Basic(n),
        16..=231 => {
            let n = n - 16;
            let level = |v: u8| if v == 0 { 0 } else { 55 + v * 40 };
            Paint::Rgb(level(n / 36), level((n / 6) % 6), level(n % 6))
        }
        _ => {
            let g = 8 + (n - 232) * 10;
            Paint::Rgb(g, g, g)
        }
    }
}

fn apply(look: &mut Look, params: &str) {
    let codes: Vec<u16> = if params.is_empty() { vec![0] } else { params.split(';').map(|p| p.parse().unwrap_or(0)).collect() };
    let mut i = 0;
    while i < codes.len() {
        match codes[i] {
            0 => *look = Look::default(),
            1 => look.bold = true,
            2 => look.dim = true,
            4 => look.underline = true,
            22 => {
                look.bold = false;
                look.dim = false;
            }
            24 => look.underline = false,
            c @ 30..=37 => look.paint = Some(Paint::Basic((c - 30) as u8)),
            c @ 90..=97 => look.paint = Some(Paint::Basic((c - 90 + 8) as u8)),
            39 => look.paint = None,
            38 => match codes.get(i + 1) {
                Some(5) => {
                    look.paint = codes.get(i + 2).map(|n| color256(*n as u8));
                    i += 2;
                }
                Some(2) => {
                    if let (Some(r), Some(g), Some(b)) = (codes.get(i + 2), codes.get(i + 3), codes.get(i + 4)) {
                        look.paint = Some(Paint::Rgb(*r as u8, *g as u8, *b as u8));
                    }
                    i += 4;
                }
                _ => {}
            },
            _ => {}
        }
        i += 1;
    }
}
