//! 直角坐标系图表视图（[`Chart`]）：支持折线、面积、柱状、横向条形、散点/气泡及多系列双 Y 轴自由混搭。
//!
//! 内部采用**双层画布架构**：
//! - **底层数据画布**：负责网格线、坐标轴、参考线/警戒区、柱/线/面积/散点主图形与可选自定义叠加层，
//!   仅在数据、缩放区间、可见系列、主题或尺寸变化时重绘；
//! - **顶层交互覆盖层**：负责 1 物理像素锐利十字准星、高亮数据节点与智能避障原生 Tooltip 浮卡，
//!   指针扫过图表时底层 **0 重绘**，在 10 万级时序数据下仍可稳定满帧交互。

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;

use aureole::prelude::*;
use aureole::{
    Builtin, Canvas, CanvasTextStyle, Cursor, DragEvent, ElementMethods, GesturePhase, Gradient, Key, KeyEvent,
    MouseButton, NamedKey, PointerEvent, Rect, Role, Stroke, View, WheelDelta, WheelEvent, canvas, deg, effect, memo,
    signal, untracked,
};

use crate::anim::{
    AnimLoop, RevealTrack, clock_secs, ease_out_back, ease_out_cubic, ease_out_quart, exp_approach, stagger_by_ratio,
    stagger_t,
};
use crate::curve::{build_area_path, build_line_path, expand_step_points, rounded_bar_path};
use crate::data::{
    AxisOptions, BoxPlotPoint, CurveStyle, DataPoint, MarkArea, MarkAxis, MarkLine, OhlcPoint, Series, SeriesKind,
    YAxisSlot, downsample_lttb, visible_slice_indices,
};
use crate::export::export_cartesian_svg;
use crate::layout::{CartesianLayout, ResolvedScale, solve_cartesian};
use crate::legend::{LegendEntry, LegendPosition, build_legend};
use crate::parts::{self, ChartPalette};
use crate::scale::format_precise_number;
use crate::state::{ChartHover, ChartHoverItem, ChartState, ChartSync};
use crate::tooltip::{TooltipViewFn, build_tooltip_layer};
use crate::zoom::build_zoom_slider;

/// 自定义画布叠加层回调（第 3 层扩展接口：可在已求解的坐标系上绘制均线、标注或自定义图形）。
pub type OverlayDrawFn = Rc<dyn Fn(&mut Canvas, &CartesianLayout)>;

/// 框选区域完成回调（接收选区起止横轴数据坐标 `(x_min, x_max)`）。
pub type BrushFn = Rc<dyn Fn((f64, f64))>;

/// 系列数据源闭包（支持静态 `Vec<Series>` 或任意响应式信号闭包）。
type SeriesSource = Rc<dyn Fn() -> Vec<Series>>;

/// 创建直角坐标系图表构建器（支持折线、面积、柱状/条形、散点与双轴组合图）。
pub fn chart(series: impl IntoSeriesSource) -> Chart {
    Chart::new(series)
}

/// 可转换为图表系列列表数据源的类型（静态 `Vec<Series>`、数组、切片或响应式闭包 `Fn() -> Vec<Series>`）。
pub trait IntoSeriesSource {
    /// 转换为内部统一数据源闭包。
    fn into_series_source(self) -> SeriesSource;
}

impl IntoSeriesSource for Vec<Series> {
    fn into_series_source(self) -> SeriesSource {
        let rc = Rc::new(self);
        Rc::new(move || (*rc).clone())
    }
}

impl<const N: usize> IntoSeriesSource for [Series; N] {
    fn into_series_source(self) -> SeriesSource {
        self.to_vec().into_series_source()
    }
}

impl<F: Fn() -> Vec<Series> + 'static> IntoSeriesSource for F {
    fn into_series_source(self) -> SeriesSource {
        Rc::new(self)
    }
}

/// 底层画布绘制完成后的最新求解快照，供指针命中与键盘导航使用（不经由信号，避免循环订阅）。
struct SolvedSnapshot {
    layout: CartesianLayout,
    series: Vec<Series>,
    visible: Vec<bool>,
    palette: ChartPalette,
}

/// 参与数值形变插值的最大总点数（超过此阈值视为海量数据，直接零开销直出）。
const MAX_MORPH_POINTS: usize = 2_000;

/// 底层数据画布的 120Hz 双向显现/收起、形变与强调透明度状态（严格不订阅 hover，确保悬停时底层 0 重绘）。
#[derive(Default)]
struct CartesianDataAnim {
    mounted: bool,
    /// 每条系列的左→右显现（`0 -> 1`）/ 右→左收起（`1 -> 0`）双向轨道。
    reveals: Vec<RevealTrack>,
    /// 仅用于图例悬停柔化强调（显示/隐藏完全交给 `reveals` 双向绘制）。
    series_alpha: Vec<f32>,
    target_alpha: Vec<f32>,
    /// 归一化值域区间 `(base_norm, top_norm)`，与画布尺寸解耦，避免纵轴跨量级切换时出现过冲或刻度闪烁。
    cur_norms: Vec<Vec<(f32, f32)>>,
    target_norms: Vec<Vec<(f32, f32)>>,
    morph_active: bool,
    last_zoom: [f64; 2],
    last_time: f64,
    initialized: bool,
}

impl CartesianDataAnim {
    #[inline]
    fn reveal_of(&self, si: usize, visible: &[bool]) -> f32 {
        if self.initialized && si < self.reveals.len() {
            self.reveals[si].cur
        } else if visible.get(si).copied().unwrap_or(true) {
            1.0
        } else {
            0.0
        }
    }

    #[inline]
    fn is_hiding(&self, si: usize) -> bool {
        self.initialized && si < self.reveals.len() && self.reveals[si].target() < 0.5
    }

    #[inline]
    fn alpha_of(&self, si: usize, emphasized: Option<usize>, is_scatter: bool) -> f32 {
        if self.initialized && si < self.series_alpha.len() {
            self.series_alpha[si]
        } else if let Some(em) = emphasized
            && em != si
        {
            if is_scatter { 0.18 } else { 0.22 }
        } else {
            1.0
        }
    }
}

fn kick_data_loop(anim_ref: &Rc<RefCell<CartesianDataAnim>>, loop_ref: &AnimLoop) {
    let anim_step = Rc::clone(anim_ref);
    loop_ref.ensure_running(move || {
        let mut st = anim_step.borrow_mut();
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

        if st.morph_active {
            let mut morph_moving = false;
            for si in 0..st.cur_norms.len().min(st.target_norms.len()) {
                let len = st.cur_norms[si].len().min(st.target_norms[si].len());
                for pi in 0..len {
                    let (cb, ct) = st.cur_norms[si][pi];
                    let (tb, tt) = st.target_norms[si][pi];
                    if !tb.is_finite() || !tt.is_finite() || !cb.is_finite() || !ct.is_finite() {
                        st.cur_norms[si][pi] = (tb, tt);
                        continue;
                    }
                    let (nb, mb) = exp_approach(cb, tb, dt, 0.052, 0.0012);
                    let (nt, mt) = exp_approach(ct, tt, dt, 0.052, 0.0012);
                    st.cur_norms[si][pi] = (nb, nt);
                    morph_moving |= mb || mt;
                }
            }
            st.morph_active = morph_moving;
            moving |= morph_moving;
        }
        moving
    });
}

/// 顶层交互覆盖画布（十字准星与高亮圆环）的 120Hz 平滑滑移与原地淡出状态。
#[derive(Default)]
struct OverlayAnimState {
    last_hit: Option<ChartHover>,
    cur_anchor: [f32; 2],
    target_anchor: [f32; 2],
    cur_points: Vec<(usize, [f32; 2])>,
    target_points: Vec<(usize, [f32; 2])>,
    cur_alpha: f32,
    target_alpha: f32,
    last_time: f64,
}

fn compute_target_norms(
    series: &[Series],
    visible: &[bool],
    x_axis: &AxisOptions,
    y_left: &AxisOptions,
    y_right: Option<&AxisOptions>,
    horizontal: bool,
    zoom: [f64; 2],
) -> Vec<Vec<(f32, f32)>> {
    let probe = solve_cartesian(
        [400.0, 200.0],
        series,
        visible,
        x_axis,
        y_left,
        y_right,
        horizontal,
        zoom,
        11.0,
        |s| (s.chars().count() as f32) * 6.0,
    );
    let zero_norm = |slot: YAxisSlot| -> f32 {
        if horizontal {
            let bw = probe.plot.width.max(1.0);
            ((probe.baseline_px(slot) - probe.plot.x) / bw).clamp(0.0, 1.0)
        } else {
            let bh = probe.plot.height.max(1.0);
            ((probe.plot.bottom() - probe.baseline_px(slot)) / bh).clamp(0.0, 1.0)
        }
    };
    let val_norm = |v: f64, slot: YAxisSlot| -> f32 {
        if !v.is_finite() {
            return f32::NAN;
        }
        if horizontal {
            (probe.x_scale.map(v) - probe.plot.x) / probe.plot.width.max(1.0)
        } else {
            let py = probe.map_data(0.0, v, slot)[1];
            (probe.plot.bottom() - py) / probe.plot.height.max(1.0)
        }
    };

    series
        .iter()
        .enumerate()
        .map(|(si, s)| {
            let vis = visible.get(si).copied().unwrap_or(true);
            let z = zero_norm(s.y_axis);
            let spans = &probe.stacked[si];
            s.points
                .iter()
                .enumerate()
                .map(|(pi, p)| {
                    if !p.is_valid() {
                        return (f32::NAN, f32::NAN);
                    }
                    let sp = spans[pi];
                    if !vis {
                        let b = if sp.base.is_finite() { val_norm(sp.base, s.y_axis) } else { z };
                        (b, b)
                    } else if s.kind == SeriesKind::Scatter {
                        let t = val_norm(p.y, s.y_axis);
                        (t, t)
                    } else {
                        let b = if sp.base.is_finite() { val_norm(sp.base, s.y_axis) } else { z };
                        let t = if sp.top.is_finite() { val_norm(sp.top, s.y_axis) } else { b };
                        (b, t)
                    }
                })
                .collect()
        })
        .collect()
}

/// 直角坐标系全能图表构建器（实现 [`View`] 与 [`ElementMethods`]，支持三层定制）。
pub struct Chart {
    source: SeriesSource,
    title: Option<String>,
    subtitle: Option<String>,
    x_axis: AxisOptions,
    y_left: AxisOptions,
    y_right: Option<AxisOptions>,
    horizontal: bool,
    legend: LegendPosition,
    interactive: bool,
    crosshair: bool,
    zoomable: bool,
    zoom_slider: bool,
    brush_zoom: bool,
    on_brush: Option<BrushFn>,
    animated: bool,
    mark_lines: Vec<MarkLine>,
    mark_areas: Vec<MarkArea>,
    palette: Option<Vec<Color>>,
    state: Option<ChartState>,
    sync: Option<ChartSync>,
    empty_text: String,
    tooltip_view: Option<TooltipViewFn>,
    overlay_draw: Option<OverlayDrawFn>,
    on_data_paint: Option<Rc<dyn Fn()>>,
    root_style: Style,
    legend_style: Style,
    legend_item_style: Style,
    tooltip_style: Style,
    zoom_style: Style,
    after: Vec<Box<dyn FnOnce(Element) -> Element>>,
}

impl Chart {
    /// 创建直角坐标系图表构建器。
    pub fn new(series: impl IntoSeriesSource) -> Self {
        Self {
            source: series.into_series_source(),
            title: None,
            subtitle: None,
            x_axis: AxisOptions::number().show_grid(false).show_line(true),
            y_left: AxisOptions::number().show_grid(true).show_line(false),
            y_right: None,
            horizontal: false,
            legend: LegendPosition::Top,
            interactive: true,
            crosshair: true,
            zoomable: false,
            zoom_slider: false,
            brush_zoom: false,
            on_brush: None,
            animated: true,
            mark_lines: Vec::new(),
            mark_areas: Vec::new(),
            palette: None,
            state: None,
            sync: None,
            empty_text: "暂无图表数据".to_owned(),
            tooltip_view: None,
            overlay_draw: None,
            on_data_paint: None,
            root_style: Style::new(),
            legend_style: Style::new(),
            legend_item_style: Style::new(),
            tooltip_style: Style::new(),
            zoom_style: Style::new(),
            after: Vec::new(),
        }
    }

    /// 设置图表主标题。
    pub fn title(mut self, title: impl Into<String>) -> Self {
        self.title = Some(title.into());
        self
    }

    /// 设置图表副标题。
    pub fn subtitle(mut self, subtitle: impl Into<String>) -> Self {
        self.subtitle = Some(subtitle.into());
        self
    }

    /// 设置离散类目 X 轴（快捷等价于 `.x_axis(AxisOptions::category(labels))`）。
    pub fn categories<S: Into<String>>(mut self, labels: impl IntoIterator<Item = S>) -> Self {
        self.x_axis = AxisOptions::category(labels);
        self
    }

    /// 配置 X 轴（数值 / 时间 / 对数 / 类目、网格、范围与格式化器）。
    pub fn x_axis(mut self, axis: AxisOptions) -> Self {
        self.x_axis = axis;
        self
    }

    /// 配置左侧主 Y 轴。
    pub fn y_axis(mut self, axis: AxisOptions) -> Self {
        self.y_left = axis;
        self
    }

    /// 配置右侧次 Y 轴（供双轴组合图使用）。
    pub fn y_axis_right(mut self, axis: AxisOptions) -> Self {
        self.y_right = Some(axis);
        self
    }

    /// 切换为横向条形图模式（类目在左侧 Y 轴，数值在底部 X 轴）。
    pub fn horizontal(mut self, horizontal: bool) -> Self {
        self.horizontal = horizontal;
        self
    }

    /// 设置图例摆放位置（顶部 / 底部 / 隐藏）。
    pub fn legend(mut self, position: LegendPosition) -> Self {
        self.legend = position;
        self
    }

    /// 开关指针悬停、十字准星与 Tooltip 浮卡交互（默认开启）。
    pub fn interactive(mut self, enabled: bool) -> Self {
        self.interactive = enabled;
        self
    }

    /// 开关十字准星引导线（默认开启）。
    pub fn crosshair(mut self, show: bool) -> Self {
        self.crosshair = show;
        self
    }

    /// 开启滚轮光标中心缩放与拖拽平移（默认关闭，大数据时序图推荐开启）。
    pub fn zoomable(mut self, enabled: bool) -> Self {
        self.zoomable = enabled;
        self
    }

    /// 显示底部带全景微缩趋势的缩略范围滑块（DataZoom，开启时自动启用缩放平移）。
    pub fn zoom_slider(mut self, show: bool) -> Self {
        self.zoom_slider = show;
        if show {
            self.zoomable = true;
        }
        self
    }

    /// 开启横向框选缩放（在绘图区左键拖选即可放大至目标时段，双击复位全景；开启时自动启用缩放）。
    pub fn brush_zoom(mut self, enabled: bool) -> Self {
        self.brush_zoom = enabled;
        if enabled {
            self.zoomable = true;
        }
        self
    }

    /// 订阅框选完成回调 `(x_min, x_max)`（即使不缩放也可配合 [`Chart::brush_zoom`] 做区间统计或筛选）。
    pub fn on_brush(mut self, f: impl Fn((f64, f64)) + 'static) -> Self {
        self.on_brush = Some(Rc::new(f));
        self
    }

    /// 开关入场生长动画（默认开启；系统启用「减少动态效果」时自动跳过）。
    pub fn animated(mut self, animated: bool) -> Self {
        self.animated = animated;
        self
    }

    /// 添加参考线（如平均值、SLA 目标线）。
    pub fn mark_line(mut self, line: MarkLine) -> Self {
        self.mark_lines.push(line);
        self
    }

    /// 添加半透明警戒区间或高亮时段带。
    pub fn mark_area(mut self, area: MarkArea) -> Self {
        self.mark_areas.push(area);
        self
    }

    /// 自定义本图表实例的多系列配色板（覆盖默认主题色板）。
    pub fn palette(mut self, colors: impl Into<Vec<Color>>) -> Self {
        let colors = colors.into();
        if !colors.is_empty() {
            self.palette = Some(colors);
        }
        self
    }

    /// 传入外部无头交互状态 [`ChartState`]，用于编程式读取或控制图例、缩放与悬停。
    pub fn state(mut self, state: ChartState) -> Self {
        self.state = Some(state);
        self
    }

    /// 接入多图联动句柄 [`ChartSync`]，与其他图表实时同步十字准星与缩放窗口。
    pub fn sync(mut self, sync: ChartSync) -> Self {
        self.sync = Some(sync);
        self
    }

    /// 设置无数据时的空态提示文案。
    pub fn empty_text(mut self, text: impl Into<String>) -> Self {
        self.empty_text = text.into();
        self
    }

    /// 自定义悬停浮卡内容插槽（第 2 层局部定制）。
    pub fn tooltip_view(mut self, view: impl Fn(&ChartHover) -> Element + 'static) -> Self {
        self.tooltip_view = Some(Rc::new(view));
        self
    }

    /// 自定义底层画布叠加绘制钩子（第 3 层扩展：在坐标系完成求解后直接调用）。
    pub fn overlay_draw(mut self, draw: impl Fn(&mut Canvas, &CartesianLayout) + 'static) -> Self {
        self.overlay_draw = Some(Rc::new(draw));
        self
    }

    /// 订阅底层数据画布重绘事件（便于性能诊断或验证悬停零重绘）。
    pub fn on_data_paint(mut self, f: impl Fn() + 'static) -> Self {
        self.on_data_paint = Some(Rc::new(f));
        self
    }

    /// 局部覆盖图表根容器样式。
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

    /// 局部覆盖悬停浮卡外框样式。
    pub fn tooltip_style(mut self, style: &Style) -> Self {
        self.tooltip_style = self.tooltip_style.extend(style);
        self
    }

    /// 局部覆盖底部缩略滑块样式。
    pub fn zoom_style(mut self, style: &Style) -> Self {
        self.zoom_style = self.zoom_style.extend(style);
        self
    }

    /// 构建最终 [`Element`]。
    pub fn build(self) -> Element {
        let state = match (self.state, self.sync) {
            (Some(st), _) => st,
            (None, Some(sync)) => ChartState::with_sync(sync),
            (None, None) => ChartState::new(),
        };
        let data_loop = AnimLoop::new(self.animated);
        let data_anim: Rc<RefCell<CartesianDataAnim>> = Rc::new(RefCell::new(CartesianDataAnim::default()));
        let overlay_loop = AnimLoop::new(self.animated);
        let overlay_anim: Rc<RefCell<OverlayAnimState>> = Rc::new(RefCell::new(OverlayAnimState::default()));

        let snapshot: Rc<RefCell<Option<SolvedSnapshot>>> = Rc::new(RefCell::new(None));
        let plot_bounds = signal(Rect::default());
        let pan_origin = signal([0.0_f64, 1.0_f64]);
        let dragging = signal(false);

        let x_axis = Rc::new(self.x_axis);
        let y_left = Rc::new(self.y_left);
        let y_right = self.y_right.map(Rc::new);
        let mark_lines = Rc::new(self.mark_lines);
        let mark_areas = Rc::new(self.mark_areas);
        let palette_override = self.palette;
        let horizontal = self.horizontal;
        let interactive = self.interactive;
        let crosshair = self.crosshair;
        let zoomable = self.zoomable;
        let brush_zoom = self.brush_zoom;
        let on_brush = self.on_brush;
        let animated = self.animated;
        let empty_text = self.empty_text;
        let brush_origin = signal(0.0_f32);

        // 驱动底层数据双向显现/收起（显示：左→右，关闭：右→左）、数据形变与图例悬停柔化过渡
        // 严格不订阅 hover 或 cursor_x，确保指针扫过图表时底层数据画布始终 0 重绘！
        {
            let src_anim = Rc::clone(&self.source);
            let xa_anim = Rc::clone(&x_axis);
            let yl_anim = Rc::clone(&y_left);
            let yr_anim = y_right.clone();
            let anim_ref = Rc::clone(&data_anim);
            let loop_ref = data_loop.clone();

            effect(move || {
                let series = src_anim();
                let visible = state.visibility_vec(series.len());
                let emphasized = state.emphasized_series();
                let zoom = state.zoom();
                let n = series.len();
                let total_pts: usize = series.iter().map(|s| s.points.len()).sum();
                let allow_morph = loop_ref.is_enabled() && total_pts <= MAX_MORPH_POINTS;
                let now = clock_secs();

                // 悬停图例柔化其余系列；显隐本身交给双向 RevealTrack（左→右画入 / 右→左收回）
                let target_alpha: Vec<f32> = (0..n)
                    .map(|i| {
                        if let Some(em) = emphasized
                            && em != i
                        {
                            if series[i].kind == SeriesKind::Scatter { 0.18 } else { 0.22 }
                        } else {
                            1.0
                        }
                    })
                    .collect();

                let mut target_norms = if allow_morph {
                    compute_target_norms(&series, &visible, &xa_anim, &yl_anim, yr_anim.as_deref(), horizontal, zoom)
                } else {
                    Vec::new()
                };

                let mut st = anim_ref.borrow_mut();
                let zoom_changed = st.initialized && ((st.last_zoom[0] - zoom[0]).abs() > 1e-6 || (st.last_zoom[1] - zoom[1]).abs() > 1e-6);
                let shape_matches = st.cur_norms.len() == target_norms.len()
                    && st.cur_norms.iter().zip(&target_norms).all(|(a, b)| a.len() == b.len());
                let snap_all = !st.initialized || !loop_ref.is_enabled() || st.reveals.len() != n;

                st.last_zoom = zoom;
                if !loop_ref.is_running() {
                    st.last_time = now;
                }
                st.target_alpha = target_alpha;

                if snap_all {
                    let wait_for_mount = loop_ref.is_enabled() && !st.mounted;
                    st.reveals = (0..n)
                        .map(|i| {
                            let vis = visible.get(i).copied().unwrap_or(true);
                            if !vis {
                                RevealTrack::settled(0.0)
                            } else if wait_for_mount {
                                // 首次挂载前停在 0.0，待 on_mount 再从左侧画到右侧
                                RevealTrack::settled(0.0)
                            } else {
                                RevealTrack::settled(1.0)
                            }
                        })
                        .collect();
                    st.series_alpha = st.target_alpha.clone();
                    st.target_norms = target_norms;
                    st.cur_norms = st.target_norms.clone();
                    st.morph_active = false;
                    st.initialized = true;
                    drop(st);
                    return;
                }

                // 1. 更新每条系列的双向显现/收起轨道（显示 0→1 左到右，关闭 1→0 右到左）
                let is_mounted = st.mounted;
                let mut reveal_moving = false;
                let mut freshly_shown = vec![false; n];
                for (i, tr) in st.reveals.iter_mut().enumerate() {
                    let vis = visible.get(i).copied().unwrap_or(true);
                    let tgt = if vis && is_mounted { 1.0 } else { 0.0 };
                    if vis && tr.target() < 0.5 && tr.cur <= 0.01 {
                        freshly_shown[i] = true;
                    }
                    let dur = if tgt > 0.5 { 0.52 } else { 0.44 };
                    tr.animate_to(now, tgt, dur);
                    if (tr.cur - tgt).abs() > 1e-4 {
                        reveal_moving = true;
                    }
                }

                // 2. 更新归一化高度形变：正在右→左收回的隐藏系列保留原高度不塌陷，刚重新开启的系列直接落位后从左向右画入
                if !allow_morph || zoom_changed || !shape_matches {
                    st.target_norms = target_norms;
                    st.cur_norms = st.target_norms.clone();
                    st.morph_active = false;
                } else {
                    for i in 0..n {
                        let vis = visible.get(i).copied().unwrap_or(true);
                        if !vis {
                            // 正在收回的隐藏系列冻结在原画面高度，纯靠右→左擦除/波浪收回
                            target_norms[i] = st.cur_norms[i].clone();
                        } else if freshly_shown[i] {
                            st.cur_norms[i] = target_norms[i].clone();
                        }
                    }
                    let norms_differ = st.cur_norms.iter().zip(&target_norms).any(|(a, b)| {
                        a.iter().zip(b).any(|(&(ab, at), &(bb, bt))| {
                            (ab.is_finite() && bb.is_finite() && (ab - bb).abs() > 0.002)
                                || (at.is_finite() && bt.is_finite() && (at - bt).abs() > 0.002)
                        })
                    });
                    st.target_norms = target_norms;
                    st.morph_active = norms_differ;
                }

                let alpha_differs = st
                    .series_alpha
                    .iter()
                    .zip(&st.target_alpha)
                    .any(|(a, b)| (a - b).abs() > 0.004);
                let need_run = reveal_moving || st.morph_active || alpha_differs;
                drop(st);

                if need_run {
                    kick_data_loop(&anim_ref, &loop_ref);
                }
            });
        }

        // 1. 底层静态/数据画布（严格不订阅 hover/cursor_x，指针移动时 0 重绘！）
        let data_canvas = {
            let source = Rc::clone(&self.source);
            let x_axis = Rc::clone(&x_axis);
            let y_left = Rc::clone(&y_left);
            let y_right = y_right.clone();
            let mark_lines = Rc::clone(&mark_lines);
            let mark_areas = Rc::clone(&mark_areas);
            let pal_ov = palette_override.clone();
            let snap_write = Rc::clone(&snapshot);
            let overlay_draw = self.overlay_draw;
            let on_paint = self.on_data_paint;
            let data_loop_draw = data_loop.clone();
            let data_anim_draw = Rc::clone(&data_anim);

            canvas(move |cx| {
                let _frame = data_loop_draw.subscribe();
                if let Some(cb) = &on_paint {
                    cb();
                }
                let size = cx.size();
                if size[0] < 20.0 || size[1] < 20.0 {
                    return;
                }
                let series = source();
                let visible = state.visibility_vec(series.len());
                let emphasized = state.emphasized_series();
                let zoom = state.zoom();

                let mut pal = ChartPalette::from_theme();
                if let Some(custom) = &pal_ov {
                    pal = pal.with_series(custom.clone());
                }

                let tick_style = CanvasTextStyle::new(pal.tick_font_size).color(pal.label).tabular_numbers(true);
                let layout = solve_cartesian(
                    size,
                    &series,
                    &visible,
                    &x_axis,
                    &y_left,
                    y_right.as_deref(),
                    horizontal,
                    zoom,
                    pal.tick_font_size,
                    |s| cx.text_metrics(s, &tick_style).map_or_else(|| (s.chars().count() as f32) * pal.tick_font_size * 0.6, |m| m.width),
                );

                // 先画网格、警戒区与参考线背景
                paint_axes_and_grid(cx, &layout, &x_axis, &y_left, y_right.as_deref(), &pal);
                paint_mark_areas(cx, &layout, &mark_areas, &pal);

                // 绘图区内裁剪绘制各系列主图形
                let anim_st = data_anim_draw.borrow();
                cx.save();
                cx.clip_rect(layout.plot.x - 1.0, layout.plot.y - 1.0, layout.plot.width + 2.0, layout.plot.height + 2.0);
                paint_bar_series(cx, &layout, &series, &visible, emphasized, &anim_st, &pal);
                paint_candlestick_series(cx, &layout, &series, &visible, emphasized, &anim_st, &pal);
                paint_boxplot_series(cx, &layout, &series, &visible, emphasized, &anim_st, &pal);
                paint_line_and_area_series(cx, &layout, &series, &visible, emphasized, &anim_st, &pal);
                paint_scatter_series(cx, &layout, &series, &visible, emphasized, &anim_st, &pal);
                paint_mark_lines(cx, &layout, &mark_lines, &pal);
                if let Some(custom) = &overlay_draw {
                    custom(cx, &layout);
                }
                cx.restore();
                drop(anim_st);

                *snap_write.borrow_mut() = Some(SolvedSnapshot { layout, series, visible, palette: pal });
            })
            .name("charts:data-canvas")
            .position(px(0.0), px(0.0))
            .full_size(true)
        };

        // 2. 顶层轻量交互覆盖画布（十字准星与高亮节点 120Hz 平滑滑移 + 原地淡出，与底层画布彻底隔离）
        {
            let x_axis_ov = Rc::clone(&x_axis);
            let snap_ov = Rc::clone(&snapshot);
            let ov_ref = Rc::clone(&overlay_anim);
            let ov_loop = overlay_loop.clone();

            effect(move || {
                if !interactive {
                    return;
                }
                let local_hover = state.hover();
                let sync_x = state.sync().and_then(|s| s.cursor_x());
                let snap_guard = snap_ov.borrow();
                let active_hover = local_hover.or_else(|| {
                    let snap = snap_guard.as_ref()?;
                    let x = sync_x?;
                    compute_hover_at_x(snap, &x_axis_ov, x)
                });
                drop(snap_guard);

                let now = clock_secs();
                let mut st = ov_ref.borrow_mut();
                if !ov_loop.is_running() {
                    st.last_time = now;
                }

                match active_hover {
                    Some(hit) => {
                        let pts: Vec<(usize, [f32; 2])> = hit.items.iter().map(|it| (it.series_index, it.point)).collect();
                        let was_hidden = st.cur_alpha <= 0.05;
                        st.target_anchor = hit.anchor;
                        st.target_points = pts.clone();
                        st.target_alpha = 1.0;
                        st.last_hit = Some(hit);

                        if !ov_loop.is_enabled() {
                            st.cur_anchor = st.target_anchor;
                            st.cur_points = st.target_points.clone();
                            st.cur_alpha = 1.0;
                            drop(st);
                            ov_loop.invalidate();
                            return;
                        }
                        if was_hidden {
                            // 首次进入画布时就地显现，绝不从边缘飞入
                            st.cur_anchor = st.target_anchor;
                            st.cur_points = pts;
                        } else {
                            let old = st.cur_points.clone();
                            st.cur_points = st
                                .target_points
                                .iter()
                                .map(|&(si, tp)| {
                                    let prev = old.iter().find(|&&(osi, _)| osi == si).map_or(tp, |&(_, p)| p);
                                    (si, prev)
                                })
                                .collect();
                        }
                    }
                    None => {
                        st.target_alpha = 0.0;
                        if !ov_loop.is_enabled() {
                            st.cur_alpha = 0.0;
                            st.last_hit = None;
                            drop(st);
                            ov_loop.invalidate();
                            return;
                        }
                    }
                }
                drop(st);

                let ov_step = Rc::clone(&ov_ref);
                ov_loop.ensure_running(move || {
                    let mut st = ov_step.borrow_mut();
                    let t_now = clock_secs();
                    let dt = ((t_now - st.last_time) as f32).clamp(0.0, 0.05);
                    st.last_time = t_now;

                    let mut moving = false;
                    let (ax, mx) = exp_approach(st.cur_anchor[0], st.target_anchor[0], dt, 0.022, 0.25);
                    let (ay, my) = exp_approach(st.cur_anchor[1], st.target_anchor[1], dt, 0.022, 0.25);
                    st.cur_anchor = [ax, ay];
                    moving |= mx || my;

                    for i in 0..st.cur_points.len().min(st.target_points.len()) {
                        let (si, cp) = st.cur_points[i];
                        let (_, tp) = st.target_points[i];
                        let (nx, mpx) = exp_approach(cp[0], tp[0], dt, 0.022, 0.25);
                        let (ny, mpy) = exp_approach(cp[1], tp[1], dt, 0.022, 0.25);
                        st.cur_points[i] = (si, [nx, ny]);
                        moving |= mpx || mpy;
                    }

                    let (na, ma) = exp_approach(st.cur_alpha, st.target_alpha, dt, 0.025, 0.008);
                    st.cur_alpha = na;
                    moving |= ma;
                    if st.cur_alpha <= 0.008 && st.target_alpha <= 0.0 {
                        st.last_hit = None;
                    }
                    moving
                });
            });
        }

        let snap_overlay = Rc::clone(&snapshot);
        let ov_read = Rc::clone(&overlay_anim);
        let ov_loop_draw = overlay_loop;
        let overlay_canvas = canvas(move |cx| {
            let _frame = ov_loop_draw.subscribe();
            let brush = state.brush_pixels();
            let size = cx.size();
            if size[0] < 20.0 || size[1] < 20.0 || !interactive {
                return;
            }
            let snap_guard = snap_overlay.borrow();
            let Some(snap) = snap_guard.as_ref() else {
                return;
            };
            // 框选拖拽高亮区（绘制在顶层画布，底层数据 0 重绘）
            if let Some([bx0, bx1]) = brush {
                let plot = snap.layout.plot;
                let left = bx0.min(bx1).clamp(plot.x, plot.right());
                let right = bx0.max(bx1).clamp(plot.x, plot.right());
                let bw = right - left;
                if bw > 1.0 {
                    let accent = snap.palette.color_at(0);
                    cx.fill_rect(left, plot.y, bw, plot.height, accent.with_alpha(0.14));
                    let edge = Stroke::new(cx.pixel().max(1.0));
                    cx.line([left, plot.y], [left, plot.bottom()], edge, accent.with_alpha(0.65));
                    cx.line([right, plot.y], [right, plot.bottom()], edge, accent.with_alpha(0.65));
                }
                return;
            }
            let ov = ov_read.borrow();
            if ov.cur_alpha <= 0.01 {
                return;
            }
            let Some(hit) = &ov.last_hit else {
                return;
            };
            paint_crosshair_and_highlights(
                cx,
                &snap.layout,
                hit,
                ov.cur_anchor,
                &ov.cur_points,
                ov.cur_alpha,
                &snap.palette,
                crosshair,
            );
        })
        .name("charts:overlay-canvas")
        .position(px(0.0), px(0.0))
        .full_size(true)
        .stack_order(10);

        // 3. 原生智能避障悬停浮卡层（120Hz 合成层弹簧滑移 + 原地淡出）
        let tooltip_layer = build_tooltip_layer(
            move || if interactive && !dragging.get() { state.hover() } else { None },
            move || {
                let r = plot_bounds.get();
                [r.width, r.height]
            },
            self.tooltip_style,
            self.tooltip_view,
            animated,
        );

        // 4. 空态提示层（全空或所有系列无有效数据时显示）
        let has_data = {
            let src = Rc::clone(&self.source);
            memo(move || src().iter().any(Series::has_valid_data))
        };
        let empty_layer = rect()
            .position(px(0.0), px(0.0))
            .full_size(true)
            .stack_order(15)
            .child_when(move || !has_data.get(), move || {
                row().name("charts:empty").style(&parts::EMPTY.style()).full_size(true).child(text(empty_text.clone()))
            });

        // 登记矢量 SVG 导出回调（允许外部按钮通过 state.export_svg() 一键导出当前图表）
        {
            let snap_export = Rc::clone(&snapshot);
            let xa_exp = Rc::clone(&x_axis);
            let yl_exp = Rc::clone(&y_left);
            let yr_exp = y_right.clone();
            let ml_exp = Rc::clone(&mark_lines);
            let ma_exp = Rc::clone(&mark_areas);
            state.set_exporter(Rc::new(move || {
                let guard = snap_export.borrow();
                match guard.as_ref() {
                    Some(snap) => export_cartesian_svg(
                        &snap.layout,
                        &snap.series,
                        &snap.visible,
                        &xa_exp,
                        &yl_exp,
                        yr_exp.as_deref(),
                        &ml_exp,
                        &ma_exp,
                        &snap.palette,
                    ),
                    None => String::new(),
                }
            }));
        }

        // 5. 画布交互舞台（指针命中、滚轮缩放、拖拽平移、双击复位、键盘无障碍导航）
        let snap_move = Rc::clone(&snapshot);
        let x_axis_move = Rc::clone(&x_axis);
        let snap_wheel = Rc::clone(&snapshot);
        let snap_drag = Rc::clone(&snapshot);
        let snap_key = Rc::clone(&snapshot);
        let x_axis_key = Rc::clone(&x_axis);
        let anim_mount = Rc::clone(&data_anim);
        let loop_mount = data_loop;

        let a11y_title = self.title.clone().unwrap_or_else(|| "数据图表".to_owned());
        let a11y_value = move || {
            if let Some(h) = state.hover() {
                let summary: Vec<String> = h.items.iter().map(|it| format!("{} {}", it.name, it.formatted_value)).collect();
                format!("{}：{}", h.title, summary.join("，"))
            } else {
                "使用左右方向键查看数据点".to_owned()
            }
        };

        let stage = rect()
            .name("charts:stage")
            .grow(1)
            .min_width(80)
            .min_height(120)
            .report_bounds(plot_bounds)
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
                let mut any_visible = false;
                let n = st.reveals.len();
                let vis = untracked(|| state.visibility_vec(n));
                for (i, tr) in st.reveals.iter_mut().enumerate() {
                    if vis.get(i).copied().unwrap_or(true) {
                        tr.animate_to(now, 1.0, 0.62);
                        any_visible = true;
                    }
                }
                drop(st);
                if any_visible {
                    kick_data_loop(&anim_mount, &loop_mount);
                }
            })
            .focusable(interactive)
            .accessibility_role(Role::Region)
            .accessibility_name(a11y_title)
            .accessibility_value_text(a11y_value)
            .cursor(move || {
                if dragging.get() {
                    if brush_zoom { Cursor::Crosshair } else { Cursor::Grabbing }
                } else if zoomable && !brush_zoom && state.is_zoomed() {
                    Cursor::Grab
                } else if interactive {
                    Cursor::Crosshair
                } else {
                    Cursor::Default
                }
            })
            .on_pointer_move(move |e: &PointerEvent| {
                if !interactive || dragging.get_untracked() {
                    return;
                }
                let guard = snap_move.borrow();
                let Some(snap) = guard.as_ref() else {
                    return;
                };
                if !snap.layout.plot.contains(e.position) {
                    state.clear_hover();
                    return;
                }
                let hit = compute_hover_at_pointer(snap, &x_axis_move, e.position);
                state.set_hover(hit);
            })
            .on_pointer_leave(move |_: &PointerEvent| {
                if !dragging.get_untracked() {
                    state.clear_hover();
                }
            })
            .on_wheel(move |e: &WheelEvent| {
                if !zoomable {
                    return;
                }
                let dy = match e.delta {
                    WheelDelta::Pixels([_, y]) => y,
                    WheelDelta::Lines([_, y]) => y * 24.0,
                };
                if dy.abs() < 0.01 {
                    return;
                }
                let guard = snap_wheel.borrow();
                let Some(snap) = guard.as_ref() else {
                    return;
                };
                if !snap.layout.plot.contains(e.position) {
                    return;
                }
                let ratio = ((e.position[0] - snap.layout.plot.x) / snap.layout.plot.width.max(1.0)).clamp(0.0, 1.0);
                // 向上滚（dy < 0）放大，向下滚（dy > 0）缩小
                let factor = (1.0 + f64::from(dy.clamp(-120.0, 120.0)) * 0.0025).clamp(0.75, 1.35);
                state.zoom_around(f64::from(ratio), factor);
                e.stop_propagation();
                e.prevent_builtin(Builtin::SCROLL);
            })
            .on_drag(move |e: &DragEvent| {
                if (!zoomable && !brush_zoom && on_brush.is_none()) || e.button != MouseButton::Left {
                    return;
                }
                let use_brush = (brush_zoom || on_brush.is_some()) && !horizontal;
                match e.phase {
                    GesturePhase::Start => {
                        if use_brush {
                            let in_plot = snap_drag.borrow().as_ref().is_some_and(|s| s.layout.plot.contains(e.position));
                            if in_plot {
                                brush_origin.set(e.position[0]);
                                state.set_brush_pixels(Some([e.position[0], e.position[0]]));
                                dragging.set(true);
                                state.clear_hover();
                                e.claim_gesture();
                            }
                        } else if state.is_zoomed() {
                            pan_origin.set(state.zoom_untracked());
                            dragging.set(true);
                            state.clear_hover();
                            e.claim_gesture();
                        }
                    }
                    GesturePhase::Move => {
                        if !dragging.get_untracked() {
                            return;
                        }
                        if use_brush {
                            let x0 = brush_origin.get_untracked();
                            state.set_brush_pixels(Some([x0, e.position[0]]));
                        } else {
                            let plot_w = snap_drag.borrow().as_ref().map_or(200.0, |s| s.layout.plot.width.max(1.0));
                            let [lo0, hi0] = pan_origin.get_untracked();
                            let span = hi0 - lo0;
                            let delta = -f64::from(e.translation[0] / plot_w) * span;
                            let next_lo = (lo0 + delta).clamp(0.0, (1.0 - span).max(0.0));
                            state.set_zoom(next_lo, next_lo + span);
                        }
                    }
                    GesturePhase::End => {
                        if use_brush && dragging.get_untracked() {
                            if let Some([bx0, bx1]) = untracked(|| state.brush_pixels()) {
                                let guard = snap_drag.borrow();
                                if let Some(snap) = guard.as_ref() {
                                    let plot = snap.layout.plot;
                                    let left = bx0.min(bx1).clamp(plot.x, plot.right());
                                    let right = bx0.max(bx1).clamp(plot.x, plot.right());
                                    if right - left >= 10.0 {
                                        if let Some(cb) = &on_brush {
                                            let dx0 = snap.layout.invert_primary([left, plot.y]);
                                            let dx1 = snap.layout.invert_primary([right, plot.y]);
                                            cb((dx0.min(dx1), dx0.max(dx1)));
                                        }
                                        if brush_zoom {
                                            let r0 = f64::from((left - plot.x) / plot.width.max(1.0));
                                            let r1 = f64::from((right - plot.x) / plot.width.max(1.0));
                                            let [zlo, zhi] = state.zoom_untracked();
                                            let zspan = zhi - zlo;
                                            state.set_zoom(zlo + zspan * r0, zlo + zspan * r1);
                                        }
                                    }
                                }
                            }
                            state.set_brush_pixels(None);
                        }
                        dragging.set(false);
                    }
                    GesturePhase::Cancel => {
                        state.set_brush_pixels(None);
                        dragging.set(false);
                    }
                }
            })
            .on_double_click(move || {
                if zoomable {
                    state.reset_zoom();
                }
            })
            .on_key_down(move |e: &KeyEvent| {
                if !interactive {
                    return;
                }
                let guard = snap_key.borrow();
                let Some(snap) = guard.as_ref() else {
                    return;
                };
                let max_len = snap.series.iter().map(Series::item_count).max().unwrap_or(0);
                if max_len == 0 {
                    return;
                }
                match &e.key {
                    Key::Named(NamedKey::ArrowRight) => {
                        let next = state.keyboard_index().map_or(0, |i| (i + 1).min(max_len - 1));
                        state.set_keyboard_index(Some(next));
                        if let Some(x) = first_x_at_index(&snap.series, &snap.visible, next) {
                            state.set_hover(compute_hover_at_x(snap, &x_axis_key, x));
                        }
                        e.stop_propagation();
                    }
                    Key::Named(NamedKey::ArrowLeft) => {
                        let next = state.keyboard_index().map_or(max_len - 1, |i| i.saturating_sub(1));
                        state.set_keyboard_index(Some(next));
                        if let Some(x) = first_x_at_index(&snap.series, &snap.visible, next) {
                            state.set_hover(compute_hover_at_x(snap, &x_axis_key, x));
                        }
                        e.stop_propagation();
                    }
                    Key::Named(NamedKey::Home) => {
                        state.set_keyboard_index(Some(0));
                        if let Some(x) = first_x_at_index(&snap.series, &snap.visible, 0) {
                            state.set_hover(compute_hover_at_x(snap, &x_axis_key, x));
                        }
                        e.stop_propagation();
                    }
                    Key::Named(NamedKey::End) => {
                        let last = max_len - 1;
                        state.set_keyboard_index(Some(last));
                        if let Some(x) = first_x_at_index(&snap.series, &snap.visible, last) {
                            state.set_hover(compute_hover_at_x(snap, &x_axis_key, x));
                        }
                        e.stop_propagation();
                    }
                    Key::Named(NamedKey::Escape) => {
                        state.set_keyboard_index(None);
                        state.clear_hover();
                        e.stop_propagation();
                    }
                    Key::Character(ch) if zoomable && (ch == "+" || ch == "=") => {
                        state.zoom_around(0.5, 0.78);
                        e.stop_propagation();
                    }
                    Key::Character(ch) if zoomable && ch == "-" => {
                        state.zoom_around(0.5, 1.28);
                        e.stop_propagation();
                    }
                    Key::Character(ch) if zoomable && ch == "0" => {
                        state.reset_zoom();
                        e.stop_propagation();
                    }
                    _ => {}
                }
            })
            .child(data_canvas)
            .child(overlay_canvas)
            .child(tooltip_layer)
            .child(empty_layer);

        // 6. 可交互图例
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

        let mut root = column().name("charts:root").style(&parts::ROOT.style()).style(&self.root_style);

        // 头部：标题 + 副标题 + 顶置图例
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

        if self.zoom_slider {
            let src = Rc::clone(&self.source);
            root = root.child(build_zoom_slider(state, move || src(), palette_override.clone(), self.zoom_style));
        }

        if self.legend == LegendPosition::Bottom {
            root = root.child(build_legend_el());
        }

        self.after.into_iter().fold(root, |el, f| f(el))
    }
}

impl ElementMethods for Chart {
    fn element(mut self, f: impl FnOnce(Element) -> Element + 'static) -> Self {
        self.after.push(Box::new(f));
        self
    }
}

impl View for Chart {
    fn into_element(self) -> Element {
        self.build()
    }
}

// ── 画布渲染细节函数 ────────────────────────────────────────────────────────

#[inline]
fn snap_px(coord: f32, pixel: f32) -> f32 {
    if pixel <= 0.0 {
        coord
    } else {
        (coord / pixel).round() * pixel + pixel * 0.5
    }
}

fn paint_axes_and_grid(
    cx: &mut Canvas,
    layout: &CartesianLayout,
    x_axis: &AxisOptions,
    y_left: &AxisOptions,
    y_right: Option<&AxisOptions>,
    pal: &ChartPalette,
) {
    let px_unit = cx.pixel();
    let plot = layout.plot;
    let grid_stroke = Stroke::new(px_unit);
    let axis_stroke = Stroke::new(px_unit);
    let label_left = CanvasTextStyle::new(pal.tick_font_size).color(pal.label).tabular_numbers(true).align(Align::End, Align::Center);
    let label_right = CanvasTextStyle::new(pal.tick_font_size).color(pal.label).tabular_numbers(true).align(Align::Start, Align::Center);
    let label_bottom = CanvasTextStyle::new(pal.tick_font_size).color(pal.label).tabular_numbers(true).align(Align::Center, Align::Start);

    // 1. 纵轴网格与左轴刻度
    let show_y_grid = if layout.horizontal { x_axis.show_grid } else { y_left.show_grid };
    let show_y_labels = if layout.horizontal { x_axis.visible } else { y_left.visible };
    for tick in &layout.y_left_ticks {
        let y = snap_px(layout.y_left_scale.map(tick.value), px_unit);
        if y < plot.y - 1.0 || y > plot.bottom() + 1.0 {
            continue;
        }
        if show_y_grid && !layout.horizontal {
            cx.line([plot.x, y], [plot.right(), y], grid_stroke, pal.grid);
        }
        if show_y_labels {
            cx.text(plot.x - 8.0, y, tick.label.as_str(), &label_left);
        }
    }

    // 2. 右侧次纵轴刻度
    if let Some(yr_scale) = &layout.y_right_scale {
        let yr_visible = y_right.is_none_or(|c| c.visible);
        if yr_visible {
            for tick in &layout.y_right_ticks {
                let y = snap_px(yr_scale.map(tick.value), px_unit);
                if y >= plot.y - 1.0 && y <= plot.bottom() + 1.0 {
                    cx.text(plot.right() + 8.0, y, tick.label.as_str(), &label_right);
                }
            }
        }
    }

    // 3. 横轴网格与底部刻度（按防重叠步长抽稀）
    let show_x_grid = if layout.horizontal { y_left.show_grid } else { x_axis.show_grid };
    let show_x_labels = if layout.horizontal { y_left.visible } else { x_axis.visible };
    let step = layout.x_label_step.max(1);
    for (idx, tick) in layout.x_ticks.iter().enumerate() {
        let x = snap_px(layout.x_scale.map(tick.value), px_unit);
        if x < plot.x - 1.0 || x > plot.right() + 1.0 {
            continue;
        }
        if show_x_grid {
            cx.line([x, plot.y], [x, plot.bottom()], grid_stroke, pal.grid);
        }
        if show_x_labels && (idx % step == 0 || (idx + 1 == layout.x_ticks.len() && idx % step > step / 2)) {
            cx.text(x, plot.bottom() + 7.0, tick.label.as_str(), &label_bottom);
        }
    }

    // 4. 坐标轴基线
    let draw_bottom_line = if layout.horizontal { y_left.show_line } else { x_axis.show_line };
    if draw_bottom_line {
        let y = snap_px(plot.bottom(), px_unit);
        cx.line([plot.x, y], [plot.right(), y], axis_stroke, pal.axis);
    }
    let draw_left_line = if layout.horizontal { x_axis.show_line } else { y_left.show_line };
    if draw_left_line {
        let x = snap_px(plot.x, px_unit);
        cx.line([x, plot.y], [x, plot.bottom()], axis_stroke, pal.axis);
    }

    // 5. 可选轴标题
    if let Some(title) = &x_axis.title
        && x_axis.visible
        && !layout.horizontal
    {
        let st = CanvasTextStyle::new(pal.axis_title_size).color(pal.label).align(Align::Center, Align::End);
        cx.text(plot.x + plot.width * 0.5, layout.canvas_size[1] - 2.0, title.as_str(), &st);
    }
    if let Some(title) = &y_left.title
        && y_left.visible
        && !layout.horizontal
    {
        let st = CanvasTextStyle::new(pal.axis_title_size).color(pal.label).align(Align::Start, Align::Start);
        cx.text(4.0, 0.0, title.as_str(), &st);
    }
    if let Some(cfg) = y_right
        && let Some(title) = &cfg.title
        && cfg.visible
        && !layout.horizontal
    {
        let st = CanvasTextStyle::new(pal.axis_title_size).color(pal.label).align(Align::End, Align::Start);
        cx.text(layout.canvas_size[0] - 4.0, 0.0, title.as_str(), &st);
    }
}

fn paint_mark_areas(cx: &mut Canvas, layout: &CartesianLayout, areas: &[MarkArea], pal: &ChartPalette) {
    let plot = layout.plot;
    let label_st = CanvasTextStyle::new(pal.tick_font_size).color(pal.label).align(Align::End, Align::Start);
    for area in areas {
        let col = area.color.unwrap_or_else(|| pal.mark.with_alpha(0.11));
        match area.axis {
            MarkAxis::Y(slot) => {
                let scale = match slot {
                    YAxisSlot::Left => &layout.y_left_scale,
                    YAxisSlot::Right => layout.y_right_scale.as_ref().unwrap_or(&layout.y_left_scale),
                };
                let y0 = scale.map(area.start).clamp(plot.y, plot.bottom());
                let y1 = scale.map(area.end).clamp(plot.y, plot.bottom());
                let (top, h) = (y0.min(y1), (y1 - y0).abs());
                if h > 0.5 {
                    cx.fill_rect(plot.x, top, plot.width, h, col);
                    if let Some(lbl) = &area.label {
                        cx.text(plot.right() - 6.0, top + 4.0, lbl.as_str(), &label_st);
                    }
                }
            }
            MarkAxis::X => {
                let x0 = layout.x_scale.map(area.start - layout.category_offset as f64).clamp(plot.x, plot.right());
                let x1 = layout.x_scale.map(area.end - layout.category_offset as f64).clamp(plot.x, plot.right());
                let (left, w) = (x0.min(x1), (x1 - x0).abs());
                if w > 0.5 {
                    cx.fill_rect(left, plot.y, w, plot.height, col);
                    if let Some(lbl) = &area.label {
                        cx.text(left + w - 4.0, plot.y + 4.0, lbl.as_str(), &label_st);
                    }
                }
            }
        }
    }
}

fn paint_mark_lines(cx: &mut Canvas, layout: &CartesianLayout, lines: &[MarkLine], pal: &ChartPalette) {
    let plot = layout.plot;
    let px_unit = cx.pixel();
    for ml in lines {
        let col = ml.color.unwrap_or(pal.mark);
        let stroke = if ml.dashed { Stroke::new(1.25).dash(4.0, 3.0) } else { Stroke::new(1.25) };
        let lbl_style = CanvasTextStyle::new(pal.tick_font_size).color(col).font_weight(500.0);
        match ml.axis {
            MarkAxis::Y(slot) => {
                let scale = match slot {
                    YAxisSlot::Left => &layout.y_left_scale,
                    YAxisSlot::Right => layout.y_right_scale.as_ref().unwrap_or(&layout.y_left_scale),
                };
                let y = snap_px(scale.map(ml.value), px_unit);
                if y >= plot.y && y <= plot.bottom() {
                    cx.line([plot.x, y], [plot.right(), y], stroke, col);
                    if let Some(lbl) = &ml.label {
                        cx.text(plot.right() - 4.0, y - 4.0, lbl.as_str(), &lbl_style.align(Align::End, Align::End));
                    }
                }
            }
            MarkAxis::X => {
                let x = snap_px(layout.x_scale.map(ml.value - layout.category_offset as f64), px_unit);
                if x >= plot.x && x <= plot.right() {
                    cx.line([x, plot.y], [x, plot.bottom()], stroke, col);
                    if let Some(lbl) = &ml.label {
                        cx.text(x + 4.0, plot.y + 4.0, lbl.as_str(), &lbl_style.align(Align::Start, Align::Start));
                    }
                }
            }
        }
    }
}

/// 绘制柱状 / 条形系列（支持分组、堆叠、100% 堆叠、正负双向、背景轨、显示左→右波浪入场与关闭右→左反向收回）。
fn paint_bar_series(
    cx: &mut Canvas,
    layout: &CartesianLayout,
    series: &[Series],
    visible: &[bool],
    emphasized: Option<usize>,
    anim_st: &CartesianDataAnim,
    pal: &ChartPalette,
) {
    // 分配逻辑柱槽：同堆叠分组共享同一个水平/垂直槽位；正在右→左收回的隐藏系列暂留槽位，避免兄弟柱突跳
    let mut slot_keys: Vec<String> = Vec::new();
    let mut series_slot: BTreeMap<usize, usize> = BTreeMap::new();
    for (si, s) in series.iter().enumerate() {
        if s.kind != SeriesKind::Bar || anim_st.reveal_of(si, visible) <= 0.001 {
            continue;
        }
        let key = match s.stack.group_name() {
            Some(g) => format!("stack:{}:{g}", matches!(s.y_axis, YAxisSlot::Right)),
            None => format!("solo:{si}"),
        };
        let slot_idx = if let Some(pos) = slot_keys.iter().position(|k| k == &key) {
            pos
        } else {
            slot_keys.push(key);
            slot_keys.len() - 1
        };
        series_slot.insert(si, slot_idx);
    }
    let num_slots = slot_keys.len();
    if num_slots == 0 {
        return;
    }

    let band_w = match if layout.horizontal { &layout.y_left_scale } else { &layout.x_scale } {
        ResolvedScale::Band(b) => b.band_width(),
        _ => {
            let max_pts = series.iter().filter(|s| s.kind == SeriesKind::Bar).map(|s| s.points.len()).max().unwrap_or(1);
            let axis_len = if layout.horizontal { layout.plot.height } else { layout.plot.width };
            (axis_len / (max_pts.max(1) as f32)) * 0.65
        }
    };
    let slot_gap = if num_slots > 1 { (band_w * 0.08).clamp(2.0, 5.0) } else { 0.0 };
    let raw_bar_w = ((band_w - slot_gap * (num_slots.saturating_sub(1) as f32)) / (num_slots as f32)).max(2.0);
    let has_norms = anim_st.cur_norms.len() == series.len();

    for (si, s) in series.iter().enumerate() {
        let Some(&slot_idx) = series_slot.get(&si) else {
            continue;
        };
        let reveal = anim_st.reveal_of(si, visible);
        if reveal <= 0.001 {
            continue;
        }
        let vis = visible.get(si).copied().unwrap_or(true);
        let alpha_mul = anim_st.alpha_of(si, emphasized, false);
        let color = s.color.unwrap_or_else(|| pal.color_at(si)).with_alpha(alpha_mul);
        let bar_w = s.bar_max_width.map_or(raw_bar_w, |m| raw_bar_w.min(m)).max(2.0);
        let total_group_w = bar_w * (num_slots as f32) + slot_gap * (num_slots.saturating_sub(1) as f32);
        let slot_offset = -total_group_w * 0.5 + (slot_idx as f32) * (bar_w + slot_gap);
        let spans = &layout.stacked[si];
        let pt_count = s.points.len();
        let norm_row = if (anim_st.morph_active || !vis) && has_norms && anim_st.cur_norms[si].len() == pt_count {
            Some(&anim_st.cur_norms[si])
        } else {
            None
        };

        for (pi, p) in s.points.iter().enumerate() {
            if !p.is_valid() {
                continue;
            }
            let sp = spans[pi];
            if !sp.base.is_finite() || !sp.top.is_finite() {
                continue;
            }
            // 显示时自左向右波浪展开，关闭时（reveal 1→0）精确反向自右向左波浪收回
            let local_t = stagger_t(reveal, pi, pt_count, 0.36);
            let anim = if anim_st.is_hiding(si) { ease_out_cubic(local_t) } else { ease_out_quart(local_t) };
            let r = if sp.is_outermost || !vis { pal.bar_radius.min(bar_w * 0.45) } else { 0.0 };

            if layout.horizontal {
                let cy = layout.y_left_scale.map(p.x - layout.category_offset as f64);
                let y = cy + slot_offset;
                if y + bar_w < layout.plot.y - 2.0 || y > layout.plot.bottom() + 2.0 {
                    continue;
                }
                if s.bar_track && slot_idx == 0 {
                    cx.fill_round_rect(layout.plot.x, y, layout.plot.width, bar_w, r, pal.bar_track);
                }
                let (x_base, x_target) = if let Some(nr) = norm_row
                    && nr[pi].0.is_finite()
                    && nr[pi].1.is_finite()
                {
                    (layout.plot.x + nr[pi].0 * layout.plot.width, layout.plot.x + nr[pi].1 * layout.plot.width)
                } else {
                    (layout.x_scale.map(sp.base), layout.x_scale.map(sp.top))
                };
                let x_end = x_base + (x_target - x_base) * anim;
                let (left, w) = (x_base.min(x_end), (x_end - x_base).abs());
                if w < 0.5 {
                    continue;
                }
                let radii = if x_end >= x_base { [0.0, r, r, 0.0] } else { [r, 0.0, 0.0, r] };
                if r > 0.25 {
                    cx.fill_path(&rounded_bar_path(left, y, w, bar_w, radii), color);
                } else {
                    cx.fill_rect(left, y, w, bar_w, color);
                }
            } else {
                let cx_pos = layout.map_data(p.x, 0.0, s.y_axis)[0];
                let x = cx_pos + slot_offset;
                if x + bar_w < layout.plot.x - 2.0 || x > layout.plot.right() + 2.0 {
                    continue;
                }
                if s.bar_track && sp.base.abs() < 1e-9 {
                    cx.fill_round_rect(x, layout.plot.y, bar_w, layout.plot.height, r, pal.bar_track);
                }
                let (y_base, y_target) = if let Some(nr) = norm_row
                    && nr[pi].0.is_finite()
                    && nr[pi].1.is_finite()
                {
                    (layout.plot.bottom() - nr[pi].0 * layout.plot.height, layout.plot.bottom() - nr[pi].1 * layout.plot.height)
                } else {
                    (layout.map_data(p.x, sp.base, s.y_axis)[1], layout.map_data(p.x, sp.top, s.y_axis)[1])
                };
                let y_end = y_base + (y_target - y_base) * anim;
                let (top, h) = (y_base.min(y_end), (y_end - y_base).abs());
                if h < 0.5 {
                    continue;
                }
                let radii = if y_end <= y_base { [r, r, 0.0, 0.0] } else { [0.0, 0.0, r, r] };
                if r > 0.25 {
                    cx.fill_path(&rounded_bar_path(x, top, bar_w, h, radii), color);
                } else {
                    cx.fill_rect(x, top, bar_w, h, color);
                }
            }
        }
    }
}

/// 绘制折线与面积系列（每条系列独立裁剪：显示从左到右画入，关闭从右到左反向收回；内置 LTTB 降采样与单调平滑样条）。
fn paint_line_and_area_series(
    cx: &mut Canvas,
    layout: &CartesianLayout,
    series: &[Series],
    visible: &[bool],
    emphasized: Option<usize>,
    anim_st: &CartesianDataAnim,
    pal: &ChartPalette,
) {
    if layout.horizontal {
        return;
    }
    let (vis_lo, vis_hi) = match &layout.x_scale {
        ResolvedScale::Band(b) => (layout.category_offset as f64, (layout.category_offset + b.count) as f64),
        _ => layout.x_scale.domain(),
    };
    let max_samples = ((layout.plot.width * 1.5).ceil() as usize).clamp(200, 1800);
    let has_norms = anim_st.cur_norms.len() == series.len();

    for (si, s) in series.iter().enumerate() {
        if !matches!(s.kind, SeriesKind::Line | SeriesKind::Area) {
            continue;
        }
        let reveal = anim_st.reveal_of(si, visible);
        if reveal <= 0.001 {
            continue;
        }
        let vis = visible.get(si).copied().unwrap_or(true);
        let alpha_mul = anim_st.alpha_of(si, emphasized, false);
        let color = s.color.unwrap_or_else(|| pal.color_at(si)).with_alpha(alpha_mul);
        let width = if emphasized == Some(si) { s.line_width + 0.8 } else { s.line_width };
        let mut stroke = Stroke::new(width).round();
        if let Some([on, off]) = s.dash {
            stroke = stroke.dash(on, off);
        }

        // 每条系列独立裁剪：显示 0→1 从左到右绘制，关闭 1→0 从右到左擦除收回
        let clipped = reveal < 0.999;
        if clipped {
            cx.save();
            cx.clip_rect(
                layout.plot.x - 4.0,
                layout.plot.y - 4.0,
                (layout.plot.width + 8.0) * reveal,
                layout.plot.height + 8.0,
            );
        }

        let is_stacked = s.stack.group_name().is_some();
        let baseline_y = layout.baseline_px(s.y_axis);
        let norm_row = if (anim_st.morph_active || !vis) && has_norms && anim_st.cur_norms[si].len() == s.points.len() {
            Some(&anim_st.cur_norms[si])
        } else {
            None
        };

        // 按缺失断点（NaN）切分连续有效段分别绘制
        let mut seg_top: Vec<[f32; 2]> = Vec::new();
        let mut seg_bot: Vec<[f32; 2]> = Vec::new();
        let flush_segment = |cx: &mut Canvas, top: &[[f32; 2]], bot: &[[f32; 2]]| {
            if top.is_empty() {
                return;
            }
            if s.kind == SeriesKind::Area && top.len() >= 2 {
                let area_path = build_area_path(top, bot, s.curve);
                let top_alpha = (s.area_opacity * alpha_mul).clamp(0.0, 1.0);
                let bot_alpha = if is_stacked { (s.area_opacity * 0.55 * alpha_mul).clamp(0.0, 1.0) } else { 0.01 };
                let grad = Gradient::linear(deg(180), [(0.0, color.with_alpha(top_alpha)), (1.0, color.with_alpha(bot_alpha))]);
                cx.fill_path(&area_path, grad);
            }
            if top.len() >= 2 {
                match s.curve {
                    CurveStyle::Linear if s.dash.is_none() => {
                        // 实线折线直接走 GPU SDF 实例化折线管线，性能极致！
                        cx.polyline(top, stroke, color);
                    }
                    CurveStyle::StepBefore | CurveStyle::StepAfter | CurveStyle::StepMiddle if s.dash.is_none() => {
                        let expanded = expand_step_points(top, s.curve);
                        cx.polyline(&expanded, stroke, color);
                    }
                    _ => {
                        let path = build_line_path(top, s.curve);
                        cx.stroke_path(&path, stroke, color);
                    }
                }
            }
            if s.show_points && top.len() <= 160 {
                let r = s.point_radius;
                for &pt in top {
                    cx.fill_circle(pt[0], pt[1], r, pal.surface.with_alpha(alpha_mul));
                    cx.stroke_circle(pt[0], pt[1], r, 1.75, color);
                }
            }
        };

        if let Some(nr) = norm_row {
            let (lo_i, hi_i) = visible_slice_indices(&s.points, vis_lo, vis_hi);
            for (p, &(bn, tn)) in s.points[lo_i..hi_i].iter().zip(&nr[lo_i..hi_i]) {
                if !p.is_valid() || !tn.is_finite() {
                    flush_segment(cx, &seg_top, &seg_bot);
                    seg_top.clear();
                    seg_bot.clear();
                    continue;
                }
                let px_x = layout.map_data(p.x, 0.0, s.y_axis)[0];
                let top_y = layout.plot.bottom() - tn * layout.plot.height;
                let bot_y = if is_stacked && bn.is_finite() {
                    layout.plot.bottom() - bn * layout.plot.height
                } else {
                    baseline_y
                };
                seg_top.push([px_x, top_y]);
                seg_bot.push([px_x, bot_y]);
            }
        } else {
            // 对非堆叠的大数据折线/面积自动执行可见窗二分切片 + LTTB 降采样
            let sampled: Vec<(DataPoint, f64, f64)> = if !is_stacked && s.points.len() > max_samples {
                let (lo_i, hi_i) = visible_slice_indices(&s.points, vis_lo, vis_hi);
                let ds = downsample_lttb(&s.points[lo_i..hi_i], max_samples);
                ds.into_iter().map(|p| { let y = p.y; (p, 0.0, y) }).collect()
            } else {
                let spans = &layout.stacked[si];
                let (lo_i, hi_i) = visible_slice_indices(&s.points, vis_lo, vis_hi);
                (lo_i..hi_i).map(|pi| (s.points[pi].clone(), spans[pi].base, spans[pi].top)).collect()
            };

            for (p, base_v, top_v) in sampled {
                if !p.is_valid() || !top_v.is_finite() {
                    flush_segment(cx, &seg_top, &seg_bot);
                    seg_top.clear();
                    seg_bot.clear();
                    continue;
                }
                let top_pt = layout.map_data(p.x, top_v, s.y_axis);
                let bot_pt = if is_stacked {
                    layout.map_data(p.x, base_v, s.y_axis)
                } else {
                    [top_pt[0], baseline_y]
                };
                seg_top.push(top_pt);
                seg_bot.push(bot_pt);
            }
        }
        flush_segment(cx, &seg_top, &seg_bot);

        if clipped {
            cx.restore();
        }
    }
}

/// 绘制散点 / 气泡系列（无描边通透纯色填充；显示按横坐标从左向右弹性弹出，关闭按横坐标从右向左反向收回）。
fn paint_scatter_series(
    cx: &mut Canvas,
    layout: &CartesianLayout,
    series: &[Series],
    visible: &[bool],
    emphasized: Option<usize>,
    anim_st: &CartesianDataAnim,
    pal: &ChartPalette,
) {
    if layout.horizontal {
        return;
    }
    let has_norms = anim_st.cur_norms.len() == series.len();
    for (si, s) in series.iter().enumerate() {
        if s.kind != SeriesKind::Scatter {
            continue;
        }
        let reveal = anim_st.reveal_of(si, visible);
        if reveal <= 0.001 {
            continue;
        }
        let vis = visible.get(si).copied().unwrap_or(true);
        let alpha_mul = anim_st.alpha_of(si, emphasized, true);
        let base_col = s.color.unwrap_or_else(|| pal.color_at(si));
        let fill_col = base_col.with_alpha(0.82 * alpha_mul);
        let pt_count = s.points.len();
        let norm_row = if (anim_st.morph_active || !vis) && has_norms && anim_st.cur_norms[si].len() == pt_count {
            Some(&anim_st.cur_norms[si])
        } else {
            None
        };
        let hiding = anim_st.is_hiding(si);

        for (pi, p) in s.points.iter().enumerate() {
            if !p.is_valid() {
                continue;
            }
            let pt = if let Some(nr) = norm_row
                && nr[pi].1.is_finite()
            {
                let px_x = layout.map_data(p.x, 0.0, s.y_axis)[0];
                [px_x, layout.plot.bottom() - nr[pi].1 * layout.plot.height]
            } else {
                layout.map_data(p.x, p.y, s.y_axis)
            };
            if pt[0] < layout.plot.x - 20.0 || pt[0] > layout.plot.right() + 20.0 {
                continue;
            }
            // 按水平坐标位置计算双向波浪：显示左→右弹出，关闭右→左收回
            let pos_ratio = ((pt[0] - layout.plot.x) / layout.plot.width.max(1.0)).clamp(0.0, 1.0);
            let local_t = stagger_by_ratio(reveal, pos_ratio, 0.42);
            let pop = if hiding { ease_out_cubic(local_t) } else { ease_out_back(local_t).max(0.0) };
            let r = p.size.unwrap_or(s.point_radius).clamp(2.0, 28.0) * pop;
            if r < 0.3 {
                continue;
            }
            cx.fill_circle(pt[0], pt[1], r, fill_col);
        }
    }
}

/// 绘制金融 K 线 / 蜡烛图系列（OHLC 影线与实体，支持收涨空心选项、自定义涨跌色与双向左→右/右→左波浪动效）。
fn paint_candlestick_series(
    cx: &mut Canvas,
    layout: &CartesianLayout,
    series: &[Series],
    visible: &[bool],
    emphasized: Option<usize>,
    anim_st: &CartesianDataAnim,
    pal: &ChartPalette,
) {
    if layout.horizontal {
        return;
    }
    let px_unit = cx.pixel();
    for (si, s) in series.iter().enumerate() {
        if s.kind != SeriesKind::Candlestick {
            continue;
        }
        let reveal = anim_st.reveal_of(si, visible);
        if reveal <= 0.001 || s.ohlc.is_empty() {
            continue;
        }
        let alpha_mul = anim_st.alpha_of(si, emphasized, false);
        let bull = s.bull_color.unwrap_or(pal.bull).with_alpha(alpha_mul);
        let bear = s.bear_color.unwrap_or(pal.bear).with_alpha(alpha_mul);
        let hiding = anim_st.is_hiding(si);

        // 根据可见范围内蜡烛数量自适应烛体宽度
        let visible_count = s
            .ohlc
            .iter()
            .filter(|c| {
                if !c.is_valid() {
                    return false;
                }
                let x = layout.map_data(c.x, 0.0, s.y_axis)[0];
                x >= layout.plot.x - 16.0 && x <= layout.plot.right() + 16.0
            })
            .count()
            .max(1);
        let step_w = match &layout.x_scale {
            ResolvedScale::Band(b) => b.step().abs(),
            _ => layout.plot.width / (visible_count as f32),
        };
        // 按步距直接推导烛体宽（约占 76%，相邻蜡烛保留约 24% 且 >= 2px 的紧凑呼吸缝）
        let gap = (step_w * 0.24).max(2.0);
        let raw_w = (step_w - gap).max(step_w * 0.55);
        let candle_w = raw_w.clamp(2.5, s.bar_max_width.unwrap_or(28.0));
        let wick_stroke = Stroke::new(px_unit.max(1.25));
        let cr = (pal.bar_radius * 0.30).min(candle_w * 0.20).min(1.8);

        for c in &s.ohlc {
            if !c.is_valid() {
                continue;
            }
            let cx_pos = layout.map_data(c.x, 0.0, s.y_axis)[0];
            if cx_pos + candle_w < layout.plot.x - 2.0 || cx_pos - candle_w > layout.plot.right() + 2.0 {
                continue;
            }
            let pos_ratio = ((cx_pos - layout.plot.x) / layout.plot.width.max(1.0)).clamp(0.0, 1.0);
            let local_t = stagger_by_ratio(reveal, pos_ratio, 0.36);
            let t = if hiding { ease_out_cubic(local_t) } else { ease_out_quart(local_t) };
            if t <= 0.01 {
                continue;
            }

            let y_hi = layout.map_data(c.x, c.high, s.y_axis)[1];
            let y_lo = layout.map_data(c.x, c.low, s.y_axis)[1];
            let y_o = layout.map_data(c.x, c.open, s.y_axis)[1];
            let y_c = layout.map_data(c.x, c.close, s.y_axis)[1];
            let mid_y = (y_o + y_c) * 0.5;
            let anim_y = |y: f32| mid_y + (y - mid_y) * t;

            let col = if c.is_bull() { bull } else { bear };
            let wx = snap_px(cx_pos, px_unit);
            let body_top = anim_y(y_o.min(y_c));
            let body_bot = anim_y(y_o.max(y_c));
            let body_h = (body_bot - body_top).max(1.5);
            let bx = cx_pos - candle_w * 0.5;

            if c.is_bull() && s.hollow_bull {
                // 空心阳线：影线断开于实体外侧，实体内底清晰干净
                cx.line([wx, anim_y(y_hi)], [wx, body_top], wick_stroke, col);
                cx.line([wx, body_bot], [wx, anim_y(y_lo)], wick_stroke, col);
                cx.fill_round_rect(bx, body_top, candle_w, body_h, cr, pal.surface);
                cx.stroke_rect(bx, body_top, candle_w, body_h, 1.4, col);
            } else {
                cx.line([wx, anim_y(y_hi)], [wx, anim_y(y_lo)], wick_stroke, col);
                if cr > 0.25 && body_h > 3.0 {
                    cx.fill_round_rect(bx, body_top, candle_w, body_h, cr, col);
                } else {
                    cx.fill_rect(bx, body_top, candle_w, body_h, col);
                }
            }
        }
    }
}

/// 绘制统计箱线图系列（上下须、端帽、四分位箱体、中位线与离散异常点，支持多组并排与双向波浪动效）。
fn paint_boxplot_series(
    cx: &mut Canvas,
    layout: &CartesianLayout,
    series: &[Series],
    visible: &[bool],
    emphasized: Option<usize>,
    anim_st: &CartesianDataAnim,
    pal: &ChartPalette,
) {
    if layout.horizontal {
        return;
    }
    let active_indices: Vec<usize> = series
        .iter()
        .enumerate()
        .filter(|(si, s)| s.kind == SeriesKind::BoxPlot && anim_st.reveal_of(*si, visible) > 0.001)
        .map(|(si, _)| si)
        .collect();
    if active_indices.is_empty() {
        return;
    }

    let num_slots = active_indices.len();
    let band_w = match &layout.x_scale {
        ResolvedScale::Band(b) => b.band_width(),
        _ => (layout.plot.width / 8.0).clamp(18.0, 64.0),
    };
    let slot_gap = if num_slots > 1 { (band_w * 0.10).clamp(4.0, 8.0) } else { 0.0 };
    let raw_w = ((band_w - slot_gap * (num_slots.saturating_sub(1) as f32)) / (num_slots as f32)).max(8.0);
    let px_unit = cx.pixel();

    for (slot_idx, &si) in active_indices.iter().enumerate() {
        let s = &series[si];
        let reveal = anim_st.reveal_of(si, visible);
        let alpha_mul = anim_st.alpha_of(si, emphasized, false);
        let base_col = s.color.unwrap_or_else(|| pal.color_at(si));
        let stroke_col = base_col.with_alpha(alpha_mul);
        let fill_col = base_col.with_alpha(0.24 * alpha_mul);
        let hiding = anim_st.is_hiding(si);

        let box_w = s.bar_max_width.map_or(raw_w, |m| raw_w.min(m)).clamp(8.0, 38.0);
        let total_w = box_w * (num_slots as f32) + slot_gap * (num_slots.saturating_sub(1) as f32);
        let offset = -total_w * 0.5 + (slot_idx as f32) * (box_w + slot_gap) + box_w * 0.5;
        let stem_stroke = Stroke::new(px_unit.max(1.4));
        let med_stroke = Stroke::new(px_unit.max(2.2));
        let cap_half = box_w * 0.30;
        let cr = (pal.bar_radius * 0.5).min(4.0);

        for bp in &s.boxplots {
            if !bp.is_valid() {
                continue;
            }
            let cx_pos = layout.map_data(bp.x, 0.0, s.y_axis)[0] + offset;
            if cx_pos + box_w < layout.plot.x - 2.0 || cx_pos - box_w > layout.plot.right() + 2.0 {
                continue;
            }
            let pos_ratio = ((cx_pos - layout.plot.x) / layout.plot.width.max(1.0)).clamp(0.0, 1.0);
            let local_t = stagger_by_ratio(reveal, pos_ratio, 0.36);
            let t = if hiding { ease_out_cubic(local_t) } else { ease_out_quart(local_t) };
            if t <= 0.01 {
                continue;
            }

            let y_med = layout.map_data(bp.x, bp.median, s.y_axis)[1];
            let anim_y = |v: f64| {
                let y = layout.map_data(bp.x, v, s.y_axis)[1];
                y_med + (y - y_med) * t
            };
            let y_max = anim_y(bp.max);
            let y_q3 = anim_y(bp.q3);
            let y_q1 = anim_y(bp.q1);
            let y_min = anim_y(bp.min);

            let wx = snap_px(cx_pos, px_unit);
            // 上下须与端帽
            cx.line([wx, y_max], [wx, y_q3.min(y_q1)], stem_stroke, stroke_col);
            cx.line([wx, y_q3.max(y_q1)], [wx, y_min], stem_stroke, stroke_col);
            cx.line([cx_pos - cap_half, y_max], [cx_pos + cap_half, y_max], stem_stroke, stroke_col);
            cx.line([cx_pos - cap_half, y_min], [cx_pos + cap_half, y_min], stem_stroke, stroke_col);

            // IQR 箱体（无多余噪点，柔淡底色 + 锐利中位线）
            let box_top = y_q3.min(y_q1);
            let box_h = (y_q1 - y_q3).abs().max(2.0);
            let bx = cx_pos - box_w * 0.5;
            if cr > 0.25 {
                cx.fill_round_rect(bx, box_top, box_w, box_h, cr, fill_col);
            } else {
                cx.fill_rect(bx, box_top, box_w, box_h, fill_col);
            }
            cx.stroke_rect(bx, box_top, box_w, box_h, 1.35, stroke_col);
            cx.line([bx, y_med], [bx + box_w, y_med], med_stroke, stroke_col);

            // 离散异常点（无描边纯色圆点）
            if t > 0.45 {
                let out_scale = ((t - 0.45) / 0.55).clamp(0.0, 1.0);
                for &ov in &bp.outliers {
                    if !ov.is_finite() {
                        continue;
                    }
                    let yo = layout.map_data(bp.x, ov, s.y_axis)[1];
                    cx.fill_circle(cx_pos, yo, 3.2 * out_scale, base_col.with_alpha(0.85 * alpha_mul));
                }
            }
        }
    }
}

/// 在顶层轻量画布绘制 1 物理像素平滑滑移的十字准星与高亮节点圆环。
fn paint_crosshair_and_highlights(
    cx: &mut Canvas,
    layout: &CartesianLayout,
    hit: &ChartHover,
    anchor: [f32; 2],
    anim_points: &[(usize, [f32; 2])],
    alpha: f32,
    pal: &ChartPalette,
    show_crosshair: bool,
) {
    let plot = layout.plot;
    let px_unit = cx.pixel();
    let a = alpha.clamp(0.0, 1.0);
    cx.save();
    cx.clip_rect(plot.x - 8.0, plot.y - 8.0, plot.width + 16.0, plot.height + 16.0);

    if show_crosshair {
        let dash = Stroke::new(px_unit).dash(3.0, 3.0);
        let col = pal.crosshair.with_alpha(a);
        if layout.horizontal {
            let y = snap_px(anchor[1], px_unit);
            if y >= plot.y && y <= plot.bottom() {
                cx.line([plot.x, y], [plot.right(), y], dash, col);
            }
        } else {
            let x = snap_px(anchor[0], px_unit);
            if x >= plot.x && x <= plot.right() {
                cx.line([x, plot.y], [x, plot.bottom()], dash, col);
            }
        }
    }

    for item in &hit.items {
        let [px, py] = anim_points
            .iter()
            .find(|&&(si, _)| si == item.series_index)
            .map_or(item.point, |&(_, p)| p);
        if px < plot.x - 6.0 || px > plot.right() + 6.0 || py < plot.y - 6.0 || py > plot.bottom() + 6.0 {
            continue;
        }
        cx.fill_circle(px, py, 7.5, item.color.with_alpha(0.20 * a));
        cx.fill_circle(px, py, 4.0, pal.surface.with_alpha(a));
        cx.stroke_circle(px, py, 4.0, 2.0, item.color.with_alpha(a));
    }

    cx.restore();
}

// ── 指针与联动命中求解 ──────────────────────────────────────────────────────

fn compute_hover_at_pointer(snap: &SolvedSnapshot, x_axis: &AxisOptions, pointer: [f32; 2]) -> Option<ChartHover> {
    let only_scatter = snap
        .series
        .iter()
        .enumerate()
        .filter(|(i, _)| snap.visible.get(*i).copied().unwrap_or(true))
        .all(|(_, s)| s.kind == SeriesKind::Scatter);

    if only_scatter {
        return compute_scatter_nearest_hover(snap, x_axis, pointer);
    }
    let primary_x = snap.layout.invert_primary(pointer);
    compute_hover_at_x(snap, x_axis, primary_x)
}

fn compute_scatter_nearest_hover(snap: &SolvedSnapshot, x_axis: &AxisOptions, pointer: [f32; 2]) -> Option<ChartHover> {
    let mut best: Option<(f32, usize, usize, [f32; 2])> = None;
    for (si, s) in snap.series.iter().enumerate() {
        if !snap.visible.get(si).copied().unwrap_or(true) {
            continue;
        }
        for (pi, p) in s.points.iter().enumerate() {
            if !p.is_valid() {
                continue;
            }
            let pt = snap.layout.map_data(p.x, p.y, s.y_axis);
            let d2 = (pt[0] - pointer[0]).powi(2) + (pt[1] - pointer[1]).powi(2);
            if d2 <= 32.0 * 32.0 && best.is_none_or(|b| d2 < b.0) {
                best = Some((d2, si, pi, pt));
            }
        }
    }
    let (_, si, pi, pt) = best?;
    let s = &snap.series[si];
    let p = &s.points[pi];
    let col = s.color.unwrap_or_else(|| snap.palette.color_at(si));
    let fmt = format_with_unit(p.y, &s.unit);
    Some(ChartHover {
        title: snap.layout.format_primary_value(p.x, x_axis),
        x_value: p.x,
        anchor: pt,
        items: vec![ChartHoverItem {
            series_index: si,
            name: s.name.clone(),
            color: col,
            value: p.y,
            formatted_value: fmt,
            point: pt,
            point_label: p.label.clone(),
        }],
    })
}

fn compute_hover_at_x(snap: &SolvedSnapshot, x_axis: &AxisOptions, target_x: f64) -> Option<ChartHover> {
    let mut items = Vec::new();
    let mut snapped_x: Option<f64> = None;
    let mut custom_title: Option<String> = None;
    let mut anchor = [snap.layout.plot.x, snap.layout.plot.y + snap.layout.plot.height * 0.5];
    let mut best_y_sum = 0.0_f32;
    let mut y_count = 0usize;

    for (si, s) in snap.series.iter().enumerate() {
        if !snap.visible.get(si).copied().unwrap_or(true) {
            continue;
        }
        match s.kind {
            SeriesKind::Candlestick => {
                let Some(c) = nearest_ohlc_by_x(&s.ohlc, target_x) else {
                    continue;
                };
                let pt = snap.layout.map_data(c.x, c.close, s.y_axis);
                if snapped_x.is_none() {
                    snapped_x = Some(c.x);
                    anchor[0] = pt[0];
                }
                if custom_title.is_none() {
                    custom_title = c.label.clone();
                }
                best_y_sum += pt[1];
                y_count += 1;
                let col = if c.is_bull() { s.bull_color.unwrap_or(snap.palette.bull) } else { s.bear_color.unwrap_or(snap.palette.bear) };
                let pct = if c.open.abs() > 1e-9 { ((c.close - c.open) / c.open) * 100.0 } else { 0.0 };
                let sign = if pct >= 0.0 { "+" } else { "" };
                for (k, (lbl, val, fmt)) in [
                    ("开盘", c.open, format_with_unit(c.open, &s.unit)),
                    ("最高", c.high, format_with_unit(c.high, &s.unit)),
                    ("最低", c.low, format_with_unit(c.low, &s.unit)),
                    ("收盘", c.close, format!("{} ({sign}{pct:.2}%)", format_with_unit(c.close, &s.unit))),
                ]
                .into_iter()
                .enumerate()
                {
                    items.push(ChartHoverItem {
                        series_index: si * 100 + k,
                        name: lbl.to_owned(),
                        color: col,
                        value: val,
                        formatted_value: fmt,
                        point: if k == 3 { pt } else { [-999.0, -999.0] },
                        point_label: None,
                    });
                }
            }
            SeriesKind::BoxPlot => {
                let Some(bp) = nearest_boxplot_by_x(&s.boxplots, target_x) else {
                    continue;
                };
                let pt = snap.layout.map_data(bp.x, bp.median, s.y_axis);
                if snapped_x.is_none() {
                    snapped_x = Some(bp.x);
                    anchor[0] = pt[0];
                }
                if custom_title.is_none() {
                    custom_title = bp.label.clone();
                }
                best_y_sum += pt[1];
                y_count += 1;
                let col = s.color.unwrap_or_else(|| snap.palette.color_at(si));
                let prefix = if snap.series.iter().filter(|x| x.kind == SeriesKind::BoxPlot).count() > 1 {
                    format!("{} · ", s.name)
                } else {
                    String::new()
                };
                for (k, (lbl, val)) in [("上须", bp.max), ("Q3", bp.q3), ("中位数", bp.median), ("Q1", bp.q1), ("下须", bp.min)]
                    .into_iter()
                    .enumerate()
                {
                    items.push(ChartHoverItem {
                        series_index: si * 100 + k,
                        name: format!("{prefix}{lbl}"),
                        color: col,
                        value: val,
                        formatted_value: format_with_unit(val, &s.unit),
                        point: if k == 2 { pt } else { [-999.0, -999.0] },
                        point_label: None,
                    });
                }
            }
            _ => {
                if s.points.is_empty() {
                    continue;
                }
                let Some((pi, p)) = nearest_point_by_x(&s.points, target_x) else {
                    continue;
                };
                let sp = snap.layout.stacked[si][pi];
                let plot_y_val = if s.stack.group_name().is_some() && sp.top.is_finite() { sp.top } else { p.y };
                let pt = snap.layout.map_data(p.x, plot_y_val, s.y_axis);
                if snapped_x.is_none() {
                    snapped_x = Some(p.x);
                    anchor[0] = pt[0];
                }
                best_y_sum += pt[1];
                y_count += 1;
                let col = s.color.unwrap_or_else(|| snap.palette.color_at(si));
                let unit = if s.stack.is_percent() { "%" } else { s.unit.as_str() };
                let display_val = if s.stack.is_percent() && sp.top.is_finite() { sp.top - sp.base } else { p.y };
                items.push(ChartHoverItem {
                    series_index: si,
                    name: s.name.clone(),
                    color: col,
                    value: p.y,
                    formatted_value: format_with_unit(display_val, unit),
                    point: pt,
                    point_label: p.label.clone(),
                });
            }
        }
    }

    let x_val = snapped_x?;
    if y_count > 0 {
        anchor[1] = best_y_sum / (y_count as f32);
    }
    Some(ChartHover {
        title: custom_title.unwrap_or_else(|| snap.layout.format_primary_value(x_val, x_axis)),
        x_value: x_val,
        anchor,
        items,
    })
}

fn nearest_ohlc_by_x(points: &[OhlcPoint], target_x: f64) -> Option<&OhlcPoint> {
    points
        .iter()
        .filter(|p| p.is_valid())
        .min_by(|a, b| (a.x - target_x).abs().total_cmp(&(b.x - target_x).abs()))
}

fn nearest_boxplot_by_x(points: &[BoxPlotPoint], target_x: f64) -> Option<&BoxPlotPoint> {
    points
        .iter()
        .filter(|p| p.is_valid())
        .min_by(|a, b| (a.x - target_x).abs().total_cmp(&(b.x - target_x).abs()))
}

fn nearest_point_by_x(points: &[DataPoint], target_x: f64) -> Option<(usize, &DataPoint)> {
    // 若有序则 O(log N) 二分，海量数据时 120Hz 零延迟
    let ordered = points.len() <= 1 || points.first().unwrap().x <= points.last().unwrap().x;
    if ordered && points.len() > 32 {
        let pos = points.partition_point(|p| p.x < target_x);
        let mut best: Option<(f64, usize)> = None;
        for cand in [pos.saturating_sub(1), pos, (pos + 1).min(points.len() - 1)] {
            if let Some(p) = points.get(cand)
                && p.is_valid()
            {
                let d = (p.x - target_x).abs();
                if best.is_none_or(|b| d < b.0) {
                    best = Some((d, cand));
                }
            }
        }
        if let Some((_, idx)) = best {
            return Some((idx, &points[idx]));
        }
    }
    points
        .iter()
        .enumerate()
        .filter(|(_, p)| p.is_valid())
        .min_by(|(_, a), (_, b)| (a.x - target_x).abs().total_cmp(&(b.x - target_x).abs()))
}

fn first_x_at_index(series: &[Series], visible: &[bool], index: usize) -> Option<f64> {
    for (si, s) in series.iter().enumerate() {
        if !visible.get(si).copied().unwrap_or(true) {
            continue;
        }
        match s.kind {
            SeriesKind::Candlestick => {
                if let Some(c) = s.ohlc.get(index)
                    && c.is_valid()
                {
                    return Some(c.x);
                }
            }
            SeriesKind::BoxPlot => {
                if let Some(b) = s.boxplots.get(index)
                    && b.is_valid()
                {
                    return Some(b.x);
                }
            }
            _ => {
                if let Some(p) = s.points.get(index)
                    && p.is_valid()
                {
                    return Some(p.x);
                }
            }
        }
    }
    None
}

fn format_with_unit(val: f64, unit: &str) -> String {
    let base = format_precise_number(val);
    if unit.is_empty() { base } else { format!("{base}{unit}") }
}
