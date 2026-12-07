//! 感知均匀 Oklab 连续色阶（[`ColorScale`]）与文字对比度工具：
//! 供热力图、仪表盘渐变弧段、气泡颜色映射与自定义叠加层（`.overlay_draw`）共同复用。

use aureole::Color;
use aureole::theme::palette;

/// 基于 Oklab 感知均匀色彩空间的连续映射色阶。
#[derive(Clone, Debug, PartialEq)]
pub struct ColorScale {
    stops: Vec<(f32, Color)>,
}

impl ColorScale {
    /// 用任意 `(位置 0.0..=1.0, 颜色)` 色标列表构建自定义色阶。
    pub fn custom(stops: impl Into<Vec<(f32, Color)>>) -> Self {
        let mut s: Vec<(f32, Color)> = stops
            .into()
            .into_iter()
            .filter(|(t, _)| t.is_finite())
            .map(|(t, c)| (t.clamp(0.0, 1.0), c))
            .collect();
        s.sort_by(|a, b| a.0.total_cmp(&b.0));
        if s.is_empty() {
            return Self::sequential(Color::hex(0xe2e8f0), Color::hex(0x2563eb));
        }
        if s.len() == 1 {
            let c = s[0].1;
            return Self { stops: vec![(0.0, c), (1.0, c)] };
        }
        Self { stops: s }
    }

    /// 两端单调渐变色阶（低值色 → 高值色）。
    pub fn sequential(low: Color, high: Color) -> Self {
        Self { stops: vec![(0.0, low), (1.0, high)] }
    }

    /// 三段发散色阶（负向色 → 中性色 → 正向色，适合相关性矩阵、盈亏与偏差热力图）。
    pub fn diverging(negative: Color, mid: Color, positive: Color) -> Self {
        Self { stops: vec![(0.0, negative), (0.5, mid), (1.0, positive)] }
    }

    /// 跟随当前活跃 [`Theme`](aureole::Theme) 强调色自动推导的浅深色自适应单色阶。
    pub fn from_theme() -> Self {
        let p = palette();
        let dark = p.background.is_dark();
        let accent = p.accent;
        let lab = accent.to_oklab();
        let chroma = (lab[1] * lab[1] + lab[2] * lab[2]).sqrt();
        let hue = lab[2].atan2(lab[1]);
        let (c_mid, c_hi) = if chroma < 0.03 {
            (0.0, 0.0)
        } else {
            ((chroma * 0.55).min(0.10), chroma.clamp(0.11, 0.17))
        };
        if dark {
            let c0 = Color::hex(0x23262d);
            let c1 = Color::from_oklab([0.40, c_mid * hue.cos(), c_mid * hue.sin(), 1.0]);
            let c2 = Color::from_oklab([0.58, (c_hi * 0.85) * hue.cos(), (c_hi * 0.85) * hue.sin(), 1.0]);
            let c3 = Color::from_oklab([0.74, c_hi * hue.cos(), c_hi * hue.sin(), 1.0]);
            Self { stops: vec![(0.0, c0), (0.35, c1), (0.70, c2), (1.0, c3)] }
        } else {
            let c0 = Color::hex(0xf1f4f8);
            let c1 = Color::from_oklab([0.84, c_mid * hue.cos(), c_mid * hue.sin(), 1.0]);
            let c2 = Color::from_oklab([0.68, (c_hi * 0.90) * hue.cos(), (c_hi * 0.90) * hue.sin(), 1.0]);
            let c3 = Color::from_oklab([0.50, c_hi * hue.cos(), c_hi * hue.sin(), 1.0]);
            Self { stops: vec![(0.0, c0), (0.35, c1), (0.72, c2), (1.0, c3)] }
        }
    }

    /// 翠绿活跃度色阶（自动校准浅深色底板，适合贡献热力图与健康指标）。
    pub fn emerald() -> Self {
        let dark = palette().background.is_dark();
        if dark {
            Self::custom([
                (0.0, Color::hex(0x23272c)),
                (0.30, Color::hex(0x144533)),
                (0.65, Color::hex(0x168058)),
                (1.0, Color::hex(0x34d399)),
            ])
        } else {
            Self::custom([
                (0.0, Color::hex(0xedf2f5)),
                (0.30, Color::hex(0xa7f3d0)),
                (0.65, Color::hex(0x10b981)),
                (1.0, Color::hex(0x047857)),
            ])
        }
    }

    /// 多彩热力温度色阶（深靛 → 青碧 → 琥珀 → 珊瑚红，浅深色均可清晰分辨高低极值）。
    pub fn thermal() -> Self {
        let dark = palette().background.is_dark();
        if dark {
            Self::custom([
                (0.0, Color::hex(0x1f293d)),
                (0.32, Color::hex(0x157a8a)),
                (0.66, Color::hex(0xd99b26)),
                (1.0, Color::hex(0xe85d56)),
            ])
        } else {
            Self::custom([
                (0.0, Color::hex(0xebf2fa)),
                (0.32, Color::hex(0x2bb3a3)),
                (0.66, Color::hex(0xf2a93b)),
                (1.0, Color::hex(0xd9463e)),
            ])
        }
    }

    /// 读取色标切片。
    #[inline]
    pub fn stops(&self) -> &[(f32, Color)] {
        &self.stops
    }

    /// 按归一化位置 `t`（`0.0..=1.0`）在 Oklab 空间平滑插值采样颜色。
    pub fn sample(&self, t: f32) -> Color {
        if self.stops.is_empty() {
            return Color::hex(0x2563eb);
        }
        let x = if t.is_finite() { t.clamp(0.0, 1.0) } else { 0.0 };
        if x <= self.stops[0].0 {
            return self.stops[0].1;
        }
        let last = self.stops.len() - 1;
        if x >= self.stops[last].0 {
            return self.stops[last].1;
        }
        for w in self.stops.windows(2) {
            let (t0, c0) = w[0];
            let (t1, c1) = w[1];
            if x >= t0 && x <= t1 {
                let span = (t1 - t0).max(1e-6);
                let k = ((x - t0) / span).clamp(0.0, 1.0);
                let l0 = c0.to_oklab();
                let l1 = c1.to_oklab();
                return Color::from_oklab([
                    l0[0] + (l1[0] - l0[0]) * k,
                    l0[1] + (l1[1] - l0[1]) * k,
                    l0[2] + (l1[2] - l0[2]) * k,
                    l0[3] + (l1[3] - l0[3]) * k,
                ]);
            }
        }
        self.stops[last].1
    }

    /// 将原始数值 `value` 依值域 `domain = (min, max)` 归一化并采样颜色。
    #[inline]
    pub fn sample_value(&self, value: f64, domain: (f64, f64)) -> Color {
        let span = (domain.1 - domain.0).abs();
        let t = if span <= 1e-12 || !value.is_finite() {
            0.5
        } else {
            ((value - domain.0) / (domain.1 - domain.0)).clamp(0.0, 1.0) as f32
        };
        self.sample(t)
    }

    /// 根据背景色在 Oklab 下的感知明度，自动返回高对比度前景文字色（浅底配深墨字、深底配纯白字）。
    #[inline]
    pub fn contrast_text(bg: Color) -> Color {
        let l = bg.to_oklab()[0];
        if l > 0.64 { Color::rgba(15, 23, 42, 0.90) } else { Color::rgba(255, 255, 255, 0.95) }
    }
}
