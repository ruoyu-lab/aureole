//! 3D 散点 / 气泡图（[`Scatter3DChart`] / [`scatter_3d`]）：
//! 支持多系列 5 维数据编码（`X / Y / Z` 空间坐标 + 气泡半径 + 色阶/系列色）、
//! 单系列单次 GPU 实例化高精度球体、可选底面投影垂线与落点圆盘、图例一键显隐与逐球 BVH 精确悬停提示。

use std::collections::HashMap;
use std::rc::Rc;

use aureole::prelude::*;
use aureole::theme::palette;
use aureole_3d::prelude::*;

use crate::chart3d::core::{
    AxesLabels3D, AxesWalls3D, Axis3DOptions, BoxSize3D, Chart3DShellConfig, Chart3DState, ColorBarSpec, HoverHitFn,
    SceneSyncFn, Tick3D, apply_chart3d_studio_environment, build_chart3d_shell, build_line_beams_mesh,
    resolve_numeric_axis, satin_chart_mat3d,
};
use crate::color_scale::ColorScale;
use crate::legend::{LegendEntry, LegendPosition};
use crate::parts::ChartPalette;
use crate::scale::LinearScale;
use crate::state::{ChartHover, ChartHoverItem};
use crate::tooltip::TooltipViewFn;

/// 3D 散点 / 气泡图中的单个三维数据点。
#[derive(Clone, Debug, PartialEq)]
pub struct Scatter3DPoint {
    /// X 轴数值。
    pub x: f64,
    /// Y 轴高度数值。
    pub y: f64,
    /// Z 轴深度数值。
    pub z: f64,
    /// 可选气泡大小映射数值（用于控制球体半径）。
    pub size: Option<f64>,
    /// 可选颜色映射数值（配置 `.color_scale(..)` 后按 Oklab 色阶映射颜色）。
    pub value: Option<f64>,
    /// 可选点位名称标签。
    pub label: Option<String>,
    /// 可选单点覆写颜色。
    pub color: Option<Color>,
}

impl Scatter3DPoint {
    /// 构造标准三维坐标散点 `(x, y, z)`。
    pub fn new(x: f64, y: f64, z: f64) -> Self {
        Self { x, y, z, size: None, value: None, label: None, color: None }
    }

    /// 附加气泡半径映射数值。
    pub const fn size(mut self, size: f64) -> Self {
        self.size = Some(size);
        self
    }

    /// 附加连续色阶映射数值。
    pub const fn value(mut self, value: f64) -> Self {
        self.value = Some(value);
        self
    }

    /// 附加点位文字标签。
    pub fn label(mut self, label: impl Into<String>) -> Self {
        self.label = Some(label.into());
        self
    }

    /// 覆盖单点颜色。
    pub const fn color(mut self, color: Color) -> Self {
        self.color = Some(color);
        self
    }
}

/// 一组 3D 散点 / 气泡数据系列。
#[derive(Clone, Debug, PartialEq)]
pub struct Scatter3DSeries {
    /// 系列名称（展示在图例与悬停浮卡中）。
    pub name: String,
    /// 系列全部三维数据点。
    pub points: Vec<Scatter3DPoint>,
    /// 可选系列专属颜色（默认按主题和谐色板自动分配）。
    pub color: Option<Color>,
}

impl Scatter3DSeries {
    /// 创建一组命名 3D 散点系列。
    pub fn new(name: impl Into<String>, points: impl Into<Vec<Scatter3DPoint>>) -> Self {
        Self { name: name.into(), points: points.into(), color: None }
    }

    /// 指定系列颜色。
    pub const fn color(mut self, color: Color) -> Self {
        self.color = Some(color);
        self
    }
}

/// 求解后的单个 3D 散点几何信息（第 3 层无头输出）。
#[derive(Clone, Debug)]
pub struct SolvedScatter3DPoint {
    /// 所属系列下标。
    pub series_index: usize,
    /// 在系列内的原始数据下标。
    pub point_index: usize,
    /// 原始三维坐标 `(x, y, z)`。
    pub coords: (f64, f64, f64),
    /// 可选原始尺寸编码值。
    pub size_value: Option<f64>,
    /// 可选原始色阶编码值。
    pub color_value: Option<f64>,
    /// 世界空间球心坐标。
    pub world_pos: Vec3,
    /// 世界空间球体半径。
    pub radius: f32,
    /// 解析后的显示颜色。
    pub color: Color,
    /// 可选点位标签。
    pub label: Option<String>,
}

/// 3D 散点 / 气泡图无头几何求解结果。
#[derive(Clone, Debug)]
pub struct Scatter3DLayout {
    /// 按系列分组的求解点列表。
    pub series_points: Vec<Vec<SolvedScatter3DPoint>>,
    /// X / Y / Z 三轴数值比例尺。
    pub x_scale: LinearScale,
    /// Y 轴数值比例尺。
    pub y_scale: LinearScale,
    /// Z 轴数值比例尺。
    pub z_scale: LinearScale,
    /// X 轴刻度。
    pub x_ticks: Vec<Tick3D>,
    /// Y 轴刻度。
    pub y_ticks: Vec<Tick3D>,
    /// Z 轴刻度。
    pub z_ticks: Vec<Tick3D>,
    /// 若启用色阶映射，返回 `(min_value, max_value)`。
    pub value_range: Option<(f64, f64)>,
}

/// 无头求解 3D 散点 / 气泡图空间坐标、半径与配色（可独立测试或驱动自定义 3D 场景）。
pub fn solve_scatter3d(
    series: &[Scatter3DSeries],
    x_axis: &Axis3DOptions,
    y_axis: &Axis3DOptions,
    z_axis: &Axis3DOptions,
    box_size: BoxSize3D,
    radius_range: (f32, f32),
    palette_colors: &ChartPalette,
    color_scale: Option<&ColorScale>,
) -> Scatter3DLayout {
    let (mut x_min, mut x_max) = (f64::INFINITY, f64::NEG_INFINITY);
    let (mut y_min, mut y_max) = (f64::INFINITY, f64::NEG_INFINITY);
    let (mut z_min, mut z_max) = (f64::INFINITY, f64::NEG_INFINITY);
    let (mut s_min, mut s_max) = (f64::INFINITY, f64::NEG_INFINITY);
    let (mut v_min, mut v_max) = (f64::INFINITY, f64::NEG_INFINITY);

    for ser in series {
        for p in &ser.points {
            if p.x.is_finite() && p.y.is_finite() && p.z.is_finite() {
                x_min = x_min.min(p.x);
                x_max = x_max.max(p.x);
                y_min = y_min.min(p.y);
                y_max = y_max.max(p.y);
                z_min = z_min.min(p.z);
                z_max = z_max.max(p.z);
                if let Some(sz) = p.size
                    && sz.is_finite()
                {
                    s_min = s_min.min(sz);
                    s_max = s_max.max(sz);
                }
                if let Some(val) = p.value
                    && val.is_finite()
                {
                    v_min = v_min.min(val);
                    v_max = v_max.max(val);
                }
            }
        }
    }

    let pad_bounds = |lo: f64, hi: f64| -> (f64, f64) {
        if !lo.is_finite() || !hi.is_finite() {
            return (0.0, 1.0);
        }
        let span = (hi - lo).abs();
        let pad = if span > 1e-9 { span * 0.06 } else { 1.0 };
        (lo - pad, hi + pad)
    };
    let (xp0, xp1) = pad_bounds(x_min, x_max);
    let (yp0, yp1) = pad_bounds(y_min, y_max);
    let (zp0, zp1) = pad_bounds(z_min, z_max);

    let (x_scale, x_ticks) = resolve_numeric_axis(xp0, xp1, x_axis, false);
    let (y_scale, y_ticks) = resolve_numeric_axis(yp0, yp1, y_axis, false);
    let (z_scale, z_ticks) = resolve_numeric_axis(zp0, zp1, z_axis, false);

    let has_size = s_min.is_finite() && s_max.is_finite();
    let s_span = (s_max - s_min).max(1e-9);
    let has_val = v_min.is_finite() && v_max.is_finite();
    let v_span = (v_max - v_min).max(1e-9);

    let r_lo = radius_range.0.clamp(0.025, 0.35);
    let r_hi = radius_range.1.clamp(r_lo, 0.45);
    let default_r = (r_lo + r_hi) * 0.42;

    let mut series_points = Vec::with_capacity(series.len());
    for (si, ser) in series.iter().enumerate() {
        let ser_color = ser.color.unwrap_or_else(|| palette_colors.color_at(si));
        let mut pts = Vec::with_capacity(ser.points.len());
        for (pi, p) in ser.points.iter().enumerate() {
            if !p.x.is_finite() || !p.y.is_finite() || !p.z.is_finite() {
                continue;
            }
            let nx = x_scale.map(p.x).clamp(0.0, 1.0);
            let ny = y_scale.map(p.y).clamp(0.0, 1.0);
            let nz = z_scale.map(p.z).clamp(0.0, 1.0);
            let radius = match p.size {
                Some(sz) if has_size && sz.is_finite() => {
                    let t = ((sz - s_min) / s_span).clamp(0.0, 1.0) as f32;
                    r_lo + (r_hi - r_lo) * t.sqrt()
                }
                _ => default_r,
            };
            let color = if let Some(c) = p.color {
                c
            } else if let (Some(cs), Some(val)) = (color_scale, p.value)
                && has_val
                && val.is_finite()
            {
                let t = ((val - v_min) / v_span).clamp(0.0, 1.0) as f32;
                cs.sample(t)
            } else {
                ser_color
            };

            pts.push(SolvedScatter3DPoint {
                series_index: si,
                point_index: pi,
                coords: (p.x, p.y, p.z),
                size_value: p.size,
                color_value: p.value,
                world_pos: box_size.to_world(nx, ny, nz),
                radius,
                color,
                label: p.label.clone(),
            });
        }
        series_points.push(pts);
    }

    Scatter3DLayout {
        series_points,
        x_scale,
        y_scale,
        z_scale,
        x_ticks,
        y_ticks,
        z_ticks,
        value_range: (color_scale.is_some() && has_val).then_some((v_min, v_max)),
    }
}

/// 3D 散点 / 气泡图视图构建器，实现 [`View`] 与 [`ElementMethods`]。
pub struct Scatter3DChart {
    series: Vec<Scatter3DSeries>,
    x_axis: Axis3DOptions,
    y_axis: Axis3DOptions,
    z_axis: Axis3DOptions,
    title: Option<String>,
    subtitle: Option<String>,
    color_scale: Option<ColorScale>,
    box_size: BoxSize3D,
    radius_range: (f32, f32),
    show_drop_lines: bool,
    legend_position: LegendPosition,
    show_toolbar: bool,
    height: f32,
    state: Option<Chart3DState>,
    tooltip_view: Option<TooltipViewFn>,
    tooltip_style: Style,
    root_style: Option<Style>,
    on_select: Option<Rc<dyn Fn(usize, usize)>>,
    after: Vec<Box<dyn FnOnce(Element) -> Element>>,
}

/// 由一组或多组 [`Scatter3DSeries`] 构造 3D 散点 / 气泡图。
pub fn scatter_3d(series: impl Into<Vec<Scatter3DSeries>>) -> Scatter3DChart {
    Scatter3DChart::new(series)
}

impl Scatter3DChart {
    /// 创建 3D 散点 / 气泡图构建器。
    pub fn new(series: impl Into<Vec<Scatter3DSeries>>) -> Self {
        Self {
            series: series.into(),
            x_axis: Axis3DOptions::new(),
            y_axis: Axis3DOptions::new(),
            z_axis: Axis3DOptions::new(),
            title: None,
            subtitle: None,
            color_scale: None,
            box_size: BoxSize3D::default(),
            radius_range: (0.065, 0.175),
            show_drop_lines: true,
            legend_position: LegendPosition::Top,
            show_toolbar: true,
            height: 400.0,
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

    /// 配置 X 轴。
    pub fn x_axis(mut self, axis: Axis3DOptions) -> Self {
        self.x_axis = axis;
        self
    }

    /// 配置 Y 轴。
    pub fn y_axis(mut self, axis: Axis3DOptions) -> Self {
        self.y_axis = axis;
        self
    }

    /// 配置 Z 轴。
    pub fn z_axis(mut self, axis: Axis3DOptions) -> Self {
        self.z_axis = axis;
        self
    }

    /// 启用按 `Scatter3DPoint::value` 映射颜色的连续 Oklab 色阶。
    pub fn color_scale(mut self, scale: ColorScale) -> Self {
        self.color_scale = Some(scale);
        self
    }

    /// 设置三维数据盒体尺寸。
    pub fn box_size(mut self, width: f32, height: f32, depth: f32) -> Self {
        self.box_size = BoxSize3D::new(width, height, depth);
        self
    }

    /// 设置气泡球体半径范围（世界单位，默认 `(0.065, 0.175)`）。
    pub fn radius_range(mut self, min_r: f32, max_r: f32) -> Self {
        self.radius_range = (min_r, max_r);
        self
    }

    /// 开关底面投影垂线与落点锚盘（默认 `true`，大幅提升 3D 空间位置可读性）。
    pub fn show_drop_lines(mut self, show: bool) -> Self {
        self.show_drop_lines = show;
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

    /// 设置 3D 视口逻辑高度（默认 `400.0`）。
    pub fn height(mut self, height: f32) -> Self {
        self.height = height.max(160.0);
        self
    }

    /// 绑定外部无头 [`Chart3DState`]。
    pub fn state(mut self, state: Chart3DState) -> Self {
        self.state = Some(state);
        self
    }

    /// 第 2 层内容插槽：自定义悬停 Tooltip 卡片。
    pub fn tooltip_view(mut self, render: impl Fn(&ChartHover) -> Element + 'static) -> Self {
        self.tooltip_view = Some(Rc::new(render));
        self
    }

    /// 第 2 层样式：覆写 Tooltip 样式。
    pub fn tooltip_style(mut self, style: &Style) -> Self {
        self.tooltip_style = style.clone();
        self
    }

    /// 第 2 层样式：覆写根容器样式。
    pub fn style(mut self, style: &Style) -> Self {
        self.root_style = Some(style.clone());
        self
    }

    /// 注册单击散点选中回调 `(series_index, point_index)`。
    pub fn on_select(mut self, handler: impl Fn(usize, usize) + 'static) -> Self {
        self.on_select = Some(Rc::new(handler));
        self
    }

    fn build(self) -> Element {
        let dark = palette().background.is_dark();
        let chart_pal = ChartPalette::from_theme();
        let layout = solve_scatter3d(
            &self.series,
            &self.x_axis,
            &self.y_axis,
            &self.z_axis,
            self.box_size,
            self.radius_range,
            &chart_pal,
            self.color_scale.as_ref(),
        );

        let state = self.state.unwrap_or_else(|| Chart3DState::with_box(self.box_size));
        state.set_default_orbit(self.box_size.center(), 0.72, 0.44, self.box_size.default_distance());
        let scene = state.scene();
        apply_chart3d_studio_environment(&scene, dark);

        let x_norms: Vec<f32> = layout.x_ticks.iter().map(|t| t.norm).collect();
        let y_norms: Vec<f32> = layout.y_ticks.iter().map(|t| t.norm).collect();
        let z_norms: Vec<f32> = layout.z_ticks.iter().map(|t| t.norm).collect();
        let walls = AxesWalls3D::build(
            &scene,
            self.box_size,
            &x_norms,
            &y_norms,
            &z_norms,
            self.x_axis.show_grid,
            self.y_axis.show_grid,
            self.z_axis.show_grid,
            dark,
        );

        let sphere_mesh = scene.add_mesh(MeshData::sphere(1.0, 20, 14));
        let sphere_mat = scene.add_material3d(satin_chart_mat3d(Color::WHITE, false));
        let disc_mesh = scene.add_mesh(MeshData::cylinder(1.0, 0.008, 12));
        let mut disc_mat_def = Material3D::standard(Color::WHITE);
        disc_mat_def.unlit = true;
        let disc_mat = scene.add_material3d(disc_mat_def);
        let mut drop_mat_def = Material3D::standard(if dark { Color::hex(0x4a4d55) } else { Color::hex(0xc4ccd8) });
        drop_mat_def.unlit = true;
        let drop_mat = scene.add_material3d(drop_mat_def);

        let total_pts: usize = layout.series_points.iter().map(Vec::len).sum();
        let draw_drops = self.show_drop_lines && total_pts <= 600;

        let mut node_to_series: HashMap<NodeId, usize> = HashMap::new();
        let mut series_nodes: Vec<(NodeId, Option<NodeId>, Option<NodeId>)> = Vec::with_capacity(self.series.len());

        for (si, pts) in layout.series_points.iter().enumerate() {
            let s_node = scene.add_mesh_node(
                format!("charts3d:scatter-series-{si}"),
                sphere_mesh,
                sphere_mat,
                Transform3D::IDENTITY,
            );
            let instances: Vec<InstanceData> = pts
                .iter()
                .map(|p| {
                    InstanceData::new(Transform3D {
                        translation: p.world_pos,
                        rotation: Quat::IDENTITY,
                        scale: Vec3::splat(p.radius),
                    })
                    .with_color(p.color.to_linear())
                })
                .collect();
            scene.set_node_instances(s_node, instances);
            node_to_series.insert(s_node, si);

            let (drop_node, disc_node) = if draw_drops && !pts.is_empty() {
                let mut segs = Vec::with_capacity(pts.len());
                let mut discs = Vec::with_capacity(pts.len());
                for p in pts {
                    let foot = Vec3::new(p.world_pos.x, 0.003, p.world_pos.z);
                    if p.world_pos.y > p.radius + 0.02 {
                        segs.push((foot, Vec3::new(p.world_pos.x, p.world_pos.y - p.radius, p.world_pos.z), 0.0042, [1.0; 4]));
                    }
                    let mut c_lin = p.color.to_linear();
                    c_lin[0] *= 0.72;
                    c_lin[1] *= 0.72;
                    c_lin[2] *= 0.72;
                    discs.push(
                        InstanceData::new(Transform3D {
                            translation: foot,
                            rotation: Quat::IDENTITY,
                            scale: Vec3::new(p.radius * 0.45, 1.0, p.radius * 0.45),
                        })
                        .with_color(c_lin),
                    );
                }
                let dn = if !segs.is_empty() {
                    let m = scene.add_mesh(build_line_beams_mesh(&segs));
                    let n = scene.add_mesh_node(format!("charts3d:scatter-drops-{si}"), m, drop_mat, Transform3D::IDENTITY);
                    scene.set_cast_shadows(n, false);
                    Some(n)
                } else {
                    None
                };
                let fn_node = scene.add_mesh_node(format!("charts3d:scatter-discs-{si}"), disc_mesh, disc_mat, Transform3D::IDENTITY);
                scene.set_cast_shadows(fn_node, false);
                scene.set_node_instances(fn_node, discs);
                (dn, Some(fn_node))
            } else {
                (None, None)
            };

            series_nodes.push((s_node, drop_node, disc_node));
        }

        let legend_entries: Vec<LegendEntry> = self
            .series
            .iter()
            .enumerate()
            .map(|(i, s)| LegendEntry {
                index: i,
                name: s.name.clone(),
                color: s.color.unwrap_or_else(|| chart_pal.color_at(i)),
                visible: true,
            })
            .collect();

        let series_names: Rc<Vec<String>> = Rc::new(self.series.iter().map(|s| s.name.clone()).collect());
        let series_pts_rc = Rc::new(layout.series_points);
        let node_map_rc = Rc::new(node_to_series);
        let x_fmt = self.x_axis.clone();
        let y_fmt = self.y_axis.clone();
        let z_fmt = self.z_axis.clone();

        let hover_pts = Rc::clone(&series_pts_rc);
        let hover_map = Rc::clone(&node_map_rc);
        let hover_names = Rc::clone(&series_names);
        let on_hover_hit: HoverHitFn =
            Rc::new(move |hit, anchor| {
                let h = hit?;
                let &si = hover_map.get(&h.node)?;
                let pi = h.instance?;
                let pt = hover_pts.get(si)?.get(pi)?;
                let title = pt
                    .label
                    .clone()
                    .unwrap_or_else(|| format!("{} #{}", hover_names[si], pt.point_index + 1));
                let mut items = vec![
                    ChartHoverItem {
                        series_index: si,
                        name: x_fmt.title.clone().unwrap_or_else(|| "X".to_owned()),
                        color: pt.color,
                        value: pt.coords.0,
                        formatted_value: x_fmt.format_value(pt.coords.0),
                        point: anchor,
                        point_label: None,
                    },
                    ChartHoverItem {
                        series_index: si,
                        name: y_fmt.title.clone().unwrap_or_else(|| "Y".to_owned()),
                        color: pt.color,
                        value: pt.coords.1,
                        formatted_value: y_fmt.format_value(pt.coords.1),
                        point: anchor,
                        point_label: None,
                    },
                    ChartHoverItem {
                        series_index: si,
                        name: z_fmt.title.clone().unwrap_or_else(|| "Z".to_owned()),
                        color: pt.color,
                        value: pt.coords.2,
                        formatted_value: z_fmt.format_value(pt.coords.2),
                        point: anchor,
                        point_label: None,
                    },
                ];
                if let Some(sz) = pt.size_value {
                    items.push(ChartHoverItem {
                        series_index: si,
                        name: "大小".to_owned(),
                        color: pt.color,
                        value: sz,
                        formatted_value: crate::scale::format_compact_number(sz),
                        point: anchor,
                        point_label: None,
                    });
                }
                if let Some(val) = pt.color_value {
                    items.push(ChartHoverItem {
                        series_index: si,
                        name: "指标".to_owned(),
                        color: pt.color,
                        value: val,
                        formatted_value: crate::scale::format_compact_number(val),
                        point: anchor,
                        point_label: None,
                    });
                }
                Some(ChartHover { title, x_value: pt.coords.0, anchor, items })
            });

        let click_map = Rc::clone(&node_map_rc);
        let click_pts = Rc::clone(&series_pts_rc);
        let on_select = self.on_select;
        let on_click_hit: Option<Rc<dyn Fn(Option<PickHit>)>> = Some(Rc::new(move |hit| {
            if let Some(h) = hit
                && let Some(&si) = click_map.get(&h.node)
                && let Some(pi) = h.instance
                && let Some(pt) = click_pts.get(si).and_then(|v| v.get(pi))
            {
                state.selected.set(Some(pt.point_index));
                if let Some(ref cb) = on_select {
                    cb(si, pt.point_index);
                }
            } else {
                state.selected.set(None);
            }
        }));

        // 图例显隐实时同步到 3D 场景节点 + 明暗主题同步垂线材质色
        let extra_sync: Option<SceneSyncFn> = Some(Rc::new(move |sc, is_dark| {
            let hidden = state.hidden_series.get();
            for (si, &(s_node, drop_node, disc_node)) in series_nodes.iter().enumerate() {
                let vis = !hidden.get(si).copied().unwrap_or(false);
                sc.set_visible(s_node, vis);
                if let Some(dn) = drop_node {
                    sc.set_visible(dn, vis);
                }
                if let Some(fn_node) = disc_node {
                    sc.set_visible(fn_node, vis);
                }
            }
            let drop_col = if is_dark { Color::hex(0x4a4d55) } else { Color::hex(0xc4ccd8) };
            sc.update_material3d(drop_mat, |m| {
                m.base_color = drop_col.to_linear();
            });
        }));

        let colorbar = layout.value_range.zip(self.color_scale).map(|((lo, hi), cs)| ColorBarSpec {
            scale: cs,
            min_label: crate::scale::format_compact_number(lo),
            max_label: crate::scale::format_compact_number(hi),
            title: None,
        });

        let mut el = build_chart3d_shell(Chart3DShellConfig {
            state,
            box_size: self.box_size,
            walls: Some(walls),
            labels: Some(AxesLabels3D {
                x_ticks: layout.x_ticks,
                y_ticks: layout.y_ticks,
                z_ticks: layout.z_ticks,
                x_title: self.x_axis.title,
                y_title: self.y_axis.title,
                z_title: self.z_axis.title,
            }),
            extra_anchors: Vec::new(),
            title: self.title,
            subtitle: self.subtitle,
            legend_entries,
            legend_position: self.legend_position,
            colorbar,
            show_toolbar: self.show_toolbar,
            continuous: false,
            surface_handle: None,
            auto_studio_env: true,
            stage_bg: None,
            tooltip_view: self.tooltip_view,
            tooltip_style: self.tooltip_style,
            root_style: self.root_style,
            height: self.height,
            on_hover_hit,
            on_click_hit,
            on_drag_state: None,
            on_frame: None,
            extra_sync,
        });
        for f in self.after {
            el = f(el);
        }
        el
    }
}

impl View for Scatter3DChart {
    fn into_element(self) -> Element {
        self.build()
    }
}

impl ElementMethods for Scatter3DChart {
    fn element(mut self, f: impl FnOnce(Element) -> Element + 'static) -> Self {
        self.after.push(Box::new(f));
        self
    }
}
