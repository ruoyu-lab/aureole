//! 3D 立体饼图 / 环形图（[`Pie3DChart`] / [`pie_3d`] / [`donut_3d`]）：
//! 真实带顶部微倒角的三维拉伸扇环体（非 2D 压扁椭圆），支持实心饼图与中空环形图、
//! 阶梯高度模式（`.variable_height(true)`）、点击扇区平滑径向弹出（静止自动降回零重绘）、
//! 柔和棚拍接触阴影、图例交互显隐、清晰 2D 锚定百分比标签与精确 BVH 悬停浮卡。

use std::collections::HashMap;
use std::f32::consts::{FRAC_PI_2, TAU};
use std::rc::Rc;
use std::sync::{Arc, Mutex, PoisonError};

use aureole::gpu::GpuSurfaceHandle;
use aureole::prelude::*;
use aureole::theme::palette;
use aureole::Appearance;
use aureole_3d::prelude::*;

use crate::chart3d::core::{
    Anchor3D, BoxSize3D, Chart3DShellConfig, Chart3DState, ClickHitFn, FrameAnimFn, HoverHitFn, SceneSyncFn,
    apply_chart3d_studio_environment, build_chart3d_shell, build_sector_prism_mesh, satin_chart_mat3d,
};
use crate::legend::{LegendEntry, LegendPosition};
use crate::parts::ChartPalette;
use crate::scale::format_compact_number;
use crate::state::{ChartHover, ChartHoverItem};
use crate::tooltip::TooltipViewFn;

/// 3D 立体饼图 / 环形图中的单个扇区条目。
#[derive(Clone, Debug, PartialEq)]
pub struct Pie3DSlice {
    /// 扇区名称。
    pub name: String,
    /// 扇区正数值。
    pub value: f64,
    /// 可选自定义颜色（未设置时取主题图表色板）。
    pub color: Option<Color>,
    /// 可选独立高度倍率（`0.4..=2.2`，覆盖自动阶梯高度）。
    pub height_ratio: Option<f32>,
    /// 初始是否处于径向弹出突出状态。
    pub exploded: bool,
    /// 数值单位后缀（用于 Tooltip 读数）。
    pub unit: String,
}

impl Pie3DSlice {
    /// 按名称与数值构造 3D 饼图扇区。
    pub fn new(name: impl Into<String>, value: f64) -> Self {
        Self {
            name: name.into(),
            value: value.max(0.0),
            color: None,
            height_ratio: None,
            exploded: false,
            unit: String::new(),
        }
    }

    /// 设置自定义颜色。
    pub fn color(mut self, color: Color) -> Self {
        self.color = Some(color);
        self
    }

    /// 设置本扇区的相对厚度倍率（例如突出重点扇区）。
    pub fn height_ratio(mut self, ratio: f32) -> Self {
        self.height_ratio = Some(ratio.clamp(0.35, 2.4));
        self
    }

    /// 设定该扇区默认径向弹出突出显示。
    pub fn exploded(mut self, exploded: bool) -> Self {
        self.exploded = exploded;
        self
    }

    /// 设置数值单位（如 `" 万"`、`" 台"`）。
    pub fn unit(mut self, unit: impl Into<String>) -> Self {
        self.unit = unit.into();
        self
    }
}

/// 无头求解后的单个 3D 饼图扇区几何信息。
#[derive(Clone, Debug)]
pub struct SolvedPie3DSlice {
    /// 原始数据索引。
    pub index: usize,
    /// 扇区名称。
    pub name: String,
    /// 数值。
    pub value: f64,
    /// 占比（`0.0..=1.0`）。
    pub ratio: f64,
    /// 起始角（弧度，`-π/2` 对应 12 点方向，顺时针展开）。
    pub start_angle: f32,
    /// 结束角（弧度）。
    pub end_angle: f32,
    /// 扇区中心角（弧度）。
    pub mid_angle: f32,
    /// 径向单位方向向量（用于点击平滑弹出位移）。
    pub radial_dir: Vec3,
    /// 扇区拉伸高度（世界单位）。
    pub height: f32,
    /// 2D 标签默认世界锚点坐标（位于扇区顶面上方）。
    pub label_anchor: Vec3,
    /// 渲染颜色。
    pub color: Color,
    /// 初始是否弹出。
    pub exploded: bool,
    /// 数值单位。
    pub unit: String,
}

/// [`solve_pie3d`] 的完整无头求解结果。
#[derive(Clone, Debug)]
pub struct Pie3DLayout {
    /// 总和数值。
    pub total: f64,
    /// 外半径。
    pub outer_radius: f32,
    /// 内半径（`0.0` 为实心饼图）。
    pub inner_radius: f32,
    /// 全部有效扇区几何。
    pub slices: Vec<SolvedPie3DSlice>,
}

/// 无头求解 3D 饼图 / 环形图各扇区起止角度、阶梯厚度与锚点坐标。
pub fn solve_pie3d(
    slices: &[Pie3DSlice],
    inner_radius: f32,
    outer_radius: f32,
    base_thickness: f32,
    variable_height: bool,
    pad_angle: f32,
    palette_colors: &ChartPalette,
) -> Pie3DLayout {
    let r_out = outer_radius.max(0.6);
    let r_in = inner_radius.clamp(0.0, (r_out - 0.15).max(0.0));
    let thick = base_thickness.clamp(0.14, 1.4);

    let total: f64 = slices.iter().filter(|s| s.value.is_finite() && s.value > 0.0).map(|s| s.value).sum();
    let max_val: f64 = slices
        .iter()
        .filter(|s| s.value.is_finite() && s.value > 0.0)
        .map(|s| s.value)
        .fold(0.0, f64::max)
        .max(1e-9);

    if total <= 1e-12 {
        return Pie3DLayout { total: 0.0, outer_radius: r_out, inner_radius: r_in, slices: Vec::new() };
    }

    let valid_count = slices.iter().filter(|s| s.value.is_finite() && s.value > 0.0).count();
    let pad = if valid_count > 1 { pad_angle.clamp(0.0, 0.08) } else { 0.0 };

    let mut cur = -FRAC_PI_2;
    let mut solved = Vec::with_capacity(valid_count);
    let base_label_r = if r_in > 0.05 { (r_in + r_out) * 0.56 } else { r_out * 0.68 };

    for (i, s) in slices.iter().enumerate() {
        if !s.value.is_finite() || s.value <= 0.0 {
            continue;
        }
        let ratio = s.value / total;
        let raw_span = (ratio as f32) * TAU;
        let half_pad = (pad * 0.5).min(raw_span * 0.25);
        let start_angle = cur + half_pad;
        let end_angle = (cur + raw_span - half_pad).max(start_angle + 0.01);
        cur += raw_span;

        let mid_angle = (start_angle + end_angle) * 0.5;
        let (sm, cm) = mid_angle.sin_cos();
        let radial_dir = Vec3::new(cm, 0.0, sm);
        let h_ratio = s.height_ratio.unwrap_or_else(|| {
            if variable_height {
                0.56 + 0.88 * (s.value / max_val) as f32
            } else {
                1.0
            }
        });
        let height = thick * h_ratio;
        // 窄扇区自动略向外移并错落高度，避免相邻小扇区 2D 标签徽标碰撞重叠
        let is_small = raw_span < 0.85;
        let label_r = if is_small { r_out * (0.98 + ((i % 2) as f32) * 0.16) } else { base_label_r };
        let label_y = height + 0.18 + if is_small && i % 2 == 1 { 0.24 } else { 0.0 };
        let label_anchor = Vec3::new(cm * label_r, label_y, sm * label_r);
        let color = s.color.unwrap_or_else(|| palette_colors.color_at(i));

        solved.push(SolvedPie3DSlice {
            index: i,
            name: s.name.clone(),
            value: s.value,
            ratio,
            start_angle,
            end_angle,
            mid_angle,
            radial_dir,
            height,
            label_anchor,
            color,
            exploded: s.exploded,
            unit: s.unit.clone(),
        });
    }

    Pie3DLayout { total, outer_radius: r_out, inner_radius: r_in, slices: solved }
}

type Pie3DSelectFn = Rc<dyn Fn(usize, &Pie3DSlice)>;

/// 3D 立体饼图 / 环形图构建器，实现 [`View`] 与 [`ElementMethods`]。
pub struct Pie3DChart {
    slices: Vec<Pie3DSlice>,
    title: Option<String>,
    subtitle: Option<String>,
    inner_radius: f32,
    outer_radius: f32,
    thickness: f32,
    variable_height: bool,
    pad_angle: f32,
    explode_distance: f32,
    show_labels: bool,
    legend_position: LegendPosition,
    show_toolbar: bool,
    height: f32,
    state: Option<Chart3DState>,
    tooltip_view: Option<TooltipViewFn>,
    tooltip_style: Style,
    root_style: Option<Style>,
    on_select: Option<Pie3DSelectFn>,
    after: Vec<Box<dyn FnOnce(Element) -> Element>>,
}

/// 构造实心 3D 立体饼图。
pub fn pie_3d(slices: impl Into<Vec<Pie3DSlice>>) -> Pie3DChart {
    Pie3DChart::new(slices)
}

/// 构造中空 3D 立体环形图（默认开启精致微倒角与合适内径比例）。
pub fn donut_3d(slices: impl Into<Vec<Pie3DSlice>>) -> Pie3DChart {
    Pie3DChart::new(slices).inner_radius(0.95)
}

impl Pie3DChart {
    /// 创建 3D 立体饼图构建器。
    pub fn new(slices: impl Into<Vec<Pie3DSlice>>) -> Self {
        Self {
            slices: slices.into(),
            title: None,
            subtitle: None,
            inner_radius: 0.0,
            outer_radius: 2.05,
            thickness: 0.56,
            variable_height: false,
            pad_angle: 0.028,
            explode_distance: 0.28,
            show_labels: true,
            legend_position: LegendPosition::Top,
            show_toolbar: true,
            height: 420.0,
            state: None,
            tooltip_view: None,
            tooltip_style: Style::new(),
            root_style: None,
            on_select: None,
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

    /// 设置内半径（`0.0` 为实心饼图，`> 0` 为中空立体环形图）。
    pub fn inner_radius(mut self, radius: f32) -> Self {
        self.inner_radius = radius.max(0.0);
        self
    }

    /// 设置外半径（默认 `2.05`）。
    pub fn outer_radius(mut self, radius: f32) -> Self {
        self.outer_radius = radius.clamp(0.8, 3.2);
        self
    }

    /// 设置基础立体厚度（世界单位，默认 `0.56`）。
    pub fn thickness(mut self, thickness: f32) -> Self {
        self.thickness = thickness.clamp(0.14, 1.4);
        self
    }

    /// 开关阶梯立体高度模式（开启后数值越大的扇区越高耸立体，默认 `false`）。
    pub fn variable_height(mut self, enabled: bool) -> Self {
        self.variable_height = enabled;
        self
    }

    /// 设置扇区之间的微小分离缝隙角（弧度，默认 `0.028`）。
    pub fn pad_angle(mut self, radians: f32) -> Self {
        self.pad_angle = radians.clamp(0.0, 0.08);
        self
    }

    /// 设置点击扇区后的径向弹出偏移距离（默认 `0.28`）。
    pub fn explode_distance(mut self, dist: f32) -> Self {
        self.explode_distance = dist.clamp(0.0, 0.7);
        self
    }

    /// 控制是否显示扇区上方的 2D 锚定百分比徽标（默认 `true`）。
    pub fn show_labels(mut self, show: bool) -> Self {
        self.show_labels = show;
        self
    }

    /// 设置图例位置（默认置顶）。
    pub fn legend(mut self, pos: LegendPosition) -> Self {
        self.legend_position = pos;
        self
    }

    /// 控制是否显示右上角视角预设工具条。
    pub fn show_toolbar(mut self, show: bool) -> Self {
        self.show_toolbar = show;
        self
    }

    /// 设置 3D 视口逻辑高度（默认 `420.0`）。
    pub fn height(mut self, height: f32) -> Self {
        self.height = height.max(200.0);
        self
    }

    /// 绑定外部无头 [`Chart3DState`] 状态句柄。
    pub fn state(mut self, state: Chart3DState) -> Self {
        self.state = Some(state);
        self
    }

    /// 自定义悬停提示浮卡内容插槽。
    pub fn tooltip_view(mut self, f: impl Fn(&ChartHover) -> Element + 'static) -> Self {
        self.tooltip_view = Some(Rc::new(f));
        self
    }

    /// 局部覆盖提示浮卡容器样式。
    pub fn tooltip_style(mut self, style: &Style) -> Self {
        self.tooltip_style = style.clone();
        self
    }

    /// 局部覆盖外层根容器样式。
    pub fn style(mut self, style: &Style) -> Self {
        self.root_style = Some(style.clone());
        self
    }

    /// 注册单击选中扇区回调。
    pub fn on_select(mut self, f: impl Fn(usize, &Pie3DSlice) + 'static) -> Self {
        self.on_select = Some(Rc::new(f));
        self
    }

    /// 构建 3D 立体饼图 / 环形图元素。
    pub fn build(self) -> Element {
        let dark = palette().background.is_dark() || aureole::appearance() == Appearance::Dark;
        let chart_pal = ChartPalette::from_theme();
        let layout = solve_pie3d(
            &self.slices,
            self.inner_radius,
            self.outer_radius,
            self.thickness,
            self.variable_height,
            self.pad_angle,
            &chart_pal,
        );

        let target = Vec3::new(0.0, self.thickness * 0.36, 0.0);
        let dist = (self.outer_radius * 3.55).max(6.8);
        let state = self.state.unwrap_or_else(|| Chart3DState::with_orbit(target, 0.36, 0.68, dist));
        state.set_default_orbit(target, 0.36, 0.68, dist);
        let scene = state.scene();
        apply_chart3d_studio_environment(&scene, dark);

        struct PieAnimState {
            target_exploded: Vec<bool>,
            hovered_slice: Option<usize>,
            cur_offsets: Vec<f32>,
            cur_lifts: Vec<f32>,
        }

        let handle = GpuSurfaceHandle::default();
        let explode_dist = self.explode_distance;
        let initial_exploded: Vec<bool> = layout.slices.iter().map(|s| s.exploded).collect();
        let initial_offsets: Vec<f32> = initial_exploded.iter().map(|&e| if e { explode_dist } else { 0.0 }).collect();
        let slice_count = layout.slices.len();

        let anim_state = Arc::new(Mutex::new(PieAnimState {
            target_exploded: initial_exploded,
            hovered_slice: None,
            cur_offsets: initial_offsets,
            cur_lifts: vec![0.0; slice_count],
        }));

        let mut slice_nodes: Vec<NodeId> = Vec::with_capacity(slice_count);
        let mut slice_dirs: Vec<Vec3> = Vec::with_capacity(slice_count);
        let mut node_to_slice: HashMap<NodeId, usize> = HashMap::new();
        let mut legend_entries: Vec<LegendEntry> = Vec::with_capacity(slice_count);
        let mut extra_anchors: Vec<Anchor3D> = Vec::new();

        for (i, sl) in layout.slices.iter().enumerate() {
            legend_entries.push(LegendEntry { index: i, name: sl.name.clone(), color: sl.color, visible: true });

            let segs = (((sl.end_angle - sl.start_angle) / TAU) * 56.0).ceil() as usize;
            let mesh = build_sector_prism_mesh(
                sl.start_angle,
                sl.end_angle,
                layout.inner_radius,
                layout.outer_radius,
                sl.height,
                0.055,
                segs.max(8),
            );
            let mesh_id = scene.add_mesh(mesh);
            let mat_id = scene.add_material3d(satin_chart_mat3d(sl.color, false));
            let init_off = if sl.exploded { explode_dist } else { 0.0 };
            let node = scene.add_mesh_node(
                format!("charts3d:pie-slice-{i}"),
                mesh_id,
                mat_id,
                Transform3D::from_translation(sl.radial_dir * init_off),
            );
            slice_nodes.push(node);
            slice_dirs.push(sl.radial_dir);
            node_to_slice.insert(node, i);

            if self.show_labels && sl.ratio >= 0.055 {
                let anim_ref = Arc::clone(&anim_state);
                let base_anchor = sl.label_anchor;
                let r_dir = sl.radial_dir;
                let pct_txt = format!("{} {:.0}%", sl.name, sl.ratio * 100.0);
                let dot_c = sl.color;
                extra_anchors.push(Anchor3D {
                    world_pos: Box::new(move || {
                        if state.is_series_hidden(i) {
                            return None;
                        }
                        let st = anim_ref.lock().unwrap_or_else(PoisonError::into_inner);
                        let off = st.cur_offsets.get(i).copied().unwrap_or(0.0);
                        let lift = st.cur_lifts.get(i).copied().unwrap_or(0.0);
                        Some(base_anchor + r_dir * off + Vec3::new(0.0, lift, 0.0))
                    }),
                    content: row()
                        .align(Align::Center)
                        .gap(4)
                        .padding_x(6)
                        .padding_y(2)
                        .radius(if aureole::theme::is_unstyled() { 0 } else { 5 })
                        .background(move || {
                            if aureole::theme::is_unstyled() {
                                palette().surface
                            } else if palette().background.is_dark() || aureole::appearance() == Appearance::Dark {
                                Color::rgba(24, 24, 28, 0.78)
                            } else {
                                Color::rgba(255, 255, 255, 0.86)
                            }
                        })
                        .translation(-28.0, -10.0)
                        .hit_test(HitTest::None)
                        .child(rect().size(6, 6).radius(3).background(dot_c))
                        .child(
                            text(pct_txt)
                                .font_size(10.0)
                                .font_weight(500.0)
                                .tabular_numbers(true)
                                .max_lines(1)
                                .color(|| ChartPalette::from_theme().text),
                        )
                        .into_element(),
                });
            }
        }

        let slices_rc = Rc::new(layout.slices);
        let raw_slices_rc = Rc::new(self.slices);
        let node_map_rc = Rc::new(node_to_slice);

        let hover_slices = Rc::clone(&slices_rc);
        let hover_map = Rc::clone(&node_map_rc);
        let hover_anim = Arc::clone(&anim_state);
        let handle_hover = handle.clone();
        let on_hover_hit: HoverHitFn = Rc::new(move |hit, anchor| {
            let next_hovered = hit.and_then(|h| hover_map.get(&h.node).copied());
            {
                let mut st = hover_anim.lock().unwrap_or_else(PoisonError::into_inner);
                if st.hovered_slice != next_hovered {
                    st.hovered_slice = next_hovered;
                    drop(st);
                    handle_hover.set_continuous(true);
                    handle_hover.request_redraw();
                }
            }
            let si = next_hovered?;
            let sl = hover_slices.get(si)?;
            let formatted = format!("{}{} ({:.1}%)", format_compact_number(sl.value), sl.unit, sl.ratio * 100.0);
            Some(ChartHover {
                title: sl.name.clone(),
                x_value: sl.value,
                anchor,
                items: vec![ChartHoverItem {
                    series_index: si,
                    name: "占比".to_owned(),
                    color: sl.color,
                    value: sl.value,
                    formatted_value: formatted,
                    point: anchor,
                    point_label: None,
                }],
            })
        });

        let click_slices = Rc::clone(&slices_rc);
        let click_map = Rc::clone(&node_map_rc);
        let click_anim = Arc::clone(&anim_state);
        let on_select = self.on_select;
        let handle_click = handle.clone();
        let on_click_hit: Option<ClickHitFn> = Some(Rc::new(move |hit: Option<PickHit>| {
            if let Some(h) = hit
                && let Some(&si) = click_map.get(&h.node)
                && let Some(sl) = click_slices.get(si)
            {
                state.selected.set(Some(sl.index));
                {
                    let mut st = click_anim.lock().unwrap_or_else(PoisonError::into_inner);
                    if let Some(slot) = st.target_exploded.get_mut(si) {
                        *slot = !*slot;
                    }
                }
                handle_click.set_continuous(true);
                handle_click.request_redraw();
                if let Some(ref cb) = on_select
                    && let Some(raw) = raw_slices_rc.get(sl.index)
                {
                    cb(sl.index, raw);
                }
            } else {
                state.selected.set(None);
            }
        }));

        // 120Hz 渲染线程离手驱动：点击平滑径向弹出 + 悬停柔和浮升，全部停稳后返回 false 自动回到 0% 静默功耗
        let frame_anim = Arc::clone(&anim_state);
        let frame_nodes = slice_nodes.clone();
        let on_frame: Option<FrameAnimFn> = Some(Box::new(move |sc, _cam, dt, _elapsed| {
            let alpha = 1.0 - (-dt.clamp(0.001, 0.05) * 14.0).exp();
            let mut st = frame_anim.lock().unwrap_or_else(PoisonError::into_inner);
            let mut any_moving = false;
            let hovered = st.hovered_slice;
            for (i, &node) in frame_nodes.iter().enumerate() {
                let target_off = if st.target_exploded.get(i).copied().unwrap_or(false) { explode_dist } else { 0.0 };
                let cur_off = st.cur_offsets.get(i).copied().unwrap_or(0.0);
                let diff_off = target_off - cur_off;
                let next_off = if diff_off.abs() < 0.0012 {
                    target_off
                } else {
                    any_moving = true;
                    cur_off + diff_off * alpha
                };
                if let Some(slot) = st.cur_offsets.get_mut(i) {
                    *slot = next_off;
                }

                let target_lift = if hovered == Some(i) { 0.075_f32 } else { 0.0_f32 };
                let cur_lift = st.cur_lifts.get(i).copied().unwrap_or(0.0);
                let diff_lift = target_lift - cur_lift;
                let next_lift = if diff_lift.abs() < 0.001 {
                    target_lift
                } else {
                    any_moving = true;
                    cur_lift + diff_lift * alpha
                };
                if let Some(slot) = st.cur_lifts.get_mut(i) {
                    *slot = next_lift;
                }

                let dir = slice_dirs[i];
                sc.set_transform(node, Transform3D::from_translation(dir * next_off + Vec3::new(0.0, next_lift, 0.0)));
            }
            any_moving
        }));

        // 主线程仅响应图例显隐变更
        let extra_sync: Option<SceneSyncFn> = Some(Rc::new(move |sc, _dark| {
            let hidden = state.hidden_series.get();
            for (i, &node) in slice_nodes.iter().enumerate() {
                let vis = !hidden.get(i).copied().unwrap_or(false);
                sc.set_visible(node, vis);
            }
        }));

        let mut el = build_chart3d_shell(Chart3DShellConfig {
            state,
            box_size: BoxSize3D::default(),
            walls: None,
            labels: None,
            extra_anchors,
            title: self.title,
            subtitle: self.subtitle,
            legend_entries,
            legend_position: self.legend_position,
            colorbar: None,
            show_toolbar: self.show_toolbar,
            continuous: false,
            surface_handle: Some(handle),
            auto_studio_env: true,
            stage_bg: None,
            tooltip_view: self.tooltip_view,
            tooltip_style: self.tooltip_style,
            root_style: self.root_style,
            height: self.height,
            on_hover_hit,
            on_click_hit,
            on_drag_state: None,
            on_frame,
            extra_sync,
        });
        for f in self.after {
            el = f(el);
        }
        el
    }
}

impl View for Pie3DChart {
    fn into_element(self) -> Element {
        self.build()
    }
}

impl ElementMethods for Pie3DChart {
    fn element(mut self, f: impl FnOnce(Element) -> Element + 'static) -> Self {
        self.after.push(Box::new(f));
        self
    }
}
