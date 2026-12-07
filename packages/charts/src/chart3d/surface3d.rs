//! 3D 光滑曲面图（[`Surface3DChart`] / [`surface_3d`]）：
//! 将规则二维标量场 `y = f(x, z)` 构建为逐顶点 Oklab 感知均匀着色的平滑 PBR 三角网格，
//! 支持双面渲染、可选参数等高网格线叠加、动态顶点缓冲与连续 BVH 曲面交点精确悬停读数。

use std::rc::Rc;

use aureole::prelude::*;
use aureole::theme::palette;
use aureole_3d::prelude::*;

use crate::chart3d::core::{
    AxesLabels3D, AxesWalls3D, Axis3DOptions, BoxSize3D, Chart3DShellConfig, Chart3DState, ColorBarSpec, HoverHitFn,
    SceneSyncFn, Tick3D, apply_chart3d_studio_environment, build_chart3d_shell, build_line_beams_mesh,
    resolve_numeric_axis, satin_chart_mat3d, to_linear,
};
use crate::color_scale::ColorScale;
use crate::legend::LegendPosition;
use crate::scale::LinearScale;
use crate::state::{ChartHover, ChartHoverItem};
use crate::tooltip::TooltipViewFn;

/// 二维标量场曲面采样网格（行对应 `z_values`，列对应 `x_values`）。
#[derive(Clone, Debug, PartialEq)]
pub struct Surface3DGrid {
    /// X 轴各列采样坐标（递增）。
    pub x_values: Vec<f64>,
    /// Z 轴各行采样坐标（递增）。
    pub z_values: Vec<f64>,
    /// 高度矩阵 `heights[iz][ix]`（长度与 `z_values.len() × x_values.len()` 对应）。
    pub heights: Vec<Vec<f64>>,
}

impl Surface3DGrid {
    /// 按显式 `x_values`、`z_values` 与二维高度矩阵构造曲面网格。
    pub fn new(x_values: Vec<f64>, z_values: Vec<f64>, heights: Vec<Vec<f64>>) -> Self {
        Self { x_values, z_values, heights }
    }

    /// 由等步长二维高度矩阵直接构造（自动生成 `0..nx`、`0..nz` 坐标）。
    pub fn from_matrix(heights: Vec<Vec<f64>>) -> Self {
        let nz = heights.len();
        let nx = heights.first().map_or(0, Vec::len);
        let x_values = (0..nx).map(|i| i as f64).collect();
        let z_values = (0..nz).map(|j| j as f64).collect();
        Self { x_values, z_values, heights }
    }

    /// 在给定 `x_range × z_range` 上按 `nx × nz` 采样数学函数 `y = f(x, z)` 生成平滑曲面网格。
    pub fn from_fn(
        x_range: (f64, f64),
        z_range: (f64, f64),
        nx: usize,
        nz: usize,
        f: impl Fn(f64, f64) -> f64,
    ) -> Self {
        let nx = nx.max(2);
        let nz = nz.max(2);
        let x_values: Vec<f64> = (0..nx)
            .map(|i| x_range.0 + (x_range.1 - x_range.0) * (i as f64 / (nx - 1) as f64))
            .collect();
        let z_values: Vec<f64> = (0..nz)
            .map(|j| z_range.0 + (z_range.1 - z_range.0) * (j as f64 / (nz - 1) as f64))
            .collect();
        let mut heights = Vec::with_capacity(nz);
        for &z in &z_values {
            let mut row = Vec::with_capacity(nx);
            for &x in &x_values {
                row.push(f(x, z));
            }
            heights.push(row);
        }
        Self { x_values, z_values, heights }
    }

    /// 网格列数（X 方向点数）。
    #[inline]
    pub fn cols(&self) -> usize {
        self.x_values.len().min(self.heights.first().map_or(0, Vec::len))
    }

    /// 网格行数（Z 方向点数）。
    #[inline]
    pub fn rows(&self) -> usize {
        self.z_values.len().min(self.heights.len())
    }
}

/// 3D 曲面图无头求解结果（第 3 层无头网格与比例尺数据）。
#[derive(Clone, Debug)]
pub struct Surface3DLayout {
    /// 带平滑法线与逐顶点线性 Oklab 颜色的曲面主网格。
    pub mesh: MeshData,
    /// 可选轻柔参数等高网格线（略沿法线抬升防深度冲突）。
    pub wireframe_mesh: Option<MeshData>,
    /// X 轴数值比例尺。
    pub x_scale: LinearScale,
    /// Y 轴高度比例尺。
    pub y_scale: LinearScale,
    /// Z 轴数值比例尺。
    pub z_scale: LinearScale,
    /// X 轴刻度。
    pub x_ticks: Vec<Tick3D>,
    /// Y 轴刻度。
    pub y_ticks: Vec<Tick3D>,
    /// Z 轴刻度。
    pub z_ticks: Vec<Tick3D>,
    /// 原始数据高度极值 `(min_y, max_y)`。
    pub value_range: (f64, f64),
}

/// 无头构建 3D 曲面网格与三轴比例尺（可独立用于科学计算测试或自定义场景）。
pub fn solve_surface3d(
    grid: &Surface3DGrid,
    x_axis: &Axis3DOptions,
    y_axis: &Axis3DOptions,
    z_axis: &Axis3DOptions,
    box_size: BoxSize3D,
    color_scale: &ColorScale,
    wireframe: bool,
    dynamic: bool,
) -> Surface3DLayout {
    let nx = grid.cols();
    let nz = grid.rows();

    let (mut x_min, mut x_max) = (f64::INFINITY, f64::NEG_INFINITY);
    for &x in grid.x_values.iter().take(nx) {
        if x.is_finite() {
            x_min = x_min.min(x);
            x_max = x_max.max(x);
        }
    }
    let (mut z_min, mut z_max) = (f64::INFINITY, f64::NEG_INFINITY);
    for &z in grid.z_values.iter().take(nz) {
        if z.is_finite() {
            z_min = z_min.min(z);
            z_max = z_max.max(z);
        }
    }
    let (mut y_min, mut y_max) = (f64::INFINITY, f64::NEG_INFINITY);
    for row in grid.heights.iter().take(nz) {
        for &y in row.iter().take(nx) {
            if y.is_finite() {
                y_min = y_min.min(y);
                y_max = y_max.max(y);
            }
        }
    }
    if !x_min.is_finite() {
        x_min = 0.0;
        x_max = 1.0;
    }
    if !z_min.is_finite() {
        z_min = 0.0;
        z_max = 1.0;
    }
    if !y_min.is_finite() {
        y_min = 0.0;
        y_max = 1.0;
    }

    let (x_scale, x_ticks) = resolve_numeric_axis(x_min, x_max, x_axis, false);
    let (y_scale, y_ticks) = resolve_numeric_axis(y_min, y_max, y_axis, false);
    let (z_scale, z_ticks) = resolve_numeric_axis(z_min, z_max, z_axis, false);

    let val_span = (y_max - y_min).max(1e-9);

    if nx < 2 || nz < 2 {
        return Surface3DLayout {
            mesh: MeshData::new(Vec::new(), Vec::new()),
            wireframe_mesh: None,
            x_scale,
            y_scale,
            z_scale,
            x_ticks,
            y_ticks,
            z_ticks,
            value_range: (y_min, y_max),
        };
    }

    let mut vertices = Vec::with_capacity(nx * nz);
    for iz in 0..nz {
        let zv = grid.z_values[iz];
        let nz_norm = z_scale.map(zv).clamp(0.0, 1.0);
        let v_uv = iz as f32 / (nz - 1) as f32;
        for ix in 0..nx {
            let xv = grid.x_values[ix];
            let yv = grid.heights[iz].get(ix).copied().filter(|v| v.is_finite()).unwrap_or(y_min);
            let nx_norm = x_scale.map(xv).clamp(0.0, 1.0);
            let ny_norm = y_scale.map(yv).clamp(0.0, 1.0);
            let t_color = ((yv - y_min) / val_span).clamp(0.0, 1.0) as f32;
            let pos = box_size.to_world(nx_norm, ny_norm, nz_norm);
            let col = to_linear(color_scale.sample(t_color));
            let u_uv = ix as f32 / (nx - 1) as f32;
            vertices.push(Vertex3D::new(pos.to_array(), [0.0, 1.0, 0.0], [u_uv, v_uv]).with_color(col));
        }
    }

    let mut indices = Vec::with_capacity((nx - 1) * (nz - 1) * 6);
    for iz in 0..(nz - 1) {
        for ix in 0..(nx - 1) {
            let a = (iz * nx + ix) as u32;
            let b = a + 1;
            let c = a + nx as u32;
            let d = c + 1;
            // 右手系 +Y 朝上绕序（同 MeshData::plane）
            indices.extend_from_slice(&[a, c, b, b, c, d]);
        }
    }

    let mut mesh = MeshData::new(vertices, indices);
    mesh.recompute_normals_and_tangents();
    if dynamic {
        mesh = mesh.with_dynamic(true);
    }

    // 按网格密度自适应抽稀参数等高线（保证高密曲面线条依然清爽通透、不糊成一团）
    let wireframe_mesh = if wireframe {
        let step_x = ((nx - 1) / 14).max(1);
        let step_z = ((nz - 1) / 14).max(1);
        let mut segs = Vec::new();
        let wire_col = [1.0, 1.0, 1.0, 1.0];
        let lift = 0.0095_f32;
        let sample_pt = |ix: usize, iz: usize| -> Vec3 {
            let v = &mesh.vertices[iz * nx + ix];
            Vec3::from(v.position) + Vec3::from(v.normal) * lift
        };
        let mut iz = 0usize;
        loop {
            for ix in 0..(nx - 1) {
                segs.push((sample_pt(ix, iz), sample_pt(ix + 1, iz), 0.0065, wire_col));
            }
            if iz == nz - 1 {
                break;
            }
            iz = (iz + step_z).min(nz - 1);
        }
        let mut ix = 0usize;
        loop {
            for iz_i in 0..(nz - 1) {
                segs.push((sample_pt(ix, iz_i), sample_pt(ix, iz_i + 1), 0.0065, wire_col));
            }
            if ix == nx - 1 {
                break;
            }
            ix = (ix + step_x).min(nx - 1);
        }
        Some(build_line_beams_mesh(&segs))
    } else {
        None
    };

    Surface3DLayout {
        mesh,
        wireframe_mesh,
        x_scale,
        y_scale,
        z_scale,
        x_ticks,
        y_ticks,
        z_ticks,
        value_range: (y_min, y_max),
    }
}

/// 3D 光滑曲面图视图构建器，实现 [`View`] 与 [`ElementMethods`]。
pub struct Surface3DChart {
    grid: Surface3DGrid,
    x_axis: Axis3DOptions,
    y_axis: Axis3DOptions,
    z_axis: Axis3DOptions,
    title: Option<String>,
    subtitle: Option<String>,
    color_scale: Option<ColorScale>,
    box_size: BoxSize3D,
    wireframe: bool,
    double_sided: bool,
    dynamic: bool,
    show_toolbar: bool,
    show_colorbar: bool,
    height: f32,
    state: Option<Chart3DState>,
    tooltip_view: Option<TooltipViewFn>,
    tooltip_style: Style,
    root_style: Option<Style>,
    after: Vec<Box<dyn FnOnce(Element) -> Element>>,
}

/// 由 [`Surface3DGrid`] 构造 3D 光滑曲面图。
pub fn surface_3d(grid: Surface3DGrid) -> Surface3DChart {
    Surface3DChart::new(grid)
}

impl Surface3DChart {
    /// 创建 3D 曲面图构建器。
    pub fn new(grid: Surface3DGrid) -> Self {
        Self {
            grid,
            x_axis: Axis3DOptions::new(),
            y_axis: Axis3DOptions::new(),
            z_axis: Axis3DOptions::new(),
            title: None,
            subtitle: None,
            color_scale: None,
            box_size: BoxSize3D::default(),
            wireframe: true,
            double_sided: true,
            dynamic: false,
            show_toolbar: true,
            show_colorbar: true,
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

    /// 配置 Y 轴（曲面高度轴）。
    pub fn y_axis(mut self, axis: Axis3DOptions) -> Self {
        self.y_axis = axis;
        self
    }

    /// 配置 Z 轴。
    pub fn z_axis(mut self, axis: Axis3DOptions) -> Self {
        self.z_axis = axis;
        self
    }

    /// 设置曲面高程连续色阶（默认 [`ColorScale::thermal`]，高低峰谷清晰可辨）。
    pub fn color_scale(mut self, scale: ColorScale) -> Self {
        self.color_scale = Some(scale);
        self
    }

    /// 设置三维数据盒体尺寸。
    pub fn box_size(mut self, width: f32, height: f32, depth: f32) -> Self {
        self.box_size = BoxSize3D::new(width, height, depth);
        self
    }

    /// 开关曲面上的轻量参数网格线（默认 `true`）。
    pub fn wireframe(mut self, show: bool) -> Self {
        self.wireframe = show;
        self
    }

    /// 控制是否双面绘制（默认 `true`，从底部仰视曲面依然完整着色）。
    pub fn double_sided(mut self, enabled: bool) -> Self {
        self.double_sided = enabled;
        self
    }

    /// 标记曲面网格为高频动态可变（便于外部以 120Hz 局部热更新曲面顶点）。
    pub fn dynamic(mut self, enabled: bool) -> Self {
        self.dynamic = enabled;
        self
    }

    /// 控制是否显示右上角视角预设工具条。
    pub fn show_toolbar(mut self, show: bool) -> Self {
        self.show_toolbar = show;
        self
    }

    /// 控制是否显示右下角连续色阶标尺。
    pub fn show_colorbar(mut self, show: bool) -> Self {
        self.show_colorbar = show;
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
        let scale = self.color_scale.unwrap_or_else(ColorScale::thermal);
        let layout = solve_surface3d(
            &self.grid,
            &self.x_axis,
            &self.y_axis,
            &self.z_axis,
            self.box_size,
            &scale,
            self.wireframe,
            self.dynamic,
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

        let surf_mesh = scene.add_mesh(layout.mesh);
        let surf_mat = scene.add_material3d(satin_chart_mat3d(Color::WHITE, self.double_sided));
        let surf_node = scene.add_mesh_node("charts3d:surface", surf_mesh, surf_mat, Transform3D::IDENTITY);

        let wire_mat_opt = layout.wireframe_mesh.map(|wm| {
            let mut m = Material3D::standard(if dark { Color::rgba(255, 255, 255, 0.16) } else { Color::rgba(15, 23, 42, 0.13) });
            m.unlit = true;
            m.double_sided = true;
            m.alpha_mode = AlphaMode::Blend;
            let mat_id = scene.add_material3d(m);
            let mesh_id = scene.add_mesh(wm);
            let w_node = scene.add_mesh_node("charts3d:surface-wireframe", mesh_id, mat_id, Transform3D::IDENTITY);
            scene.set_cast_shadows(w_node, false);
            mat_id
        });

        let extra_sync: Option<SceneSyncFn> = wire_mat_opt.map(|w_mat| {
            let f: SceneSyncFn = Rc::new(move |sc, is_dark| {
                let col = if is_dark { Color::rgba(255, 255, 255, 0.16) } else { Color::rgba(15, 23, 42, 0.13) };
                sc.update_material3d(w_mat, |m| {
                    m.base_color = to_linear(col);
                });
            });
            f
        });

        let box_size = self.box_size;
        let x_scale = layout.x_scale;
        let y_scale = layout.y_scale;
        let z_scale = layout.z_scale;
        let val_range = layout.value_range;
        let cs_hover = scale.clone();
        let x_fmt = self.x_axis.clone();
        let y_fmt = self.y_axis.clone();
        let z_fmt = self.z_axis.clone();

        let on_hover_hit: HoverHitFn =
            Rc::new(move |hit, anchor| {
                let h = hit?;
                if h.node != surf_node {
                    return None;
                }
                let nx = (h.point.x / box_size.width + 0.5).clamp(0.0, 1.0);
                let ny = (h.point.y / box_size.height).clamp(0.0, 1.0);
                let nz = (h.point.z / box_size.depth + 0.5).clamp(0.0, 1.0);
                let xv = x_scale.invert(nx);
                let yv = y_scale.invert(ny);
                let zv = z_scale.invert(nz);
                let t = ((yv - val_range.0) / (val_range.1 - val_range.0).max(1e-9)).clamp(0.0, 1.0) as f32;
                let swatch = cs_hover.sample(t);
                Some(ChartHover {
                    title: format!("({}, {})", x_fmt.format_value(xv), z_fmt.format_value(zv)),
                    x_value: xv,
                    anchor,
                    items: vec![ChartHoverItem {
                        series_index: 0,
                        name: y_fmt.title.clone().unwrap_or_else(|| "高程".to_owned()),
                        color: swatch,
                        value: yv,
                        formatted_value: y_fmt.format_value(yv),
                        point: anchor,
                        point_label: None,
                    }],
                })
            });

        let colorbar = self.show_colorbar.then(|| ColorBarSpec {
            scale,
            min_label: self.y_axis.format_value(layout.value_range.0),
            max_label: self.y_axis.format_value(layout.value_range.1),
            title: self.y_axis.title.clone(),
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
            legend_entries: Vec::new(),
            legend_position: LegendPosition::None,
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

impl View for Surface3DChart {
    fn into_element(self) -> Element {
        self.build()
    }
}

impl ElementMethods for Surface3DChart {
    fn element(mut self, f: impl FnOnce(Element) -> Element + 'static) -> Self {
        self.after.push(Box::new(f));
        self
    }
}
