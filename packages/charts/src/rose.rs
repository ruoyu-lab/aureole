//! 南丁格尔玫瑰图视图（[`RoseChart`]）：
//! - 支持半径映射（[`RoseMode::Radius`]）与面积平方根映射（[`RoseMode::Area`]，视觉比例更准确）；
//! - 圆角花瓣扇区 + 极淡同心极坐标参考圆环 + 双列防碰撞引导线；
//! - 120Hz 旋转绽放动效、悬停与点击选中外移、交互图例、无边框滑行浮卡与矢量 SVG 导出。

use std::cell::RefCell;
use std::f32::consts::{FRAC_PI_2, PI, TAU};
use std::rc::Rc;

use aureole::prelude::*;
use aureole::theme::palette as theme_palette;
use aureole::{
    Canvas, CanvasTextStyle, Cursor, ElementMethods, Key, KeyEvent, NamedKey, PointerEvent, Rect, Role, Stroke, View,
    canvas, effect, memo, signal, untracked,
};

use crate::anim::{AnimLoop, MountIntro, brighten, clock_secs, ease_out_cubic, ease_out_quart, exp_approach};
use crate::curve::donut_sector_path;
use crate::data::PieSlice;
use crate::export::{SvgBuilder, sector_svg_d};
use crate::legend::{LegendEntry, LegendPosition, build_legend};
use crate::parts::{self, ChartPalette};
use crate::pie::IntoPieSource;
use crate::scale::format_precise_number;
use crate::state::{ChartHover, ChartHoverItem, RoseState};
use crate::tooltip::{TooltipViewFn, build_tooltip_layer};

/// 南丁格尔玫瑰图自定义画布叠加层回调（第 3 层扩展接口）。
pub type RoseOverlayDrawFn = Rc<dyn Fn(&mut Canvas, &RoseLayout)>;

type RoseSource = Rc<dyn Fn() -> Vec<PieSlice>>;
type RoseClickFn = Rc<dyn Fn(usize, &PieSlice)>;

/// 南丁格尔玫瑰图数值到花瓣外半径的映射模式。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum RoseMode {
    /// 面积平方根映射（默认）：花瓣面积与数值严格成正比，视觉不夸大大值。
    #[default]
    Area,
    /// 线性半径映射：花瓣外半径与数值成正比，高低对比更强烈。
    Radius,
}

/// 单个玫瑰花瓣的已求解几何与引导线布局。
#[derive(Clone, Debug, PartialEq)]
pub struct RosePetalLayout {
    /// 原始切片索引。
    pub index: usize,
    /// 名称。
    pub name: String,
    /// 原始数值。
    pub value: f64,
    /// 单位后缀。
    pub unit: String,
    /// 占比（`0.0..=1.0`）。
    pub ratio: f32,
    /// 颜色。
    pub color: Color,
    /// 起始弧度。
    pub start_angle: f32,
    /// 结束弧度。
    pub end_angle: f32,
    /// 中线弧度。
    pub mid_angle: f32,
    /// 该花瓣的外半径。
    pub outer_r: f32,
    /// 引导线起点（花瓣外缘）。
    pub anchor: [f32; 2],
    /// 引导线拐点。
    pub elbow: [f32; 2],
    /// 标签文字终点坐标。
    pub label_pos: [f32; 2],
    /// 标签是否位于圆心右侧。
    pub on_right: bool,
    /// 是否显示外部标签。
    pub show_label: bool,
}

/// 南丁格尔玫瑰图完整几何布局解（无界面求解结果）。
#[derive(Clone, Debug, PartialEq)]
pub struct RoseLayout {
    /// 画布尺寸 `[width, height]`。
    pub canvas_size: [f32; 2],
    /// 圆心坐标 `[cx, cy]`。
    pub center: [f32; 2],
    /// 内圆心半径。
    pub inner_radius: f32,
    /// 最大外半径。
    pub max_radius: f32,
    /// 所有可见项的数值总和。
    pub total: f64,
    /// 极坐标同心参考圆环半径列表。
    pub guide_rings: Vec<f32>,
    /// 全部可见花瓣布局。
    pub petals: Vec<RosePetalLayout>,
}

impl RoseLayout {
    /// 命中检测：返回指针坐标所落入的花瓣原始索引（平滑跨越瓣间缝隙角，避免扫过时闪烁）。
    pub fn hit_test(&self, pt: [f32; 2]) -> Option<usize> {
        if self.petals.is_empty() {
            return None;
        }
        let dx = pt[0] - self.center[0];
        let dy = pt[1] - self.center[1];
        let dist = dx.hypot(dy);
        if dist < self.inner_radius - 2.0 || dist > self.max_radius + 10.0 {
            return None;
        }
        let mut angle = dy.atan2(dx);
        while angle < -FRAC_PI_2 {
            angle += TAU;
        }
        while angle >= -FRAC_PI_2 + TAU {
            angle -= TAU;
        }
        let half_sector = TAU / (self.petals.len() as f32) * 0.5 + 0.002;
        for p in &self.petals {
            let diff = ((angle - p.mid_angle + PI).rem_euclid(TAU) - PI).abs();
            if diff <= half_sector && dist <= p.outer_r + 8.0 {
                return Some(p.index);
            }
        }
        None
    }
}

/// 求解南丁格尔玫瑰图几何、极坐标参考圆环与双列防碰撞引导线布局。
pub fn solve_rose(
    canvas_size: [f32; 2],
    slices: &[PieSlice],
    visible: &[bool],
    mode: RoseMode,
    inner_ratio: f32,
    pad_angle: f32,
    show_labels: bool,
    label_height: f32,
    pal: &ChartPalette,
) -> RoseLayout {
    let [w, h] = [canvas_size[0].max(80.0), canvas_size[1].max(80.0)];
    let cx = w * 0.5;
    let cy = h * 0.5;

    let labels_on = show_labels && w >= 260.0;
    let label_margin = if labels_on { (w * 0.24).clamp(72.0, 144.0) } else { 16.0 };
    let avail_w = (w - label_margin * 2.0).max(40.0);
    let avail_h = if labels_on { (h - 46.0).max(40.0) } else { (h - 24.0).max(40.0) };
    let max_radius = (avail_w.min(avail_h) * 0.5).max(20.0);
    let inner_radius = max_radius * inner_ratio.clamp(0.06, 0.42);

    let guide_rings: Vec<f32> = [0.25_f32, 0.50, 0.75, 1.0]
        .into_iter()
        .map(|f| inner_radius + (max_radius - inner_radius) * f)
        .collect();

    let active: Vec<(usize, &PieSlice)> = slices
        .iter()
        .enumerate()
        .filter(|(i, s)| visible.get(*i).copied().unwrap_or(true) && s.value.is_finite() && s.value > 0.0)
        .collect();
    let total: f64 = active.iter().map(|(_, s)| s.value).sum();
    if active.is_empty() || total <= 1e-12 {
        return RoseLayout {
            canvas_size: [w, h],
            center: [cx, cy],
            inner_radius,
            max_radius,
            total: 0.0,
            guide_rings,
            petals: Vec::new(),
        };
    }

    let max_val = active.iter().map(|(_, s)| s.value).fold(0.0_f64, f64::max).max(1e-9);
    let n = active.len();
    let raw_sweep = TAU / (n as f32);
    let gap = if n > 1 { pad_angle.clamp(0.0, 0.08).min(raw_sweep * 0.35) } else { 0.0 };
    let elbow_r = max_radius + (max_radius * 0.18).clamp(14.0, 20.0);
    let horiz_min = (max_radius * 0.14).clamp(12.0, 18.0);

    let mut petals = Vec::with_capacity(n);
    for (rank, &(orig_idx, s)) in active.iter().enumerate() {
        let base_start = -FRAC_PI_2 + raw_sweep * (rank as f32);
        let start_angle = base_start + gap * 0.5;
        let end_angle = (base_start + raw_sweep - gap * 0.5).max(start_angle + 0.002);
        let mid_angle = (start_angle + end_angle) * 0.5;

        let norm = (s.value / max_val).clamp(0.0, 1.0) as f32;
        let floor_norm = 0.16 + 0.84 * norm;
        let outer_r = match mode {
            RoseMode::Radius => inner_radius + (max_radius - inner_radius) * floor_norm,
            RoseMode::Area => {
                let r_in2 = inner_radius * inner_radius;
                let r_max2 = max_radius * max_radius;
                (r_in2 + (r_max2 - r_in2) * floor_norm).sqrt()
            }
        };

        let (sin_m, cos_m) = mid_angle.sin_cos();
        let on_right = cos_m >= 0.0;
        let anchor = [cx + outer_r * cos_m, cy + outer_r * sin_m];
        let elbow_dist = elbow_r.max(outer_r + 10.0);
        let elbow = [cx + elbow_dist * cos_m, cy + elbow_dist * sin_m];
        let label_x = if on_right { (cx + elbow_r + horiz_min).min(w - 8.0) } else { (cx - elbow_r - horiz_min).max(8.0) };

        petals.push(RosePetalLayout {
            index: orig_idx,
            name: s.name.clone(),
            value: s.value,
            unit: s.unit.clone(),
            ratio: (s.value / total) as f32,
            color: s.color.unwrap_or_else(|| pal.color_at(orig_idx)),
            start_angle,
            end_angle,
            mid_angle,
            outer_r,
            anchor,
            elbow,
            label_pos: [label_x, elbow[1]],
            on_right,
            show_label: labels_on,
        });
    }

    // 左右双列 Pool-Adjacent-Violators 防碰撞避让
    let min_gap = (label_height + 3.0).max(15.0);
    let min_y = 10.0;
    let max_y = (h - 10.0).max(min_y + min_gap);
    relax_rose_labels(&mut petals, true, cx, cy, elbow_r, min_gap, min_y, max_y);
    relax_rose_labels(&mut petals, false, cx, cy, elbow_r, min_gap, min_y, max_y);

    RoseLayout {
        canvas_size: [w, h],
        center: [cx, cy],
        inner_radius,
        max_radius,
        total,
        guide_rings,
        petals,
    }
}

fn relax_rose_labels(
    petals: &mut [RosePetalLayout],
    right: bool,
    cx: f32,
    cy: f32,
    elbow_r: f32,
    min_gap: f32,
    min_y: f32,
    max_y: f32,
) {
    let mut indices: Vec<usize> = petals
        .iter()
        .enumerate()
        .filter(|(_, p)| p.show_label && p.on_right == right)
        .map(|(i, _)| i)
        .collect();
    if indices.is_empty() {
        return;
    }
    indices.sort_by(|&a, &b| petals[a].label_pos[1].total_cmp(&petals[b].label_pos[1]));

    struct Cluster {
        start: usize,
        count: usize,
        sum_y: f32,
        center: f32,
    }
    impl Cluster {
        fn top(&self, gap: f32) -> f32 {
            self.center - ((self.count.saturating_sub(1)) as f32) * 0.5 * gap
        }
        fn bottom(&self, gap: f32) -> f32 {
            self.center + ((self.count.saturating_sub(1)) as f32) * 0.5 * gap
        }
        fn clamp(&mut self, gap: f32, lo: f32, hi: f32) {
            let half = ((self.count.saturating_sub(1)) as f32) * 0.5 * gap;
            let min_c = lo + half;
            let max_c = hi - half;
            self.center = if min_c <= max_c { self.center.clamp(min_c, max_c) } else { (lo + hi) * 0.5 };
        }
    }

    let mut stack: Vec<Cluster> = Vec::with_capacity(indices.len());
    for (k, &pi) in indices.iter().enumerate() {
        let ty = petals[pi].label_pos[1].clamp(min_y, max_y);
        let mut cur = Cluster { start: k, count: 1, sum_y: ty, center: ty };
        while let Some(prev) = stack.last() {
            if cur.top(min_gap) < prev.bottom(min_gap) + min_gap - 0.01 {
                let prev = stack.pop().unwrap();
                let count = prev.count + cur.count;
                let sum_y = prev.sum_y + cur.sum_y;
                cur = Cluster { start: prev.start, count, sum_y, center: sum_y / (count as f32) };
                cur.clamp(min_gap, min_y, max_y);
            } else {
                break;
            }
        }
        stack.push(cur);
    }

    let mut ys = vec![0.0_f32; indices.len()];
    for cl in stack {
        let top = cl.top(min_gap);
        for j in 0..cl.count {
            ys[cl.start + j] = (top + (j as f32) * min_gap).clamp(min_y, max_y);
        }
    }

    for (k, &pi) in indices.iter().enumerate() {
        let y = ys[k];
        let dy = y - cy;
        let (_, cos_m) = petals[pi].mid_angle.sin_cos();
        let label_x = petals[pi].label_pos[0];
        let dx_circ = if dy.abs() < elbow_r { (elbow_r * elbow_r - dy * dy).sqrt() } else { 0.0 };
        let nat_x = cx + elbow_r * cos_m;
        let elbow_x = if right {
            nat_x.max(cx + dx_circ).min(label_x - 8.0)
        } else {
            nat_x.min(cx - dx_circ).max(label_x + 8.0)
        };
        petals[pi].label_pos[1] = y;
        petals[pi].elbow = [elbow_x, y];
    }
}

/// 将南丁格尔玫瑰图快照导出为纯矢量 SVG 文档字符串。
pub fn export_rose_svg(layout: &RoseLayout, pal: &ChartPalette) -> String {
    let [w, h] = layout.canvas_size;
    let mut svg = SvgBuilder::new(w, h, Some(pal.surface));
    let [cx, cy] = layout.center;

    let last_ring = layout.guide_rings.len().saturating_sub(1);
    svg.stroke_circle(cx, cy, layout.inner_radius, 1.0, pal.grid);
    for (ri, &r) in layout.guide_rings.iter().enumerate() {
        let col = if ri == last_ring { parts::scale_alpha(pal.axis, 0.72) } else { pal.grid };
        svg.stroke_circle(cx, cy, r, 1.0, col);
    }

    for p in &layout.petals {
        if p.show_label {
            let line_end_x = if p.on_right { p.label_pos[0] - 5.0 } else { p.label_pos[0] + 5.0 };
            svg.polyline(&[p.anchor, p.elbow, [line_end_x, p.label_pos[1]]], 1.15, p.color.with_alpha(0.5), None, false);
        }
    }

    for p in &layout.petals {
        let d = sector_svg_d(cx, cy, layout.inner_radius, p.outer_r, p.start_angle, p.end_angle);
        svg.path(&d, Some(p.color), None);
    }

    for p in &layout.petals {
        if !p.show_label {
            continue;
        }
        let lbl = format!("{} {:.1}%", p.name, p.ratio * 100.0);
        svg.text(
            p.label_pos[0],
            p.label_pos[1],
            &lbl,
            pal.tick_font_size,
            400,
            pal.label,
            if p.on_right { "start" } else { "end" },
        );
    }

    svg.finish()
}

/// 创建南丁格尔玫瑰图构建器（复用 [`PieSlice`] 数据项）。
pub fn rose_chart(slices: impl IntoPieSource) -> RoseChart {
    RoseChart::new(slices)
}

/// 南丁格尔玫瑰图组件：以等角不等径圆角花瓣呈现多类别规模对比，支持半径/面积双模式、防碰撞引导线与点击选中外移。
pub struct RoseChart {
    source: RoseSource,
    title: Option<String>,
    subtitle: Option<String>,
    mode: RoseMode,
    inner_ratio: f32,
    pad_angle: f32,
    corner_radius: Option<f32>,
    show_labels: bool,
    show_guides: bool,
    legend: LegendPosition,
    state: Option<RoseState>,
    palette: Option<ChartPalette>,
    animated: bool,
    interactive: bool,
    tooltip_view: Option<TooltipViewFn>,
    overlay_draw: Option<RoseOverlayDrawFn>,
    on_click: Option<RoseClickFn>,
    root_style: Style,
    legend_style: Style,
    legend_item_style: Style,
    tooltip_style: Style,
    empty_text: String,
    aria_label: Option<String>,
    after: Vec<Box<dyn FnOnce(Element) -> Element>>,
}

impl RoseChart {
    /// 创建南丁格尔玫瑰图构建器（默认面积映射 [`RoseMode::Area`]）。
    pub fn new(slices: impl IntoPieSource) -> Self {
        Self {
            source: slices.into_pie_source(),
            title: None,
            subtitle: None,
            mode: RoseMode::Area,
            inner_ratio: 0.16,
            pad_angle: 0.032,
            corner_radius: None,
            show_labels: true,
            show_guides: true,
            legend: LegendPosition::Bottom,
            state: None,
            palette: None,
            animated: true,
            interactive: true,
            tooltip_view: None,
            overlay_draw: None,
            on_click: None,
            root_style: Style::new(),
            legend_style: Style::new(),
            legend_item_style: Style::new(),
            tooltip_style: Style::new(),
            empty_text: "暂无玫瑰图数据".to_owned(),
            aria_label: None,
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

    /// 切换数值映射模式（[`RoseMode::Area`] 面积平方根映射 / [`RoseMode::Radius`] 线性半径映射）。
    pub fn mode(mut self, mode: RoseMode) -> Self {
        self.mode = mode;
        self
    }

    /// 设置中心内圆比例（默认 `0.16`）。
    pub fn inner_ratio(mut self, ratio: f32) -> Self {
        self.inner_ratio = ratio.clamp(0.06, 0.42);
        self
    }

    /// 设置相邻花瓣缝隙角（弧度，默认 `0.032`）。
    pub fn pad_angle(mut self, radians: f32) -> Self {
        self.pad_angle = radians.clamp(0.0, 0.08);
        self
    }

    /// 显式设置花瓣圆角半径。
    pub fn corner_radius(mut self, px: f32) -> Self {
        self.corner_radius = Some(px.max(0.0));
        self
    }

    /// 开关双列防碰撞引导线标签（默认开启）。
    pub fn show_labels(mut self, show: bool) -> Self {
        self.show_labels = show;
        self
    }

    /// 开关同心极坐标参考圆环（默认开启）。
    pub fn show_guides(mut self, show: bool) -> Self {
        self.show_guides = show;
        self
    }

    /// 设置图例位置（默认底部）。
    pub fn legend(mut self, pos: LegendPosition) -> Self {
        self.legend = pos;
        self
    }

    /// 绑定外部无头 [`RoseState`]。
    pub fn state(mut self, state: RoseState) -> Self {
        self.state = Some(state);
        self
    }

    /// 覆盖画布内部色板。
    pub fn palette(mut self, palette: ChartPalette) -> Self {
        self.palette = Some(palette);
        self
    }

    /// 开关 120Hz 旋转绽放与交互外移动效（默认开启）。
    pub fn animated(mut self, animated: bool) -> Self {
        self.animated = animated;
        self
    }

    /// 开关指针与键盘交互（默认开启）。
    pub fn interactive(mut self, interactive: bool) -> Self {
        self.interactive = interactive;
        self
    }

    /// 自定义悬停浮卡内容（第 2 层插槽）。
    pub fn tooltip_view<V: View + 'static>(mut self, f: impl Fn(&ChartHover) -> V + 'static) -> Self {
        self.tooltip_view = Some(Rc::new(move |h| f(h).into_element()));
        self
    }

    /// 追加自定义画布叠绘（第 3 层扩展）。
    pub fn overlay_draw(mut self, f: impl Fn(&mut Canvas, &RoseLayout) + 'static) -> Self {
        self.overlay_draw = Some(Rc::new(f));
        self
    }

    /// 花瓣点击回调。
    pub fn on_click(mut self, f: impl Fn(usize, &PieSlice) + 'static) -> Self {
        self.on_click = Some(Rc::new(f));
        self
    }

    /// 追加根容器样式。
    pub fn style(mut self, style: &Style) -> Self {
        self.root_style = self.root_style.extend(style);
        self
    }

    /// 追加图例容器样式。
    pub fn legend_style(mut self, style: &Style) -> Self {
        self.legend_style = self.legend_style.extend(style);
        self
    }

    /// 追加单个图例项样式。
    pub fn legend_item_style(mut self, style: &Style) -> Self {
        self.legend_item_style = self.legend_item_style.extend(style);
        self
    }

    /// 追加悬停浮卡外框样式。
    pub fn tooltip_style(mut self, style: &Style) -> Self {
        self.tooltip_style = self.tooltip_style.extend(style);
        self
    }

    /// 设置无障碍名称。
    pub fn aria_label(mut self, label: impl Into<String>) -> Self {
        self.aria_label = Some(label.into());
        self
    }

    /// 构建南丁格尔玫瑰图元素树。
    pub fn build(self) -> Element {
        let RoseChart {
            source,
            title,
            subtitle,
            mode,
            inner_ratio,
            pad_angle,
            corner_radius,
            show_labels,
            show_guides,
            legend,
            state,
            palette: custom_palette,
            animated,
            interactive,
            tooltip_view,
            overlay_draw,
            on_click,
            root_style,
            legend_style,
            legend_item_style,
            tooltip_style,
            empty_text,
            aria_label,
            after,
        } = self;

        let state = state.unwrap_or_default();
        let stage_bounds = signal(Rect { x: 0.0, y: 0.0, width: 420.0, height: 280.0 });
        let pointer_pos = signal([0.0_f32, 0.0]);

        let pal_memo = memo(move || custom_palette.clone().unwrap_or_else(ChartPalette::from_theme));
        let slices_memo = memo(move || source());
        let layout_memo = memo(move || {
            let slices = slices_memo.get();
            let vis = state.visibility_vec(slices.len());
            let b = stage_bounds.get();
            let sz = [b.width.max(120.0), b.height.max(120.0)];
            let pal = pal_memo.get();
            solve_rose(sz, &slices, &vis, mode, inner_ratio, pad_angle, show_labels, pal.tick_font_size + 4.0, &pal)
        });

        let intro = MountIntro::new(animated, 680);
        let anim_loop = AnimLoop::new(animated);
        let anim_state = Rc::new(RefCell::new(RoseAnimState {
            focus_w: Vec::new(),
            any_fw: 0.0,
            last_time: clock_secs(),
        }));

        {
            let anim_loop = anim_loop.clone();
            let anim_state = Rc::clone(&anim_state);
            effect(move || {
                let n = slices_memo.with(Vec::len);
                let _ = state.hovered();
                let _ = state.selected();
                let _ = state.visibility_vec(n);
                {
                    let mut st = anim_state.borrow_mut();
                    st.focus_w.resize(n, 0.0);
                    if !anim_loop.is_running() {
                        st.last_time = clock_secs();
                    }
                }
                let anim_step = Rc::clone(&anim_state);
                let enabled = anim_loop.is_enabled();
                anim_loop.ensure_running(move || {
                    let now = clock_secs();
                    let focus = untracked(|| {
                        state
                            .hovered()
                            .or_else(|| state.selected())
                            .filter(|&i| state.is_slice_visible(i))
                    });
                    let mut st = anim_step.borrow_mut();
                    let dt = (now - st.last_time).clamp(0.0, 0.05) as f32;
                    st.last_time = now;
                    let mut moving = false;
                    for (i, w) in st.focus_w.iter_mut().enumerate() {
                        let tgt = if focus == Some(i) { 1.0_f32 } else { 0.0_f32 };
                        if !enabled {
                            *w = tgt;
                        } else {
                            let (next, m) = exp_approach(*w, tgt, dt, 0.04, 0.002);
                            *w = next;
                            moving |= m;
                        }
                    }
                    let any_tgt = if focus.is_some() { 1.0_f32 } else { 0.0_f32 };
                    if !enabled {
                        st.any_fw = any_tgt;
                    } else {
                        let (na, ma) = exp_approach(st.any_fw, any_tgt, dt, 0.04, 0.002);
                        st.any_fw = na;
                        moving |= ma;
                    }
                    moving
                });
            });
        }

        state.set_exporter(Rc::new(move || {
            untracked(|| {
                let layout = layout_memo.get();
                let pal = pal_memo.get();
                export_rose_svg(&layout, &pal)
            })
        }));

        let intro_draw = intro.clone();
        let anim_loop_draw = anim_loop.clone();
        let anim_state_draw = Rc::clone(&anim_state);
        let overlay_draw_c = overlay_draw.clone();
        let rose_canvas = canvas(move |cx: &mut Canvas| {
            let _tick = anim_loop_draw.subscribe();
            let sz = cx.size();
            if sz[0] <= 2.0 || sz[1] <= 2.0 {
                return;
            }
            let slices = slices_memo.get();
            let vis = state.visibility_vec(slices.len());
            let pal = pal_memo.get();
            let dark = theme_palette().background.is_dark();
            let layout = solve_rose(sz, &slices, &vis, mode, inner_ratio, pad_angle, show_labels, pal.tick_font_size + 4.0, &pal);
            let [cx0, cy0] = layout.center;
            let px_unit = cx.pixel();

            // 1. 极淡同心极坐标参考圆环（内环跟随网格色，最外环按比例缩放轴线色，不刺眼）
            if show_guides {
                let last_ring = layout.guide_rings.len().saturating_sub(1);
                cx.stroke_circle(cx0, cy0, layout.inner_radius, px_unit.max(1.0), pal.grid);
                for (ri, &r) in layout.guide_rings.iter().enumerate() {
                    let ring_col = if ri == last_ring {
                        parts::scale_alpha(pal.axis, 0.72)
                    } else {
                        pal.grid
                    };
                    cx.stroke_circle(cx0, cy0, r, px_unit.max(1.0), ring_col);
                }
            }

            if layout.petals.is_empty() {
                return;
            }

            let raw_t = intro_draw.raw();
            let spin_offset = (1.0 - ease_out_quart(raw_t)) * 0.42;
            let radial_bloom = ease_out_cubic(raw_t);
            let label_alpha = ((raw_t - 0.52) / 0.48).clamp(0.0, 1.0);
            let cr = corner_radius.unwrap_or(pal.bar_radius.min(6.0));
            let selected = state.selected().filter(|&i| state.is_slice_visible(i));
            let anim = anim_state_draw.borrow();
            let any_fw = anim.any_fw;
            let n = layout.petals.len().max(1);

            // 2. 底层引导线（沿花瓣法线径向引出，遇紧凑避让自动补短径向折膝，避免折返）
            if label_alpha > 0.01 {
                let line_stroke = Stroke::new(px_unit.max(1.15)).round();
                for p in &layout.petals {
                    if !p.show_label {
                        continue;
                    }
                    let fw = anim.focus_w.get(p.index).copied().unwrap_or(0.0);
                    let (sin_m, cos_m) = p.mid_angle.sin_cos();
                    let cur_r = layout.inner_radius + (p.outer_r - layout.inner_radius) * radial_bloom + 6.0 * fw;
                    let rim_pt = [
                        cx0 + (cur_r - 1.5).max(0.0) * cos_m,
                        cy0 + (cur_r - 1.5).max(0.0) * sin_m,
                    ];
                    let line_end_x = if p.on_right { p.label_pos[0] - 5.0 } else { p.label_pos[0] + 5.0 };
                    let dim = 1.0 - 0.62 * any_fw * (1.0 - fw);
                    let line_col = p.color.with_alpha((0.48 + 0.52 * fw) * dim * label_alpha);
                    let dot_out = (p.elbow[0] - rim_pt[0]) * cos_m + (p.elbow[1] - rim_pt[1]) * sin_m;
                    if dot_out < 4.0 {
                        let knee = [cx0 + (cur_r + 8.0) * cos_m, cy0 + (cur_r + 8.0) * sin_m];
                        cx.polyline(&[rim_pt, knee, p.elbow, [line_end_x, p.label_pos[1]]], line_stroke, line_col);
                    } else {
                        cx.polyline(&[rim_pt, p.elbow, [line_end_x, p.label_pos[1]]], line_stroke, line_col);
                    }
                }
            }

            // 3. 不透明圆角玫瑰花瓣：
            //    - 同心径向伸展（圆心与内环始终严丝合缝，绝不遮挡或挤压相邻花瓣）
            //    - 非聚焦花瓣向主题底面色柔和混色压暗（保持实心不透明，杜绝底层圆环与引导线透底）
            //    - 聚焦花瓣置于最顶层绘制，选中时附加清晰克制的轮廓强调
            let mut draw_order: Vec<usize> = (0..layout.petals.len()).collect();
            draw_order.sort_by(|&a, &b| {
                let fa = anim.focus_w.get(layout.petals[a].index).copied().unwrap_or(0.0);
                let fb = anim.focus_w.get(layout.petals[b].index).copied().unwrap_or(0.0);
                fa.total_cmp(&fb).then(a.cmp(&b))
            });
            for rank in draw_order {
                let p = &layout.petals[rank];
                let delay = (rank as f32 / (n as f32)) * 0.24;
                let petal_t = ease_out_quart(((raw_t - delay) / (1.0 - delay).max(0.25)).clamp(0.0, 1.0));
                if petal_t <= 0.004 {
                    continue;
                }
                let fw = anim.focus_w.get(p.index).copied().unwrap_or(0.0);
                let dim_t = 0.60 * any_fw * (1.0 - fw);
                let fill_col = if fw > 0.01 {
                    brighten(p.color, 0.04 * fw)
                } else {
                    p.color.mix(pal.surface, dim_t)
                };
                let a0 = p.start_angle - spin_offset;
                let a1 = p.end_angle - spin_offset;
                let cur_r = layout.inner_radius + (p.outer_r - layout.inner_radius) * petal_t + 6.0 * fw;
                let path = donut_sector_path(cx0, cy0, layout.inner_radius, cur_r, a0, a1, cr);
                cx.fill_path(&path, fill_col);

                let is_sel = selected == Some(p.index);
                if is_sel || fw > 0.04 {
                    let stroke_a = if is_sel {
                        if dark { 0.36 } else { 0.28 }
                    } else if dark {
                        0.20 * fw
                    } else {
                        0.15 * fw
                    };
                    let stroke_col = if dark {
                        Color::rgba(255, 255, 255, stroke_a)
                    } else {
                        Color::rgba(15, 23, 42, stroke_a)
                    };
                    let width = if is_sel { 1.4 } else { 1.1 };
                    cx.stroke_path(&path, Stroke::new(width).round(), stroke_col);
                }
            }

            // 4. 外部清晰双列标签
            if label_alpha > 0.01 {
                for p in &layout.petals {
                    if !p.show_label {
                        continue;
                    }
                    let fw = anim.focus_w.get(p.index).copied().unwrap_or(0.0);
                    let dim = 1.0 - 0.50 * any_fw * (1.0 - fw);
                    let lbl = format!("{} {:.1}%", p.name, p.ratio * 100.0);
                    let col = pal.label.mix(pal.text, fw);
                    let st = CanvasTextStyle::new(pal.tick_font_size)
                        .color(col.with_alpha(dim * label_alpha))
                        .font_weight(if fw > 0.35 { 600.0 } else { 400.0 })
                        .align(if p.on_right { Align::Start } else { Align::End }, Align::Center);
                    cx.text(p.label_pos[0], p.label_pos[1], lbl, &st);
                }
            }

            if let Some(draw) = &overlay_draw_c {
                draw(cx, &layout);
            }
        })
        .name("charts:rose-canvas")
        .position(px(0.0), px(0.0))
        .full_size(true);

        let tooltip_layer = build_tooltip_layer(
            move || {
                if !interactive {
                    return None;
                }
                let idx = state.hovered()?;
                let layout = layout_memo.get();
                let petal = layout.petals.iter().find(|p| p.index == idx)?;
                let p = pointer_pos.get();
                let anchor = if p[0] > 0.0 || p[1] > 0.0 { p } else { petal.anchor };
                Some(ChartHover {
                    title: petal.name.clone(),
                    x_value: idx as f64,
                    anchor,
                    items: vec![
                        ChartHoverItem {
                            series_index: idx,
                            name: "数值".to_owned(),
                            color: petal.color,
                            value: petal.value,
                            formatted_value: format!("{}{}", format_precise_number(petal.value), petal.unit),
                            point: petal.anchor,
                            point_label: None,
                        },
                        ChartHoverItem {
                            series_index: idx,
                            name: "占比".to_owned(),
                            color: petal.color,
                            value: f64::from(petal.ratio) * 100.0,
                            formatted_value: format!("{:.1}%", petal.ratio * 100.0),
                            point: petal.anchor,
                            point_label: None,
                        },
                    ],
                })
            },
            move || {
                let b = stage_bounds.get();
                [b.width, b.height]
            },
            tooltip_style,
            tooltip_view,
            animated,
        );

        let has_data = memo(move || !layout_memo.with(|l| l.petals.is_empty()));
        let empty_layer = rect()
            .position(px(0.0), px(0.0))
            .full_size(true)
            .stack_order(15)
            .child_when(move || !has_data.get(), move || {
                row().name("charts:rose-empty").style(&parts::EMPTY.style()).full_size(true).child(text(empty_text.clone()))
            });

        let intro_mount = intro.clone();
        let on_click_c = on_click.clone();
        let a11y_title = aria_label.or_else(|| title.clone()).unwrap_or_else(|| "南丁格尔玫瑰图".to_owned());

        let stage = rect()
            .name("charts:rose-stage")
            .grow(1)
            .min_width(200)
            .min_height(180)
            .report_bounds(stage_bounds)
            .focusable(interactive)
            .cursor(if interactive { Cursor::Pointer } else { Cursor::Default })
            .accessibility_role(Role::Region)
            .accessibility_name(a11y_title)
            .on_mount(move || intro_mount.start())
            .on_pointer_move(move |ev: &PointerEvent| {
                if !interactive {
                    return;
                }
                pointer_pos.set_if_changed(ev.position);
                let layout = layout_memo.get_untracked();
                state.set_hovered(layout.hit_test(ev.position));
            })
            .on_pointer_leave(move |_: &PointerEvent| {
                pointer_pos.set_if_changed([0.0, 0.0]);
                state.set_hovered(None);
            })
            .on_pointer_down(move |ev: &PointerEvent| {
                if !interactive {
                    return;
                }
                let layout = layout_memo.get_untracked();
                if let Some(idx) = layout.hit_test(ev.position) {
                    state.toggle_selected(idx);
                    if let Some(cb) = &on_click_c {
                        let slices = untracked(|| slices_memo.get());
                        if let Some(s) = slices.get(idx) {
                            cb(idx, s);
                        }
                    }
                } else {
                    state.set_selected(None);
                }
            })
            .on_key_down(move |ev: &KeyEvent| {
                if !interactive {
                    return;
                }
                let layout = layout_memo.get_untracked();
                if layout.petals.is_empty() {
                    return;
                }
                let cur_rank = state.hovered().and_then(|idx| layout.petals.iter().position(|p| p.index == idx));
                match &ev.key {
                    Key::Named(NamedKey::ArrowRight | NamedKey::ArrowDown) => {
                        let next = cur_rank.map_or(0, |r| (r + 1) % layout.petals.len());
                        state.set_hovered(Some(layout.petals[next].index));
                        ev.stop_propagation();
                    }
                    Key::Named(NamedKey::ArrowLeft | NamedKey::ArrowUp) => {
                        let prev = match cur_rank {
                            Some(0) | None => layout.petals.len() - 1,
                            Some(r) => r - 1,
                        };
                        state.set_hovered(Some(layout.petals[prev].index));
                        ev.stop_propagation();
                    }
                    Key::Named(NamedKey::Enter | NamedKey::Space) => {
                        if let Some(idx) = state.hovered() {
                            state.toggle_selected(idx);
                            ev.stop_propagation();
                        }
                    }
                    Key::Named(NamedKey::Escape) => {
                        state.set_hovered(None);
                        state.set_selected(None);
                        ev.stop_propagation();
                    }
                    _ => {}
                }
            })
            .child(rose_canvas)
            .child(tooltip_layer)
            .child(empty_layer);

        let build_legend_el = || {
            let leg_style = legend_style.clone();
            let item_style = legend_item_style.clone();
            build_legend(
                move || {
                    let slices = slices_memo.get();
                    let pal = pal_memo.get();
                    slices
                        .iter()
                        .enumerate()
                        .map(|(i, s)| LegendEntry {
                            index: i,
                            name: s.name.clone(),
                            color: s.color.unwrap_or_else(|| pal.color_at(i)),
                            visible: state.is_slice_visible(i),
                        })
                        .collect()
                },
                leg_style,
                item_style,
                move |idx| state.toggle_slice(idx),
                move |idx| {
                    let filtered = idx.filter(|&i| untracked(|| state.is_slice_visible(i)));
                    state.set_hovered(filtered);
                },
            )
        };

        let mut root = column().name("charts:rose-root").style(&parts::ROOT.style()).style(&root_style);
        let has_header = title.is_some() || subtitle.is_some();
        if has_header || legend == LegendPosition::Top {
            let mut top_row = row().width(pct(100)).align(Align::End).justify(Justify::SpaceBetween).gap(12).wrap(true);
            if has_header {
                let mut hdr = column().style(&parts::HEADER.style());
                if let Some(t) = title {
                    hdr = hdr.child(text(t).style(&parts::TITLE.style()));
                }
                if let Some(sub) = subtitle {
                    hdr = hdr.child(text(sub).style(&parts::SUBTITLE.style()));
                }
                top_row = top_row.child(hdr);
            }
            if legend == LegendPosition::Top {
                top_row = top_row.child(build_legend_el());
            }
            root = root.child(top_row);
        }
        root = root.child(stage);
        if legend == LegendPosition::Bottom {
            root = root.child(build_legend_el());
        }
        after.into_iter().fold(root, |el, f| f(el))
    }
}

impl ElementMethods for RoseChart {
    fn element(mut self, f: impl FnOnce(Element) -> Element + 'static) -> Self {
        self.after.push(Box::new(f));
        self
    }
}

impl View for RoseChart {
    fn into_element(self) -> Element {
        self.build()
    }
}

struct RoseAnimState {
    focus_w: Vec<f32>,
    any_fw: f32,
    last_time: f64,
}
