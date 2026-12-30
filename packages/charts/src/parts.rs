//! 图表包的部位（[`Part`]）与主题联动色板定义。
//!
//! 外围容器、标题、图例、悬停浮卡、缩放滑块与空状态全部通过公开 [`Part`] 暴露，
//! 可直接在 `Theme::part(&aureole_charts::parts::..., ..)` 或外观包中统一定制；
//! 画布内部网格、坐标轴、系列配色与柱头圆角则实时读取当前 [`Theme`] 调色板与度量。

use aureole::prelude::*;
use aureole::theme::{Metrics, Part, palette, tone};

/// 响应式读取当前主题度量（切换圆角或大小档位时自动重新求值）。
pub(crate) fn reactive_metrics() -> Metrics {
    let _ = aureole::theme::theme();
    aureole::theme::metrics()
}

/// 按比例缩放颜色既有不透明度（避免 `Color::with_alpha` 直接覆盖半透明色板通道）。
#[inline]
pub(crate) fn scale_alpha(color: Color, factor: f32) -> Color {
    let cur = f32::from(color.0[3]) / 255.0;
    color.with_alpha((cur * factor).clamp(0.0, 1.0))
}

/// 按当前控件弧度比例缩放圆角：锐角保持 `0`，胶囊风格钳制至半高。
pub(crate) fn scaled_radius(m: &Metrics, height: f32) -> f32 {
    if m.radius <= 0.0 || height <= 0.0 || m.control_height <= 0.0 {
        return 0.0;
    }
    (m.radius * height / m.control_height).clamp(0.0, height * 0.5)
}

/// 线性插值当前疏密档位（`Size::Small = 0.0`, `Medium = 0.5`, `Large = 1.0`）。
pub(crate) fn density_lerp(m: &Metrics, small: f32, large: f32) -> f32 {
    let t = ((m.control_height - 26.0) / 8.0).clamp(0.0, 1.5);
    small + (large - small) * t
}

/// 画布内部使用的完整解析色板与尺寸参数，默认由当前 [`Theme`] 自动推导，也可按需整体或逐字段覆盖。
#[derive(Clone, Debug, PartialEq)]
pub struct ChartPalette {
    /// 多系列循环配色（默认首色跟随当前主题 `accent`，其余色按 Oklab 均匀分布并避让主色邻近色相）。
    pub series: Vec<Color>,
    /// 辅助网格线颜色。
    pub grid: Color,
    /// 坐标轴基线与短刻度线颜色。
    pub axis: Color,
    /// 坐标轴刻度文字与轴标题颜色。
    pub label: Color,
    /// 十字准星引导线颜色。
    pub crosshair: Color,
    /// 柱状/条形图背景底轨颜色。
    pub bar_track: Color,
    /// 节点内芯与环形缝隙反白底色。
    pub surface: Color,
    /// 强对比文字颜色（数据标注与环图中心主数字）。
    pub text: Color,
    /// 参考线默认颜色。
    pub mark: Color,
    /// K 线收涨默认颜色（跟随主题语义成功色）。
    pub bull: Color,
    /// K 线收跌默认颜色（跟随主题语义危险色）。
    pub bear: Color,
    /// 柱顶与条形端头的圆角上限（锐角主题为 `0.0`）。
    pub bar_radius: f32,
    /// 坐标轴刻度字号（逻辑像素）。
    pub tick_font_size: f32,
    /// 坐标轴标题字号（逻辑像素）。
    pub axis_title_size: f32,
}

impl ChartPalette {
    /// 从当前活跃 [`Theme`] 与明暗外观响应式推导一套和谐的图表色板与字号。
    pub fn from_theme() -> Self {
        let p = palette();
        let m = reactive_metrics();
        let dark = p.background.is_dark();
        let series = build_harmonic_series(p.accent, dark);
        let bare = aureole::theme::is_unstyled();
        let bar_radius = if m.radius <= 0.0 {
            0.0
        } else {
            (m.radius * 0.65).clamp(2.0, 7.0)
        };
        Self {
            series,
            grid: if bare { Color::TRANSPARENT } else if dark { Color::rgba(255, 255, 255, 0.075) } else { Color::rgba(15, 23, 42, 0.07) },
            axis: if dark { Color::rgba(255, 255, 255, 0.16) } else { Color::rgba(15, 23, 42, 0.15) },
            label: p.muted,
            crosshair: if dark { Color::rgba(255, 255, 255, 0.28) } else { Color::rgba(15, 23, 42, 0.26) },
            bar_track: if bare { Color::TRANSPARENT } else if dark { Color::rgba(255, 255, 255, 0.035) } else { Color::rgba(15, 23, 42, 0.035) },
            surface: p.surface,
            text: p.text,
            mark: p.warning,
            bull: p.success,
            bear: p.danger,
            bar_radius,
            tick_font_size: (m.small_font_size - 1.0).clamp(10.0, 13.0),
            axis_title_size: m.small_font_size.clamp(11.0, 14.0),
        }
    }

    /// 当前主题色板；给了 `series` 就换掉系列配色。
    pub(crate) fn themed(series: Option<&Vec<Color>>) -> Self {
        let pal = Self::from_theme();
        match series {
            Some(colors) => pal.with_series(colors.clone()),
            None => pal,
        }
    }

    /// 替换多系列配色列表。
    pub fn with_series(mut self, colors: impl Into<Vec<Color>>) -> Self {
        let colors = colors.into();
        if !colors.is_empty() {
            self.series = colors;
        }
        self
    }

    /// 按系列序号循环取色。
    pub fn color_at(&self, index: usize) -> Color {
        if self.series.is_empty() {
            Color::hex(0x2563eb)
        } else {
            self.series[index % self.series.len()]
        }
    }
}

/// 以主题主强调色为第一序列，在 Oklab 感知均匀色轮上构造 8 个高区分度、浅深色分别调校的和谐配色。
fn build_harmonic_series(accent: Color, dark: bool) -> Vec<Color> {
    // 精选 8 组基准色相角（度），覆盖青碧、蓝、橙琥珀、紫、珊瑚红、翠绿、玫瑰粉、靛蓝
    const CANDIDATE_HUES: [f32; 9] = [182.0, 32.0, 274.0, 148.0, 352.0, 224.0, 62.0, 312.0, 200.0];
    let lab = accent.to_oklab();
    let accent_chroma = (lab[1] * lab[1] + lab[2] * lab[2]).sqrt();
    let accent_hue = lab[2].atan2(lab[1]).to_degrees().rem_euclid(360.0);

    // 深色背景下略提亮过暗的强调色（如墨黑），保持图表线条清晰可见
    let primary = if dark && lab[0] < 0.52 {
        Color::from_oklab([0.70, lab[1] * 0.9, lab[2] * 0.9, 1.0])
    } else if !dark && lab[0] > 0.78 {
        Color::from_oklab([0.52, lab[1], lab[2], 1.0])
    } else {
        accent
    };

    let target_l = if dark { 0.72 } else { 0.59 };
    let target_c = if dark { 0.135 } else { 0.15 };

    let mut out = Vec::with_capacity(8);
    out.push(primary);
    for &hue in &CANDIDATE_HUES {
        if out.len() >= 8 {
            break;
        }
        // 主色有明显色相时，跳过与主色过于接近的候选色相（< 28°）
        if accent_chroma > 0.04 {
            let diff = ((hue - accent_hue + 540.0).rem_euclid(360.0) - 180.0).abs();
            if diff < 28.0 {
                continue;
            }
        }
        let rad = hue.to_radians();
        // 暖黄与翠绿微调明度，保证白底/黑底对比度均衡
        let l = if (45.0..=110.0).contains(&hue) {
            if dark { 0.76 } else { 0.62 }
        } else {
            target_l
        };
        let c = if (45.0..=110.0).contains(&hue) { target_c * 0.92 } else { target_c };
        out.push(Color::from_oklab([l, c * rad.cos(), c * rad.sin(), 1.0]));
    }
    out
}

/// 图表根容器：竖向排布标题、图例、画布主体与可选缩放滑块。
pub static ROOT: Part = Part::new("charts.root", |m: &Metrics| {
    Style::new().gap(density_lerp(m, 6.0, 10.0)).min_width(0).min_height(0)
});

/// 图表头部区域（包含主标题、副标题与顶置图例）。
pub static HEADER: Part = Part::new("charts.header", |m: &Metrics| {
    Style::new().gap(density_lerp(m, 2.0, 4.0)).min_width(0)
});

/// 图表主标题文字。
pub static TITLE: Part = Part::new("charts.title", |m: &Metrics| {
    Style::new().font_size((m.font_size + 1.0).max(13.0)).font_weight(600.0).color(tone(|p| p.text))
});

/// 图表副标题说明文字。
pub static SUBTITLE: Part = Part::new("charts.subtitle", |m: &Metrics| {
    Style::new().font_size(m.small_font_size).color(tone(|p| p.muted))
});

/// 图例容器行（自动换行，支持顶部或底部排布）。
pub static LEGEND: Part = Part::new("charts.legend", |m: &Metrics| {
    Style::new().gap(density_lerp(m, 6.0, 10.0)).align(Align::Center).wrap(true)
});

/// 单个可交互图例项（支持点击开关与悬停高亮联动）。
pub static LEGEND_ITEM: Part = Part::new("charts.legend.item", |m: &Metrics| {
    let h = density_lerp(m, 22.0, 26.0).round();
    Style::new()
        .height(h)
        .padding_x(density_lerp(m, 6.0, 8.0).round())
        .gap(6)
        .radius(scaled_radius(m, h))
        .align(Align::Center)
        .font_size(m.small_font_size)
        .color(tone(|p| p.text))
        .hovered(|s| s.background(tone(|p| p.fill)))
        .disabled(|s| s.opacity(0.42).color(tone(|p| p.muted)))
});

/// 悬停数据浮卡（Tooltip）外框：无边框通透浮层，自带柔和阴影与圆角。
pub static TOOLTIP: Part = Part::new("charts.tooltip", |m: &Metrics| {
    let shadow = m.overlay_shadow;
    let r = if m.panel_radius > 0.0 { m.panel_radius.min(10.0) } else { 0.0 };
    Style::new()
        .padding_x(density_lerp(m, 10.0, 12.0).round())
        .padding_y(density_lerp(m, 7.0, 9.0).round())
        .gap(4)
        .radius(r)
        .background(tone(|p| p.surface))
        .shadow(shadow)
}).unstyled(|s, _| s.background(tone(|p| p.surface)).color(tone(|p| p.text)));

/// 悬停数据浮卡的头部标题（当前 X 类目或时间戳）。
pub static TOOLTIP_TITLE: Part = Part::new("charts.tooltip.title", |m: &Metrics| {
    Style::new().font_size(m.small_font_size).font_weight(600.0).color(tone(|p| p.text))
});

/// 悬停数据浮卡内的系列名文字。
pub static TOOLTIP_LABEL: Part = Part::new("charts.tooltip.label", |m: &Metrics| {
    Style::new().font_size(m.small_font_size).color(tone(|p| p.muted))
});

/// 悬停数据浮卡内的数值文字。
pub static TOOLTIP_VALUE: Part = Part::new("charts.tooltip.value", |m: &Metrics| {
    Style::new().font_size(m.small_font_size).font_weight(600.0).color(tone(|p| p.text))
});

/// 底部缩略范围滑块（DataZoom）外轨容器。
pub static ZOOM_TRACK: Part = Part::new("charts.zoom.track", |m: &Metrics| {
    let h = density_lerp(m, 26.0, 32.0).round();
    Style::new()
        .height(h)
        .radius(scaled_radius(m, h).min(8.0))
        .background(tone(|p| p.fill))
        .border(1, tone(|p| p.line))
        .clip(true)
});

/// 底部缩略范围滑块的选中可视窗口高亮区。
pub static ZOOM_SELECTION: Part = Part::new("charts.zoom.selection", |_| {
    Style::new()
        .background(tone(|p| p.accent.with_alpha(0.14)))
        .border(1, tone(|p| p.accent.with_alpha(0.55)))
}).unstyled(|s, _| s.border(1, tone(|p| p.text)));

/// 底部缩略范围滑块左右边缘拖拽手柄。
pub static ZOOM_HANDLE: Part = Part::new("charts.zoom.handle", |m: &Metrics| {
    let r = if m.radius > 0.0 { 3.0 } else { 0.0 };
    Style::new()
        .width(8)
        .radius(r)
        .background(tone(|p| p.surface))
        .border(1, tone(|p| p.accent))
        .hovered(|s| s.background(tone(|p| p.accent_soft)))
}).unstyled(|s, _| s.background(tone(|p| p.muted)).hovered(|s| s.background(tone(|p| p.text))));

/// 环形图中心默认指标区容器。
pub static PIE_CENTER: Part = Part::new("charts.pie.center", |_| {
    Style::new().align(Align::Center).justify(Justify::Center).gap(2)
});

/// 热力图连续色阶图例条（VisualMap）外容器。
pub static VISUAL_MAP: Part = Part::new("charts.visual_map", |m: &Metrics| {
    Style::new().gap(8).align(Align::Center).font_size(m.small_font_size).color(tone(|p| p.muted))
});

/// 仪表盘中心主读数文字样式。
pub static GAUGE_VALUE: Part = Part::new("charts.gauge.value", |m: &Metrics| {
    Style::new()
        .font_size((m.font_size * 1.9).clamp(22.0, 32.0))
        .font_weight(700.0)
        .color(tone(|p| p.text))
});

/// 仪表盘中心副标题说明文字样式。
pub static GAUGE_LABEL: Part = Part::new("charts.gauge.label", |m: &Metrics| {
    Style::new().font_size(m.small_font_size).color(tone(|p| p.muted))
});

/// 层级下钻面包屑导航栏容器（用于矩形树图与旭日图）。
pub static BREADCRUMB: Part = Part::new("charts.breadcrumb", |m: &Metrics| {
    Style::new().gap(density_lerp(m, 3.0, 5.0)).align(Align::Center).wrap(true)
});

/// 层级下钻面包屑单个可点击路径项。
pub static BREADCRUMB_ITEM: Part = Part::new("charts.breadcrumb.item", |m: &Metrics| {
    let h = density_lerp(m, 22.0, 26.0).round();
    Style::new()
        .height(h)
        .padding_x(density_lerp(m, 7.0, 9.0).round())
        .radius(scaled_radius(m, h))
        .align(Align::Center)
        .font_size(m.small_font_size)
        .color(tone(|p| p.muted))
        .hovered(|s| s.background(tone(|p| p.fill)).color(tone(|p| p.text)))
});

/// 无数据时的空态占位容器。
pub static EMPTY: Part = Part::new("charts.empty", |m: &Metrics| {
    Style::new()
        .align(Align::Center)
        .justify(Justify::Center)
        .font_size(m.small_font_size)
        .color(tone(|p| p.muted))
});

#[cfg(feature = "3d")]
fn overlay(s: Style, _: &Metrics) -> Style {
    s.background(tone(|p| p.surface)).color(tone(|p| p.text))
}

/// 三维图表的视角按钮。
#[cfg(feature = "3d")]
pub static CAMERA_ACTION: Part = Part::new("charts.camera.action", |_| {
    Style::new().radius(5).hovered(|s| s.background(tone(|p| {
        if p.background.is_dark() { Color::rgba(255, 255, 255, 0.10) } else { Color::rgba(15, 23, 42, 0.07) }
    })))
});

/// 三维图表的悬浮视角工具栏。
#[cfg(feature = "3d")]
pub static CAMERA_TOOLBAR: Part = Part::new("charts.camera.toolbar", |_| {
    Style::new()
        .radius(8)
        .background(tone(|p| if p.background.is_dark() { Color::rgba(28, 28, 30, 0.82) } else { Color::rgba(255, 255, 255, 0.86) }))
        .border(1.0, tone(|p| if p.background.is_dark() { Color::rgba(255, 255, 255, 0.10) } else { Color::rgba(15, 23, 42, 0.09) }))
}).unstyled(overlay);

/// 三维图表的连续色阶图例面板。
#[cfg(feature = "3d")]
pub static COLORBAR: Part = Part::new("charts.colorbar", |_| {
    Style::new()
        .radius(7)
        .background(tone(|p| if p.background.is_dark() { Color::rgba(28, 28, 30, 0.78) } else { Color::rgba(255, 255, 255, 0.82) }))
        .border(1.0, tone(|p| if p.background.is_dark() { Color::rgba(255, 255, 255, 0.08) } else { Color::rgba(15, 23, 42, 0.08) }))
}).unstyled(overlay);
