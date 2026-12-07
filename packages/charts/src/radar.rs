//! 雷达图视图（[`RadarChart`]）：支持多边形 / 圆形蛛网、多系列半透明对比、120Hz 径向双向显现/收起、
//! 维度悬停对比浮卡、交互图例、键盘遍历与矢量 SVG 导出。

use std::cell::RefCell;
use std::f32::consts::{FRAC_PI_2, TAU};
use std::rc::Rc;

use aureole::prelude::*;
use aureole::{
    Canvas, CanvasTextStyle, Cursor, ElementMethods, Key, KeyEvent, NamedKey, PointerEvent, Rect, Role, Stroke,
    VectorPath, View, canvas, effect, memo, signal, untracked,
};

use crate::anim::{AnimLoop, RevealTrack, clock_secs, ease_out_cubic, ease_out_quart, exp_approach};
use crate::export::SvgBuilder;
use crate::legend::{LegendEntry, LegendPosition, build_legend};
use crate::parts::{self, ChartPalette};
use crate::scale::format_precise_number;
use crate::state::{ChartHover, ChartHoverItem, RadarState};
use crate::tooltip::{TooltipViewFn, build_tooltip_layer};

/// 雷达图自定义画布叠加层回调（第 3 层扩展接口）。
pub type RadarOverlayDrawFn = Rc<dyn Fn(&mut Canvas, &RadarLayout)>;

type RadarSource = Rc<dyn Fn() -> Vec<RadarSeries>>;

/// 雷达图背景网格形态。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum RadarShape {
    /// 正多边形蛛网（默认）。
    #[default]
    Polygon,
    /// 同心圆网格。
    Circle,
}

/// 雷达图单个指标维度定义。
#[derive(Clone, Debug, PartialEq)]
pub struct RadarIndicator {
    /// 维度名称（显示在最外圈顶点旁）。
    pub name: String,
    /// 该维度最小值（默认 `0.0`）。
    pub min: f64,
    /// 该维度最大值（外圈满分）。
    pub max: f64,
    /// 可选单位后缀（用于 Tooltip 展示）。
    pub unit: String,
}

impl RadarIndicator {
    /// 创建雷达维度指标（默认下限 `0.0`）。
    pub fn new(name: impl Into<String>, max: f64) -> Self {
        Self { name: name.into(), min: 0.0, max: if max.is_finite() && max > 0.0 { max } else { 100.0 }, unit: String::new() }
    }

    /// 指定维度下限。
    pub fn min(mut self, min: f64) -> Self {
        self.min = min;
        self
    }

    /// 设置单位后缀。
    pub fn unit(mut self, unit: impl Into<String>) -> Self {
        self.unit = unit.into();
        self
    }

    /// 将原始值归一化到 `[0.0, 1.0]`。
    #[inline]
    pub fn normalize(&self, value: f64) -> f32 {
        let span = (self.max - self.min).abs();
        if !value.is_finite() || span <= 1e-12 {
            0.0
        } else {
            ((value - self.min) / (self.max - self.min)).clamp(0.0, 1.0) as f32
        }
    }
}

/// 雷达图单条对比系列。
#[derive(Clone, Debug, PartialEq)]
pub struct RadarSeries {
    /// 系列名称。
    pub name: String,
    /// 按指标顺序排列的各维度数值。
    pub values: Vec<f64>,
    /// 可选显式颜色（`None` 时自动从当前主题色板分配）。
    pub color: Option<Color>,
    /// 填充区域不透明度（默认 `0.20`）。
    pub fill_opacity: f32,
    /// 轮廓线宽（默认 `2.0`）。
    pub line_width: f32,
    /// 是否绘制顶点圆点（默认开启）。
    pub show_points: bool,
}

impl RadarSeries {
    /// 创建雷达对比系列。
    pub fn new(name: impl Into<String>, values: impl IntoIterator<Item = f64>) -> Self {
        Self {
            name: name.into(),
            values: values.into_iter().collect(),
            color: None,
            fill_opacity: 0.20,
            line_width: 2.0,
            show_points: true,
        }
    }

    /// 指定显式颜色。
    pub fn color(mut self, color: Color) -> Self {
        self.color = Some(color);
        self
    }

    /// 设置多边形填充不透明度（`0.0..=1.0`）。
    pub fn fill_opacity(mut self, opacity: f32) -> Self {
        self.fill_opacity = opacity.clamp(0.0, 1.0);
        self
    }

    /// 设置轮廓线宽。
    pub fn line_width(mut self, width: f32) -> Self {
        self.line_width = width.clamp(0.75, 6.0);
        self
    }

    /// 是否常驻绘制各维度顶点圆点。
    pub fn show_points(mut self, show: bool) -> Self {
        self.show_points = show;
        self
    }
}

/// 可转换为雷达系列数据源的类型（静态集合或响应式闭包）。
pub trait IntoRadarSource {
    /// 转换为内部统一数据源闭包。
    fn into_radar_source(self) -> RadarSource;
}

impl IntoRadarSource for Vec<RadarSeries> {
    fn into_radar_source(self) -> RadarSource {
        let rc = Rc::new(self);
        Rc::new(move || (*rc).clone())
    }
}

impl<const N: usize> IntoRadarSource for [RadarSeries; N] {
    fn into_radar_source(self) -> RadarSource {
        self.to_vec().into_radar_source()
    }
}

impl<F: Fn() -> Vec<RadarSeries> + 'static> IntoRadarSource for F {
    fn into_radar_source(self) -> RadarSource {
        Rc::new(self)
    }
}

/// 雷达图单个指标轴的几何求解结果。
#[derive(Clone, Debug, PartialEq)]
pub struct RadarAxisLayout {
    /// 维度序号。
    pub index: usize,
    /// 射线弧度（`-PI/2` 为正上方，顺时针等分）。
    pub angle: f32,
    /// 外圈顶点坐标。
    pub tip: [f32; 2],
    /// 外侧标签锚点坐标。
    pub label_pos: [f32; 2],
    /// 标签水平对齐方式（按象限自动推导防裁切）。
    pub align_h: Align,
    /// 标签竖直对齐方式。
    pub align_v: Align,
}

/// 雷达图完整几何排版解（公开给第 3 层自定义叠加与无头交互）。
#[derive(Clone, Debug, PartialEq)]
pub struct RadarLayout {
    /// 画布宽高。
    pub canvas_size: [f32; 2],
    /// 中心坐标。
    pub center: [f32; 2],
    /// 外圈半径。
    pub radius: f32,
    /// 同心网格分段层数。
    pub split_number: usize,
    /// 网格形态（多边形 / 圆形）。
    pub shape: RadarShape,
    /// 各维度轴布局解。
    pub axes: Vec<RadarAxisLayout>,
}

impl RadarLayout {
    /// 将第 `axis_idx` 个维度上的归一化比例 `ratio`（`0.0..=1.0`）映射为画布坐标。
    #[inline]
    pub fn point_for(&self, axis_idx: usize, ratio: f32) -> [f32; 2] {
        let Some(ax) = self.axes.get(axis_idx) else {
            return self.center;
        };
        let r = self.radius * ratio.clamp(0.0, 1.0);
        let (sin_a, cos_a) = ax.angle.sin_cos();
        [self.center[0] + r * cos_a, self.center[1] + r * sin_a]
    }
}

/// 求解雷达图几何与四象限防裁切标签位置。
pub fn solve_radar(
    canvas_size: [f32; 2],
    indicators: &[RadarIndicator],
    split_number: usize,
    shape: RadarShape,
) -> RadarLayout {
    let [w, h] = [canvas_size[0].max(80.0), canvas_size[1].max(80.0)];
    let cx = (w * 0.5).round();
    let cy = (h * 0.5).round();
    let pad_x = (w * 0.20).clamp(48.0, 96.0);
    let pad_y = 32.0_f32;
    let radius = (((w - pad_x * 2.0).max(40.0)).min((h - pad_y * 2.0).max(40.0)) * 0.5).max(16.0);
    let n = indicators.len();
    let mut axes = Vec::with_capacity(n);

    for i in 0..n {
        let angle = -FRAC_PI_2 + TAU * (i as f32) / (n.max(1) as f32);
        let (sin_a, cos_a) = angle.sin_cos();
        let tip = [cx + radius * cos_a, cy + radius * sin_a];
        let lbl_r = radius + 14.0;
        let label_pos = [cx + lbl_r * cos_a, cy + lbl_r * sin_a];
        let align_h = if cos_a.abs() < 0.22 {
            Align::Center
        } else if cos_a > 0.0 {
            Align::Start
        } else {
            Align::End
        };
        let align_v = if sin_a < -0.65 {
            Align::End
        } else if sin_a > 0.65 {
            Align::Start
        } else {
            Align::Center
        };
        axes.push(RadarAxisLayout { index: i, angle, tip, label_pos, align_h, align_v });
    }

    RadarLayout {
        canvas_size: [w, h],
        center: [cx, cy],
        radius,
        split_number: split_number.clamp(2, 8),
        shape,
        axes,
    }
}

/// 创建雷达图构建器。
pub fn radar_chart(
    indicators: impl IntoIterator<Item = RadarIndicator>,
    series: impl IntoRadarSource,
) -> RadarChart {
    RadarChart::new(indicators, series)
}

struct RadarSnapshot {
    layout: RadarLayout,
    series: Vec<RadarSeries>,
    visible: Vec<bool>,
    palette: ChartPalette,
}

#[derive(Default)]
struct RadarAnimState {
    mounted: bool,
    reveals: Vec<RevealTrack>,
    series_alpha: Vec<f32>,
    target_alpha: Vec<f32>,
    last_time: f64,
    initialized: bool,
}

/// 雷达图构建器（实现 [`View`] 与 [`ElementMethods`]，支持三层定制）。
pub struct RadarChart {
    indicators: Vec<RadarIndicator>,
    source: RadarSource,
    title: Option<String>,
    subtitle: Option<String>,
    shape: RadarShape,
    split_number: usize,
    legend: LegendPosition,
    interactive: bool,
    animated: bool,
    palette: Option<Vec<Color>>,
    state: Option<RadarState>,
    empty_text: String,
    tooltip_view: Option<TooltipViewFn>,
    overlay_draw: Option<RadarOverlayDrawFn>,
    root_style: Style,
    legend_style: Style,
    legend_item_style: Style,
    tooltip_style: Style,
    after: Vec<Box<dyn FnOnce(Element) -> Element>>,
}

impl RadarChart {
    /// 创建雷达图构建器。
    pub fn new(indicators: impl IntoIterator<Item = RadarIndicator>, series: impl IntoRadarSource) -> Self {
        Self {
            indicators: indicators.into_iter().collect(),
            source: series.into_radar_source(),
            title: None,
            subtitle: None,
            shape: RadarShape::Polygon,
            split_number: 4,
            legend: LegendPosition::Top,
            interactive: true,
            animated: true,
            palette: None,
            state: None,
            empty_text: "暂无雷达数据".to_owned(),
            tooltip_view: None,
            overlay_draw: None,
            root_style: Style::new(),
            legend_style: Style::new(),
            legend_item_style: Style::new(),
            tooltip_style: Style::new(),
            after: Vec::new(),
        }
    }

    /// 设置主标题。
    pub fn title(mut self, title: impl Into<String>) -> Self {
        self.title = Some(title.into());
        self
    }

    /// 设置副标题。
    pub fn subtitle(mut self, subtitle: impl Into<String>) -> Self {
        self.subtitle = Some(subtitle.into());
        self
    }

    /// 设置蛛网形态（多边形 / 同心圆）。
    pub fn shape(mut self, shape: RadarShape) -> Self {
        self.shape = shape;
        self
    }

    /// 设置同心网格环数（默认 `4`）。
    pub fn split_number(mut self, count: usize) -> Self {
        self.split_number = count.clamp(2, 8);
        self
    }

    /// 设置图例位置。
    pub fn legend(mut self, position: LegendPosition) -> Self {
        self.legend = position;
        self
    }

    /// 开关指针悬停与键盘遍历交互。
    pub fn interactive(mut self, enabled: bool) -> Self {
        self.interactive = enabled;
        self
    }

    /// 开关 120Hz 双向径向绽放动效。
    pub fn animated(mut self, animated: bool) -> Self {
        self.animated = animated;
        self
    }

    /// 自定义多系列配色板。
    pub fn palette(mut self, colors: impl Into<Vec<Color>>) -> Self {
        let c = colors.into();
        if !c.is_empty() {
            self.palette = Some(c);
        }
        self
    }

    /// 传入外部无头交互状态 [`RadarState`]。
    pub fn state(mut self, state: RadarState) -> Self {
        self.state = Some(state);
        self
    }

    /// 自定义悬停浮卡内容插槽。
    pub fn tooltip_view(mut self, view: impl Fn(&ChartHover) -> Element + 'static) -> Self {
        self.tooltip_view = Some(Rc::new(view));
        self
    }

    /// 自定义画布叠加绘制钩子（第 3 层扩展）。
    pub fn overlay_draw(mut self, draw: impl Fn(&mut Canvas, &RadarLayout) + 'static) -> Self {
        self.overlay_draw = Some(Rc::new(draw));
        self
    }

    /// 局部覆盖根容器样式。
    pub fn style(mut self, style: &Style) -> Self {
        self.root_style = self.root_style.extend(style);
        self
    }

    /// 局部覆盖图例容器样式。
    pub fn legend_style(mut self, style: &Style) -> Self {
        self.legend_style = self.legend_style.extend(style);
        self
    }

    /// 局部覆盖单个图例项样式。
    pub fn legend_item_style(mut self, style: &Style) -> Self {
        self.legend_item_style = self.legend_item_style.extend(style);
        self
    }

    /// 局部覆盖悬停浮卡样式。
    pub fn tooltip_style(mut self, style: &Style) -> Self {
        self.tooltip_style = self.tooltip_style.extend(style);
        self
    }

    /// 构建最终 [`Element`]。
    pub fn build(self) -> Element {
        let state = self.state.unwrap_or_default();
        let indicators = Rc::new(self.indicators);
        let data_loop = AnimLoop::new(self.animated);
        let anim_state: Rc<RefCell<RadarAnimState>> = Rc::new(RefCell::new(RadarAnimState::default()));
        let snapshot: Rc<RefCell<Option<RadarSnapshot>>> = Rc::new(RefCell::new(None));
        let stage_bounds = signal(Rect::default());

        let shape = self.shape;
        let split_number = self.split_number;
        let interactive = self.interactive;
        let animated = self.animated;
        let palette_override = self.palette;

        let kick = |anim_ref: &Rc<RefCell<RadarAnimState>>, loop_ref: &AnimLoop| {
            let step_ref = Rc::clone(anim_ref);
            loop_ref.ensure_running(move || {
                let mut st = step_ref.borrow_mut();
                let t_now = clock_secs();
                let dt = ((t_now - st.last_time) as f32).clamp(0.0, 0.05);
                st.last_time = t_now;
                let mut moving = false;
                for tr in &mut st.reveals {
                    moving |= tr.step(t_now);
                }
                for i in 0..st.series_alpha.len().min(st.target_alpha.len()) {
                    let (na, m) = exp_approach(st.series_alpha[i], st.target_alpha[i], dt, 0.038, 0.004);
                    st.series_alpha[i] = na;
                    moving |= m;
                }
                moving
            });
        };

        {
            let src_anim = Rc::clone(&self.source);
            let anim_ref = Rc::clone(&anim_state);
            let loop_ref = data_loop.clone();
            effect(move || {
                let series = src_anim();
                let visible = state.visibility_vec(series.len());
                let emphasized = state.emphasized_series();
                let n = series.len();
                let now = clock_secs();

                let target_alpha: Vec<f32> = (0..n)
                    .map(|i| if let Some(em) = emphasized && em != i { 0.22 } else { 1.0 })
                    .collect();

                let mut st = anim_ref.borrow_mut();
                if !loop_ref.is_running() {
                    st.last_time = now;
                }
                st.target_alpha = target_alpha;

                if !st.initialized || !loop_ref.is_enabled() || st.reveals.len() != n {
                    let wait = loop_ref.is_enabled() && !st.mounted;
                    st.reveals = (0..n)
                        .map(|i| {
                            let vis = visible.get(i).copied().unwrap_or(true);
                            RevealTrack::settled(if !vis || wait { 0.0 } else { 1.0 })
                        })
                        .collect();
                    st.series_alpha = st.target_alpha.clone();
                    st.initialized = true;
                    drop(st);
                    if !loop_ref.is_enabled() {
                        loop_ref.invalidate();
                    }
                    return;
                }

                let is_mounted = st.mounted;
                let mut moving = false;
                for (i, tr) in st.reveals.iter_mut().enumerate() {
                    let vis = visible.get(i).copied().unwrap_or(true);
                    let tgt = if vis && is_mounted { 1.0 } else { 0.0 };
                    tr.animate_to(now, tgt, if tgt > 0.5 { 0.54 } else { 0.40 });
                    if (tr.cur - tgt).abs() > 1e-4 {
                        moving = true;
                    }
                }
                let alpha_diff = st.series_alpha.iter().zip(&st.target_alpha).any(|(a, b)| (a - b).abs() > 0.004);
                drop(st);
                if moving || alpha_diff {
                    kick(&anim_ref, &loop_ref);
                }
            });
        }

        // 1. 底层雷达数据画布（严格不订阅 hovered_axis，悬停零重绘）
        let data_canvas = {
            let source = Rc::clone(&self.source);
            let inds = Rc::clone(&indicators);
            let pal_ov = palette_override.clone();
            let snap_write = Rc::clone(&snapshot);
            let anim_read = Rc::clone(&anim_state);
            let loop_draw = data_loop.clone();
            let overlay_draw = self.overlay_draw;
            canvas(move |cx| {
                let _frame = loop_draw.subscribe();
                let size = cx.size();
                if size[0] < 40.0 || size[1] < 40.0 || inds.len() < 3 {
                    return;
                }
                let series = source();
                let visible = state.visibility_vec(series.len());
                let emphasized = state.emphasized_series();
                let mut pal = ChartPalette::from_theme();
                if let Some(custom) = &pal_ov {
                    pal = pal.with_series(custom.clone());
                }

                let layout = solve_radar(size, &inds, split_number, shape);
                let px_unit = cx.pixel();
                let grid_stroke = Stroke::new(px_unit);

                // 同心蛛网层与极淡交替环底（圆形模式按独立环形带填充，避免半透明圆重复叠加导致中心发灰）
                let ring_step = layout.radius / (layout.split_number as f32);
                for level in (1..=layout.split_number).rev() {
                    let ratio = (level as f32) / (layout.split_number as f32);
                    let r = layout.radius * ratio;
                    match layout.shape {
                        RadarShape::Circle => {
                            if level % 2 == 0 {
                                let mid_r = (r - ring_step * 0.5).max(0.5);
                                cx.stroke_circle(layout.center[0], layout.center[1], mid_r, ring_step, pal.bar_track);
                            }
                            let stroke_w = px_unit.max(1.0);
                            let col = if level == layout.split_number { pal.axis.with_alpha(0.55) } else { pal.grid };
                            cx.stroke_circle(layout.center[0], layout.center[1], r, stroke_w, col);
                        }
                        RadarShape::Polygon => {
                            let pts: Vec<[f32; 2]> = (0..layout.axes.len()).map(|i| layout.point_for(i, ratio)).collect();
                            let mut pb = VectorPath::builder().move_to(pts[0][0], pts[0][1]);
                            for p in &pts[1..] {
                                pb = pb.line_to(p[0], p[1]);
                            }
                            let path = pb.close().build();
                            if level % 2 == 0 {
                                cx.fill_path(&path, pal.bar_track);
                            }
                            cx.stroke_path(&path, grid_stroke, pal.grid);
                        }
                    }
                }

                // 辐射轴线与外侧维度名称
                for ax in &layout.axes {
                    cx.line(layout.center, ax.tip, grid_stroke, pal.grid);
                    let st = CanvasTextStyle::new(pal.tick_font_size)
                        .color(pal.label)
                        .align(ax.align_h, ax.align_v);
                    cx.text(ax.label_pos[0], ax.label_pos[1], inds[ax.index].name.as_str(), &st);
                }

                // 各系列闭合多边形（显示从圆心径向绽放，关闭平滑收回圆心）
                let st_anim = anim_read.borrow();
                for (si, s) in series.iter().enumerate() {
                    let reveal = if st_anim.initialized && si < st_anim.reveals.len() {
                        st_anim.reveals[si].cur
                    } else if visible.get(si).copied().unwrap_or(true) {
                        1.0
                    } else {
                        0.0
                    };
                    if reveal <= 0.002 {
                        continue;
                    }
                    let hiding = st_anim.initialized && si < st_anim.reveals.len() && st_anim.reveals[si].target() < 0.5;
                    let t = if hiding { ease_out_cubic(reveal) } else { ease_out_quart(reveal) };
                    let alpha_mul = if st_anim.initialized && si < st_anim.series_alpha.len() {
                        st_anim.series_alpha[si]
                    } else if let Some(em) = emphasized && em != si {
                        0.22
                    } else {
                        1.0
                    };
                    let base_col = s.color.unwrap_or_else(|| pal.color_at(si));
                    let stroke_col = base_col.with_alpha(alpha_mul);
                    let fill_col = base_col.with_alpha(s.fill_opacity * alpha_mul);

                    let pts: Vec<[f32; 2]> = inds
                        .iter()
                        .enumerate()
                        .map(|(ai, ind)| {
                            let val = s.values.get(ai).copied().unwrap_or(ind.min);
                            layout.point_for(ai, ind.normalize(val) * t)
                        })
                        .collect();
                    if pts.len() >= 3 {
                        let mut pb = VectorPath::builder().move_to(pts[0][0], pts[0][1]);
                        for p in &pts[1..] {
                            pb = pb.line_to(p[0], p[1]);
                        }
                        let path = pb.close().build();
                        cx.fill_path(&path, fill_col);
                        let lw = if emphasized == Some(si) { s.line_width + 0.8 } else { s.line_width };
                        cx.stroke_path(&path, Stroke::new(lw).round(), stroke_col);
                        if s.show_points && t > 0.3 {
                            for &p in &pts {
                                cx.fill_circle(p[0], p[1], 3.2, stroke_col);
                            }
                        }
                    }
                }
                drop(st_anim);

                if let Some(custom) = &overlay_draw {
                    custom(cx, &layout);
                }

                *snap_write.borrow_mut() = Some(RadarSnapshot { layout, series, visible, palette: pal });
            })
            .name("charts:radar-canvas")
            .position(px(0.0), px(0.0))
            .full_size(true)
        };

        // 2. 顶层轻量悬停覆盖画布（高亮当前指标射线与各系列对应顶点）
        let snap_ov = Rc::clone(&snapshot);
        let inds_ov = Rc::clone(&indicators);
        let overlay_canvas = canvas(move |cx| {
            if !interactive {
                return;
            }
            let Some(axis_idx) = state.hovered_axis() else {
                return;
            };
            let guard = snap_ov.borrow();
            let Some(snap) = guard.as_ref() else {
                return;
            };
            let Some(ax) = snap.layout.axes.get(axis_idx) else {
                return;
            };
            let Some(ind) = inds_ov.get(axis_idx) else {
                return;
            };
            let accent = snap.palette.color_at(0);
            cx.line(snap.layout.center, ax.tip, Stroke::new(1.5).dash(3.0, 3.0), accent.with_alpha(0.65));
            for (si, s) in snap.series.iter().enumerate() {
                if !snap.visible.get(si).copied().unwrap_or(true) {
                    continue;
                }
                let val = s.values.get(axis_idx).copied().unwrap_or(ind.min);
                let pt = snap.layout.point_for(axis_idx, ind.normalize(val));
                let col = s.color.unwrap_or_else(|| snap.palette.color_at(si));
                cx.fill_circle(pt[0], pt[1], 7.0, col.with_alpha(0.22));
                cx.fill_circle(pt[0], pt[1], 3.8, snap.palette.surface);
                cx.stroke_circle(pt[0], pt[1], 3.8, 2.0, col);
            }
        })
        .name("charts:radar-overlay")
        .position(px(0.0), px(0.0))
        .full_size(true)
        .stack_order(10);

        // 3. 原生无边框智能浮卡
        let snap_tip = Rc::clone(&snapshot);
        let inds_tip = Rc::clone(&indicators);
        let tooltip_layer = build_tooltip_layer(
            move || {
                if !interactive {
                    return None;
                }
                let axis_idx = state.hovered_axis()?;
                let guard = snap_tip.borrow();
                let snap = guard.as_ref()?;
                let ax = snap.layout.axes.get(axis_idx)?;
                let ind = inds_tip.get(axis_idx)?;
                let mut items = Vec::new();
                for (si, s) in snap.series.iter().enumerate() {
                    if !snap.visible.get(si).copied().unwrap_or(true) {
                        continue;
                    }
                    let val = s.values.get(axis_idx).copied().unwrap_or(ind.min);
                    let pt = snap.layout.point_for(axis_idx, ind.normalize(val));
                    let col = s.color.unwrap_or_else(|| snap.palette.color_at(si));
                    let fmt = if ind.unit.is_empty() {
                        format_precise_number(val)
                    } else {
                        format!("{}{}", format_precise_number(val), ind.unit)
                    };
                    items.push(ChartHoverItem {
                        series_index: si,
                        name: s.name.clone(),
                        color: col,
                        value: val,
                        formatted_value: fmt,
                        point: pt,
                        point_label: None,
                    });
                }
                if items.is_empty() {
                    return None;
                }
                Some(ChartHover {
                    title: ind.name.clone(),
                    x_value: axis_idx as f64,
                    anchor: ax.tip,
                    items,
                })
            },
            move || {
                let r = stage_bounds.get();
                [r.width, r.height]
            },
            self.tooltip_style,
            self.tooltip_view,
            animated,
        );

        // 登记 SVG 导出
        {
            let snap_exp = Rc::clone(&snapshot);
            let inds_exp = Rc::clone(&indicators);
            state.set_exporter(Rc::new(move || {
                let guard = snap_exp.borrow();
                match guard.as_ref() {
                    Some(snap) => export_radar_svg(&snap.layout, &inds_exp, &snap.series, &snap.visible, &snap.palette),
                    None => String::new(),
                }
            }));
        }

        let has_data = {
            let src = Rc::clone(&self.source);
            let ind_len = indicators.len();
            memo(move || ind_len >= 3 && !src().is_empty())
        };
        let empty_text = self.empty_text;
        let empty_layer = rect()
            .position(px(0.0), px(0.0))
            .full_size(true)
            .stack_order(15)
            .child_when(move || !has_data.get(), move || {
                row().name("charts:radar-empty").style(&parts::EMPTY.style()).full_size(true).child(text(empty_text.clone()))
            });

        let snap_move = Rc::clone(&snapshot);
        let inds_key = Rc::clone(&indicators);
        let anim_mount = Rc::clone(&anim_state);
        let loop_mount = data_loop;
        let a11y_title = self.title.clone().unwrap_or_else(|| "雷达图".to_owned());

        let stage = rect()
            .name("charts:radar-stage")
            .grow(1)
            .min_width(160)
            .min_height(180)
            .report_bounds(stage_bounds)
            .on_mount(move || {
                let mut st = anim_mount.borrow_mut();
                if st.mounted {
                    return;
                }
                st.mounted = true;
                if !loop_mount.is_enabled() {
                    return;
                }
                let now = clock_secs();
                if !loop_mount.is_running() {
                    st.last_time = now;
                }
                let n = st.reveals.len();
                let vis = untracked(|| state.visibility_vec(n));
                let mut any = false;
                for (i, tr) in st.reveals.iter_mut().enumerate() {
                    if vis.get(i).copied().unwrap_or(true) {
                        tr.animate_to(now, 1.0, 0.62);
                        any = true;
                    }
                }
                drop(st);
                if any {
                    kick(&anim_mount, &loop_mount);
                }
            })
            .focusable(interactive)
            .accessibility_role(Role::Region)
            .accessibility_name(a11y_title)
            .cursor(if interactive { Cursor::Crosshair } else { Cursor::Default })
            .on_pointer_move(move |e: &PointerEvent| {
                if !interactive {
                    return;
                }
                let guard = snap_move.borrow();
                let Some(snap) = guard.as_ref() else {
                    return;
                };
                let hit = hit_test_radar_axis(&snap.layout, e.position);
                state.set_hovered_axis(hit);
            })
            .on_pointer_leave(move |_: &PointerEvent| {
                state.set_hovered_axis(None);
            })
            .on_key_down(move |e: &KeyEvent| {
                if !interactive || inds_key.is_empty() {
                    return;
                }
                let n = inds_key.len();
                match &e.key {
                    Key::Named(NamedKey::ArrowRight | NamedKey::ArrowDown) => {
                        let next = state.hovered_axis().map_or(0, |i| (i + 1) % n);
                        state.set_hovered_axis(Some(next));
                        e.stop_propagation();
                    }
                    Key::Named(NamedKey::ArrowLeft | NamedKey::ArrowUp) => {
                        let next = state.hovered_axis().map_or(n - 1, |i| (i + n - 1) % n);
                        state.set_hovered_axis(Some(next));
                        e.stop_propagation();
                    }
                    Key::Named(NamedKey::Escape) => {
                        state.set_hovered_axis(None);
                        e.stop_propagation();
                    }
                    _ => {}
                }
            })
            .child(data_canvas)
            .child(overlay_canvas)
            .child(tooltip_layer)
            .child(empty_layer);

        let build_legend_el = || {
            let src = Rc::clone(&self.source);
            let pal_ov = palette_override.clone();
            let leg_style = self.legend_style.clone();
            let item_style = self.legend_item_style.clone();
            build_legend(
                move || {
                    let series = src();
                    let mut pal = ChartPalette::from_theme();
                    if let Some(custom) = &pal_ov {
                        pal = pal.with_series(custom.clone());
                    }
                    series
                        .iter()
                        .enumerate()
                        .map(|(i, s)| LegendEntry {
                            index: i,
                            name: s.name.clone(),
                            color: s.color.unwrap_or_else(|| pal.color_at(i)),
                            visible: state.is_series_visible(i),
                        })
                        .collect()
                },
                leg_style,
                item_style,
                move |idx| state.toggle_series(idx),
                move |idx| state.set_emphasized_series(idx),
            )
        };

        let mut root = column().name("charts:radar-root").style(&parts::ROOT.style()).style(&self.root_style);
        let has_header = self.title.is_some() || self.subtitle.is_some();
        if has_header || self.legend == LegendPosition::Top {
            let mut top_row = row().width(pct(100)).align(Align::End).justify(Justify::SpaceBetween).gap(12).wrap(true);
            if has_header {
                let mut hdr = column().style(&parts::HEADER.style());
                if let Some(t) = self.title {
                    hdr = hdr.child(text(t).style(&parts::TITLE.style()));
                }
                if let Some(sub) = self.subtitle {
                    hdr = hdr.child(text(sub).style(&parts::SUBTITLE.style()));
                }
                top_row = top_row.child(hdr);
            }
            if self.legend == LegendPosition::Top {
                top_row = top_row.child(build_legend_el());
            }
            root = root.child(top_row);
        }

        root = root.child(stage);
        if self.legend == LegendPosition::Bottom {
            root = root.child(build_legend_el());
        }
        self.after.into_iter().fold(root, |el, f| f(el))
    }
}

impl ElementMethods for RadarChart {
    fn element(mut self, f: impl FnOnce(Element) -> Element + 'static) -> Self {
        self.after.push(Box::new(f));
        self
    }
}

impl View for RadarChart {
    fn into_element(self) -> Element {
        self.build()
    }
}

fn hit_test_radar_axis(layout: &RadarLayout, pt: [f32; 2]) -> Option<usize> {
    if layout.axes.is_empty() {
        return None;
    }
    let dx = pt[0] - layout.center[0];
    let dy = pt[1] - layout.center[1];
    let dist = (dx * dx + dy * dy).sqrt();
    if dist > layout.radius + 24.0 || dist < 6.0 {
        return None;
    }
    let mut ang = dy.atan2(dx) + FRAC_PI_2;
    while ang < 0.0 {
        ang += TAU;
    }
    while ang >= TAU {
        ang -= TAU;
    }
    let step = TAU / (layout.axes.len() as f32);
    let idx = ((ang + step * 0.5) / step).floor() as usize % layout.axes.len();
    Some(idx)
}

/// 将雷达图导出为标准矢量 SVG 文档。
pub fn export_radar_svg(
    layout: &RadarLayout,
    indicators: &[RadarIndicator],
    series: &[RadarSeries],
    visible: &[bool],
    pal: &ChartPalette,
) -> String {
    let mut svg = SvgBuilder::new(layout.canvas_size[0], layout.canvas_size[1], Some(pal.surface));
    for level in 1..=layout.split_number {
        let ratio = (level as f32) / (layout.split_number as f32);
        match layout.shape {
            RadarShape::Circle => svg.stroke_circle(layout.center[0], layout.center[1], layout.radius * ratio, 1.0, pal.grid),
            RadarShape::Polygon => {
                let pts: Vec<[f32; 2]> = (0..layout.axes.len()).map(|i| layout.point_for(i, ratio)).collect();
                svg.polyline(&pts, 1.0, pal.grid, None, true);
            }
        }
    }
    for ax in &layout.axes {
        svg.line(layout.center, ax.tip, 1.0, pal.grid, None);
        let anchor = match ax.align_h {
            Align::Start => "start",
            Align::End => "end",
            _ => "middle",
        };
        svg.text(ax.label_pos[0], ax.label_pos[1], &indicators[ax.index].name, pal.tick_font_size, 400, pal.label, anchor);
    }
    for (si, s) in series.iter().enumerate() {
        if !visible.get(si).copied().unwrap_or(true) {
            continue;
        }
        let col = s.color.unwrap_or_else(|| pal.color_at(si));
        let pts: Vec<[f32; 2]> = indicators
            .iter()
            .enumerate()
            .map(|(ai, ind)| layout.point_for(ai, ind.normalize(s.values.get(ai).copied().unwrap_or(ind.min))))
            .collect();
        if pts.len() >= 3 {
            let mut d = format!("M{:.2},{:.2}", pts[0][0], pts[0][1]);
            for p in &pts[1..] {
                d.push_str(&format!(" L{:.2},{:.2}", p[0], p[1]));
            }
            d.push_str(" Z");
            svg.path(&d, Some(col.with_alpha(s.fill_opacity)), Some((col, s.line_width, None)));
        }
    }
    svg.finish()
}
