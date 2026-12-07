//! 饼图与环形图视图（[`PieChart`]）：支持圆角扇区、缝隙、悬停外移、防重叠双列引导线标注、中心 KPI 插槽与交互图例。

use std::cell::RefCell;
use std::f32::consts::{FRAC_PI_2, TAU};
use std::rc::Rc;

use aureole::prelude::*;
use aureole::{
    CanvasTextStyle, ClickEvent, Cursor, ElementMethods, Key, KeyEvent, NamedKey, PointerEvent, Rect, Role, Stroke,
    View, canvas, effect, memo, signal,
};

use crate::anim::{AnimLoop, MountIntro, clock_secs, ease_out_cubic, ease_out_quart, exp_approach};
use crate::curve::donut_sector_path;
use crate::data::PieSlice;
use crate::export::export_pie_svg;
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
        let state = self.state.unwrap_or_default();
        let intro = MountIntro::new(self.animated, 680);
        let anim_loop = AnimLoop::new(self.animated);
        let anim_state: Rc<RefCell<PieAnimState>> = Rc::new(RefCell::new(PieAnimState::default()));
        let snapshot: Rc<RefCell<Option<PieSnapshot>>> = Rc::new(RefCell::new(None));
        let stage_bounds = signal(Rect::default());
        let pointer_pos = signal([0.0_f32, 0.0_f32]);

        let inner_ratio = self.inner_ratio;
        let is_donut = inner_ratio > 0.05;
        let pad_angle = self.pad_angle.unwrap_or(if is_donut { 0.025 } else { 0.0 });
        let corner_override = self.corner_radius;
        let show_labels = self.show_labels;
        let interactive = self.interactive;
        let animated = self.animated;
        let palette_override = self.palette;

        // 驱动扇区角度平滑形变（图例切换 / 数据更新）与悬停外移/柔化过渡（120Hz 按需运行，停稳自动停表）
        {
            let src_anim = Rc::clone(&self.source);
            let anim_ref = Rc::clone(&anim_state);
            let loop_ref = anim_loop.clone();
            effect(move || {
                let slices = src_anim();
                let visible = state.visibility_vec(slices.len());
                let focus = state.hovered().or_else(|| state.selected());
                let targets = compute_target_arcs(&slices, &visible, pad_angle);
                let n = slices.len();
                let now = clock_secs();

                let mut st = anim_ref.borrow_mut();
                let snap_immediately = !st.initialized || st.cur_arcs.len() != n || !loop_ref.is_enabled();
                st.target_arcs = targets;
                st.target_focus = focus;
                if !loop_ref.is_running() {
                    st.last_time = now;
                }

                if snap_immediately {
                    st.cur_arcs = st.target_arcs.clone();
                    st.focus_w = (0..n).map(|i| if focus == Some(i) { 1.0 } else { 0.0 }).collect();
                    st.any_focus_w = if focus.is_some() { 1.0 } else { 0.0 };
                    st.initialized = true;
                    drop(st);
                    loop_ref.invalidate();
                } else {
                    drop(st);
                    let anim_step = Rc::clone(&anim_ref);
                    loop_ref.ensure_running(move || {
                        let mut st = anim_step.borrow_mut();
                        let t_now = clock_secs();
                        let dt = ((t_now - st.last_time) as f32).clamp(0.0, 0.05);
                        st.last_time = t_now;

                        let mut moving = false;
                        for i in 0..st.cur_arcs.len().min(st.target_arcs.len()) {
                            let (s0, e0) = st.cur_arcs[i];
                            let (s1, e1) = st.target_arcs[i];
                            let (ns, ms) = exp_approach(s0, s1, dt, 0.055, 0.0008);
                            let (ne, me) = exp_approach(e0, e1, dt, 0.055, 0.0008);
                            st.cur_arcs[i] = (ns, ne);
                            moving |= ms || me;
                        }
                        let tf = st.target_focus;
                        for i in 0..st.focus_w.len() {
                            let tgt = if tf == Some(i) { 1.0 } else { 0.0 };
                            let (nw, mw) = exp_approach(st.focus_w[i], tgt, dt, 0.036, 0.002);
                            st.focus_w[i] = nw;
                            moving |= mw;
                        }
                        let any_tgt = if tf.is_some() { 1.0 } else { 0.0 };
                        let (na, ma) = exp_approach(st.any_focus_w, any_tgt, dt, 0.036, 0.002);
                        st.any_focus_w = na;
                        moving |= ma;
                        moving
                    });
                }
            });
        }

        let pie_canvas = {
            let source = Rc::clone(&self.source);
            let pal_ov = palette_override.clone();
            let snap_write = Rc::clone(&snapshot);
            let anim_read = Rc::clone(&anim_state);
            let intro_draw = intro.clone();
            let loop_draw = anim_loop.clone();
            canvas(move |cx| {
                let _frame = loop_draw.subscribe();
                let size = cx.size();
                if size[0] < 24.0 || size[1] < 24.0 {
                    return;
                }
                let slices = source();
                let visible = state.visibility_vec(slices.len());
                let raw_intro = intro_draw.raw();
                let sweep_t = ease_out_quart(raw_intro);
                let scale_t = 0.94 + 0.06 * ease_out_cubic(raw_intro);
                let label_alpha = ((raw_intro - 0.56) / 0.44).clamp(0.0, 1.0);

                let mut pal = ChartPalette::from_theme();
                if let Some(custom) = &pal_ov {
                    pal = pal.with_series(custom.clone());
                }

                let layout = solve_pie(size, &slices, &visible, inner_ratio, pad_angle, show_labels, pal.tick_font_size + 4.0);
                let cr = corner_override.unwrap_or(if is_donut { pal.bar_radius } else { 0.0 });
                let px_unit = cx.pixel();
                let sweep_limit = -FRAC_PI_2 + TAU * sweep_t;

                let st_anim = anim_read.borrow();
                let any_fw = st_anim.any_focus_w;
                let has_anim_arcs = st_anim.initialized && st_anim.cur_arcs.len() == slices.len();
                let focus_of = |idx: usize| -> f32 {
                    if st_anim.initialized {
                        st_anim.focus_w.get(idx).copied().unwrap_or(0.0)
                    } else if state.hovered().or_else(|| state.selected()) == Some(idx) {
                        1.0
                    } else {
                        0.0
                    }
                };

                // 第 1 遍：在扇区底层绘制引导线（起点藏入扇区外缘内侧 1.5px，被抗锯齿弧边利落裁切，零缺口零毛刺）
                if label_alpha > 0.01 {
                    let line_stroke = Stroke::new(px_unit.max(1.2)).round();
                    for sec in &layout.sectors {
                        if !sec.show_label {
                            continue;
                        }
                        let (s_ang, e_ang) = if has_anim_arcs { st_anim.cur_arcs[sec.index] } else { (sec.start_angle, sec.end_angle) };
                        if e_ang <= s_ang + 0.01 || sweep_limit < sec.mid_angle - 0.08 {
                            continue;
                        }
                        let s = &slices[sec.index];
                        let base_col = s.color.unwrap_or_else(|| pal.color_at(sec.index));
                        let fw = focus_of(sec.index);
                        let shift = 5.5 * fw;
                        let r_outer = layout.outer_radius * scale_t + 2.0 * fw;
                        let live_mid = if has_anim_arcs { (s_ang + e_ang) * 0.5 } else { sec.mid_angle };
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

                // 第 2 遍：绘制所有平滑形变中的扇区（覆盖引导线根部，形成严丝合缝的径向出口）
                for (i, s) in slices.iter().enumerate() {
                    let (s_ang, e_ang) = if has_anim_arcs {
                        st_anim.cur_arcs[i]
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
                    let fw = focus_of(i);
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

                // 第 3 遍：绘制顶层清晰百分比标注文字
                if label_alpha > 0.01 {
                    for sec in &layout.sectors {
                        if !sec.show_label || sweep_limit < sec.mid_angle - 0.08 {
                            continue;
                        }
                        let s = &slices[sec.index];
                        let fw = focus_of(sec.index);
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

                drop(st_anim);
                *snap_write.borrow_mut() = Some(PieSnapshot { size, layout, slices, palette: pal });
            })
            .name("charts:pie-canvas")
            .position(px(0.0), px(0.0))
            .full_size(true)
        };

        // 环形图中心指标插槽
        let center_layer = if inner_ratio > 0.25 {
            let src = Rc::clone(&self.source);
            let center_label = self.center_label;
            let custom_center = self.center_view;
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

            Some(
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
                    }),
            )
        } else {
            None
        };

        // 悬停 Tooltip（实心饼图默认开启，环形图默认由中心指标直接展示以免遮挡圆心，可由 show_tooltip 显式覆盖）
        let enable_tooltip = self.show_tooltip.unwrap_or(inner_ratio <= 0.25);
        let snap_tip = Rc::clone(&snapshot);
        let tooltip_layer = build_tooltip_layer(
            move || {
                if !interactive || !enable_tooltip {
                    return None;
                }
                let idx = state.hovered()?;
                let guard = snap_tip.borrow();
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
                let p = pointer_pos.get();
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
            },
            move || {
                let r = stage_bounds.get();
                [r.width, r.height]
            },
            self.tooltip_style,
            self.tooltip_view,
            animated,
        );

        let has_data = {
            let src = Rc::clone(&self.source);
            memo(move || src().iter().any(|s| s.value > 0.0 && s.value.is_finite()))
        };
        let empty_text = self.empty_text;
        let empty_layer = rect()
            .position(px(0.0), px(0.0))
            .full_size(true)
            .stack_order(15)
            .child_when(move || !has_data.get(), move || {
                row().name("charts:pie-empty").style(&parts::EMPTY.style()).full_size(true).child(text(empty_text.clone()))
            });

        let snap_export = Rc::clone(&snapshot);
        state.set_exporter(Rc::new(move || {
            let guard = snap_export.borrow();
            match guard.as_ref() {
                Some(snap) => export_pie_svg(snap.size, &snap.layout, &snap.slices, &snap.palette),
                None => String::new(),
            }
        }));

        let snap_move = Rc::clone(&snapshot);
        let snap_click = Rc::clone(&snapshot);
        let snap_key = Rc::clone(&snapshot);
        let intro_mount = intro;

        let a11y_title = self.title.clone().unwrap_or_else(|| "分布图表".to_owned());
        let mut stage = rect()
            .name("charts:pie-stage")
            .grow(1)
            .min_width(120)
            .min_height(140)
            .report_bounds(stage_bounds)
            .on_mount(move || intro_mount.start())
            .focusable(interactive)
            .accessibility_role(Role::Region)
            .accessibility_name(a11y_title)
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
            .child(pie_canvas);

        if let Some(center) = center_layer {
            stage = stage.child(center);
        }
        stage = stage.child(tooltip_layer).child(empty_layer);

        let build_legend_el = || {
            let src = Rc::clone(&self.source);
            let pal_ov = palette_override.clone();
            let leg_style = self.legend_style.clone();
            let item_style = self.legend_item_style.clone();
            build_legend(
                move || {
                    let slices = src();
                    let mut pal = ChartPalette::from_theme();
                    if let Some(custom) = &pal_ov {
                        pal = pal.with_series(custom.clone());
                    }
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
                move |idx| state.set_hovered(idx),
            )
        };

        let mut root = column().name("charts:pie-root").style(&parts::ROOT.style()).style(&self.root_style);
        if self.title.is_some() || self.subtitle.is_some() || self.legend == LegendPosition::Top {
            let mut top_row = row().width(pct(100)).align(Align::End).justify(Justify::SpaceBetween).gap(12).wrap(true);
            if self.title.is_some() || self.subtitle.is_some() {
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
