//! 转化漏斗图视图（[`FunnelChart`]）：支持居中/左/右对齐梯形、自动计算环比与累计转化率、
//! 120Hz 双向展开/收起动效、无边框滑行浮卡、交互图例、键盘遍历与矢量 SVG 导出。

use std::cell::RefCell;
use std::rc::Rc;

use aureole::prelude::*;
use aureole::{
    Canvas, CanvasTextStyle, Cursor, ElementMethods, Key, KeyEvent, NamedKey, PointerEvent, Rect, Role, Stroke,
    VectorPath, View, canvas, effect, memo, signal, untracked,
};

use crate::anim::{AnimLoop, RevealTrack, clock_secs, ease_out_cubic, exp_approach};
use crate::color_scale::ColorScale;
use crate::export::SvgBuilder;
use crate::layout::PlotRect;
use crate::legend::{LegendEntry, LegendPosition, build_legend};
use crate::parts::{self, ChartPalette};
use crate::scale::{format_compact_number, format_precise_number};
use crate::state::{ChartHover, ChartHoverItem, FunnelState};
use crate::tooltip::{TooltipViewFn, build_tooltip_layer};

/// 漏斗图自定义画布叠加层回调（第 3 层扩展接口）。
pub type FunnelOverlayDrawFn = Rc<dyn Fn(&mut Canvas, &FunnelLayout)>;

type FunnelSource = Rc<dyn Fn() -> Vec<FunnelStage>>;
type FunnelClickFn = Rc<dyn Fn(usize, &FunnelStage)>;

/// 漏斗图单个转化阶段数据。
#[derive(Clone, Debug, PartialEq)]
pub struct FunnelStage {
    /// 阶段名称（如 `"曝光"`、`"点击"`、`"下单"`）。
    pub name: String,
    /// 阶段数量（需非负）。
    pub value: f64,
    /// 可选单位后缀（如 `"人"`、`"单"`）。
    pub unit: String,
    /// 可选显式颜色（`None` 时按主题色板自动分配）。
    pub color: Option<Color>,
}

impl FunnelStage {
    /// 创建漏斗阶段数据。
    pub fn new(name: impl Into<String>, value: f64) -> Self {
        Self { name: name.into(), value: value.max(0.0), unit: String::new(), color: None }
    }

    /// 设置单位后缀。
    pub fn unit(mut self, unit: impl Into<String>) -> Self {
        self.unit = unit.into();
        self
    }

    /// 指定显式阶段颜色。
    pub fn color(mut self, color: Color) -> Self {
        self.color = Some(color);
        self
    }
}

/// 漏斗阶段排序策略。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum FunnelSort {
    /// 按数值降序排列（经典上宽下窄漏斗，默认）。
    #[default]
    Descending,
    /// 按数值升序排列（倒置金字塔）。
    Ascending,
    /// 保持传入数据原始业务顺序。
    None,
}

/// 漏斗水平对齐方式。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum FunnelAlign {
    /// 居中对称漏斗（默认）。
    #[default]
    Center,
    /// 左对齐阶梯漏斗。
    Left,
    /// 右对齐阶梯漏斗。
    Right,
}

/// 将静态阶段列表或响应式闭包统一转为漏斗数据源。
pub trait IntoFunnelSource {
    /// 转换为响应式阶段读取闭包。
    fn into_funnel_source(self) -> FunnelSource;
}

impl IntoFunnelSource for Vec<FunnelStage> {
    fn into_funnel_source(self) -> FunnelSource {
        Rc::new(move || self.clone())
    }
}

impl<const N: usize> IntoFunnelSource for [FunnelStage; N] {
    fn into_funnel_source(self) -> FunnelSource {
        let v = self.to_vec();
        Rc::new(move || v.clone())
    }
}

impl<F> IntoFunnelSource for F
where
    F: Fn() -> Vec<FunnelStage> + 'static,
{
    fn into_funnel_source(self) -> FunnelSource {
        Rc::new(self)
    }
}

/// 单个可见漏斗梯形的已求解几何信息。
#[derive(Clone, Debug, PartialEq)]
pub struct FunnelStageLayout {
    /// 原始阶段索引（用于与图例和无头状态对齐）。
    pub index: usize,
    /// 可见排序后位次（从 `0` 开始）。
    pub rank: usize,
    /// 阶段名称。
    pub name: String,
    /// 阶段数值。
    pub value: f64,
    /// 单位后缀。
    pub unit: String,
    /// 渲染颜色。
    pub color: Color,
    /// 顶边像素宽度。
    pub top_width: f32,
    /// 底边像素宽度。
    pub bottom_width: f32,
    /// 顶边纵坐标。
    pub y_top: f32,
    /// 底边纵坐标。
    pub y_bottom: f32,
    /// 梯形四顶点 `[左上, 右上, 右下, 左下]`。
    pub polygon: [[f32; 2]; 4],
    /// 梯形视觉中心 `[x, y]`。
    pub center: [f32; 2],
    /// 相对首阶段（或最大值）的累计总转化率（`0.0..=1.0`）。
    pub overall_rate: f64,
    /// 相对上一阶段的环比转化率（首阶段为 `1.0`）。
    pub step_rate: f64,
}

/// 漏斗图完整几何布局（无界面求解结果）。
#[derive(Clone, Debug, PartialEq)]
pub struct FunnelLayout {
    /// 画布逻辑尺寸 `[width, height]`。
    pub canvas_size: [f32; 2],
    /// 漏斗主体绘图区矩形。
    pub plot: PlotRect,
    /// 是否为右侧留出了转化率标注区。
    pub has_conversion_column: bool,
    /// 全部可见阶段的已求解梯形列表。
    pub stages: Vec<FunnelStageLayout>,
}

impl FunnelLayout {
    /// 命中检测：返回指针坐标所落入的原始阶段索引。
    pub fn hit_test(&self, pt: [f32; 2]) -> Option<usize> {
        let [px, py] = pt;
        for st in &self.stages {
            if py < st.y_top || py > st.y_bottom {
                continue;
            }
            let h = (st.y_bottom - st.y_top).max(1e-3);
            let frac = ((py - st.y_top) / h).clamp(0.0, 1.0);
            let x_left = st.polygon[0][0] + (st.polygon[3][0] - st.polygon[0][0]) * frac;
            let x_right = st.polygon[1][0] + (st.polygon[2][0] - st.polygon[1][0]) * frac;
            if px >= x_left && px <= x_right {
                return Some(st.index);
            }
        }
        None
    }
}

/// 求解漏斗图几何布局与每阶段环比/累计转化率。
pub fn solve_funnel(
    canvas_size: [f32; 2],
    stages: &[FunnelStage],
    visible: &[bool],
    sort: FunnelSort,
    align: FunnelAlign,
    gap: f32,
    min_width_ratio: f32,
    show_conversion: bool,
    pal: &ChartPalette,
) -> FunnelLayout {
    let w = canvas_size[0].max(1.0);
    let h = canvas_size[1].max(1.0);
    let has_conversion_column = show_conversion && w >= 320.0;
    let right_pad = if has_conversion_column { 112.0 } else { 16.0 };
    let left_pad = 16.0;
    let top_pad = 10.0;
    let bottom_pad = 10.0;
    let plot = PlotRect {
        x: left_pad,
        y: top_pad,
        width: (w - left_pad - right_pad).max(40.0),
        height: (h - top_pad - bottom_pad).max(40.0),
    };

    let mut active: Vec<(usize, &FunnelStage)> = stages
        .iter()
        .enumerate()
        .filter(|(i, s)| visible.get(*i).copied().unwrap_or(true) && s.value.is_finite() && s.value >= 0.0)
        .collect();

    match sort {
        FunnelSort::Descending => active.sort_by(|a, b| b.1.value.total_cmp(&a.1.value)),
        FunnelSort::Ascending => active.sort_by(|a, b| a.1.value.total_cmp(&b.1.value)),
        FunnelSort::None => {}
    }

    if active.is_empty() {
        return FunnelLayout { canvas_size: [w, h], plot, has_conversion_column, stages: Vec::new() };
    }

    let max_val = active.iter().map(|(_, s)| s.value).fold(0.0_f64, f64::max).max(1e-9);
    let first_val = active[0].1.value.max(1e-9);
    let n = active.len();
    let clamped_gap = gap.clamp(0.0, 14.0);
    let stage_h = ((plot.height - clamped_gap * ((n.saturating_sub(1)) as f32)) / (n as f32)).max(12.0);
    let min_ratio = min_width_ratio.clamp(0.08, 0.45);

    let width_of = |val: f64| -> f32 {
        let r = (val / max_val).clamp(0.0, 1.0) as f32;
        plot.width * (min_ratio + (1.0 - min_ratio) * r)
    };

    let x_bounds = |width: f32| -> (f32, f32) {
        match align {
            FunnelAlign::Center => {
                let cx = plot.x + plot.width * 0.5;
                (cx - width * 0.5, cx + width * 0.5)
            }
            FunnelAlign::Left => (plot.x, plot.x + width),
            FunnelAlign::Right => (plot.right() - width, plot.right()),
        }
    };

    let mut out = Vec::with_capacity(n);
    for (rank, &(orig_idx, st)) in active.iter().enumerate() {
        let y_top = plot.y + (rank as f32) * (stage_h + clamped_gap);
        let y_bottom = y_top + stage_h;
        let top_w = width_of(st.value);
        let bottom_w = if rank + 1 < n {
            width_of(active[rank + 1].1.value)
        } else {
            (top_w * 0.72).max(plot.width * min_ratio * 0.78)
        };
        let (tl, tr) = x_bounds(top_w);
        let (bl, br) = x_bounds(bottom_w);
        let center_x = (tl + tr + bl + br) * 0.25;
        let center_y = (y_top + y_bottom) * 0.5;
        let overall_rate = (st.value / first_val).clamp(0.0, 10.0);
        let step_rate = if rank == 0 {
            1.0
        } else {
            let prev = active[rank - 1].1.value;
            if prev > 1e-9 { (st.value / prev).clamp(0.0, 10.0) } else { 0.0 }
        };

        out.push(FunnelStageLayout {
            index: orig_idx,
            rank,
            name: st.name.clone(),
            value: st.value,
            unit: st.unit.clone(),
            color: st.color.unwrap_or_else(|| pal.color_at(orig_idx)),
            top_width: top_w,
            bottom_width: bottom_w,
            y_top,
            y_bottom,
            polygon: [[tl, y_top], [tr, y_top], [br, y_bottom], [bl, y_bottom]],
            center: [center_x, center_y],
            overall_rate,
            step_rate,
        });
    }

    FunnelLayout { canvas_size: [w, h], plot, has_conversion_column, stages: out }
}

/// 将漏斗图导出为纯矢量 SVG 文档字符串。
pub fn export_funnel_svg(layout: &FunnelLayout, show_conversion: bool, pal: &ChartPalette) -> String {
    let [w, h] = layout.canvas_size;
    let mut svg = SvgBuilder::new(w, h, Some(pal.surface));

    for st in &layout.stages {
        let p = st.polygon;
        let d = format!(
            "M{:.2},{:.2} L{:.2},{:.2} L{:.2},{:.2} L{:.2},{:.2} Z",
            p[0][0], p[0][1], p[1][0], p[1][1], p[2][0], p[2][1], p[3][0], p[3][1]
        );
        svg.path(&d, Some(st.color), None);

        let min_w = st.top_width.min(st.bottom_width);
        let label = format!("{} · {}{}", st.name, format_compact_number(st.value), st.unit);
        if min_w >= 86.0 && (st.y_bottom - st.y_top) >= 20.0 {
            let fg = ColorScale::contrast_text(st.color);
            svg.text(st.center[0], st.center[1], &label, pal.axis_title_size, 600, fg, "middle");
        }

        if show_conversion && layout.has_conversion_column {
            let mid_rx = (p[1][0] + p[2][0]) * 0.5;
            let text_x = layout.plot.right() + 14.0;
            svg.line([mid_rx + 4.0, st.center[1]], [text_x - 6.0, st.center[1]], 1.0, pal.axis, None);
            let conv = if st.rank == 0 {
                "100%".to_owned()
            } else {
                format!("{:.1}% · 总 {:.1}%", st.step_rate * 100.0, st.overall_rate * 100.0)
            };
            svg.text(text_x, st.center[1], &conv, (pal.tick_font_size - 0.5).max(10.0), 500, pal.label, "start");
        }
    }

    svg.finish()
}

/// 转化漏斗图组件：用于业务流程漏斗、销售转化与步骤留存分析。
pub struct FunnelChart {
    source: FunnelSource,
    title: Option<String>,
    subtitle: Option<String>,
    sort: FunnelSort,
    align: FunnelAlign,
    gap: f32,
    min_width_ratio: f32,
    show_labels: bool,
    show_conversion: bool,
    legend_position: LegendPosition,
    state: Option<FunnelState>,
    palette: Option<ChartPalette>,
    animated: bool,
    interactive: bool,
    tooltip_view: Option<TooltipViewFn>,
    overlay_draw: Option<FunnelOverlayDrawFn>,
    on_click: Option<FunnelClickFn>,
    root_style: Style,
    legend_style: Style,
    legend_item_style: Style,
    tooltip_style: Style,
    empty_text: String,
    aria_label: Option<String>,
    after: Vec<Box<dyn FnOnce(Element) -> Element>>,
}

/// 创建转化漏斗图组件。
pub fn funnel_chart(stages: impl IntoFunnelSource) -> FunnelChart {
    FunnelChart {
        source: stages.into_funnel_source(),
        title: None,
        subtitle: None,
        sort: FunnelSort::Descending,
        align: FunnelAlign::Center,
        gap: 4.0,
        min_width_ratio: 0.22,
        show_labels: true,
        show_conversion: true,
        legend_position: LegendPosition::Bottom,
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
        empty_text: "暂无漏斗数据".to_owned(),
        aria_label: None,
        after: Vec::new(),
    }
}

impl FunnelChart {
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

    /// 设置排序策略（默认降序）。
    pub fn sort(mut self, sort: FunnelSort) -> Self {
        self.sort = sort;
        self
    }

    /// 设置漏斗水平对齐方式（默认居中）。
    pub fn align(mut self, align: FunnelAlign) -> Self {
        self.align = align;
        self
    }

    /// 设置相邻漏斗层间隙（逻辑像素，默认 `4.0`）。
    pub fn gap(mut self, gap: f32) -> Self {
        self.gap = gap.max(0.0);
        self
    }

    /// 设置最小漏斗宽度占绘图区宽度的比例（默认 `0.22`）。
    pub fn min_width_ratio(mut self, ratio: f32) -> Self {
        self.min_width_ratio = ratio.clamp(0.08, 0.45);
        self
    }

    /// 开关梯形内部名称与数值文字（默认开启）。
    pub fn show_labels(mut self, show: bool) -> Self {
        self.show_labels = show;
        self
    }

    /// 开关右侧环比与累计转化率标注列（默认开启）。
    pub fn show_conversion(mut self, show: bool) -> Self {
        self.show_conversion = show;
        self
    }

    /// 设置图例位置（默认底部）。
    pub fn legend(mut self, pos: LegendPosition) -> Self {
        self.legend_position = pos;
        self
    }

    /// 绑定外部无头 [`FunnelState`]。
    pub fn state(mut self, state: FunnelState) -> Self {
        self.state = Some(state);
        self
    }

    /// 覆盖画布内部色板。
    pub fn palette(mut self, palette: ChartPalette) -> Self {
        self.palette = Some(palette);
        self
    }

    /// 开关 120Hz 入场与交互动效（默认开启）。
    pub fn animated(mut self, animated: bool) -> Self {
        self.animated = animated;
        self
    }

    /// 开关指针与键盘交互（默认开启）。
    pub fn interactive(mut self, interactive: bool) -> Self {
        self.interactive = interactive;
        self
    }

    /// 替换悬停浮卡内容（第 2 层自定义插槽）。
    pub fn tooltip_view<V: View + 'static>(mut self, f: impl Fn(&ChartHover) -> V + 'static) -> Self {
        self.tooltip_view = Some(Rc::new(move |h| f(h).into_element()));
        self
    }

    /// 追加自定义画布叠绘（第 3 层扩展）。
    pub fn overlay_draw(mut self, f: impl Fn(&mut Canvas, &FunnelLayout) + 'static) -> Self {
        self.overlay_draw = Some(Rc::new(f));
        self
    }

    /// 阶段点击回调。
    pub fn on_click(mut self, f: impl Fn(usize, &FunnelStage) + 'static) -> Self {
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

    /// 设置无障碍标签。
    pub fn aria_label(mut self, label: impl Into<String>) -> Self {
        self.aria_label = Some(label.into());
        self
    }

    /// 构建漏斗图元素树。
    pub fn build(self) -> Element {
        let FunnelChart {
            source,
            title,
            subtitle,
            sort,
            align,
            gap,
            min_width_ratio,
            show_labels,
            show_conversion,
            legend_position,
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
        let stage_bounds = signal(Rect { x: 0.0, y: 0.0, width: 440.0, height: 280.0 });
        let pointer_pos = signal([0.0_f32, 0.0]);

        let pal_memo = memo(move || custom_palette.clone().unwrap_or_else(ChartPalette::from_theme));
        let stages_memo = memo(move || source());
        let layout_memo = memo(move || {
            let stages = stages_memo.get();
            let vis = state.visibility_vec(stages.len());
            let b = stage_bounds.get();
            let sz = [b.width.max(120.0), b.height.max(120.0)];
            let pal = pal_memo.get();
            solve_funnel(sz, &stages, &vis, sort, align, gap, min_width_ratio, show_conversion, &pal)
        });

        // 120Hz 双向展开/收起 + 悬停柔和强调动画
        let anim_loop = AnimLoop::new(animated);
        let init_n = stages_memo.get_untracked().len();
        let anim_state = Rc::new(RefCell::new(FunnelAnimState {
            reveals: (0..init_n).map(|_| RevealTrack::settled(if anim_loop.is_enabled() { 0.0 } else { 1.0 })).collect(),
            focus_weights: vec![0.0; init_n],
            last_time: clock_secs(),
            mounted: false,
        }));

        let kick_anim = {
            let anim_loop = anim_loop.clone();
            let anim_state = Rc::clone(&anim_state);
            Rc::new(move || {
                if !anim_loop.is_running() {
                    anim_state.borrow_mut().last_time = clock_secs();
                }
                let anim_state = Rc::clone(&anim_state);
                let enabled = anim_loop.is_enabled();
                anim_loop.ensure_running(move || {
                    let now = clock_secs();
                    let hovered = untracked(|| state.hovered().or_else(|| state.selected()));
                    let mut st = anim_state.borrow_mut();
                    let dt = (now - st.last_time).clamp(0.0, 0.05) as f32;
                    st.last_time = now;
                    let mut active = false;
                    for rev in &mut st.reveals {
                        if !enabled {
                            *rev = RevealTrack::settled(rev.target());
                        } else if rev.step(now) {
                            active = true;
                        }
                    }
                    for (idx, fw) in st.focus_weights.iter_mut().enumerate() {
                        let tgt = if hovered == Some(idx) { 1.0_f32 } else { 0.0_f32 };
                        if !enabled {
                            *fw = tgt;
                        } else {
                            let (next, moving) = exp_approach(*fw, tgt, dt, 0.05, 0.002);
                            *fw = next;
                            if moving {
                                active = true;
                            }
                        }
                    }
                    active
                });
            })
        };

        // 监听阶段显隐、悬停与选中状态，驱动双向显隐动画
        {
            let anim_state = Rc::clone(&anim_state);
            let kick_anim = Rc::clone(&kick_anim);
            let enabled = anim_loop.is_enabled();
            effect(move || {
                let stages = stages_memo.get();
                let vis = state.visibility_vec(stages.len());
                let _ = state.hovered();
                let _ = state.selected();
                let now = clock_secs();
                let mut st = anim_state.borrow_mut();
                let is_mounted = st.mounted;
                while st.reveals.len() < stages.len() {
                    st.reveals.push(RevealTrack::settled(if enabled && is_mounted { 0.0 } else { 1.0 }));
                }
                st.reveals.truncate(stages.len());
                st.focus_weights.resize(stages.len(), 0.0);
                if st.mounted {
                    for (i, &is_vis) in vis.iter().enumerate() {
                        let tgt = if is_vis { 1.0 } else { 0.0 };
                        let dur = if is_vis { 0.42 } else { 0.28 };
                        if enabled {
                            st.reveals[i].animate_to(now, tgt, dur);
                        } else {
                            st.reveals[i] = RevealTrack::settled(tgt);
                        }
                    }
                    drop(st);
                    kick_anim();
                }
            });
        }

        // 注册 SVG 导出闭包
        state.set_exporter(Rc::new(move || {
            untracked(|| {
                let layout = layout_memo.get();
                let pal = pal_memo.get();
                export_funnel_svg(&layout, show_conversion, &pal)
            })
        }));

        // 主画布绘制
        let anim_loop_draw = anim_loop.clone();
        let anim_state_draw = Rc::clone(&anim_state);
        let overlay_draw_c = overlay_draw.clone();
        let funnel_canvas = canvas(move |cx: &mut Canvas| {
            let _tick = anim_loop_draw.subscribe();
            let sz = cx.size();
            if sz[0] <= 2.0 || sz[1] <= 2.0 {
                return;
            }
            let stages = stages_memo.get();
            let vis = state.visibility_vec(stages.len());
            let pal = pal_memo.get();
            let layout = solve_funnel(sz, &stages, &vis, sort, align, gap, min_width_ratio, show_conversion, &pal);
            if layout.stages.is_empty() {
                return;
            }
            let active_focus = state.hovered().or_else(|| state.selected());
            let anim = anim_state_draw.borrow();
            let n = layout.stages.len().max(1);

            for st in &layout.stages {
                let rev = anim.reveals.get(st.index).map_or(1.0, |r| r.cur);
                if rev <= 0.004 {
                    continue;
                }
                let fw = anim.focus_weights.get(st.index).copied().unwrap_or(0.0);
                let delay = (st.rank as f32 / (n as f32)) * 0.24;
                let local_t = ease_out_cubic(((rev - delay) / (1.0 - delay).max(0.2)).clamp(0.0, 1.0));
                if local_t <= 0.004 {
                    continue;
                }

                let dimmed = active_focus.is_some() && active_focus != Some(st.index);
                let alpha = (if dimmed { 0.42 } else { 0.94 + 0.06 * fw }) * local_t;
                let expand = 3.0 * fw;

                let anchor_x = match align {
                    FunnelAlign::Center => layout.plot.x + layout.plot.width * 0.5,
                    FunnelAlign::Left => layout.plot.x,
                    FunnelAlign::Right => layout.plot.right(),
                };
                let scale_pt = |pt: [f32; 2], is_right: bool| -> [f32; 2] {
                    let dx = (pt[0] - anchor_x) * local_t;
                    let ex = if is_right { expand } else { -expand };
                    let ex_adj = match align {
                        FunnelAlign::Center => ex,
                        FunnelAlign::Left => if is_right { expand * 1.5 } else { 0.0 },
                        FunnelAlign::Right => if is_right { 0.0 } else { -expand * 1.5 },
                    };
                    [anchor_x + dx + ex_adj, pt[1]]
                };

                let p0 = scale_pt(st.polygon[0], false);
                let p1 = scale_pt(st.polygon[1], true);
                let p2 = scale_pt(st.polygon[2], true);
                let p3 = scale_pt(st.polygon[3], false);

                let path = VectorPath::builder()
                    .move_to(p0[0], p0[1])
                    .line_to(p1[0], p1[1])
                    .line_to(p2[0], p2[1])
                    .line_to(p3[0], p3[1])
                    .close()
                    .build();
                cx.fill_path(&path, st.color.with_alpha(alpha));

                // 内部高对比名称与数值
                let cur_min_w = (p1[0] - p0[0]).min(p2[0] - p3[0]);
                let stage_h = st.y_bottom - st.y_top;
                if show_labels && local_t > 0.55 && stage_h >= 20.0 {
                    let fg = ColorScale::contrast_text(st.color).with_alpha(((local_t - 0.55) / 0.45).clamp(0.0, 1.0));
                    let full_lbl = format!("{} · {}{}", st.name, format_compact_number(st.value), st.unit);
                    let lbl_style = CanvasTextStyle::new(pal.axis_title_size)
                        .color(fg)
                        .font_weight(600.0)
                        .align(Align::Center, Align::Center);
                    let label_cx = (p0[0] + p1[0] + p2[0] + p3[0]) * 0.25;
                    let est_full = estimate_text_width(&full_lbl, pal.axis_title_size);
                    if est_full + 16.0 <= cur_min_w {
                        cx.text(label_cx, st.center[1], full_lbl, &lbl_style);
                    } else if estimate_text_width(&st.name, pal.axis_title_size) + 12.0 <= cur_min_w {
                        cx.text(label_cx, st.center[1], st.name.as_str(), &lbl_style);
                    }
                }

                // 右侧转化率标注
                if show_conversion && layout.has_conversion_column && local_t > 0.35 {
                    let fade = ((local_t - 0.35) / 0.65).clamp(0.0, 1.0);
                    let mid_rx = (p1[0] + p2[0]) * 0.5;
                    let text_x = layout.plot.right() + 14.0;
                    let line_col = if active_focus == Some(st.index) { st.color } else { pal.axis.with_alpha(0.7) };
                    cx.line(
                        [mid_rx + 5.0, st.center[1]],
                        [text_x - 6.0, st.center[1]],
                        Stroke::new(if active_focus == Some(st.index) { 1.4 } else { 1.0 }),
                        line_col.with_alpha(fade),
                    );
                    let txt = if st.rank == 0 { "100%".to_owned() } else { format!("{:.1}%", st.step_rate * 100.0) };
                    let txt_col = if active_focus == Some(st.index) { pal.text } else { pal.label };
                    let conv_style = CanvasTextStyle::new(pal.tick_font_size)
                        .color(txt_col.with_alpha(fade))
                        .font_weight(if active_focus == Some(st.index) { 600.0 } else { 500.0 })
                        .align(Align::Start, Align::Center);
                    let tw = estimate_text_width(&txt, pal.tick_font_size);
                    cx.text(text_x, st.center[1], txt, &conv_style);
                    if st.rank > 0 {
                        let total_txt = format!("总 {:.0}%", st.overall_rate * 100.0);
                        let sub_style = CanvasTextStyle::new((pal.tick_font_size - 1.5).max(9.5))
                            .color(pal.label.with_alpha(0.75 * fade))
                            .align(Align::Start, Align::Center);
                        cx.text(text_x + tw + 6.0, st.center[1], total_txt, &sub_style);
                    }
                }
            }

            if let Some(draw) = &overlay_draw_c {
                draw(cx, &layout);
            }
        })
        .name("charts:funnel-canvas")
        .position(px(0.0), px(0.0))
        .full_size(true);

        let tooltip_layer = build_tooltip_layer(
            move || {
                if !interactive {
                    return None;
                }
                let idx = state.hovered()?;
                let layout = layout_memo.get();
                let st = layout.stages.iter().find(|s| s.index == idx)?;
                let p = pointer_pos.get();
                let anchor = if p[0] > 0.0 || p[1] > 0.0 { p } else { st.center };
                Some(ChartHover {
                    title: st.name.clone(),
                    x_value: idx as f64,
                    anchor,
                    items: vec![
                        ChartHoverItem {
                            series_index: idx,
                            name: "规模".to_owned(),
                            color: st.color,
                            value: st.value,
                            formatted_value: format!("{}{}", format_precise_number(st.value), st.unit),
                            point: st.center,
                            point_label: None,
                        },
                        ChartHoverItem {
                            series_index: idx,
                            name: "环比转化".to_owned(),
                            color: st.color,
                            value: st.step_rate * 100.0,
                            formatted_value: format!("{:.1}%", st.step_rate * 100.0),
                            point: st.center,
                            point_label: None,
                        },
                        ChartHoverItem {
                            series_index: idx,
                            name: "累计总转化".to_owned(),
                            color: st.color,
                            value: st.overall_rate * 100.0,
                            formatted_value: format!("{:.1}%", st.overall_rate * 100.0),
                            point: st.center,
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

        let has_data = memo(move || !stages_memo.get().is_empty());
        let empty_layer = rect()
            .position(px(0.0), px(0.0))
            .full_size(true)
            .stack_order(15)
            .child_when(move || !has_data.get(), move || {
                row().name("charts:funnel-empty").style(&parts::EMPTY.style()).full_size(true).child(text(empty_text.clone()))
            });

        let anim_mount = Rc::clone(&anim_state);
        let kick_mount = Rc::clone(&kick_anim);
        let enabled = anim_loop.is_enabled();
        let on_click_c = on_click.clone();
        let a11y_title = aria_label.or_else(|| title.clone()).unwrap_or_else(|| "转化漏斗图".to_owned());
        let stage = rect()
            .name("charts:funnel-stage")
            .grow(1)
            .min_width(180)
            .min_height(160)
            .report_bounds(stage_bounds)
            .focusable(interactive)
            .cursor(if interactive { Cursor::Pointer } else { Cursor::Default })
            .accessibility_role(Role::Region)
            .accessibility_name(a11y_title)
            .on_mount(move || {
                let vis = untracked(|| {
                    let stages = stages_memo.get();
                    state.visibility_vec(stages.len())
                });
                let now = clock_secs();
                {
                    let mut st = anim_mount.borrow_mut();
                    st.mounted = true;
                    st.reveals.resize(vis.len(), RevealTrack::settled(if enabled { 0.0 } else { 1.0 }));
                    for (i, &v) in vis.iter().enumerate() {
                        let tgt = if v { 1.0 } else { 0.0 };
                        if enabled {
                            st.reveals[i].animate_to(now, tgt, 0.50);
                        } else {
                            st.reveals[i] = RevealTrack::settled(tgt);
                        }
                    }
                }
                kick_mount();
            })
            .on_pointer_move(move |ev: &PointerEvent| {
                if !interactive {
                    return;
                }
                pointer_pos.set_if_changed(ev.position);
                let layout = layout_memo.get_untracked();
                let hit = layout.hit_test(ev.position);
                state.set_hovered(hit);
            })
            .on_pointer_leave(move |_: &PointerEvent| {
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
                        let stages = untracked(|| stages_memo.get());
                        if let Some(st) = stages.get(idx) {
                            cb(idx, st);
                        }
                    }
                }
            })
            .on_key_down(move |ev: &KeyEvent| {
                if !interactive {
                    return;
                }
                let layout = layout_memo.get_untracked();
                if layout.stages.is_empty() {
                    return;
                }
                let cur_rank = state.hovered().and_then(|idx| layout.stages.iter().position(|s| s.index == idx));
                match &ev.key {
                    Key::Named(NamedKey::ArrowDown | NamedKey::ArrowRight) => {
                        let next = cur_rank.map_or(0, |r| (r + 1) % layout.stages.len());
                        state.set_hovered(Some(layout.stages[next].index));
                        ev.stop_propagation();
                    }
                    Key::Named(NamedKey::ArrowUp | NamedKey::ArrowLeft) => {
                        let prev = match cur_rank {
                            Some(0) | None => layout.stages.len() - 1,
                            Some(r) => r - 1,
                        };
                        state.set_hovered(Some(layout.stages[prev].index));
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
                        ev.stop_propagation();
                    }
                    _ => {}
                }
            })
            .child(funnel_canvas)
            .child(tooltip_layer)
            .child(empty_layer);

        let build_legend_el = || {
            let leg_style = legend_style.clone();
            let item_style = legend_item_style.clone();
            build_legend(
                move || {
                    let stages = stages_memo.get();
                    let pal = pal_memo.get();
                    stages
                        .iter()
                        .enumerate()
                        .map(|(i, s)| LegendEntry {
                            index: i,
                            name: s.name.clone(),
                            color: s.color.unwrap_or_else(|| pal.color_at(i)),
                            visible: state.is_stage_visible(i),
                        })
                        .collect()
                },
                leg_style,
                item_style,
                move |idx| state.toggle_stage(idx),
                move |idx| state.set_hovered(idx),
            )
        };

        let mut root = column().name("charts:funnel-root").style(&parts::ROOT.style()).style(&root_style);
        let has_header = title.is_some() || subtitle.is_some();
        if has_header || legend_position == LegendPosition::Top {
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
            if legend_position == LegendPosition::Top {
                top_row = top_row.child(build_legend_el());
            }
            root = root.child(top_row);
        }

        root = root.child(stage);
        if legend_position == LegendPosition::Bottom {
            root = root.child(build_legend_el());
        }
        after.into_iter().fold(root, |el, f| f(el))
    }
}

impl ElementMethods for FunnelChart {
    fn element(mut self, f: impl FnOnce(Element) -> Element + 'static) -> Self {
        self.after.push(Box::new(f));
        self
    }
}

impl View for FunnelChart {
    fn into_element(self) -> Element {
        self.build()
    }
}

struct FunnelAnimState {
    reveals: Vec<RevealTrack>,
    focus_weights: Vec<f32>,
    last_time: f64,
    mounted: bool,
}

fn estimate_text_width(s: &str, font_size: f32) -> f32 {
    s.chars().map(|ch| if ch.is_ascii() { font_size * 0.56 } else { font_size * 1.0 }).sum()
}
