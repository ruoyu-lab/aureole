//! 迷你趋势图（[`Sparkline`]）：无坐标轴、紧凑利落的微型折线 / 面积 / 柱状趋势图，
//! 专为表格单元格、指标卡片与状态栏设计，支持悬停高亮当前点。

use std::rc::Rc;

use aureole::prelude::*;
use aureole::{Cursor, ElementMethods, Gradient, PointerEvent, Rect, Role, Stroke, View, canvas, deg, signal};

use crate::anim::{MountIntro, ease_out_cubic, ease_out_quart, stagger_t};
use crate::curve::{build_area_path, build_line_path, rounded_bar_path};
use crate::data::CurveStyle;
use crate::parts::{self, ChartPalette};
use crate::scale::format_compact_number;

type SparkSource = Rc<dyn Fn() -> Vec<f64>>;
type SparkHoverFn = Rc<dyn Fn(Option<(usize, f64)>)>;

/// 迷你趋势图的视觉形态。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum SparklineKind {
    /// 折线（默认）。
    #[default]
    Line,
    /// 带柔淡渐变底的面积趋势图。
    Area,
    /// 微型柱状图。
    Bar,
}

/// 创建迷你趋势图构建器。
pub fn sparkline(values: impl IntoSparkSource) -> Sparkline {
    Sparkline::new(values)
}

/// 可转换为迷你趋势图数值序列的数据源。
pub trait IntoSparkSource {
    /// 转换为内部数据源闭包。
    fn into_spark_source(self) -> SparkSource;
}

impl IntoSparkSource for Vec<f64> {
    fn into_spark_source(self) -> SparkSource {
        let rc = Rc::new(self);
        Rc::new(move || (*rc).clone())
    }
}

impl<const N: usize> IntoSparkSource for [f64; N] {
    fn into_spark_source(self) -> SparkSource {
        self.to_vec().into_spark_source()
    }
}

impl<F: Fn() -> Vec<f64> + 'static> IntoSparkSource for F {
    fn into_spark_source(self) -> SparkSource {
        Rc::new(self)
    }
}

/// 迷你趋势图构建器（默认 `120 × 32`，可直接通过 `.size(..)` 调整以嵌入表格行或卡片）。
pub struct Sparkline {
    source: SparkSource,
    kind: SparklineKind,
    curve: CurveStyle,
    color: Option<Color>,
    line_width: f32,
    show_end_dot: bool,
    interactive: bool,
    animated: bool,
    on_hover: Option<SparkHoverFn>,
    after: Vec<Box<dyn FnOnce(Element) -> Element>>,
}

impl Sparkline {
    /// 创建迷你趋势图（默认柔和面积或折线）。
    pub fn new(values: impl IntoSparkSource) -> Self {
        Self {
            source: values.into_spark_source(),
            kind: SparklineKind::Area,
            curve: CurveStyle::Smooth,
            color: None,
            line_width: 1.75,
            show_end_dot: true,
            interactive: true,
            animated: true,
            on_hover: None,
            after: Vec::new(),
        }
    }

    /// 设置形态（折线 / 面积 / 柱状）。
    pub fn kind(mut self, kind: SparklineKind) -> Self {
        self.kind = kind;
        self
    }

    /// 设置曲线风格（直线 / 平滑 / 阶梯）。
    pub fn curve(mut self, curve: CurveStyle) -> Self {
        self.curve = curve;
        self
    }

    /// 指定颜色（`None` 时跟随当前主题主强调色）。
    pub fn color(mut self, color: Color) -> Self {
        self.color = Some(color);
        self
    }

    /// 设置线宽。
    pub fn line_width(mut self, width: f32) -> Self {
        self.line_width = width.clamp(0.75, 4.0);
        self
    }

    /// 是否在末端绘制强调圆点。
    pub fn show_end_dot(mut self, show: bool) -> Self {
        self.show_end_dot = show;
        self
    }

    /// 开关指针悬停联动（默认开启）。
    pub fn interactive(mut self, enabled: bool) -> Self {
        self.interactive = enabled;
        self
    }

    /// 开关入场展开动效（默认开启；系统启用「减少动态效果」时自动跳过）。
    pub fn animated(mut self, animated: bool) -> Self {
        self.animated = animated;
        self
    }

    /// 订阅悬停点变化 `(index, value)`，方便在卡片旁同步显示精确数值。
    pub fn on_hover(mut self, f: impl Fn(Option<(usize, f64)>) + 'static) -> Self {
        self.on_hover = Some(Rc::new(f));
        self
    }

    /// 构建最终 [`Element`]。
    pub fn build(self) -> Element {
        let intro = MountIntro::new(self.animated, 480);
        let hovered_idx = signal(None::<usize>);
        let bounds = signal(Rect::default());
        let source_draw = Rc::clone(&self.source);
        let source_move = Rc::clone(&self.source);
        let source_a11y = Rc::clone(&self.source);
        let kind = self.kind;
        let curve = self.curve;
        let color_ov = self.color;
        let line_width = self.line_width;
        let show_end_dot = self.show_end_dot;
        let interactive = self.interactive;
        let on_hover = self.on_hover;

        let intro_draw = intro.clone();
        let draw = canvas(move |cx| {
            let [w, h] = cx.size();
            if w < 10.0 || h < 8.0 {
                return;
            }
            let values = source_draw();
            let valid: Vec<f64> = values.iter().copied().filter(|v| v.is_finite()).collect();
            if valid.is_empty() {
                return;
            }
            let pal = ChartPalette::from_theme();
            let col = color_ov.unwrap_or_else(|| pal.color_at(0));
            let hi_idx = hovered_idx.get();
            let raw_intro = intro_draw.raw();

            let (mut lo, mut hi) = (f64::INFINITY, f64::NEG_INFINITY);
            for &v in &valid {
                lo = lo.min(v);
                hi = hi.max(v);
            }
            if kind == SparklineKind::Bar {
                lo = lo.min(0.0);
                hi = hi.max(0.0);
            }
            let span = (hi - lo).max(1e-9);
            let pad_x = 3.0_f32;
            let pad_y = 3.5_f32;
            let iw = (w - pad_x * 2.0).max(2.0);
            let ih = (h - pad_y * 2.0).max(2.0);

            match kind {
                SparklineKind::Bar => {
                    let n = values.len().max(1);
                    let gap = if n > 1 { (iw / (n as f32) * 0.22).clamp(1.0, 3.0) } else { 0.0 };
                    let bw = ((iw - gap * (n.saturating_sub(1) as f32)) / (n as f32)).max(1.5);
                    let base_y = pad_y + ((hi - 0.0) / span) as f32 * ih;
                    let r = (parts::reactive_metrics().radius * 0.4).clamp(0.0, bw * 0.45);
                    for (i, &v) in values.iter().enumerate() {
                        if !v.is_finite() {
                            continue;
                        }
                        let t = ease_out_quart(stagger_t(raw_intro, i, n, 0.35));
                        let x = pad_x + (i as f32) * (bw + gap);
                        let target_y = pad_y + ((hi - v) / span) as f32 * ih;
                        let y = base_y + (target_y - base_y) * t;
                        let (top, bh) = (y.min(base_y), (y - base_y).abs());
                        if bh < 0.5 {
                            continue;
                        }
                        let c = match hi_idx {
                            Some(hi_i) if hi_i != i => col.with_alpha(0.32),
                            _ => col,
                        };
                        let radii = if y <= base_y { [r, r, 0.0, 0.0] } else { [0.0, 0.0, r, r] };
                        if r > 0.25 {
                            cx.fill_path(&rounded_bar_path(x, top, bw, bh, radii), c);
                        } else {
                            cx.fill_rect(x, top, bw, bh, c);
                        }
                    }
                }
                SparklineKind::Line | SparklineKind::Area => {
                    let reveal = ease_out_cubic(raw_intro);
                    let n = values.len();
                    let denom = (n.saturating_sub(1).max(1)) as f32;
                    let pts: Vec<[f32; 2]> = values
                        .iter()
                        .enumerate()
                        .filter(|(_, v)| v.is_finite())
                        .map(|(i, &v)| {
                            let x = pad_x + ((i as f32) / denom) * iw;
                            let y = pad_y + ((hi - v) / span) as f32 * ih;
                            [x, y]
                        })
                        .collect();
                    if reveal < 0.999 {
                        cx.save();
                        cx.clip_rect(0.0, 0.0, w * reveal, h);
                    }
                    if pts.len() >= 2 {
                        if kind == SparklineKind::Area {
                            let bot: Vec<[f32; 2]> = pts.iter().map(|p| [p[0], h - pad_y + 1.0]).collect();
                            let area = build_area_path(&pts, &bot, curve);
                            let grad = Gradient::linear(deg(180), [(0.0, col.with_alpha(0.24)), (1.0, col.with_alpha(0.01))]);
                            cx.fill_path(&area, grad);
                        }
                        let stroke = Stroke::new(line_width).round();
                        if curve == CurveStyle::Linear {
                            cx.polyline(&pts, stroke, col);
                        } else {
                            cx.stroke_path(&build_line_path(&pts, curve), stroke, col);
                        }
                    }
                    if reveal < 0.999 {
                        cx.restore();
                    }
                    let focus_pt = hi_idx
                        .and_then(|i| values.get(i).filter(|v| v.is_finite()).map(|&v| [pad_x + ((i as f32) / denom) * iw, pad_y + ((hi - v) / span) as f32 * ih]))
                        .or_else(|| if show_end_dot && reveal >= 0.95 { pts.last().copied() } else { None });
                    if let Some(pt) = focus_pt {
                        if hi_idx.is_some() {
                            cx.fill_circle(pt[0], pt[1], 5.5, col.with_alpha(0.22));
                        }
                        cx.fill_circle(pt[0], pt[1], 2.75, pal.surface);
                        cx.stroke_circle(pt[0], pt[1], 2.75, 1.6, col);
                    }
                }
            }
        })
        .position(px(0.0), px(0.0))
        .full_size(true);

        let on_hover_move = on_hover.clone();
        let on_hover_leave = on_hover;
        let intro_mount = intro;

        let el = rect()
            .name("charts:sparkline")
            .size(120, 32)
            .report_bounds(bounds)
            .on_mount(move || intro_mount.start())
            .accessibility_role(Role::Image)
            .accessibility_name(move || {
                let vals = source_a11y();
                match vals.last().copied().filter(|v| v.is_finite()) {
                    Some(v) => format!("趋势图，最新值 {}", format_compact_number(v)),
                    None => "趋势图".to_owned(),
                }
            })
            .cursor(if interactive { Cursor::Crosshair } else { Cursor::Default })
            .on_pointer_move(move |e: &PointerEvent| {
                if !interactive {
                    return;
                }
                let vals = source_move();
                if vals.is_empty() {
                    return;
                }
                let w = bounds.get_untracked().width.max(1.0);
                let ratio = ((e.position[0] - 3.0) / (w - 6.0).max(1.0)).clamp(0.0, 1.0);
                let idx = ((ratio * (vals.len().saturating_sub(1) as f32)).round() as usize).min(vals.len() - 1);
                if hovered_idx.get_untracked() != Some(idx) {
                    hovered_idx.set(Some(idx));
                    if let Some(cb) = &on_hover_move {
                        cb(vals.get(idx).copied().filter(|v| v.is_finite()).map(|v| (idx, v)));
                    }
                }
            })
            .on_pointer_leave(move |_: &PointerEvent| {
                if hovered_idx.get_untracked().is_some() {
                    hovered_idx.set(None);
                    if let Some(cb) = &on_hover_leave {
                        cb(None);
                    }
                }
            })
            .child(draw);

        self.after.into_iter().fold(el, |e, f| f(e))
    }
}

impl ElementMethods for Sparkline {
    fn element(mut self, f: impl FnOnce(Element) -> Element + 'static) -> Self {
        self.after.push(Box::new(f));
        self
    }
}

impl View for Sparkline {
    fn into_element(self) -> Element {
        self.build()
    }
}
