//! 饼图与环形图视图（[`PieChart`]）：支持圆角扇区、缝隙、悬停外移、防重叠双列引导线标注、中心 KPI 插槽与交互图例。

use std::cell::RefCell;
use std::f32::consts::{FRAC_PI_2, TAU};
use std::rc::Rc;

use aureole::prelude::*;
use aureole::{
    CanvasTextStyle, ClickEvent, Cursor, ElementMethods, Key, KeyEvent, NamedKey, PointerEvent, Rect, Stroke,
    View, canvas, effect, memo, signal,
};

use crate::anim::{AnimLoop, MountIntro, clock_secs, ease_out_cubic, ease_out_quart, exp_approach};
use crate::curve::donut_sector_path;
use crate::data::PieSlice;
use crate::export::export_pie_svg;
use crate::frame::{self, ChartFrame};
use crate::layout::{PieLayout, solve_pie};
use crate::legend::{LegendEntry, LegendPosition, build_legend};
use crate::parts::{self, ChartPalette};
use crate::scale::format_precise_number;
use crate::state::{ChartHover, ChartHoverItem, PieState};
use crate::tooltip::{TooltipViewFn, build_tooltip_layer};

type PieSource = Rc<dyn Fn() -> Vec<PieSlice>>;
type CenterViewFn = Rc<dyn Fn(f64, Option<usize>) -> Element>;

/// 创建饼图 / 环形图构建器。
pub fn pie_chart(slices: impl IntoPieSource) -> PieChart {
    PieChart::new(slices)
}

/// 创建环形图构建器（默认内径占比 `0.62`）。
pub fn donut_chart(slices: impl IntoPieSource) -> PieChart {
    PieChart::new(slices).donut(0.62)
}

/// 可转换为饼图切片列表数据源的类型（静态 `Vec<PieSlice>`、数组或响应式闭包）。
pub trait IntoPieSource {
    /// 转换为内部统一切片数据源。
    fn into_pie_source(self) -> PieSource;
}

impl IntoPieSource for Vec<PieSlice> {
    fn into_pie_source(self) -> PieSource {
        let rc = Rc::new(self);
        Rc::new(move || (*rc).clone())
    }
}

impl<const N: usize> IntoPieSource for [PieSlice; N] {
    fn into_pie_source(self) -> PieSource {
        self.to_vec().into_pie_source()
    }
}

impl<F: Fn() -> Vec<PieSlice> + 'static> IntoPieSource for F {
    fn into_pie_source(self) -> PieSource {
        Rc::new(self)
    }
}

struct PieSnapshot {
    size: [f32; 2],
    layout: PieLayout,
    slices: Vec<PieSlice>,
    palette: ChartPalette,
}

#[derive(Default)]
struct PieAnimState {
    cur_arcs: Vec<(f32, f32)>,
    target_arcs: Vec<(f32, f32)>,
    focus_w: Vec<f32>,
    target_focus: Option<usize>,
    any_focus_w: f32,
    last_time: f64,
    initialized: bool,
}

fn compute_target_arcs(slices: &[PieSlice], visible: &[bool], pad_angle: f32) -> Vec<(f32, f32)> {
    let active_count = slices
        .iter()
        .enumerate()
        .filter(|(i, s)| visible.get(*i).copied().unwrap_or(true) && s.value.is_finite() && s.value > 0.0)
        .count();
    let total: f64 = slices
        .iter()
        .enumerate()
        .filter(|(i, s)| visible.get(*i).copied().unwrap_or(true) && s.value.is_finite() && s.value > 0.0)
        .map(|(_, s)| s.value)
        .sum();

    let mut arcs = vec![(-FRAC_PI_2, -FRAC_PI_2); slices.len()];
    if total <= 1e-12 || active_count == 0 {
        return arcs;
    }
    let gap = if active_count > 1 { pad_angle.clamp(0.0, 0.08) } else { 0.0 };
    let mut cursor = -FRAC_PI_2;
    for (i, s) in slices.iter().enumerate() {
        let vis = visible.get(i).copied().unwrap_or(true) && s.value.is_finite() && s.value > 0.0;
        if vis {
            let raw_sweep = ((s.value / total) as f32) * TAU;
            let half_gap = (gap * 0.5).min(raw_sweep * 0.35);
            let start = cursor + half_gap;
            let end = (cursor + raw_sweep - half_gap).max(start + 0.002);
            arcs[i] = (start, end);
            cursor += raw_sweep;
        } else {
            // 隐藏扇区平滑收拢至相邻扇区交界线
            arcs[i] = (cursor, cursor);
        }
    }
    arcs
}

/// 饼图与环形图构建器（实现 [`View`] 与 [`ElementMethods`]，支持三层定制）。
pub struct PieChart {
    source: PieSource,
    title: Option<String>,
    subtitle: Option<String>,
    inner_ratio: f32,
    pad_angle: Option<f32>,
    corner_radius: Option<f32>,
    show_labels: bool,
    show_tooltip: Option<bool>,
    legend: LegendPosition,
    interactive: bool,
    animated: bool,
    palette: Option<Vec<Color>>,
    state: Option<PieState>,
    center_label: Option<String>,
    center_view: Option<CenterViewFn>,
    tooltip_view: Option<TooltipViewFn>,
    empty_text: String,
    root_style: Style,
    legend_style: Style,
    legend_item_style: Style,
    tooltip_style: Style,
    after: Vec<Box<dyn FnOnce(Element) -> Element>>,
}

impl PieChart {
    /// 创建实心饼图构建器（可链式调用 `.donut(0.62)` 切换为环形图）。
    pub fn new(slices: impl IntoPieSource) -> Self {
        Self {
            source: slices.into_pie_source(),
            title: None,
            subtitle: None,
            inner_ratio: 0.0,
            pad_angle: None,
            corner_radius: None,
            show_labels: true,
            show_tooltip: None,
            legend: LegendPosition::Bottom,
            interactive: true,
            animated: true,
            palette: None,
            state: None,
            center_label: None,
            center_view: None,
            tooltip_view: None,
            empty_text: "暂无分布数据".to_owned(),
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

    /// 切换为环形图并指定内径占外径比例（推荐 `0.55..=0.72`；`0.0` 为实心饼图）。
    pub fn donut(mut self, inner_ratio: f32) -> Self {
        self.inner_ratio = inner_ratio.clamp(0.0, 0.85);
        self
    }

    /// 设置相邻扇区之间的缝隙角（弧度；未显式设置时，实心饼图默认为 `0.0` 无缝贴合，环形图默认为 `0.025`）。
    pub fn pad_angle(mut self, radians: f32) -> Self {
        self.pad_angle = Some(radians.clamp(0.0, 0.1));
        self
    }

    /// 显式设置扇区圆角半径（`None` 时实心饼图默认 `0.0` 保持标准正圆，环形图自动随当前主题圆弧联动）。
    pub fn corner_radius(mut self, px: f32) -> Self {
        self.corner_radius = Some(px.max(0.0));
        self
    }

    /// 开关防碰撞外部引导线标签（默认开启）。
    pub fn show_labels(mut self, show: bool) -> Self {
        self.show_labels = show;
        self
    }

    /// 显式开关悬停数据浮卡（默认：实心饼图开启，环形图已在中心展示动态大字指标故默认关闭以避免遮挡圆心）。
    pub fn show_tooltip(mut self, show: bool) -> Self {
        self.show_tooltip = Some(show);
        self
    }

    /// 设置图例位置（顶部 / 底部 / 隐藏）。
    pub fn legend(mut self, position: LegendPosition) -> Self {
        self.legend = position;
        self
    }

    /// 开关悬停与点击交互。
    pub fn interactive(mut self, enabled: bool) -> Self {
        self.interactive = enabled;
        self
    }

    /// 开关扇区扫入动画。
    pub fn animated(mut self, animated: bool) -> Self {
        self.animated = animated;
        self
    }

    /// 覆盖默认主题色板。
    pub fn palette(mut self, colors: impl Into<Vec<Color>>) -> Self {
        let colors = colors.into();
        if !colors.is_empty() {
            self.palette = Some(colors);
        }
        self
    }

    /// 传入外部无头交互状态 [`PieState`]。
    pub fn state(mut self, state: PieState) -> Self {
        self.state = Some(state);
        self
    }

    /// 设置环形图中心默认展示的总计标题（例如 `"总计"`、`"月度支出"`）。
    pub fn center_label(mut self, label: impl Into<String>) -> Self {
        self.center_label = Some(label.into());
        self
    }

    /// 自定义环形图中心区内容插槽（接收当前总和与悬停/选中切片索引）。
    pub fn center_view(mut self, view: impl Fn(f64, Option<usize>) -> Element + 'static) -> Self {
        self.center_view = Some(Rc::new(view));
        self
    }

    /// 自定义悬停浮卡内容。
    pub fn tooltip_view(mut self, view: impl Fn(&ChartHover) -> Element + 'static) -> Self {
        self.tooltip_view = Some(Rc::new(view));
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
        let scene = PieScene::new(&self);
        let canvas = scene.canvas();
        let center = (self.inner_ratio > 0.25).then(|| scene.center(self.center_label, self.center_view));
        let card = scene.clone();
        let size = frame::stage_size(scene.stage_bounds);
        let tooltip = build_tooltip_layer(move || card.hover_card(), size, self.tooltip_style, self.tooltip_view, self.animated);
        let source = Rc::clone(&self.source);
        let has_data = memo(move || source().iter().any(|s| s.value > 0.0 && s.value.is_finite()));
        let empty = frame::empty_layer("charts:pie-empty", has_data, self.empty_text);
        scene.register_exporter();
        let label = self.title.clone().unwrap_or_else(|| "分布图表".to_owned());
        let stage = [Some(canvas), center, Some(tooltip), Some(empty)].into_iter().flatten().fold(scene.stage(label), Element::child);
        let (legend_style, legend_item_style) = (self.legend_style, self.legend_item_style);
        ChartFrame {
            name: "charts:pie-root",
            style: self.root_style,
            title: self.title,
            subtitle: self.subtitle,
            after: self.after,
        }
        .with_legend(self.legend, || scene.legend(legend_style.clone(), legend_item_style.clone()), [stage])
    }
}

impl ElementMethods for PieChart {
    fn element(mut self, f: impl FnOnce(Element) -> Element + 'static) -> Self {
        self.after.push(Box::new(f));
        self
    }
}

impl View for PieChart {
    fn into_element(self) -> Element {
        self.build()
    }
}

/// 极坐标精确命中测试：检查点是否落在内外径之间并落入某扇区的起止角范围。
pub(crate) fn hit_test_pie(layout: &PieLayout, pt: [f32; 2]) -> Option<usize> {
    let dx = pt[0] - layout.center[0];
    let dy = pt[1] - layout.center[1];
    let dist = (dx * dx + dy * dy).sqrt();
    if dist < layout.inner_radius || dist > layout.outer_radius + 8.0 {
        return None;
    }
    let mut angle = dy.atan2(dx);
    // 归一化到 [-PI/2, 3*PI/2) 与扇区坐标系一致
    while angle < -FRAC_PI_2 {
        angle += TAU;
    }
    while angle >= -FRAC_PI_2 + TAU {
        angle -= TAU;
    }
    layout
        .sectors
        .iter()
        .find(|s| angle >= s.start_angle && angle <= s.end_angle)
        .map(|s| s.index)
}

/// 一张饼图 / 环形图里各部分共用的句柄与选项。
#[derive(Clone)]
struct PieScene {
    state: PieState,
    source: PieSource,
    series_colors: Option<Vec<Color>>,
    inner_ratio: f32,
    pad_angle: f32,
    corner_radius: Option<f32>,
    show_labels: bool,
    show_tooltip: bool,
    interactive: bool,
    intro: MountIntro,
    anim_loop: AnimLoop,
    anim: Rc<RefCell<PieAnimState>>,
    /// 最近一次绘制的结果，给浮卡、命中与导出用。
    snapshot: Rc<RefCell<Option<PieSnapshot>>>,
    stage_bounds: Signal<Rect>,
    pointer_pos: Signal<[f32; 2]>,
}

impl PieScene {
    fn new(chart: &PieChart) -> Self {
        let inner_ratio = chart.inner_ratio;
        let scene = Self {
            state: chart.state.unwrap_or_default(),
            source: Rc::clone(&chart.source),
            series_colors: chart.palette.clone(),
            inner_ratio,
            pad_angle: chart.pad_angle.unwrap_or(if inner_ratio > 0.05 { 0.025 } else { 0.0 }),
            corner_radius: chart.corner_radius,
            show_labels: chart.show_labels,
            // 实心饼图默认开启浮卡；环形图默认由中心指标直接展示，以免遮挡圆心
            show_tooltip: chart.show_tooltip.unwrap_or(inner_ratio <= 0.25),
            interactive: chart.interactive,
            intro: MountIntro::new(chart.animated, 680),
            anim_loop: AnimLoop::new(chart.animated),
            anim: Rc::new(RefCell::new(PieAnimState::default())),
            snapshot: Rc::new(RefCell::new(None)),
            stage_bounds: signal(Rect::default()),
            pointer_pos: signal([0.0_f32, 0.0_f32]),
        };
        scene.watch_arcs();
        scene
    }

    /// 图例切换、数据更新、悬停选中变化时，让扇区角度与强调平滑过渡（按需运行，停稳自动停表）。
    fn watch_arcs(&self) {
        let Self { state, pad_angle, .. } = *self;
        let source = Rc::clone(&self.source);
        let anim = Rc::clone(&self.anim);
        let anim_loop = self.anim_loop.clone();
        effect(move || {
            let slices = source();
            let visible = state.visibility_vec(slices.len());
            let focus = state.hovered().or_else(|| state.selected());
            let targets = compute_target_arcs(&slices, &visible, pad_angle);
            let now = clock_secs();
            let settled = anim.borrow_mut().retarget(targets, focus, now, &anim_loop);
            if settled {
                anim_loop.invalidate();
            } else {
                let anim = Rc::clone(&anim);
                anim_loop.ensure_running(move || anim.borrow_mut().step(clock_secs()));
            }
        });
    }

    fn register_exporter(&self) {
        let snapshot = Rc::clone(&self.snapshot);
        self.state.set_exporter(Rc::new(move || {
            let guard = snapshot.borrow();
            match guard.as_ref() {
                Some(snap) => export_pie_svg(snap.size, &snap.layout, &snap.slices, &snap.palette),
                None => String::new(),
            }
        }));
    }

    fn canvas(&self) -> Element {
        let scene = self.clone();
        canvas(move |cx| scene.paint(cx)).name("charts:pie-canvas").position(px(0.0), px(0.0)).full_size(true)
    }

    fn paint(&self, cx: &mut Canvas) {
        self.anim_loop.subscribe();
        let size = cx.size();
        if size[0] < 24.0 || size[1] < 24.0 {
            return;
        }
        let state = self.state;
        let slices = (self.source)();
        let visible = state.visibility_vec(slices.len());
        let raw_intro = self.intro.raw();
        let pal = ChartPalette::themed(self.series_colors.as_ref());
        let layout = solve_pie(size, &slices, &visible, self.inner_ratio, self.pad_angle, self.show_labels, pal.tick_font_size + 4.0);
        let is_donut = self.inner_ratio > 0.05;
        let corner = self.corner_radius.unwrap_or(if is_donut { pal.bar_radius } else { 0.0 });

        let anim = self.anim.borrow();
        let frame = PieFrame {
            state,
            layout: &layout,
            slices: &slices,
            pal: &pal,
            anim: &anim,
            arcs: (anim.initialized && anim.cur_arcs.len() == slices.len()).then_some(&anim.cur_arcs),
            sweep_limit: -FRAC_PI_2 + TAU * ease_out_quart(raw_intro),
            scale_t: 0.94 + 0.06 * ease_out_cubic(raw_intro),
            label_alpha: ((raw_intro - 0.56) / 0.44).clamp(0.0, 1.0),
        };
        if frame.label_alpha > 0.01 {
            frame.paint_leaders(cx);
        }
        frame.paint_sectors(cx, corner);
        if frame.label_alpha > 0.01 {
            frame.paint_labels(cx);
        }
        drop(anim);
        *self.snapshot.borrow_mut() = Some(PieSnapshot { size, layout, slices, palette: pal });
    }

    /// 环形图中心指标：默认显示总计，悬停或选中时显示那一片。
    fn center(&self, center_label: Option<String>, custom_center: Option<CenterViewFn>) -> Element {
        let state = self.state;
        let src = Rc::clone(&self.source);
        let center_key = memo(move || {
            let slices = src();
            let vis = state.visibility_vec(slices.len());
            let total: f64 = slices
                .iter()
                .enumerate()
                .filter(|(i, s)| vis.get(*i).copied().unwrap_or(true) && s.value > 0.0)
                .map(|(_, s)| s.value)
                .sum();
            let focus = state.hovered().or_else(|| state.selected());
            let focus_info = focus.and_then(|idx| slices.get(idx).map(|s| (idx, s.name.clone(), s.value, s.unit.clone())));
            (total.to_bits(), focus_info)
        });
        row()
            .name("charts:pie-center")
            .position(px(0.0), px(0.0))
            .full_size(true)
            .align(Align::Center)
            .justify(Justify::Center)
            .stack_order(5)
            .child_keyed(move || center_key.get(), move |(total_bits, focus_info)| {
                let total = f64::from_bits(total_bits);
                if let Some(custom) = &custom_center {
                    return custom(total, focus_info.as_ref().map(|(i, _, _, _)| *i));
                }
                let (primary, secondary) = if let Some((_, name, val, unit)) = focus_info {
                    let pct = if total > 1e-12 { (val / total) * 100.0 } else { 0.0 };
                    let num = if unit.is_empty() { format_precise_number(val) } else { format!("{}{unit}", format_precise_number(val)) };
                    (num, format!("{name} · {pct:.1}%"))
                } else {
                    (format_precise_number(total), center_label.clone().unwrap_or_else(|| "总计".to_owned()))
                };
                column()
                    .style(&parts::PIE_CENTER.style())
                    .child(text(primary).font_size(18.0).font_weight(700.0).color(aureole::theme::tone(|p| p.text)).max_lines(1))
                    .child(text(secondary).font_size(11.0).color(aureole::theme::tone(|p| p.muted)).max_lines(1))
            })
    }

    /// 当前悬停扇区的浮卡内容。
    fn hover_card(&self) -> Option<ChartHover> {
        if !self.interactive || !self.show_tooltip {
            return None;
        }
        let idx = self.state.hovered()?;
        let guard = self.snapshot.borrow();
        let snap = guard.as_ref()?;
        let sec = snap.layout.sectors.iter().find(|s| s.index == idx)?;
        let slice = snap.slices.get(idx)?;
        let col = slice.color.unwrap_or_else(|| snap.palette.color_at(idx));
        let pct = f64::from(sec.ratio) * 100.0;
        let val_str = if slice.unit == "%" && (slice.value - pct).abs() < 0.15 {
            format!("{pct:.1}%")
        } else if slice.unit.is_empty() {
            format!("{} ({pct:.1}%)", format_precise_number(slice.value))
        } else {
            format!("{}{} ({pct:.1}%)", format_precise_number(slice.value), slice.unit)
        };
        let p = self.pointer_pos.get();
        let anchor = if p[0] > 0.0 || p[1] > 0.0 { p } else { sec.anchor };
        Some(ChartHover {
            title: slice.name.clone(),
            x_value: idx as f64,
            anchor,
            items: vec![ChartHoverItem {
                series_index: idx,
                name: "占比".to_owned(),
                color: col,
                value: slice.value,
                formatted_value: val_str,
                point: sec.anchor,
                point_label: None,
            }],
        })
    }

    /// 互动舞台：指针、点击与键盘。
    fn stage(&self, label: String) -> Element {
        let Self { state, interactive, pointer_pos, stage_bounds, .. } = *self;
        let snap_move = Rc::clone(&self.snapshot);
        let snap_click = Rc::clone(&self.snapshot);
        let snap_key = Rc::clone(&self.snapshot);
        let intro = self.intro.clone();
        frame::stage("charts:pie-stage", [120.0, 140.0], stage_bounds, interactive, label)
            .on_mount(move || intro.start())
            .cursor(move || if interactive && state.hovered().is_some() { Cursor::Pointer } else { Cursor::Default })
            .on_pointer_move(move |e: &PointerEvent| {
                if !interactive {
                    return;
                }
                pointer_pos.set(e.position);
                let hit = snap_move.borrow().as_ref().and_then(|s| hit_test_pie(&s.layout, e.position));
                state.set_hovered(hit);
            })
            .on_pointer_leave(move |_: &PointerEvent| {
                state.set_hovered(None);
            })
            .on_click(move |e: &ClickEvent| {
                if !interactive {
                    return;
                }
                let hit = snap_click.borrow().as_ref().and_then(|s| hit_test_pie(&s.layout, e.position));
                if let Some(idx) = hit {
                    state.toggle_selected(idx);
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
                if snap.layout.sectors.is_empty() {
                    return;
                }
                let cur_pos = state
                    .hovered()
                    .and_then(|idx| snap.layout.sectors.iter().position(|s| s.index == idx));
                match &e.key {
                    Key::Named(NamedKey::ArrowRight | NamedKey::ArrowDown) => {
                        let next = cur_pos.map_or(0, |p| (p + 1) % snap.layout.sectors.len());
                        state.set_hovered(Some(snap.layout.sectors[next].index));
                        e.stop_propagation();
                    }
                    Key::Named(NamedKey::ArrowLeft | NamedKey::ArrowUp) => {
                        let next = cur_pos.map_or(snap.layout.sectors.len() - 1, |p| (p + snap.layout.sectors.len() - 1) % snap.layout.sectors.len());
                        state.set_hovered(Some(snap.layout.sectors[next].index));
                        e.stop_propagation();
                    }
                    Key::Named(NamedKey::Enter | NamedKey::Space) => {
                        if let Some(idx) = state.hovered() {
                            state.toggle_selected(idx);
                            e.stop_propagation();
                        }
                    }
                    Key::Named(NamedKey::Escape) => {
                        state.set_hovered(None);
                        e.stop_propagation();
                    }
                    _ => {}
                }
            })
    }

    fn legend(&self, style: Style, item_style: Style) -> Element {
        let state = self.state;
        let source = Rc::clone(&self.source);
        let series_colors = self.series_colors.clone();
        let entries = move || {
            let slices = source();
            let pal = ChartPalette::themed(series_colors.as_ref());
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
        };
        build_legend(entries, style, item_style, move |idx| state.toggle_slice(idx), move |idx| state.set_hovered(idx))
    }
}

impl PieAnimState {
    /// 换目标；第一次、片数变了或动画关闭时直接到位，返回是否已经到位。
    fn retarget(&mut self, targets: Vec<(f32, f32)>, focus: Option<usize>, now: f64, anim_loop: &AnimLoop) -> bool {
        let n = targets.len();
        let snap_immediately = !self.initialized || self.cur_arcs.len() != n || !anim_loop.is_enabled();
        self.target_arcs = targets;
        self.target_focus = focus;
        if !anim_loop.is_running() {
            self.last_time = now;
        }
        if snap_immediately {
            self.cur_arcs = self.target_arcs.clone();
            self.focus_w = (0..n).map(|i| if focus == Some(i) { 1.0 } else { 0.0 }).collect();
            self.any_focus_w = if focus.is_some() { 1.0 } else { 0.0 };
            self.initialized = true;
        }
        snap_immediately
    }

    /// 走一步，返回是否还没停稳。
    fn step(&mut self, t_now: f64) -> bool {
        let dt = ((t_now - self.last_time) as f32).clamp(0.0, 0.05);
        self.last_time = t_now;

        let mut moving = false;
        for i in 0..self.cur_arcs.len().min(self.target_arcs.len()) {
            let (s0, e0) = self.cur_arcs[i];
            let (s1, e1) = self.target_arcs[i];
            let (ns, ms) = exp_approach(s0, s1, dt, 0.055, 0.0008);
            let (ne, me) = exp_approach(e0, e1, dt, 0.055, 0.0008);
            self.cur_arcs[i] = (ns, ne);
            moving |= ms || me;
        }
        let tf = self.target_focus;
        for i in 0..self.focus_w.len() {
            let tgt = if tf == Some(i) { 1.0 } else { 0.0 };
            let (nw, mw) = exp_approach(self.focus_w[i], tgt, dt, 0.036, 0.002);
            self.focus_w[i] = nw;
            moving |= mw;
        }
        let any_tgt = if tf.is_some() { 1.0 } else { 0.0 };
        let (na, ma) = exp_approach(self.any_focus_w, any_tgt, dt, 0.036, 0.002);
        self.any_focus_w = na;
        moving |= ma;
        moving
    }

    fn focus_of(&self, idx: usize, state: PieState) -> f32 {
        if self.initialized {
            self.focus_w.get(idx).copied().unwrap_or(0.0)
        } else if state.hovered().or_else(|| state.selected()) == Some(idx) {
            1.0
        } else {
            0.0
        }
    }
}

/// 一帧里各遍绘制共用的量。
struct PieFrame<'a> {
    state: PieState,
    layout: &'a PieLayout,
    slices: &'a [PieSlice],
    pal: &'a ChartPalette,
    anim: &'a PieAnimState,
    /// 形变中的扇区起止角（按片的序号）；没有时用布局里的角度。
    arcs: Option<&'a Vec<(f32, f32)>>,
    /// 入场扫到的角度。
    sweep_limit: f32,
    /// 入场时整体缩放。
    scale_t: f32,
    /// 标签与引导线的不透明度。
    label_alpha: f32,
}

impl PieFrame<'_> {
    /// 第 1 遍：扇区底层的引导线（起点藏入扇区外缘内侧 1.5px，被抗锯齿弧边利落裁切，零缺口零毛刺）。
    fn paint_leaders(&self, cx: &mut Canvas) {
        let Self { state, layout, slices, pal, anim, arcs, sweep_limit, scale_t, label_alpha } = *self;
        let any_fw = anim.any_focus_w;
        let px_unit = cx.pixel();
        let line_stroke = Stroke::new(px_unit.max(1.2)).round();
        for sec in &layout.sectors {
            if !sec.show_label {
                continue;
            }
            let (s_ang, e_ang) = if let Some(arcs) = arcs { arcs[sec.index] } else { (sec.start_angle, sec.end_angle) };
            if e_ang <= s_ang + 0.01 || sweep_limit < sec.mid_angle - 0.08 {
                continue;
            }
            let s = &slices[sec.index];
            let base_col = s.color.unwrap_or_else(|| pal.color_at(sec.index));
            let fw = anim.focus_of(sec.index, state);
            let shift = 5.5 * fw;
            let r_outer = layout.outer_radius * scale_t + 2.0 * fw;
            let live_mid = if arcs.is_some() { (s_ang + e_ang) * 0.5 } else { sec.mid_angle };
            let (sin_m, cos_m) = live_mid.sin_cos();
            let cx_s = layout.center[0] + shift * cos_m;
            let cy_s = layout.center[1] + shift * sin_m;

            let rim_pt = [cx_s + r_outer * cos_m, cy_s + r_outer * sin_m];
            let start_r = (r_outer - 1.5).max(0.0);
            let a_pt = [cx_s + start_r * cos_m, cy_s + start_r * sin_m];
            let line_end_x = if sec.on_right { sec.label_pos[0] - 5.0 } else { sec.label_pos[0] + 5.0 };

            // 悬停外移时拐点 X 同步微幅避让，保持折角舒展不回折
            let elbow_x = if sec.on_right {
                (sec.elbow[0] + (shift + 2.0 * fw) * 0.45 * cos_m.max(0.0))
                    .max(rim_pt[0] + 6.0)
                    .min(line_end_x - 6.0)
            } else {
                (sec.elbow[0] + (shift + 2.0 * fw) * 0.45 * cos_m.min(0.0))
                    .min(rim_pt[0] - 6.0)
                    .max(line_end_x + 6.0)
            };
            let elbow_pt = [elbow_x, sec.label_pos[1]];

            // 引导线采用扇区同色系克制半透（浅/深色下均清爽通透，悬停时亮起至 100%）
            let dim = 1.0 - 0.65 * any_fw * (1.0 - fw);
            let base_alpha = 0.46 + 0.54 * fw;
            let line_col = base_col.with_alpha(base_alpha * dim * label_alpha);

            // 几何安全检查：若极端拥挤导致首段接近切线，则先沿法线向外伸出短径向段再拐弯
            let dot_out = (elbow_pt[0] - rim_pt[0]) * cos_m + (elbow_pt[1] - rim_pt[1]) * sin_m;
            if dot_out < 2.0 {
                let knee = [cx_s + (r_outer + 9.0) * cos_m, cy_s + (r_outer + 9.0) * sin_m];
                cx.polyline(&[a_pt, knee, elbow_pt, [line_end_x, sec.label_pos[1]]], line_stroke, line_col);
            } else {
                cx.polyline(&[a_pt, elbow_pt, [line_end_x, sec.label_pos[1]]], line_stroke, line_col);
            }
        }
    }

    /// 第 2 遍：所有平滑形变中的扇区（覆盖引导线根部，形成严丝合缝的径向出口）。
    fn paint_sectors(&self, cx: &mut Canvas, cr: f32) {
        let Self { state, layout, slices, pal, anim, arcs, sweep_limit, scale_t, .. } = *self;
        let any_fw = anim.any_focus_w;
        for (i, s) in slices.iter().enumerate() {
            let (s_ang, e_ang) = if let Some(arcs) = arcs {
                arcs[i]
            } else if let Some(sec) = layout.sectors.iter().find(|sec| sec.index == i) {
                (sec.start_angle, sec.end_angle)
            } else {
                continue;
            };
            let end = e_ang.min(sweep_limit);
            if end <= s_ang + 0.0015 {
                continue;
            }
            let mid = (s_ang + e_ang) * 0.5;
            let fw = anim.focus_of(i, state);
            let dim = 1.0 - 0.66 * any_fw * (1.0 - fw);
            let base_col = s.color.unwrap_or_else(|| pal.color_at(i));
            let color = base_col.with_alpha(dim);

            let shift = 5.5 * fw;
            let cx_s = layout.center[0] + shift * mid.cos();
            let cy_s = layout.center[1] + shift * mid.sin();
            let outer_r = layout.outer_radius * scale_t + 2.0 * fw;
            let inner_r = layout.inner_radius * scale_t;

            let path = donut_sector_path(cx_s, cy_s, inner_r, outer_r, s_ang, end, cr);
            cx.fill_path(&path, color);
        }
    }

    /// 第 3 遍：顶层清晰的百分比标注文字。
    fn paint_labels(&self, cx: &mut Canvas) {
        let Self { state, layout, slices, pal, anim, sweep_limit, label_alpha, .. } = *self;
        let any_fw = anim.any_focus_w;
        for sec in &layout.sectors {
            if !sec.show_label || sweep_limit < sec.mid_angle - 0.08 {
                continue;
            }
            let s = &slices[sec.index];
            let fw = anim.focus_of(sec.index, state);
            let dim = 1.0 - 0.48 * any_fw * (1.0 - fw);
            let pct_txt = format!("{} {:.1}%", s.name, sec.ratio * 100.0);
            let lbl_align = if sec.on_right { Align::Start } else { Align::End };
            let txt_col = pal.label.mix(pal.text, fw).with_alpha(dim * label_alpha);
            let st = CanvasTextStyle::new(pal.tick_font_size)
                .color(txt_col)
                .font_weight(if fw > 0.45 { 600.0 } else { 400.0 })
                .tabular_numbers(true)
                .align(lbl_align, Align::Center);
            cx.text(sec.label_pos[0], sec.label_pos[1], pct_txt, &st);
        }
    }
}
