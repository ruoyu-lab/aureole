//! 仪表盘 / 进度弧视图（[`GaugeChart`]）：支持响应式实时数值驱动的 120Hz 平滑扫弧、
//! 单色 / 分段阈值 / Oklab 连续色阶轨道、主次刻度与指针样式、中心 KPI 自定义插槽与矢量 SVG 导出。

use std::cell::Cell;
use std::rc::Rc;

use aureole::prelude::*;
use aureole::{
    Canvas, CanvasTextStyle, ElementMethods, LineCap, LineJoin, Rect, Role, Stroke, VectorPath, View, canvas, effect,
    memo, signal, untracked,
};

use crate::anim::{AnimLoop, clock_secs, exp_approach};
use crate::color_scale::ColorScale;
use crate::export::SvgBuilder;
use crate::parts::{self, ChartPalette};
use crate::scale::{format_compact_number, format_precise_number};
use crate::state::GaugeState;

/// 仪表盘自定义画布叠加层回调（第 3 层扩展接口）。
pub type GaugeOverlayDrawFn = Rc<dyn Fn(&mut Canvas, &GaugeLayout)>;

/// 仪表盘中心区域自定义视图插槽（接收当前展示值与归一化进度 `0.0..=1.0`）。
pub type GaugeCenterViewFn = Rc<dyn Fn(f64, f32) -> Element>;

type GaugeValueSource = Rc<dyn Fn() -> f64>;

/// 将静态数值或响应式闭包统一转为仪表盘数据源。
pub trait IntoGaugeValue {
    /// 转换为响应式值读取闭包。
    fn into_gauge_value(self) -> GaugeValueSource;
}

impl IntoGaugeValue for f64 {
    fn into_gauge_value(self) -> GaugeValueSource {
        Rc::new(move || self)
    }
}

impl IntoGaugeValue for f32 {
    fn into_gauge_value(self) -> GaugeValueSource {
        let v = f64::from(self);
        Rc::new(move || v)
    }
}

impl IntoGaugeValue for Signal<f64> {
    fn into_gauge_value(self) -> GaugeValueSource {
        Rc::new(move || self.get())
    }
}

impl IntoGaugeValue for Signal<f32> {
    fn into_gauge_value(self) -> GaugeValueSource {
        Rc::new(move || f64::from(self.get()))
    }
}

impl<F> IntoGaugeValue for F
where
    F: Fn() -> f64 + 'static,
{
    fn into_gauge_value(self) -> GaugeValueSource {
        Rc::new(self)
    }
}

/// 仪表盘分段阈值配色项（按归一化上界 `up_to` 升序排列）。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GaugeSegment {
    /// 该分段覆盖到的归一化上界（`0.0..=1.0`，例如 `0.6` 表示前 60%）。
    pub up_to: f32,
    /// 分段颜色。
    pub color: Color,
}

impl GaugeSegment {
    /// 创建分段配色项。
    pub const fn new(up_to: f32, color: Color) -> Self {
        Self { up_to, color }
    }
}

/// 仪表盘指示器样式。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum GaugePointer {
    /// 经典现代锥形指针（默认）。
    #[default]
    Needle,
    /// 轨道末端圆点游标（极简进度环风格）。
    Dot,
    /// 仅展示进度弧，不绘指针。
    None,
}

/// 仪表盘求解后的几何布局（无界面求解输出，可供自定义叠绘与矢量导出复用）。
#[derive(Clone, Debug)]
pub struct GaugeLayout {
    /// 画布逻辑尺寸 `[width, height]`。
    pub canvas_size: [f32; 2],
    /// 圆弧圆心坐标 `[cx, cy]`。
    pub center: [f32; 2],
    /// 轨道中心线半径。
    pub radius: f32,
    /// 轨道线宽（逻辑像素）。
    pub thickness: f32,
    /// 起始角（度，数学极角：0° 正右、90° 正上、180° 正左、225° 左下）。
    pub start_deg: f32,
    /// 结束角（度，顺时针扫向负方向，默认 `-45°` 右下）。
    pub end_deg: f32,
    /// 数值范围下限。
    pub min: f64,
    /// 数值范围上限。
    pub max: f64,
    /// 当前值。
    pub value: f64,
    /// 当前值归一化进度（`0.0..=1.0`）。
    pub ratio: f32,
    /// 当前值对应的弧上角度（度）。
    pub value_deg: f32,
}

impl GaugeLayout {
    /// 按数学极角（度）与半径求取画布像素点。
    #[inline]
    pub fn point_on_arc(&self, deg: f32, r: f32) -> [f32; 2] {
        let rad = deg.to_radians();
        [self.center[0] + r * rad.cos(), self.center[1] - r * rad.sin()]
    }

    /// 按归一化比例 `ratio`（`0.0..=1.0`）插值对应角度（度）。
    #[inline]
    pub fn deg_at_ratio(&self, ratio: f32) -> f32 {
        let t = ratio.clamp(0.0, 1.0);
        self.start_deg + (self.end_deg - self.start_deg) * t
    }
}

/// 求解仪表盘精确光学居中圆心与半径（自动适配 270° 表盘、180° 半圆弧与 360° 整环）。
pub fn solve_gauge(
    canvas_size: [f32; 2],
    min: f64,
    max: f64,
    value: f64,
    start_deg: f32,
    end_deg: f32,
    thickness: f32,
) -> GaugeLayout {
    let w = canvas_size[0].max(1.0);
    let h = canvas_size[1].max(1.0);
    let (lo, hi) = if max > min && min.is_finite() && max.is_finite() { (min, max) } else { (0.0, 100.0) };
    let val = if value.is_finite() { value } else { lo };
    let ratio = ((val - lo) / (hi - lo)).clamp(0.0, 1.0) as f32;
    let value_deg = start_deg + (end_deg - start_deg) * ratio;

    // 采样整条圆弧单位圆包络，保证半圆表盘与 270° 表盘均严格光学居中
    let mut min_ux = f32::INFINITY;
    let mut max_ux = f32::NEG_INFINITY;
    let mut min_uy = f32::INFINITY;
    let mut max_uy = f32::NEG_INFINITY;
    let samples = 64usize;
    for i in 0..=samples {
        let t = (i as f32) / (samples as f32);
        let rad = (start_deg + (end_deg - start_deg) * t).to_radians();
        let ux = rad.cos();
        let uy = -rad.sin();
        min_ux = min_ux.min(ux);
        max_ux = max_ux.max(ux);
        min_uy = min_uy.min(uy);
        max_uy = max_uy.max(uy);
    }
    min_ux = min_ux.min(-0.25);
    max_ux = max_ux.max(0.25);
    min_uy = min_uy.min(-0.25);
    max_uy = max_uy.max(0.25);

    let span_ux = (max_ux - min_ux).max(0.5);
    let span_uy = (max_uy - min_uy).max(0.5);
    let pad = (thickness * 0.65 + 14.0).max(16.0);
    let avail_w = (w - pad * 2.0).max(20.0);
    let avail_h = (h - pad * 2.0).max(20.0);
    let radius = (avail_w / span_ux).min(avail_h / span_uy).max(16.0);
    let clamped_thick = thickness.clamp(4.0, (radius * 0.34).max(6.0));

    let cx = w * 0.5 - ((min_ux + max_ux) * 0.5) * radius;
    let cy = h * 0.5 - ((min_uy + max_uy) * 0.5) * radius;

    GaugeLayout {
        canvas_size: [w, h],
        center: [cx, cy],
        radius,
        thickness: clamped_thick,
        start_deg,
        end_deg,
        min: lo,
        max: hi,
        value: val,
        ratio,
        value_deg,
    }
}

/// 仪表盘组件：用于实时指标监控、健康度评分与进度弧展示。
pub struct GaugeChart {
    source: GaugeValueSource,
    min: f64,
    max: f64,
    start_deg: f32,
    end_deg: f32,
    thickness: f32,
    color: Option<Color>,
    segments: Vec<GaugeSegment>,
    color_scale: Option<ColorScale>,
    pointer_style: GaugePointer,
    show_ticks: bool,
    show_tick_labels: bool,
    major_ticks: usize,
    title: Option<String>,
    subtitle: Option<String>,
    unit: String,
    center_label: Option<String>,
    center_view: Option<GaugeCenterViewFn>,
    state: Option<GaugeState>,
    palette: Option<ChartPalette>,
    animated: bool,
    overlay_draw: Option<GaugeOverlayDrawFn>,
    root_style: Style,
    aria_label: Option<String>,
    after: Vec<Box<dyn FnOnce(Element) -> Element>>,
}

/// 创建仪表盘组件（支持传入静态数值、`Signal<f64>` 或响应式闭包 `move || value.get()`）。
pub fn gauge_chart(value: impl IntoGaugeValue) -> GaugeChart {
    GaugeChart {
        source: value.into_gauge_value(),
        min: 0.0,
        max: 100.0,
        start_deg: 225.0,
        end_deg: -45.0,
        thickness: 14.0,
        color: None,
        segments: Vec::new(),
        color_scale: None,
        pointer_style: GaugePointer::Needle,
        show_ticks: true,
        show_tick_labels: true,
        major_ticks: 5,
        title: None,
        subtitle: None,
        unit: String::new(),
        center_label: None,
        center_view: None,
        state: None,
        palette: None,
        animated: true,
        overlay_draw: None,
        root_style: Style::new(),
        aria_label: None,
        after: Vec::new(),
    }
}

impl GaugeChart {
    /// 设置量程范围 `[min, max]`（默认 `0.0..=100.0`）。
    pub fn range(mut self, min: f64, max: f64) -> Self {
        self.min = min;
        self.max = max;
        self
    }

    /// 设置圆弧起止角度（度，默认 `225.0` 至 `-45.0` 即 270° 表盘；半圆可用 `180.0, 0.0`）。
    pub fn angles(mut self, start_deg: f32, end_deg: f32) -> Self {
        self.start_deg = start_deg;
        self.end_deg = end_deg;
        self
    }

    /// 设置轨道宽度（逻辑像素，默认 `14.0`）。
    pub fn thickness(mut self, px: f32) -> Self {
        self.thickness = px.max(4.0);
        self
    }

    /// 指定进度弧主色（不设时跟随主题主强调色）。
    pub fn color(mut self, color: Color) -> Self {
        self.color = Some(color);
        self
    }

    /// 配置分段阈值着色（按 `up_to` 归一化比例升序生效）。
    pub fn segments(mut self, segments: impl IntoIterator<Item = GaugeSegment>) -> Self {
        let mut list: Vec<GaugeSegment> = segments.into_iter().collect();
        list.sort_by(|a, b| a.up_to.total_cmp(&b.up_to));
        self.segments = list;
        self
    }

    /// 配置连续 Oklab 色阶（使进度弧呈感知均匀的平滑渐变）。
    pub fn color_scale(mut self, scale: ColorScale) -> Self {
        self.color_scale = Some(scale);
        self
    }

    /// 设置指针指示器形态（锥形指针 / 轨道光点 / 隐藏）。
    pub fn pointer(mut self, pointer: GaugePointer) -> Self {
        self.pointer_style = pointer;
        self
    }

    /// 快捷开关默认指针。
    pub fn show_pointer(mut self, show: bool) -> Self {
        self.pointer_style = if show { GaugePointer::Needle } else { GaugePointer::None };
        self
    }

    /// 开关轨道内侧主次刻度线（默认开启）。
    pub fn show_ticks(mut self, show: bool) -> Self {
        self.show_ticks = show;
        self
    }

    /// 开关刻度读数标签（默认开启）。
    pub fn show_tick_labels(mut self, show: bool) -> Self {
        self.show_tick_labels = show;
        self
    }

    /// 设置主刻度分段数（默认 `5` 段，即 `6` 个主刻度）。
    pub fn major_ticks(mut self, count: usize) -> Self {
        self.major_ticks = count.clamp(2, 12);
        self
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

    /// 设置数值单位后缀（如 `"%"`、`"ms"`、`"MB/s"`）。
    pub fn unit(mut self, unit: impl Into<String>) -> Self {
        self.unit = unit.into();
        self
    }

    /// 设置中心指标副说明文字（如 `"系统健康度"`、`"CPU 占用"`）。
    pub fn center_label(mut self, label: impl Into<String>) -> Self {
        self.center_label = Some(label.into());
        self
    }

    /// 替换中心指标区域视图（第 2 层自定义插槽）。
    pub fn center_view<V: View + 'static>(mut self, f: impl Fn(f64, f32) -> V + 'static) -> Self {
        self.center_view = Some(Rc::new(move |val, ratio| f(val, ratio).into_element()));
        self
    }

    /// 绑定外部无头 [`GaugeState`]（用于导出 SVG）。
    pub fn state(mut self, state: GaugeState) -> Self {
        self.state = Some(state);
        self
    }

    /// 覆盖画布内部色板。
    pub fn palette(mut self, palette: ChartPalette) -> Self {
        self.palette = Some(palette);
        self
    }

    /// 开关入场与数值变更 120Hz 平滑扫弧动画（默认开启）。
    pub fn animated(mut self, animated: bool) -> Self {
        self.animated = animated;
        self
    }

    /// 追加自定义画布叠绘闭包（第 3 层扩展）。
    pub fn overlay_draw(mut self, f: impl Fn(&mut Canvas, &GaugeLayout) + 'static) -> Self {
        self.overlay_draw = Some(Rc::new(f));
        self
    }

    /// 追加根容器样式。
    pub fn style(mut self, style: &Style) -> Self {
        self.root_style = self.root_style.extend(style);
        self
    }

    /// 设置无障碍标签。
    pub fn aria_label(mut self, label: impl Into<String>) -> Self {
        self.aria_label = Some(label.into());
        self
    }

    /// 构建仪表盘元素树。
    pub fn build(self) -> Element {
        let GaugeChart {
            source,
            min,
            max,
            start_deg,
            end_deg,
            thickness,
            color,
            segments,
            color_scale,
            pointer_style,
            show_ticks,
            show_tick_labels,
            major_ticks,
            title,
            subtitle,
            unit,
            center_label,
            center_view,
            state,
            palette: custom_palette,
            animated,
            overlay_draw,
            root_style,
            aria_label,
            after,
        } = self;

        let state = state.unwrap_or_default();
        let stage_bounds = signal(Rect { x: 0.0, y: 0.0, width: 300.0, height: 240.0 });
        let segments = Rc::new(segments);
        let color_scale = Rc::new(color_scale);

        let pal_memo = memo(move || custom_palette.clone().unwrap_or_else(ChartPalette::from_theme));

        // 120Hz 平滑扫弧动效状态（支持首帧挂载从 0 扫入 + 实时变更平滑追随）
        let anim_loop = AnimLoop::new(animated);
        let initial_target = untracked(|| {
            let v = source();
            if max > min && v.is_finite() { ((v - min) / (max - min)).clamp(0.0, 1.0) as f32 } else { 0.0 }
        });
        let anim_ratio = Rc::new(Cell::new(if anim_loop.is_enabled() { 0.0_f32 } else { initial_target }));
        let target_ratio = Rc::new(Cell::new(initial_target));
        let last_time = Rc::new(Cell::new(clock_secs()));
        let mounted = Rc::new(Cell::new(false));
        let display_value = signal(min + (max - min) * f64::from(anim_ratio.get()));

        let kick_anim = {
            let anim_loop = anim_loop.clone();
            let anim_ratio = Rc::clone(&anim_ratio);
            let target_ratio = Rc::clone(&target_ratio);
            let last_time = Rc::clone(&last_time);
            Rc::new(move || {
                if !anim_loop.is_running() {
                    last_time.set(clock_secs());
                }
                let anim_ratio = Rc::clone(&anim_ratio);
                let target_ratio = Rc::clone(&target_ratio);
                let last_time = Rc::clone(&last_time);
                let enabled = anim_loop.is_enabled();
                anim_loop.ensure_running(move || {
                    let now = clock_secs();
                    let dt = (now - last_time.replace(now)).clamp(0.0, 0.05) as f32;
                    let tgt = target_ratio.get();
                    if !enabled {
                        anim_ratio.set(tgt);
                        display_value.set_if_changed(min + (max - min) * f64::from(tgt));
                        return false;
                    }
                    let (next, moving) = exp_approach(anim_ratio.get(), tgt, dt, 0.085, 0.0008);
                    anim_ratio.set(next);
                    display_value.set_if_changed(min + (max - min) * f64::from(next));
                    moving
                });
            })
        };

        // 响应式监听外部 value 变化，平滑过渡到最新读数
        {
            let source = Rc::clone(&source);
            let target_ratio = Rc::clone(&target_ratio);
            let mounted = Rc::clone(&mounted);
            let kick_anim = Rc::clone(&kick_anim);
            let anim_ratio = Rc::clone(&anim_ratio);
            let enabled = anim_loop.is_enabled();
            effect(move || {
                let v = source();
                let r = if max > min && v.is_finite() { ((v - min) / (max - min)).clamp(0.0, 1.0) as f32 } else { 0.0 };
                target_ratio.set(r);
                if mounted.get() || !enabled {
                    if !enabled {
                        anim_ratio.set(r);
                        display_value.set_if_changed(v);
                    }
                    kick_anim();
                }
            });
        }

        // 注册 SVG 矢量导出闭包
        {
            let source = Rc::clone(&source);
            let segments = Rc::clone(&segments);
            let color_scale = Rc::clone(&color_scale);
            let unit_exp = unit.clone();
            let center_label_exp = center_label.clone();
            state.set_exporter(Rc::new(move || {
                untracked(|| {
                    let v = source();
                    let b = stage_bounds.get();
                    let sz = [b.width.max(120.0), b.height.max(120.0)];
                    let pal = pal_memo.get();
                    let layout = solve_gauge(sz, min, max, v, start_deg, end_deg, thickness);
                    export_gauge_svg(
                        &layout,
                        color,
                        &segments,
                        color_scale.as_ref().as_ref(),
                        pointer_style,
                        show_ticks,
                        show_tick_labels,
                        major_ticks,
                        &unit_exp,
                        center_label_exp.as_deref(),
                        &pal,
                    )
                })
            }));
        }

        // 画布绘制
        let anim_loop_draw = anim_loop.clone();
        let anim_ratio_draw = Rc::clone(&anim_ratio);
        let segments_draw = Rc::clone(&segments);
        let color_scale_draw = Rc::clone(&color_scale);
        let overlay_draw_c = overlay_draw.clone();
        let gauge_canvas = canvas(move |cx: &mut Canvas| {
            let _tick = anim_loop_draw.subscribe();
            let sz = cx.size();
            if sz[0] <= 2.0 || sz[1] <= 2.0 {
                return;
            }
            let ratio = anim_ratio_draw.get();
            let val = min + (max - min) * f64::from(ratio);
            let layout = solve_gauge(sz, min, max, val, start_deg, end_deg, thickness);
            let pal = pal_memo.get();
            let [ccx, ccy] = layout.center;
            let r = layout.radius;
            let thick = layout.thickness;

            let round_stroke = |w: f32| Stroke::new(w).cap(LineCap::Round).join(LineJoin::Round);

            // 1. 背景底轨
            let track_path = build_arc_path(ccx, ccy, r, layout.start_deg, layout.end_deg);
            let track_color = pal.axis.with_alpha(0.18);
            cx.stroke_path(&track_path, round_stroke(thick), track_color);

            // 若配置了分段且未设连续色阶，先铺极淡分段底色提示量程分布
            if !segments_draw.is_empty() && color_scale_draw.is_none() {
                let mut prev = 0.0_f32;
                for seg in segments_draw.iter() {
                    let end = seg.up_to.clamp(prev, 1.0);
                    if end > prev + 1e-4 {
                        let p = build_arc_path(ccx, ccy, r, layout.deg_at_ratio(prev), layout.deg_at_ratio(end));
                        cx.stroke_path(&p, Stroke::new(thick).cap(LineCap::Butt), seg.color.with_alpha(0.14));
                    }
                    prev = end;
                }
            }

            // 2. 活跃进度弧
            if ratio > 0.002 {
                if let Some(scale) = color_scale_draw.as_ref() {
                    let pieces = ((ratio * 48.0).ceil() as usize).clamp(6, 72);
                    for i in 0..pieces {
                        let t0 = ratio * (i as f32) / (pieces as f32);
                        let t1 = ratio * ((i + 1) as f32) / (pieces as f32);
                        let overlap = if i + 1 < pieces { (layout.end_deg - layout.start_deg) * 0.004 } else { 0.0 };
                        let p = build_arc_path(ccx, ccy, r, layout.deg_at_ratio(t0), layout.deg_at_ratio(t1) + overlap);
                        let col = scale.sample((t0 + t1) * 0.5);
                        let cap = if i == 0 || i + 1 == pieces { LineCap::Round } else { LineCap::Butt };
                        cx.stroke_path(&p, Stroke::new(thick).cap(cap).join(LineJoin::Round), col);
                    }
                } else if !segments_draw.is_empty() {
                    let mut prev = 0.0_f32;
                    for (idx, seg) in segments_draw.iter().enumerate() {
                        let end = seg.up_to.clamp(prev, 1.0).min(ratio);
                        if end > prev + 1e-4 {
                            let p = build_arc_path(ccx, ccy, r, layout.deg_at_ratio(prev), layout.deg_at_ratio(end));
                            let cap = if idx == 0 || end >= ratio - 1e-4 { LineCap::Round } else { LineCap::Butt };
                            cx.stroke_path(&p, Stroke::new(thick).cap(cap).join(LineJoin::Round), seg.color);
                        }
                        prev = seg.up_to.clamp(prev, 1.0);
                        if prev >= ratio {
                            break;
                        }
                    }
                } else {
                    let col = color.unwrap_or_else(|| pal.color_at(0));
                    let p = build_arc_path(ccx, ccy, r, layout.start_deg, layout.value_deg);
                    cx.stroke_path(&p, round_stroke(thick), col);
                }
            }

            // 3. 主次刻度与刻度数值
            let inner_r = (r - thick * 0.5 - 5.0).max(8.0);
            if show_ticks && inner_r > 24.0 {
                let total = major_ticks * 4;
                let tick_style = CanvasTextStyle::new((pal.tick_font_size - 1.0).max(9.0))
                    .color(pal.label)
                    .align(Align::Center, Align::Center);
                for i in 0..=total {
                    let t = (i as f32) / (total as f32);
                    let deg = layout.deg_at_ratio(t);
                    let is_major = i % 4 == 0;
                    let len = if is_major { 7.0 } else { 3.5 };
                    let p0 = layout.point_on_arc(deg, inner_r);
                    let p1 = layout.point_on_arc(deg, (inner_r - len).max(4.0));
                    let col = if is_major { pal.axis } else { pal.grid };
                    cx.line(p0, p1, Stroke::new(if is_major { 1.4 } else { 1.0 }).cap(LineCap::Round), col);

                    if is_major && show_tick_labels && inner_r > 48.0 {
                        let tick_val = layout.min + (layout.max - layout.min) * f64::from(t);
                        let lbl = format_compact_number(tick_val);
                        let lp = layout.point_on_arc(deg, (inner_r - 18.0).max(10.0));
                        cx.text(lp[0], lp[1], lbl, &tick_style);
                    }
                }
            }

            // 4. 指针 / 轨道光点
            let active_col = resolve_gauge_color(ratio, color, &segments_draw, color_scale_draw.as_ref().as_ref(), &pal);
            match pointer_style {
                GaugePointer::Needle => {
                    let rad = layout.value_deg.to_radians();
                    let dir = [rad.cos(), -rad.sin()];
                    let perp = [-dir[1], dir[0]];
                    let tip_r = (r - thick * 0.5 - 3.0).max(14.0);
                    let tail_r = (r * 0.14).clamp(6.0, 14.0);
                    let half_w = (thick * 0.22).clamp(2.2, 4.0);
                    let tip = [ccx + dir[0] * tip_r, ccy + dir[1] * tip_r];
                    let base_l = [ccx - dir[0] * tail_r + perp[0] * half_w, ccy - dir[1] * tail_r + perp[1] * half_w];
                    let base_r = [ccx - dir[0] * tail_r - perp[0] * half_w, ccy - dir[1] * tail_r - perp[1] * half_w];
                    let needle = VectorPath::builder()
                        .move_to(tip[0], tip[1])
                        .line_to(base_l[0], base_l[1])
                        .line_to(base_r[0], base_r[1])
                        .close()
                        .build();
                    cx.fill_path(&needle, active_col);
                    cx.fill_circle(ccx, ccy, (half_w * 1.5).max(4.5), active_col);
                    cx.fill_circle(ccx, ccy, (half_w * 0.65).max(2.0), pal.surface);
                }
                GaugePointer::Dot => {
                    let pt = layout.point_on_arc(layout.value_deg, r);
                    cx.fill_circle(pt[0], pt[1], thick * 0.56, pal.surface);
                    cx.fill_circle(pt[0], pt[1], thick * 0.36, active_col);
                }
                GaugePointer::None => {}
            }

            // 5. 开发者自定义画布叠绘（第 3 层）
            if let Some(draw) = &overlay_draw_c {
                draw(cx, &layout);
            }
        })
        .name("charts:gauge-canvas")
        .position(px(0.0), px(0.0))
        .full_size(true);

        // 中心读数叠层（根据表盘开口角度与指针样式智能定位，避免与指针枢轴碰撞）
        let is_needle = pointer_style == GaugePointer::Needle;
        let is_semicircle = (start_deg - end_deg).abs() <= 195.0;
        let center_key = memo(move || {
            let v = display_value.get();
            let b = stage_bounds.get();
            ((v * 10.0).round() as i64, b.width.round() as i32, b.height.round() as i32)
        });
        let center_layer = rect()
            .name("charts:gauge-center")
            .position(px(0.0), px(0.0))
            .full_size(true)
            .stack_order(5)
            .child_keyed(
                move || center_key.get(),
                move |_| {
                    let val = display_value.get_untracked();
                    let ratio = if max > min { ((val - min) / (max - min)).clamp(0.0, 1.0) as f32 } else { 0.0 };
                    let b = stage_bounds.get_untracked();
                    let sz = [b.width.max(120.0), b.height.max(120.0)];
                    let layout = solve_gauge(sz, min, max, val, start_deg, end_deg, thickness);
                    let y_offset = if is_needle {
                        if is_semicircle { layout.radius * 0.24 } else { layout.radius * 0.44 }
                    } else if is_semicircle {
                        -layout.radius * 0.08
                    } else {
                        0.0
                    };
                    let top = (layout.center[1] + y_offset - 22.0).clamp(8.0, (sz[1] - 48.0).max(8.0));

                    let inner = if let Some(custom) = &center_view {
                        custom(val, ratio)
                    } else {
                        let val_str = format!("{}{}", format_precise_number(val), unit);
                        let mut c = column()
                            .align(Align::Center)
                            .gap(2)
                            .child(text(val_str).style(&parts::GAUGE_VALUE.style()).max_lines(1));
                        if let Some(lbl) = &center_label {
                            c = c.child(text(lbl.clone()).style(&parts::GAUGE_LABEL.style()).max_lines(1));
                        }
                        c
                    };

                    row()
                        .position(px(0.0), px(top))
                        .width(pct(100))
                        .justify(Justify::Center)
                        .align(Align::Center)
                        .child(inner)
                },
            );

        let mounted_cb = Rc::clone(&mounted);
        let kick_mount = Rc::clone(&kick_anim);
        let a11y_title = aria_label.or_else(|| title.clone()).unwrap_or_else(|| "仪表盘".to_owned());
        let stage = rect()
            .name("charts:gauge-stage")
            .grow(1)
            .min_width(140)
            .min_height(140)
            .report_bounds(stage_bounds)
            .accessibility_role(Role::Region)
            .accessibility_name(a11y_title)
            .on_mount(move || {
                mounted_cb.set(true);
                kick_mount();
            })
            .child(gauge_canvas)
            .child(center_layer);

        let mut root = column().name("charts:gauge-root").style(&parts::ROOT.style()).style(&root_style);
        if title.is_some() || subtitle.is_some() {
            let mut hdr = column().style(&parts::HEADER.style());
            if let Some(t) = title {
                hdr = hdr.child(text(t).style(&parts::TITLE.style()));
            }
            if let Some(sub) = subtitle {
                hdr = hdr.child(text(sub).style(&parts::SUBTITLE.style()));
            }
            root = root.child(hdr);
        }
        root = root.child(stage);
        after.into_iter().fold(root, |el, f| f(el))
    }
}

impl ElementMethods for GaugeChart {
    fn element(mut self, f: impl FnOnce(Element) -> Element + 'static) -> Self {
        self.after.push(Box::new(f));
        self
    }
}

impl View for GaugeChart {
    fn into_element(self) -> Element {
        self.build()
    }
}

/// 解析当前归一化值对应的活跃颜色。
fn resolve_gauge_color(
    ratio: f32,
    explicit: Option<Color>,
    segments: &[GaugeSegment],
    color_scale: Option<&ColorScale>,
    pal: &ChartPalette,
) -> Color {
    if let Some(scale) = color_scale {
        return scale.sample(ratio);
    }
    if !segments.is_empty() {
        for seg in segments {
            if ratio <= seg.up_to + 1e-4 {
                return seg.color;
            }
        }
        return segments.last().map_or_else(|| pal.color_at(0), |s| s.color);
    }
    explicit.unwrap_or_else(|| pal.color_at(0))
}

/// 沿圆弧区间 `[deg_a, deg_b]` 构建平滑矢量路径。
fn build_arc_path(cx: f32, cy: f32, r: f32, deg_a: f32, deg_b: f32) -> VectorPath {
    let span = (deg_b - deg_a).abs();
    if span < 1e-3 || r <= 0.5 {
        return VectorPath::builder().build();
    }
    let steps = ((span / 3.0).ceil() as usize).clamp(4, 180);
    let mut pb = VectorPath::builder();
    for i in 0..=steps {
        let t = (i as f32) / (steps as f32);
        let rad = (deg_a + (deg_b - deg_a) * t).to_radians();
        let x = cx + r * rad.cos();
        let y = cy - r * rad.sin();
        if i == 0 {
            pb = pb.move_to(x, y);
        } else {
            pb = pb.line_to(x, y);
        }
    }
    pb.build()
}

/// 构造 SVG 圆弧路径命令字符串。
fn arc_svg_d(cx: f32, cy: f32, r: f32, deg_a: f32, deg_b: f32) -> String {
    let span = (deg_b - deg_a).abs();
    if span < 1e-3 || r <= 0.5 {
        return String::new();
    }
    if span >= 359.0 {
        let mid = deg_a + (deg_b - deg_a) * 0.5;
        return format!("{} {}", arc_svg_d(cx, cy, r, deg_a, mid), arc_svg_d(cx, cy, r, mid, deg_b));
    }
    let ra = deg_a.to_radians();
    let rb = deg_b.to_radians();
    let x0 = cx + r * ra.cos();
    let y0 = cy - r * ra.sin();
    let x1 = cx + r * rb.cos();
    let y1 = cy - r * rb.sin();
    let large = if span > 180.0 { 1 } else { 0 };
    let sweep = if deg_b < deg_a { 1 } else { 0 };
    format!("M{x0:.2},{y0:.2} A{r:.2},{r:.2} 0 {large} {sweep} {x1:.2},{y1:.2}")
}

/// 将仪表盘导出为纯矢量 SVG 文档字符串。
pub fn export_gauge_svg(
    layout: &GaugeLayout,
    explicit_color: Option<Color>,
    segments: &[GaugeSegment],
    color_scale: Option<&ColorScale>,
    pointer_style: GaugePointer,
    show_ticks: bool,
    show_tick_labels: bool,
    major_ticks: usize,
    unit: &str,
    center_label: Option<&str>,
    pal: &ChartPalette,
) -> String {
    let [w, h] = layout.canvas_size;
    let [cx, cy] = layout.center;
    let r = layout.radius;
    let thick = layout.thickness;
    let mut svg = SvgBuilder::new(w, h, Some(pal.surface));

    // 底轨
    let track_d = arc_svg_d(cx, cy, r, layout.start_deg, layout.end_deg);
    svg.path(&track_d, None, Some((pal.axis.with_alpha(0.18), thick, None)));

    // 活跃进度弧
    if layout.ratio > 0.002 {
        if let Some(scale) = color_scale {
            let pieces = ((layout.ratio * 36.0).ceil() as usize).clamp(4, 48);
            for i in 0..pieces {
                let t0 = layout.ratio * (i as f32) / (pieces as f32);
                let t1 = layout.ratio * ((i + 1) as f32) / (pieces as f32);
                let d = arc_svg_d(cx, cy, r, layout.deg_at_ratio(t0), layout.deg_at_ratio(t1));
                svg.path(&d, None, Some((scale.sample((t0 + t1) * 0.5), thick, None)));
            }
        } else if !segments.is_empty() {
            let mut prev = 0.0_f32;
            for seg in segments {
                let end = seg.up_to.clamp(prev, 1.0).min(layout.ratio);
                if end > prev + 1e-4 {
                    let d = arc_svg_d(cx, cy, r, layout.deg_at_ratio(prev), layout.deg_at_ratio(end));
                    svg.path(&d, None, Some((seg.color, thick, None)));
                }
                prev = seg.up_to.clamp(prev, 1.0);
                if prev >= layout.ratio {
                    break;
                }
            }
        } else {
            let col = explicit_color.unwrap_or_else(|| pal.color_at(0));
            let d = arc_svg_d(cx, cy, r, layout.start_deg, layout.value_deg);
            svg.path(&d, None, Some((col, thick, None)));
        }
    }

    // 刻度
    let inner_r = (r - thick * 0.5 - 5.0).max(8.0);
    if show_ticks && inner_r > 24.0 {
        let total = major_ticks * 4;
        for i in 0..=total {
            let t = (i as f32) / (total as f32);
            let deg = layout.deg_at_ratio(t);
            let is_major = i % 4 == 0;
            let len = if is_major { 7.0 } else { 3.5 };
            let p0 = layout.point_on_arc(deg, inner_r);
            let p1 = layout.point_on_arc(deg, (inner_r - len).max(4.0));
            svg.line(p0, p1, if is_major { 1.4 } else { 1.0 }, if is_major { pal.axis } else { pal.grid }, None);

            if is_major && show_tick_labels && inner_r > 46.0 {
                let tick_val = layout.min + (layout.max - layout.min) * f64::from(t);
                let lp = layout.point_on_arc(deg, (inner_r - 17.0).max(8.0));
                svg.text(lp[0], lp[1], &format_compact_number(tick_val), (pal.tick_font_size - 1.0).max(9.0), 400, pal.label, "middle");
            }
        }
    }

    // 指针
    let active_col = resolve_gauge_color(layout.ratio, explicit_color, segments, color_scale, pal);
    match pointer_style {
        GaugePointer::Needle => {
            let rad = layout.value_deg.to_radians();
            let dir = [rad.cos(), -rad.sin()];
            let perp = [-dir[1], dir[0]];
            let tip_r = (r - thick * 0.5 - 3.0).max(12.0);
            let tail_r = (r * 0.14).clamp(6.0, 14.0);
            let half_w = (thick * 0.22).clamp(2.2, 4.0);
            let tip = [cx + dir[0] * tip_r, cy + dir[1] * tip_r];
            let base_l = [cx - dir[0] * tail_r + perp[0] * half_w, cy - dir[1] * tail_r + perp[1] * half_w];
            let base_r = [cx - dir[0] * tail_r - perp[0] * half_w, cy - dir[1] * tail_r - perp[1] * half_w];
            let d = format!("M{:.2},{:.2} L{:.2},{:.2} L{:.2},{:.2} Z", tip[0], tip[1], base_l[0], base_l[1], base_r[0], base_r[1]);
            svg.path(&d, Some(active_col), None);
            svg.fill_circle(cx, cy, (half_w * 1.45).max(4.0), active_col);
            svg.fill_circle(cx, cy, (half_w * 0.65).max(2.0), pal.surface);
        }
        GaugePointer::Dot => {
            let p = layout.point_on_arc(layout.value_deg, r);
            svg.fill_circle(p[0], p[1], thick * 0.56, pal.surface);
            svg.fill_circle(p[0], p[1], thick * 0.36, active_col);
        }
        GaugePointer::None => {}
    }

    // 中心数值与标题
    let val_y = if pointer_style == GaugePointer::Needle { cy + r * 0.44 } else { cy - 4.0 };
    let val_str = format!("{}{}", format_precise_number(layout.value), unit);
    svg.text(cx, val_y, &val_str, (r * 0.28).clamp(18.0, 28.0), 700, pal.text, "middle");
    if let Some(lbl) = center_label {
        svg.text(cx, val_y + 20.0, lbl, pal.axis_title_size, 400, pal.label, "middle");
    }

    svg.finish()
}
