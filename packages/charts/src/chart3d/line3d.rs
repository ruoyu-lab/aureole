//! 3D 空间折线 / 轨迹图（[`Line3DChart`] / [`line_3d`]）：
//! 基于平行输运平滑三维管状网格与 Catmull-Rom 空间样条细分，支持多条曲线、沿线 Oklab 色阶渐变、
//! 关键节点球标、图例交互显隐与沿线最近点精确悬停读数（适合飞行/机械臂轨迹、相空间吸引子与多通道 3D 频谱）。

use std::collections::HashMap;
use std::rc::Rc;

use aureole::prelude::*;
use aureole::theme::palette;
use aureole_3d::prelude::*;

use crate::chart3d::core::{
    AxesLabels3D, AxesWalls3D, Axis3DOptions, BoxSize3D, Chart3DShellConfig, Chart3DState, ColorBarSpec, HoverHitFn,
    SceneSyncFn, Tick3D, apply_chart3d_studio_environment, build_chart3d_shell, build_tube_mesh, catmull_rom_3d,
    resolve_numeric_axis, satin_chart_mat3d, to_linear,
};
use crate::color_scale::ColorScale;
use crate::legend::{LegendEntry, LegendPosition};
use crate::parts::ChartPalette;
use crate::scale::LinearScale;
use crate::state::{ChartHover, ChartHoverItem};
use crate::tooltip::TooltipViewFn;

/// 3D 空间折线中的单个三维控制点。
#[derive(Clone, Debug, PartialEq)]
pub struct Line3DPoint {
    /// X 轴坐标。
    pub x: f64,
    /// Y 轴高度坐标。
    pub y: f64,
    /// Z 轴深度坐标。
    pub z: f64,
    /// 可选附加标量（配合 `.color_scale(..)` 按沿线速度/温度/能量渐变着色）。
    pub value: Option<f64>,
    /// 可选节点标签。
    pub label: Option<String>,
}

impl Line3DPoint {
    /// 构造标准三维路径点 `(x, y, z)`。
    pub fn new(x: f64, y: f64, z: f64) -> Self {
        Self { x, y, z, value: None, label: None }
    }

    /// 附加沿线颜色映射数值。
    pub const fn value(mut self, value: f64) -> Self {
        self.value = Some(value);
        self
    }

    /// 附加节点标签。
    pub fn label(mut self, label: impl Into<String>) -> Self {
        self.label = Some(label.into());
        self
    }
}

/// 一条 3D 空间折线 / 轨迹系列。
#[derive(Clone, Debug, PartialEq)]
pub struct Line3DSeries {
    /// 系列名称。
    pub name: String,
    /// 有序三维采样点序列。
    pub points: Vec<Line3DPoint>,
    /// 可选系列专属颜色。
    pub color: Option<Color>,
    /// 可选覆写单条管线半径（世界单位）。
    pub radius: Option<f32>,
    /// 可选覆写平滑插值开关。
    pub smooth: Option<bool>,
    /// 可选覆写节点球标显隐。
    pub show_markers: Option<bool>,
}

impl Line3DSeries {
    /// 创建一条命名 3D 折线系列。
    pub fn new(name: impl Into<String>, points: impl Into<Vec<Line3DPoint>>) -> Self {
        Self {
            name: name.into(),
            points: points.into(),
            color: None,
            radius: None,
            smooth: None,
            show_markers: None,
        }
    }

    /// 指定本条曲线颜色。
    pub const fn color(mut self, color: Color) -> Self {
        self.color = Some(color);
        self
    }

    /// 指定本条曲线管径。
    pub const fn radius(mut self, radius: f32) -> Self {
        self.radius = Some(radius);
        self
    }

    /// 控制本条曲线是否启用 Catmull-Rom 空间平滑。
    pub const fn smooth(mut self, smooth: bool) -> Self {
        self.smooth = Some(smooth);
        self
    }

    /// 控制是否在原始采样点绘制圆球节点标。
    pub const fn show_markers(mut self, show: bool) -> Self {
        self.show_markers = Some(show);
        self
    }
}

/// 求解后的单个 3D 折线数据点（用于悬停最近点检索与球标定位）。
#[derive(Clone, Debug)]
pub struct SolvedLine3DPoint {
    /// 原采样下标。
    pub index: usize,
    /// 原始 `(x, y, z)` 数值。
    pub coords: (f64, f64, f64),
    /// 可选附加标量值。
    pub value: Option<f64>,
    /// 世界空间位置。
    pub world_pos: Vec3,
    /// 解析后的显示颜色。
    pub color: Color,
    /// 可选点位标签。
    pub label: Option<String>,
}

/// 求解后的单条 3D 折线几何输出。
#[derive(Clone, Debug)]
pub struct SolvedLine3DSeries {
    /// 系列名称。
    pub name: String,
    /// 系列主色（供图例展示）。
    pub base_color: Color,
    /// 平滑管状网格。
    pub tube_mesh: MeshData,
    /// 管线半径。
    pub radius: f32,
    /// 是否绘制采样点球标。
    pub show_markers: bool,
    /// 原始数据点的世界位置与元数据。
    pub points: Vec<SolvedLine3DPoint>,
}

/// 3D 空间折线图无头布局结果。
#[derive(Clone, Debug)]
pub struct Line3DLayout {
    /// 全部求解后的曲线系列。
    pub series: Vec<SolvedLine3DSeries>,
    /// X 轴数值比例尺。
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
    /// 启用色阶时的标量范围。
    pub value_range: Option<(f64, f64)>,
}

/// 无头求解 3D 空间折线图全部管状网格与三轴比例尺。
pub fn solve_line3d(
    series: &[Line3DSeries],
    x_axis: &Axis3DOptions,
    y_axis: &Axis3DOptions,
    z_axis: &Axis3DOptions,
    box_size: BoxSize3D,
    default_radius: f32,
    default_smooth: bool,
    default_markers: bool,
    palette_colors: &ChartPalette,
    color_scale: Option<&ColorScale>,
) -> Line3DLayout {
    let (mut x_min, mut x_max) = (f64::INFINITY, f64::NEG_INFINITY);
    let (mut y_min, mut y_max) = (f64::INFINITY, f64::NEG_INFINITY);
    let (mut z_min, mut z_max) = (f64::INFINITY, f64::NEG_INFINITY);
    let (mut v_min, mut v_max) = (f64::INFINITY, f64::NEG_INFINITY);
    let mut any_explicit_val = false;

    for ser in series {
        for p in &ser.points {
            if p.x.is_finite() && p.y.is_finite() && p.z.is_finite() {
                x_min = x_min.min(p.x);
                x_max = x_max.max(p.x);
                y_min = y_min.min(p.y);
                y_max = y_max.max(p.y);
                z_min = z_min.min(p.z);
                z_max = z_max.max(p.z);
                if let Some(v) = p.value
                    && v.is_finite()
                {
                    any_explicit_val = true;
                    v_min = v_min.min(v);
                    v_max = v_max.max(v);
                }
            }
        }
    }

    let pad_bounds = |lo: f64, hi: f64| -> (f64, f64) {
        if !lo.is_finite() || !hi.is_finite() {
            return (0.0, 1.0);
        }
        let span = (hi - lo).abs();
        let pad = if span > 1e-9 { span * 0.05 } else { 1.0 };
        (lo - pad, hi + pad)
    };
    let (xp0, xp1) = pad_bounds(x_min, x_max);
    let (yp0, yp1) = pad_bounds(y_min, y_max);
    let (zp0, zp1) = pad_bounds(z_min, z_max);

    let (x_scale, x_ticks) = resolve_numeric_axis(xp0, xp1, x_axis, false);
    let (y_scale, y_ticks) = resolve_numeric_axis(yp0, yp1, y_axis, false);
    let (z_scale, z_ticks) = resolve_numeric_axis(zp0, zp1, z_axis, false);

    let (c_lo, c_hi) = if any_explicit_val {
        (v_min, v_max)
    } else if y_min.is_finite() && y_max.is_finite() {
        (y_min, y_max)
    } else {
        (0.0, 1.0)
    };
    let c_span = (c_hi - c_lo).max(1e-9);

    let mut solved_series = Vec::with_capacity(series.len());
    for (si, ser) in series.iter().enumerate() {
        let base_color = ser.color.unwrap_or_else(|| palette_colors.color_at(si));
        let radius = ser.radius.unwrap_or(default_radius).clamp(0.012, 0.16);
        let smooth = ser.smooth.unwrap_or(default_smooth);
        let show_markers = ser.show_markers.unwrap_or(default_markers);

        let mut pts = Vec::with_capacity(ser.points.len());
        let mut world_pts = Vec::with_capacity(ser.points.len());
        let mut lin_cols = Vec::with_capacity(ser.points.len());

        for (pi, p) in ser.points.iter().enumerate() {
            if !p.x.is_finite() || !p.y.is_finite() || !p.z.is_finite() {
                continue;
            }
            let nx = x_scale.map(p.x).clamp(0.0, 1.0);
            let ny = y_scale.map(p.y).clamp(0.0, 1.0);
            let nz = z_scale.map(p.z).clamp(0.0, 1.0);
            let wp = box_size.to_world(nx, ny, nz);
            let col = if let Some(cs) = color_scale {
                let raw_v = p.value.unwrap_or(p.y);
                let t = ((raw_v - c_lo) / c_span).clamp(0.0, 1.0) as f32;
                cs.sample(t)
            } else {
                base_color
            };
            world_pts.push(wp);
            lin_cols.push(to_linear(col));
            pts.push(SolvedLine3DPoint {
                index: pi,
                coords: (p.x, p.y, p.z),
                value: p.value,
                world_pos: wp,
                color: col,
                label: p.label.clone(),
            });
        }

        let (final_pts, final_cols) = if smooth && world_pts.len() >= 3 {
            // 点数较多时自动降低细分倍率，既保丝滑又控顶点数
            let sub = if world_pts.len() > 250 { 2 } else if world_pts.len() > 80 { 4 } else { 6 };
            catmull_rom_3d(&world_pts, &lin_cols, sub)
        } else {
            (world_pts, lin_cols)
        };
        let tube_mesh = build_tube_mesh(&final_pts, &final_cols, radius, 16);

        solved_series.push(SolvedLine3DSeries {
            name: ser.name.clone(),
            base_color,
            tube_mesh,
            radius,
            show_markers,
            points: pts,
        });
    }

    Line3DLayout {
        series: solved_series,
        x_scale,
        y_scale,
        z_scale,
        x_ticks,
        y_ticks,
        z_ticks,
        value_range: color_scale.map(|_| (c_lo, c_hi)),
    }
}

/// 3D 空间折线 / 轨迹图视图构建器，实现 [`View`] 与 [`ElementMethods`]。
pub struct Line3DChart {
    series: Vec<Line3DSeries>,
    x_axis: Axis3DOptions,
    y_axis: Axis3DOptions,
    z_axis: Axis3DOptions,
    title: Option<String>,
    subtitle: Option<String>,
    color_scale: Option<ColorScale>,
    box_size: BoxSize3D,
    tube_radius: f32,
    smooth: bool,
    show_markers: bool,
    legend_position: LegendPosition,
    show_toolbar: bool,
    height: f32,
    state: Option<Chart3DState>,
    tooltip_view: Option<TooltipViewFn>,
    tooltip_style: Style,
    root_style: Option<Style>,
    after: Vec<Box<dyn FnOnce(Element) -> Element>>,
}

/// 由一条或多条 [`Line3DSeries`] 构造 3D 空间折线 / 轨迹图。
pub fn line_3d(series: impl Into<Vec<Line3DSeries>>) -> Line3DChart {
    Line3DChart::new(series)
}

impl Line3DChart {
    /// 创建 3D 空间折线图构建器。
    pub fn new(series: impl Into<Vec<Line3DSeries>>) -> Self {
        Self {
            series: series.into(),
            x_axis: Axis3DOptions::new(),
            y_axis: Axis3DOptions::new(),
            z_axis: Axis3DOptions::new(),
            title: None,
            subtitle: None,
            color_scale: None,
            box_size: BoxSize3D::default(),
            tube_radius: 0.042,
            smooth: true,
            show_markers: false,
            legend_position: LegendPosition::Top,
            show_toolbar: true,
            height: 400.0,
            state: None,
            tooltip_view: None,
            tooltip_style: Style::new(),
            root_style: None,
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

    /// 启用沿曲线的连续 Oklab 色阶渐变着色（优先取 `Line3DPoint::value`，否则按 Y 高度映射）。
    pub fn color_scale(mut self, scale: ColorScale) -> Self {
        self.color_scale = Some(scale);
        self
    }

    /// 设置三维数据盒体尺寸。
    pub fn box_size(mut self, width: f32, height: f32, depth: f32) -> Self {
        self.box_size = BoxSize3D::new(width, height, depth);
        self
    }

    /// 设置三维管线默认半径（世界单位，默认 `0.042`）。
    pub fn tube_radius(mut self, radius: f32) -> Self {
        self.tube_radius = radius.clamp(0.012, 0.16);
        self
    }

    /// 开关 Catmull-Rom 空间平滑插值（默认 `true`）。
    pub fn smooth(mut self, smooth: bool) -> Self {
        self.smooth = smooth;
        self
    }

    /// 控制是否在原始采样点绘制圆球节点标（默认 `false`）。
    pub fn show_markers(mut self, show: bool) -> Self {
        self.show_markers = show;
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

    fn build(self) -> Element {
        let dark = palette().background.is_dark();
        let chart_pal = ChartPalette::from_theme();
        let layout = solve_line3d(
            &self.series,
            &self.x_axis,
            &self.y_axis,
            &self.z_axis,
            self.box_size,
            self.tube_radius,
            self.smooth,
            self.show_markers,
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

        let tube_mat = scene.add_material3d(satin_chart_mat3d(Color::WHITE, false));
        let marker_mesh = scene.add_mesh(MeshData::sphere(1.0, 14, 10));

        let mut node_to_series: HashMap<NodeId, usize> = HashMap::new();
        let mut series_nodes: Vec<(NodeId, Option<NodeId>)> = Vec::with_capacity(layout.series.len());
        let mut legend_entries = Vec::with_capacity(layout.series.len());
        let mut hover_data: Vec<(String, Vec<SolvedLine3DPoint>)> = Vec::with_capacity(layout.series.len());

        for (si, ser) in layout.series.into_iter().enumerate() {
            legend_entries.push(LegendEntry { index: si, name: ser.name.clone(), color: ser.base_color, visible: true });
            let mesh_id = scene.add_mesh(ser.tube_mesh);
            let tube_node = scene.add_mesh_node(
                format!("charts3d:line-series-{si}"),
                mesh_id,
                tube_mat,
                Transform3D::IDENTITY,
            );
            node_to_series.insert(tube_node, si);

            let marker_node = if ser.show_markers && !ser.points.is_empty() {
                let mn = scene.add_mesh_node(
                    format!("charts3d:line-markers-{si}"),
                    marker_mesh,
                    tube_mat,
                    Transform3D::IDENTITY,
                );
                let mr = (ser.radius * 1.85).clamp(0.04, 0.18);
                let insts: Vec<InstanceData> = ser
                    .points
                    .iter()
                    .map(|p| {
                        InstanceData::new(Transform3D {
                            translation: p.world_pos,
                            rotation: Quat::IDENTITY,
                            scale: Vec3::splat(mr),
                        })
                        .with_color(to_linear(p.color))
                    })
                    .collect();
                scene.set_instances(mn, insts);
                node_to_series.insert(mn, si);
                Some(mn)
            } else {
                None
            };

            series_nodes.push((tube_node, marker_node));
            hover_data.push((ser.name, ser.points));
        }

        let hover_data_rc = Rc::new(hover_data);
        let node_map_rc = Rc::new(node_to_series);
        let x_fmt = self.x_axis.clone();
        let y_fmt = self.y_axis.clone();
        let z_fmt = self.z_axis.clone();

        let on_hover_hit: HoverHitFn =
            Rc::new(move |hit, anchor| {
                let h = hit?;
                let &si = node_map_rc.get(&h.node)?;
                let (ref ser_name, ref pts) = hover_data_rc[si];
                if pts.is_empty() {
                    return None;
                }
                // 优先取实例命中点，否则按三维交点距离找最近采样点
                let pt = if let Some(inst) = h.instance
                    && let Some(p) = pts.get(inst)
                {
                    p
                } else {
                    pts.iter().min_by(|a, b| {
                        let da = (a.world_pos - h.point).length_squared();
                        let db = (b.world_pos - h.point).length_squared();
                        da.total_cmp(&db)
                    })?
                };
                let title = pt
                    .label
                    .clone()
                    .unwrap_or_else(|| format!("{ser_name} #{}", pt.index + 1));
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
                if let Some(v) = pt.value {
                    items.push(ChartHoverItem {
                        series_index: si,
                        name: "数值".to_owned(),
                        color: pt.color,
                        value: v,
                        formatted_value: crate::scale::format_compact_number(v),
                        point: anchor,
                        point_label: None,
                    });
                }
                Some(ChartHover { title, x_value: pt.coords.0, anchor, items })
            });

        let extra_sync: Option<SceneSyncFn> = Some(Rc::new(move |sc, _dark| {
            let hidden = state.hidden_series.get();
            for (si, &(tube_node, marker_node)) in series_nodes.iter().enumerate() {
                let vis = !hidden.get(si).copied().unwrap_or(false);
                sc.set_visible(tube_node, vis);
                if let Some(mn) = marker_node {
                    sc.set_visible(mn, vis);
                }
            }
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
            on_click_hit: None,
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

impl View for Line3DChart {
    fn into_element(self) -> Element {
        self.build()
    }
}

impl ElementMethods for Line3DChart {
    fn element(mut self, f: impl FnOnce(Element) -> Element + 'static) -> Self {
        self.after.push(Box::new(f));
        self
    }
}
