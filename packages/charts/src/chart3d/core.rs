//! 3D 图表公共基础设施：三维数据坐标盒、自动避让参考网格墙、棚拍浅深色 PBR 照明、
//! 通用程序化几何（倒角柱、细棱网格线、平行输运平滑管线与 3D Catmull-Rom 样条）、
//! 3D 坐标锚定 2D 刻度标签、连续色条图例与无头 [`Chart3DState`] 状态句柄。

use std::f32::consts::TAU;
use std::rc::Rc;

use aureole::gpu::GpuSurfaceHandle;
use aureole::prelude::*;
use aureole::theme::palette;
use aureole::{Appearance, Cursor, PointerEvent, signal};
use aureole_3d::prelude::*;
use aureole_3d::pbr::color_to_linear_rgba;

use crate::color_scale::ColorScale;
use crate::data::TickFormatter;
use crate::legend::{LegendEntry, LegendPosition, build_legend};
use crate::parts::{self, ChartPalette, reactive_metrics};
use crate::scale::{LinearScale, format_compact_number};
use crate::state::ChartHover;
use crate::tooltip::{TooltipViewFn, build_tooltip_layer};

/// 三维图表数据空间盒体尺寸（世界单位，底面紧贴 `y = 0`）。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BoxSize3D {
    /// X 轴方向总宽度（`x ∈ [-width/2, +width/2]`）。
    pub width: f32,
    /// Y 轴方向总高度（`y ∈ [0, height]`）。
    pub height: f32,
    /// Z 轴方向总深度（`z ∈ [-depth/2, +depth/2]`）。
    pub depth: f32,
}

impl Default for BoxSize3D {
    fn default() -> Self {
        Self { width: 4.2, height: 2.5, depth: 4.2 }
    }
}

impl BoxSize3D {
    /// 按给定宽、高、深构造三维图表空间盒（自动钳制正下限）。
    pub fn new(width: f32, height: f32, depth: f32) -> Self {
        Self { width: width.max(0.8), height: height.max(0.6), depth: depth.max(0.8) }
    }

    /// 将归一化坐标 `(nx, ny, nz) ∈ [0, 1]³` 映射到世界坐标。
    #[inline]
    pub fn to_world(&self, nx: f32, ny: f32, nz: f32) -> Vec3 {
        Vec3::new((nx - 0.5) * self.width, ny * self.height, (nz - 0.5) * self.depth)
    }

    /// 盒体几何中心世界坐标。
    #[inline]
    pub fn center(&self) -> Vec3 {
        Vec3::new(0.0, self.height * 0.42, 0.0)
    }

    /// 推荐默认观察距离（确保连同外侧刻度标签与轴标题完整落入视口）。
    #[inline]
    pub fn default_distance(&self) -> f32 {
        let diag = (self.width * self.width + self.height * self.height + self.depth * self.depth).sqrt();
        (diag * 1.46).max(8.8)
    }

    /// 空间盒世界包围盒。
    #[inline]
    pub fn aabb(&self) -> Aabb {
        Aabb {
            min: Vec3::new(-self.width * 0.5, 0.0, -self.depth * 0.5),
            max: Vec3::new(self.width * 0.5, self.height, self.depth * 0.5),
        }
    }
}

/// 单根三维坐标轴（X / Y / Z）的刻度与显示配置。
#[derive(Clone, Default)]
pub struct Axis3DOptions {
    /// 坐标轴标题文字。
    pub title: Option<String>,
    /// 手动下限（为空时由数据自动推导）。
    pub min: Option<f64>,
    /// 手动上限（为空时由数据自动推导）。
    pub max: Option<f64>,
    /// 期望刻度个数（默认 `5`）。
    pub tick_count: Option<usize>,
    /// 是否绘制本轴对应的参考网格线（默认 `true`）。
    pub show_grid: bool,
    /// 自定义刻度格式化器。
    pub formatter: Option<TickFormatter>,
}

impl std::fmt::Debug for Axis3DOptions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Axis3DOptions")
            .field("title", &self.title)
            .field("min", &self.min)
            .field("max", &self.max)
            .field("tick_count", &self.tick_count)
            .field("show_grid", &self.show_grid)
            .finish()
    }
}

impl Axis3DOptions {
    /// 创建带默认网格显示的坐标轴配置。
    pub fn new() -> Self {
        Self { title: None, min: None, max: None, tick_count: None, show_grid: true, formatter: None }
    }

    /// 设置坐标轴标题。
    pub fn title(mut self, title: impl Into<String>) -> Self {
        self.title = Some(title.into());
        self
    }

    /// 显式锁定数值上下限。
    pub fn range(mut self, min: f64, max: f64) -> Self {
        self.min = Some(min);
        self.max = Some(max);
        self
    }

    /// 设置期望刻度数量。
    pub fn ticks(mut self, count: usize) -> Self {
        self.tick_count = Some(count.clamp(2, 16));
        self
    }

    /// 控制是否绘制参考网格线。
    pub fn show_grid(mut self, show: bool) -> Self {
        self.show_grid = show;
        self
    }

    /// 自定义数值刻度文字格式化闭包。
    pub fn formatter(mut self, f: impl Fn(f64) -> String + 'static) -> Self {
        self.formatter = Some(Rc::new(f));
        self
    }

    /// 格式化单个数值读数。
    pub fn format_value(&self, v: f64) -> String {
        if let Some(f) = &self.formatter {
            f(v)
        } else {
            format_compact_number(v)
        }
    }
}

/// 单个 3D 刻度条目（归一化位置 `0..=1` + 显示文本）。
#[derive(Clone, Debug)]
pub struct Tick3D {
    /// 沿轴方向的归一化位置 `0.0..=1.0`。
    pub norm: f32,
    /// 刻度显示文本。
    pub label: String,
}

/// 无头 3D 图表状态句柄（`Clone + Copy`），公开相机、场景、悬停数据与系列显隐控制。
#[derive(Clone, Copy)]
pub struct Chart3DState {
    scene: StoredValue<Scene3D>,
    camera: StoredValue<OrbitCamera>,
    default_orbit: Signal<(Vec3, f32, f32, f32)>,
    /// 当前悬停拾取到的数据浮卡信息。
    pub hover: Signal<Option<ChartHover>>,
    /// 最近一次单击选中的数据索引。
    pub selected: Signal<Option<usize>>,
    /// 各系列隐藏标记（供图例点击切换显示/隐藏）。
    pub hidden_series: Signal<Vec<bool>>,
    /// 当前着色检视模式（`Pbr` / `WireframeOverlay` 等）。
    pub shading: Signal<ShadingMode>,
    /// 是否正交投影（供工具条高亮同步）。
    pub orthographic: Signal<bool>,
}

impl Chart3DState {
    /// 创建带默认棚拍构图的无头 3D 图表状态句柄。
    pub fn new() -> Self {
        Self::with_box(BoxSize3D::default())
    }

    /// 按指定三维数据盒体尺寸初始化默认相机位置。
    pub fn with_box(box_size: BoxSize3D) -> Self {
        Self::with_orbit(box_size.center(), 0.72, 0.44, box_size.default_distance())
    }

    /// 按指定轨道目标点、方位角、俯仰角与距离初始化无头 3D 图表状态句柄。
    pub fn with_orbit(target: Vec3, yaw: f32, pitch: f32, dist: f32) -> Self {
        let camera = OrbitCamera::new()
            .with_orbit(target, yaw, pitch, dist)
            .with_distance_limits(1.6, 36.0)
            .with_damping(15.0);
        Self {
            scene: StoredValue::new(Scene3D::new()),
            camera: StoredValue::new(camera),
            default_orbit: signal((target, yaw, pitch, dist)),
            hover: signal(None),
            selected: signal(None),
            hidden_series: signal(Vec::new()),
            shading: signal(ShadingMode::Pbr),
            orthographic: signal(false),
        }
    }

    /// 获取底层无头 [`Scene3D`] 句柄（第 3 层高级自定义：可自行追加灯光、参考面或自定义通道）。
    pub fn scene(&self) -> Scene3D {
        self.scene.with(Clone::clone)
    }

    /// 获取底层无头阻尼 [`OrbitCamera`] 控制器句柄。
    pub fn camera(&self) -> OrbitCamera {
        self.camera.with(Clone::clone)
    }

    /// 读取当前悬停数据信息。
    pub fn hover(&self) -> Option<ChartHover> {
        self.hover.get()
    }

    /// 更新默认复位构图参数。
    pub(crate) fn set_default_orbit(&self, target: Vec3, yaw: f32, pitch: f32, dist: f32) {
        self.default_orbit.set((target, yaw, pitch, dist));
    }

    /// 平滑切换预设视角（透视 / 等轴测 / 俯视 / 正视 / 右视）。
    pub fn set_preset(&self, preset: ViewPreset) {
        let cam = self.camera();
        cam.set_preset(preset);
        self.orthographic.set_if_changed(cam.is_orthographic());
    }

    /// 平滑复位回默认 3/4 棚拍透视视角。
    pub fn reset_camera(&self) {
        let (target, _yaw, _pitch, dist) = self.default_orbit.get_untracked();
        let cam = self.camera();
        cam.set_preset(ViewPreset::Perspective);
        cam.focus_bounds(Aabb {
            min: target - Vec3::splat(dist * 0.28),
            max: target + Vec3::splat(dist * 0.28),
        });
        self.orthographic.set_if_changed(false);
    }

    /// 切换透视 / 正交投影。
    pub fn set_orthographic(&self, ortho: bool) {
        self.camera().set_orthographic(ortho);
        self.orthographic.set_if_changed(ortho);
    }

    /// 切换着色模式（如 `ShadingMode::Pbr` / `ShadingMode::WireframeOverlay`）。
    pub fn set_shading(&self, mode: ShadingMode) {
        self.scene().set_shading_mode(mode);
        self.shading.set_if_changed(mode);
    }

    /// 切换第 `index` 个系列的显隐状态。
    pub fn toggle_series(&self, index: usize) {
        self.hidden_series.update(|v| {
            if v.len() <= index {
                v.resize(index + 1, false);
            }
            v[index] = !v[index];
        });
    }

    /// 判断第 `index` 个系列当前是否被图例隐藏。
    pub fn is_series_hidden(&self, index: usize) -> bool {
        self.hidden_series.with(|v| v.get(index).copied().unwrap_or(false))
    }
}

impl Default for Chart3DState {
    fn default() -> Self {
        Self::new()
    }
}

/// 根据明暗主题为 3D 图表配置克制干净的棚拍 PBR 照明与透明融入背景（由宿主纯白/纯炭黑底板直接呈现，彻底避免色调映射发灰）。
pub(crate) fn apply_chart3d_studio_environment(scene: &Scene3D, dark: bool) {
    scene.set_environment(|env| {
        env.backdrop = EnvironmentBackdrop::Transparent;
        env.dark_backdrop = dark;
        env.dark_studio_color = Color::hex(0x181818);
        env.light_studio_color = Color::WHITE;
        env.ibl_intensity = if dark { 0.90 } else { 1.05 };
        env.exposure = if dark { 1.04 } else { 1.08 };
        env.tone_mapping = ToneMapping::AgX;
        env.bloom = BloomOptions { enabled: false, threshold: 2.0, intensity: 0.0, soft_knee: 0.5 };
        env.ssao = SsaoOptions { enabled: true, radius: 0.40, intensity: if dark { 0.62 } else { 0.45 }, bias: 0.022 };
    });
    scene.set_grid(|g| {
        g.visible = false;
        g.y = -0.004;
        g.shadow_catcher = true;
        g.shadow_opacity = if dark { 0.32 } else { 0.14 };
    });
    scene.set_directional_light(Some(DirectionalLight {
        direction: Vec3::new(-0.48, -1.0, -0.42).normalize_or_zero(),
        color: [1.0, 0.99, 0.97],
        intensity: if dark { 2.45 } else { 2.65 },
        cast_shadows: true,
        shadow_distance: 11.0,
    }));
    // 柔和反向补光，避免柱体与曲面背光面过暗失细节
    scene.set_point_lights(vec![
        PointLight::new(Vec3::new(-5.5, 4.4, -5.0), Color::hex(0xe4eeff), if dark { 14.0 } else { 18.0 }, 24.0),
    ]);
}

/// 3D 坐标参考网格盒节点集合（支持随相机旋转自动翻转展示背面两堵墙，永不遮挡前景数据）。
#[derive(Clone, Copy)]
pub(crate) struct AxesWalls3D {
    pub floor_plate_mat: MaterialId,
    pub grid_mat: MaterialId,
    pub edge_mat: MaterialId,
    pub wall_neg_z: NodeId,
    pub wall_pos_z: NodeId,
    pub wall_neg_x: NodeId,
    pub wall_pos_x: NodeId,
}

impl AxesWalls3D {
    /// 在 `scene` 中构建底板、底面网格与四面可自动切换的立体坐标参考墙。
    pub fn build(
        scene: &Scene3D,
        box_size: BoxSize3D,
        x_norms: &[f32],
        y_norms: &[f32],
        z_norms: &[f32],
        show_x_grid: bool,
        show_y_grid: bool,
        show_z_grid: bool,
        dark: bool,
    ) -> Self {
        let (hw, h, hd) = (box_size.width * 0.5, box_size.height, box_size.depth * 0.5);
        let floor_plate_mat = scene.add_material3d(floor_plate_mat3d(dark));
        let grid_mat = scene.add_material3d(grid_line_mat3d(dark, false));
        let edge_mat = scene.add_material3d(grid_line_mat3d(dark, true));

        // 1. 极淡底面托板（略低于 y=0，承接数据实体与柔和接触阴影）
        let plate_mesh = scene.add_mesh(MeshData::box_mesh(box_size.width + 0.04, 0.012, box_size.depth + 0.04));
        let plate_node = scene.add_mesh_node(
            "chart3d:floor-plate",
            plate_mesh,
            floor_plate_mat,
            Transform3D::from_translation(Vec3::new(0.0, -0.008, 0.0)),
        );
        scene.set_cast_shadows(plate_node, false);

        // 2. 底面参考网格与四边外框
        let white = [1.0, 1.0, 1.0, 1.0];
        let mut floor_segs = Vec::new();
        let fy = 0.002;
        if show_x_grid {
            for &nx in x_norms {
                let x = (nx - 0.5) * box_size.width;
                floor_segs.push((Vec3::new(x, fy, -hd), Vec3::new(x, fy, hd), 0.0055, white));
            }
        }
        if show_z_grid {
            for &nz in z_norms {
                let z = (nz - 0.5) * box_size.depth;
                floor_segs.push((Vec3::new(-hw, fy, z), Vec3::new(hw, fy, z), 0.0055, white));
            }
        }
        if !floor_segs.is_empty() {
            let m = scene.add_mesh(build_line_beams_mesh(&floor_segs));
            let n = scene.add_mesh_node("chart3d:floor-grid", m, grid_mat, Transform3D::IDENTITY);
            scene.set_cast_shadows(n, false);
        }

        let floor_edges = vec![
            (Vec3::new(-hw, fy, -hd), Vec3::new(hw, fy, -hd), 0.0095, white),
            (Vec3::new(-hw, fy, hd), Vec3::new(hw, fy, hd), 0.0095, white),
            (Vec3::new(-hw, fy, -hd), Vec3::new(-hw, fy, hd), 0.0095, white),
            (Vec3::new(hw, fy, -hd), Vec3::new(hw, fy, hd), 0.0095, white),
        ];
        let floor_edge_mesh = scene.add_mesh(build_line_beams_mesh(&floor_edges));
        let floor_edge_node = scene.add_mesh_node("chart3d:floor-edges", floor_edge_mesh, edge_mat, Transform3D::IDENTITY);
        scene.set_cast_shadows(floor_edge_node, false);

        // 3. 四面立墙（仅实时显示背向相机的两面，绕行 360° 永不挡住前景柱体与曲面）
        let build_z_wall = |z_val: f32, name: &str| -> NodeId {
            let mut segs = Vec::new();
            if show_y_grid {
                for &ny in y_norms {
                    let y = ny * h;
                    segs.push((Vec3::new(-hw, y, z_val), Vec3::new(hw, y, z_val), 0.0055, white));
                }
            }
            if show_x_grid {
                for &nx in x_norms {
                    let x = (nx - 0.5) * box_size.width;
                    segs.push((Vec3::new(x, 0.0, z_val), Vec3::new(x, h, z_val), 0.0050, white));
                }
            }
            // 左右两根竖棱 + 顶棱
            segs.push((Vec3::new(-hw, 0.0, z_val), Vec3::new(-hw, h, z_val), 0.0085, white));
            segs.push((Vec3::new(hw, 0.0, z_val), Vec3::new(hw, h, z_val), 0.0085, white));
            let m = scene.add_mesh(build_line_beams_mesh(&segs));
            let n = scene.add_mesh_node(name, m, grid_mat, Transform3D::IDENTITY);
            scene.set_cast_shadows(n, false);
            n
        };

        let build_x_wall = |x_val: f32, name: &str| -> NodeId {
            let mut segs = Vec::new();
            if show_y_grid {
                for &ny in y_norms {
                    let y = ny * h;
                    segs.push((Vec3::new(x_val, y, -hd), Vec3::new(x_val, y, hd), 0.0055, white));
                }
            }
            if show_z_grid {
                for &nz in z_norms {
                    let z = (nz - 0.5) * box_size.depth;
                    segs.push((Vec3::new(x_val, 0.0, z), Vec3::new(x_val, h, z), 0.0050, white));
                }
            }
            segs.push((Vec3::new(x_val, 0.0, -hd), Vec3::new(x_val, h, -hd), 0.0085, white));
            segs.push((Vec3::new(x_val, 0.0, hd), Vec3::new(x_val, h, hd), 0.0085, white));
            let m = scene.add_mesh(build_line_beams_mesh(&segs));
            let n = scene.add_mesh_node(name, m, grid_mat, Transform3D::IDENTITY);
            scene.set_cast_shadows(n, false);
            n
        };

        let wall_neg_z = build_z_wall(-hd, "chart3d:wall-neg-z");
        let wall_pos_z = build_z_wall(hd, "chart3d:wall-pos-z");
        let wall_neg_x = build_x_wall(-hw, "chart3d:wall-neg-x");
        let wall_pos_x = build_x_wall(hw, "chart3d:wall-pos-x");

        let walls = Self {
            floor_plate_mat,
            grid_mat,
            edge_mat,
            wall_neg_z,
            wall_pos_z,
            wall_neg_x,
            wall_pos_x,
        };
        walls.update_visibility(scene, Vec3::new(4.0, 3.0, 4.0));
        walls
    }

    /// 按当前相机位置自动翻转背面网格墙可见性。
    pub fn update_visibility(&self, scene: &Scene3D, cam_pos: Vec3) {
        scene.set_visible(self.wall_neg_z, cam_pos.z >= 0.0);
        scene.set_visible(self.wall_pos_z, cam_pos.z < 0.0);
        scene.set_visible(self.wall_neg_x, cam_pos.x >= 0.0);
        scene.set_visible(self.wall_pos_x, cam_pos.x < 0.0);
    }

    /// 按明暗主题同步底板与网格线材质颜色。
    pub fn sync_theme(&self, scene: &Scene3D, dark: bool) {
        let plate = floor_plate_mat3d(dark);
        let grid = grid_line_mat3d(dark, false);
        let edge = grid_line_mat3d(dark, true);
        scene.update_material3d(self.floor_plate_mat, |m| *m = plate);
        scene.update_material3d(self.grid_mat, |m| *m = grid);
        scene.update_material3d(self.edge_mat, |m| *m = edge);
    }
}

fn floor_plate_mat3d(dark: bool) -> Material3D {
    let c = if dark { Color::hex(0x1e1e20) } else { Color::hex(0xfafbfc) };
    let mut m = Material3D::standard(c);
    m.metallic = 0.0;
    m.roughness = 0.94;
    m.reflectance = 0.18;
    m
}

fn grid_line_mat3d(dark: bool, strong: bool) -> Material3D {
    let c = match (dark, strong) {
        (true, true) => Color::hex(0x46464a),
        (true, false) => Color::hex(0x2f2f33),
        (false, true) => Color::hex(0xb8c0cc),
        (false, false) => Color::hex(0xdce1e9),
    };
    let mut m = Material3D::standard(c);
    m.unlit = true;
    m.double_sided = true;
    m
}

/// 构造精致微倒角单元柱体网格（范围 `x ∈ [-0.5, 0.5], y ∈ [0, 1], z ∈ [-0.5, 0.5]`），
/// 顶面与四棱带柔和倒角，可在棚拍光照下呈现清晰立体的微高光棱线。
pub(crate) fn build_beveled_bar_mesh(bevel: f32) -> MeshData {
    let b = bevel.clamp(0.0, 0.22);
    if b <= 1e-4 {
        let mut m = MeshData::box_mesh(1.0, 1.0, 1.0);
        for v in &mut m.vertices {
            v.position[1] += 0.5;
        }
        m.recompute_normals_and_tangents();
        return m;
    }
    let outer = 0.5_f32;
    let inner = outer - b;
    let y0 = 0.0_f32;
    let y1 = (1.0 - b * 0.65).max(0.5);
    let y2 = 1.0_f32;

    // 8 边形倒角轮廓（逆时针，绕 +Y）
    let ring = |r: f32, c: f32, y: f32| -> [[f32; 3]; 8] {
        [
            [-c, y, r],
            [c, y, r],
            [r, y, c],
            [r, y, -c],
            [c, y, -r],
            [-c, y, -r],
            [-r, y, -c],
            [-r, y, c],
        ]
    };

    let bot = ring(outer, inner, y0);
    let mid = ring(outer, inner, y1);
    let top = ring(inner, (inner - b * 0.4).max(0.05), y2);

    let mut vertices = Vec::with_capacity(96);
    let mut indices = Vec::with_capacity(144);

    let mut push_quad = |a: [f32; 3], b_pt: [f32; 3], c: [f32; 3], d: [f32; 3]| {
        let pa = Vec3::from(a);
        let pb = Vec3::from(b_pt);
        let pc = Vec3::from(c);
        let n = (pb - pa).cross(pc - pa).normalize_or_zero();
        let norm = if n.length_squared() > 0.5 { n.to_array() } else { [0.0, 1.0, 0.0] };
        let base = vertices.len() as u32;
        vertices.push(Vertex3D::new(a, norm, [0.0, 1.0]));
        vertices.push(Vertex3D::new(b_pt, norm, [1.0, 1.0]));
        vertices.push(Vertex3D::new(c, norm, [1.0, 0.0]));
        vertices.push(Vertex3D::new(d, norm, [0.0, 0.0]));
        indices.extend_from_slice(&[base, base + 1, base + 2, base, base + 2, base + 3]);
    };

    for i in 0..8 {
        let next = (i + 1) % 8;
        // 垂直主体侧面
        push_quad(bot[i], bot[next], mid[next], mid[i]);
        // 顶部柔和斜切倒角带
        push_quad(mid[i], mid[next], top[next], top[i]);
    }

    // 顶面与底面扇形封盖
    let top_center = vertices.len() as u32;
    vertices.push(Vertex3D::new([0.0, y2, 0.0], [0.0, 1.0, 0.0], [0.5, 0.5]));
    for p in &top {
        vertices.push(Vertex3D::new(*p, [0.0, 1.0, 0.0], [p[0] + 0.5, p[2] + 0.5]));
    }
    for i in 0..8u32 {
        let next = (i + 1) % 8;
        indices.extend_from_slice(&[top_center, top_center + 1 + i, top_center + 1 + next]);
    }

    let bot_center = vertices.len() as u32;
    vertices.push(Vertex3D::new([0.0, y0, 0.0], [0.0, -1.0, 0.0], [0.5, 0.5]));
    for p in &bot {
        vertices.push(Vertex3D::new(*p, [0.0, -1.0, 0.0], [p[0] + 0.5, p[2] + 0.5]));
    }
    for i in 0..8u32 {
        let next = (i + 1) % 8;
        indices.extend_from_slice(&[bot_center, bot_center + 1 + next, bot_center + 1 + i]);
    }

    MeshData::new(vertices, indices)
}

/// 将任意数量的三维细线段 `(起点, 终点, 半宽, 线性顶点色)` 合并打包为单个轻量四棱柱网格（零闪烁抗锯齿）。
pub(crate) fn build_line_beams_mesh(segments: &[(Vec3, Vec3, f32, [f32; 4])]) -> MeshData {
    let mut vertices = Vec::with_capacity(segments.len() * 16);
    let mut indices = Vec::with_capacity(segments.len() * 24);

    for &(a, b, half_w, color) in segments {
        let dir = b - a;
        let len = dir.length();
        if len <= 1e-5 {
            continue;
        }
        let fwd = dir / len;
        let up_ref = if fwd.y.abs() < 0.92 { Vec3::Y } else { Vec3::X };
        let side = fwd.cross(up_ref).normalize_or_zero() * half_w;
        let up = side.cross(fwd).normalize_or_zero() * half_w;

        let ring_a = [a - side - up, a + side - up, a + side + up, a - side + up];
        let ring_b = [b - side - up, b + side - up, b + side + up, b - side + up];

        for i in 0..4 {
            let next = (i + 1) % 4;
            let p0 = ring_a[i];
            let p1 = ring_a[next];
            let p2 = ring_b[next];
            let p3 = ring_b[i];
            let n = (p1 - p0).cross(p2 - p0).normalize_or_zero();
            let norm = if n.length_squared() > 0.5 { n.to_array() } else { [0.0, 1.0, 0.0] };
            let base = vertices.len() as u32;
            vertices.push(Vertex3D::new(p0.to_array(), norm, [0.0, 0.0]).with_color(color));
            vertices.push(Vertex3D::new(p1.to_array(), norm, [1.0, 0.0]).with_color(color));
            vertices.push(Vertex3D::new(p2.to_array(), norm, [1.0, 1.0]).with_color(color));
            vertices.push(Vertex3D::new(p3.to_array(), norm, [0.0, 1.0]).with_color(color));
            indices.extend_from_slice(&[base, base + 1, base + 2, base, base + 2, base + 3]);
        }
    }

    MeshData::new(vertices, indices)
}

/// 采用平行输运（Bishop 标架）沿任意三维折线构造零扭曲平滑管状网格（带逐顶点渐变色与两端封盖）。
pub(crate) fn build_tube_mesh(
    points: &[Vec3],
    colors: &[[f32; 4]],
    radius: f32,
    radial_segments: u32,
) -> MeshData {
    if points.len() < 2 {
        return MeshData::new(Vec::new(), Vec::new());
    }
    let segs = radial_segments.max(6) as usize;
    let n_pts = points.len();

    // 1. 计算每个采样点的切向量
    let mut tangents = Vec::with_capacity(n_pts);
    for i in 0..n_pts {
        let t = if i == 0 {
            points[1] - points[0]
        } else if i + 1 == n_pts {
            points[i] - points[i - 1]
        } else {
            (points[i + 1] - points[i]).normalize_or_zero() + (points[i] - points[i - 1]).normalize_or_zero()
        };
        let unit = t.normalize_or_zero();
        tangents.push(if unit.length_squared() > 0.5 { unit } else { Vec3::X });
    }

    // 2. 平行输运初始正交标架，避免曲线竖直穿过 Y 轴时出现翻转扭结
    let mut normals = Vec::with_capacity(n_pts);
    let mut binormals = Vec::with_capacity(n_pts);
    let ref_axis = if tangents[0].y.abs() < 0.9 { Vec3::Y } else { Vec3::X };
    let mut cur_n = tangents[0].cross(ref_axis).normalize_or_zero();
    if cur_n.length_squared() < 0.5 {
        cur_n = Vec3::Z;
    }
    let mut cur_b = tangents[0].cross(cur_n).normalize_or_zero();
    normals.push(cur_n);
    binormals.push(cur_b);

    for i in 1..n_pts {
        let prev_t = tangents[i - 1];
        let next_t = tangents[i];
        let axis = prev_t.cross(next_t);
        let sin_a = axis.length();
        if sin_a > 1e-5 {
            let cos_a = prev_t.dot(next_t).clamp(-1.0, 1.0);
            let angle = sin_a.atan2(cos_a);
            let q = Quat::from_axis_angle(axis / sin_a, angle);
            cur_n = q.rotate_vec3(cur_n).normalize_or_zero();
        }
        // 正交化防浮点漂移
        cur_n = (cur_n - next_t * cur_n.dot(next_t)).normalize_or_zero();
        if cur_n.length_squared() < 0.5 {
            cur_n = normals[i - 1];
        }
        cur_b = next_t.cross(cur_n).normalize_or_zero();
        normals.push(cur_n);
        binormals.push(cur_b);
    }

    let mut vertices = Vec::with_capacity(n_pts * (segs + 1) + (segs + 2) * 2);
    let mut indices = Vec::with_capacity((n_pts - 1) * segs * 6 + segs * 6);

    for i in 0..n_pts {
        let p = points[i];
        let n_vec = normals[i];
        let b_vec = binormals[i];
        let col = colors.get(i).copied().unwrap_or([1.0, 1.0, 1.0, 1.0]);
        let v_coord = i as f32 / (n_pts - 1) as f32;
        for s in 0..=segs {
            let u = s as f32 / segs as f32;
            let theta = u * TAU;
            let (st, ct) = theta.sin_cos();
            let radial = (n_vec * ct + b_vec * st).normalize_or_zero();
            let pos = p + radial * radius;
            vertices.push(Vertex3D::new(pos.to_array(), radial.to_array(), [u, v_coord]).with_color(col));
        }
    }

    let stride = (segs + 1) as u32;
    for i in 0..(n_pts as u32 - 1) {
        let r0 = i * stride;
        let r1 = (i + 1) * stride;
        for s in 0..(segs as u32) {
            let a = r0 + s;
            let b = a + 1;
            let c = r1 + s;
            let d = c + 1;
            // 右手系外法线（(b - a) × (c - a) = +radial）
            indices.extend_from_slice(&[a, b, c, b, d, c]);
        }
    }

    // 起止两端封盖圆盘
    for (idx, flip) in [(0usize, true), (n_pts - 1, false)] {
        let p = points[idx];
        let cap_n = if flip { -tangents[idx] } else { tangents[idx] };
        let col = colors.get(idx).copied().unwrap_or([1.0, 1.0, 1.0, 1.0]);
        let center_id = vertices.len() as u32;
        vertices.push(Vertex3D::new(p.to_array(), cap_n.to_array(), [0.5, 0.5]).with_color(col));
        let ring_base = vertices.len() as u32;
        for s in 0..=segs {
            let theta = (s as f32 / segs as f32) * TAU;
            let (st, ct) = theta.sin_cos();
            let radial = normals[idx] * ct + binormals[idx] * st;
            vertices.push(
                Vertex3D::new((p + radial * radius).to_array(), cap_n.to_array(), [0.5 + 0.5 * ct, 0.5 + 0.5 * st])
                    .with_color(col),
            );
        }
        for s in 0..(segs as u32) {
            if flip {
                indices.extend_from_slice(&[center_id, ring_base + s, ring_base + s + 1]);
            } else {
                indices.extend_from_slice(&[center_id, ring_base + s + 1, ring_base + s]);
            }
        }
    }

    MeshData::new(vertices, indices)
}

/// 三维 Catmull-Rom 样条细分，用于平滑 3D 空间曲线与轨迹。
pub(crate) fn catmull_rom_3d(
    points: &[Vec3],
    colors: &[[f32; 4]],
    subdivisions: usize,
) -> (Vec<Vec3>, Vec<[f32; 4]>) {
    if points.len() < 3 || subdivisions <= 1 {
        return (points.to_vec(), colors.to_vec());
    }
    let n = points.len();
    let mut out_pts = Vec::with_capacity((n - 1) * subdivisions + 1);
    let mut out_cols = Vec::with_capacity((n - 1) * subdivisions + 1);

    for i in 0..(n - 1) {
        let p0 = points[i.saturating_sub(1)];
        let p1 = points[i];
        let p2 = points[i + 1];
        let p3 = points[(i + 2).min(n - 1)];
        let c1 = colors.get(i).copied().unwrap_or([1.0; 4]);
        let c2 = colors.get(i + 1).copied().unwrap_or(c1);

        let steps = if i + 2 == n { subdivisions + 1 } else { subdivisions };
        for s in 0..steps {
            let t = (s as f32) / (subdivisions as f32);
            let t2 = t * t;
            let t3 = t2 * t;
            let pos = (p1 * 2.0
                + (p2 - p0) * t
                + (p0 * 2.0 - p1 * 5.0 + p2 * 4.0 - p3) * t2
                + (-p0 + p1 * 3.0 - p2 * 3.0 + p3) * t3)
                * 0.5;
            let col = [
                c1[0] + (c2[0] - c1[0]) * t,
                c1[1] + (c2[1] - c1[1]) * t,
                c1[2] + (c2[2] - c1[2]) * t,
                c1[3] + (c2[3] - c1[3]) * t,
            ];
            out_pts.push(pos);
            out_cols.push(col);
        }
    }
    (out_pts, out_cols)
}

/// 求解单轴线性比例尺并生成归一化刻度列表（`0.0..=1.0`）。
pub(crate) fn resolve_numeric_axis(
    data_min: f64,
    data_max: f64,
    cfg: &Axis3DOptions,
    include_zero: bool,
) -> (LinearScale, Vec<Tick3D>) {
    let mut lo = cfg.min.unwrap_or(data_min);
    let mut hi = cfg.max.unwrap_or(data_max);
    if !lo.is_finite() || !hi.is_finite() {
        lo = 0.0;
        hi = 1.0;
    }
    if include_zero && cfg.min.is_none() && lo > 0.0 {
        lo = 0.0;
    }
    if include_zero && cfg.max.is_none() && hi < 0.0 {
        hi = 0.0;
    }
    if (hi - lo).abs() < 1e-9 {
        lo -= 1.0;
        hi += 1.0;
    }
    let base = LinearScale::new((lo, hi), (0.0, 1.0));
    let count = cfg.tick_count.unwrap_or(5);
    let scale = if cfg.min.is_some() && cfg.max.is_some() {
        base
    } else {
        base.nice(count, include_zero)
    };
    let raw_ticks = scale.ticks(count);
    let ticks = raw_ticks
        .into_iter()
        .map(|t| Tick3D {
            norm: scale.map(t.value).clamp(0.0, 1.0),
            label: cfg.format_value(t.value),
        })
        .collect();
    (scale, ticks)
}

/// 将类目名称列表转为等距居中归一化刻度（适用于 3D 柱状矩阵 X/Z 轴）。
pub(crate) fn category_ticks(labels: &[String]) -> Vec<Tick3D> {
    let n = labels.len().max(1);
    labels
        .iter()
        .enumerate()
        .map(|(i, label)| Tick3D {
            norm: ((i as f32) + 0.5) / (n as f32),
            label: label.clone(),
        })
        .collect()
}

/// 3D 坐标轴标签与标题描述，供公共视口壳层通过 3D 世界坐标锚定清晰 2D 矢量文字。
pub(crate) struct AxesLabels3D {
    pub x_ticks: Vec<Tick3D>,
    pub y_ticks: Vec<Tick3D>,
    pub z_ticks: Vec<Tick3D>,
    pub x_title: Option<String>,
    pub y_title: Option<String>,
    pub z_title: Option<String>,
}

/// 连续 Oklab 色阶图例配置（用于 3D 柱状矩阵 / 3D 曲面高度色条）。
#[derive(Clone)]
pub(crate) struct ColorBarSpec {
    pub scale: ColorScale,
    pub min_label: String,
    pub max_label: String,
    pub title: Option<String>,
}

/// 3D 世界坐标锚定的自定义 2D 浮标（供地球城市标注、3D 饼图百分比等无箱体图型使用）。
pub(crate) struct Anchor3D {
    pub world_pos: Box<dyn Fn() -> Option<Vec3>>,
    pub content: Element,
}

/// 悬停射线命中转换为标准 `ChartHover` 数据的回调类型。
pub(crate) type HoverHitFn = Rc<dyn Fn(Option<PickHit>, [f32; 2]) -> Option<ChartHover>>;

/// 单击射线命中回调类型。
pub(crate) type ClickHitFn = Rc<dyn Fn(Option<PickHit>)>;

/// 每帧场景状态/主题扩展同步回调类型。
pub(crate) type SceneSyncFn = Rc<dyn Fn(&Scene3D, bool)>;

/// 自定义舞台底色解析回调类型。
pub(crate) type StageBgFn = Rc<dyn Fn(bool) -> Color>;

/// 拖拽交互态变更通知回调（用于暂停/恢复自动旋转等动效）。
pub(crate) type DragStateFn = Rc<dyn Fn(bool)>;

/// 渲染线程 120Hz 独立每帧动效回调 `(scene, camera, dt, elapsed) -> keep_animating`。
pub(crate) type FrameAnimFn = Box<dyn FnMut(&Scene3D, &OrbitCamera, f32, f32) -> bool + Send>;

/// 通用 3D 图表外壳配置（标题、图例、色条、工具条、自定义浮卡、BVH 悬停/点击解析回调）。
pub(crate) struct Chart3DShellConfig {
    pub state: Chart3DState,
    pub box_size: BoxSize3D,
    pub walls: Option<AxesWalls3D>,
    pub labels: Option<AxesLabels3D>,
    pub extra_anchors: Vec<Anchor3D>,
    pub title: Option<String>,
    pub subtitle: Option<String>,
    pub legend_entries: Vec<LegendEntry>,
    pub legend_position: LegendPosition,
    pub colorbar: Option<ColorBarSpec>,
    pub show_toolbar: bool,
    pub continuous: bool,
    pub surface_handle: Option<GpuSurfaceHandle>,
    pub auto_studio_env: bool,
    pub stage_bg: Option<StageBgFn>,
    pub tooltip_view: Option<TooltipViewFn>,
    pub tooltip_style: Style,
    pub root_style: Option<Style>,
    pub height: f32,
    pub on_hover_hit: HoverHitFn,
    pub on_click_hit: Option<ClickHitFn>,
    pub on_drag_state: Option<DragStateFn>,
    pub on_frame: Option<FrameAnimFn>,
    pub extra_sync: Option<SceneSyncFn>,
}

/// 装配统一风格的 3D 图表视图外壳（头部标题/图例 + 棚拍 3D 视口 + 2D 锚定刻度 + 视角工具条 + 智能避障 Tooltip）。
pub(crate) fn build_chart3d_shell(cfg: Chart3DShellConfig) -> Element {
    let state = cfg.state;
    let scene = state.scene();
    let camera = state.camera();
    let box_size = cfg.box_size;
    let (hw, h, hd) = (box_size.width * 0.5, box_size.height, box_size.depth * 0.5);

    let handle = cfg.surface_handle.unwrap_or_default();
    let walls = cfg.walls;
    let walls_for_frame = cfg.walls;
    let extra_sync = cfg.extra_sync;
    let auto_studio_env = cfg.auto_studio_env;
    let cam_for_sync = camera.clone();
    let last_dark = Rc::new(std::cell::Cell::new(palette().background.is_dark()));
    let mut user_on_frame = cfg.on_frame;

    let mut vp = viewport_3d(scene.clone(), camera.clone())
        .handle(handle.clone())
        .continuous(cfg.continuous)
        .auto_theme(false)
        .on_frame(move |sc, cam, dt, elapsed| {
            let keep = user_on_frame.as_mut().is_some_and(|f| f(sc, cam, dt, elapsed));
            if let Some(w) = walls_for_frame {
                w.update_visibility(sc, cam.snapshot().position);
            }
            keep
        })
        .sync(move |sc| {
            let _ = aureole::theme::theme();
            let dark = palette().background.is_dark() || aureole::appearance() == Appearance::Dark;
            if last_dark.get() != dark {
                last_dark.set(dark);
                if auto_studio_env {
                    apply_chart3d_studio_environment(sc, dark);
                }
                if let Some(ref w) = walls {
                    w.sync_theme(sc, dark);
                }
            }
            if let Some(ref w) = walls {
                let snap = cam_for_sync.snapshot();
                w.update_visibility(sc, snap.position);
            }
            if let Some(ref f) = extra_sync {
                f(sc, dark);
            }
        });

    if let Some(on_click) = cfg.on_click_hit {
        vp = vp.on_pick(move |hit| on_click(hit));
    }

    // 绑定 3D 世界坐标锚定的 2D 清晰刻度文字与轴标题（随视角旋转自动切到面向相机的前景边；纯展示不挡 3D 拖拽与拾取）
    let tick_el = |label: String, strong: bool| -> Element {
        let size = if strong { 11.0 } else { 10.0 };
        text(label)
            .font_size(size)
            .font_weight(if strong { 600.0 } else { 400.0 })
            .tabular_numbers(true)
            .max_lines(1)
            .color(move || {
                let p = ChartPalette::from_theme();
                if strong { p.text } else { p.label }
            })
            .translation(-14.0, -7.0)
            .hit_test(HitTest::None)
            .into_element()
    };

    if let Some(labels) = cfg.labels {
        for tick in labels.x_ticks {
            let cam_c = camera.clone();
            let nx = tick.norm;
            vp = vp.anchor(
                move || {
                    let pos = cam_c.snapshot().position;
                    let z = if pos.z >= 0.0 { hd + 0.30 } else { -hd - 0.30 };
                    Vec3::new((nx - 0.5) * box_size.width, -0.12, z)
                },
                tick_el(tick.label, false),
            );
        }

        for tick in labels.z_ticks {
            let cam_c = camera.clone();
            let nz = tick.norm;
            vp = vp.anchor(
                move || {
                    let pos = cam_c.snapshot().position;
                    let x = if pos.x >= 0.0 { hw + 0.32 } else { -hw - 0.32 };
                    Vec3::new(x, -0.12, (nz - 0.5) * box_size.depth)
                },
                tick_el(tick.label, false),
            );
        }

        for tick in labels.y_ticks {
            let cam_c = camera.clone();
            let ny = tick.norm;
            vp = vp.anchor(
                move || {
                    let snap = cam_c.snapshot();
                    let (cx, cz, left) = leftmost_vertical_corner(&snap, hw, hd);
                    let y_nudge = if ny < 0.02 { 0.07 } else { 0.0 };
                    Vec3::new(cx, ny * h + y_nudge, cz) + left * 0.40
                },
                tick_el(tick.label, false),
            );
        }

        if let Some(x_title) = labels.x_title {
            let cam_c = camera.clone();
            vp = vp.anchor(
                move || {
                    let pos = cam_c.snapshot().position;
                    let z = if pos.z >= 0.0 { hd + 0.82 } else { -hd - 0.82 };
                    Vec3::new(0.0, -0.16, z)
                },
                tick_el(x_title, true),
            );
        }
        if let Some(z_title) = labels.z_title {
            let cam_c = camera.clone();
            vp = vp.anchor(
                move || {
                    let pos = cam_c.snapshot().position;
                    let x = if pos.x >= 0.0 { hw + 0.86 } else { -hw - 0.86 };
                    Vec3::new(x, -0.16, 0.0)
                },
                tick_el(z_title, true),
            );
        }
        if let Some(y_title) = labels.y_title {
            let cam_c = camera.clone();
            vp = vp.anchor(
                move || {
                    let snap = cam_c.snapshot();
                    let (cx, cz, left) = leftmost_vertical_corner(&snap, hw, hd);
                    Vec3::new(cx, h + 0.32, cz) + left * 0.30
                },
                tick_el(y_title, true),
            );
        }
    }

    for extra in cfg.extra_anchors {
        vp = vp.anchor_opt(extra.world_pos, extra.content);
    }

    // 顶部右上角极简视角预设浮标（透视 / 等轴 / 俯视 / 重置）
    if cfg.show_toolbar {
        vp = vp.overlay(build_camera_toolbar(state, handle.clone()));
    }

    // 右下角连续色阶标尺（如有）
    if let Some(cb) = cfg.colorbar {
        vp = vp.overlay(build_colorbar_overlay(cb));
    }

    // 复用 2D 图表的 120Hz 智能避障悬停 Tooltip 层
    let handle_tt = handle.clone();
    let tooltip_layer = build_tooltip_layer(
        move || state.hover.get(),
        move || {
            let sz = handle_tt.logical_size();
            if sz[0] > 1.0 && sz[1] > 1.0 { sz } else { [640.0, cfg.height] }
        },
        cfg.tooltip_style,
        cfg.tooltip_view,
        true,
    );
    vp = vp.overlay(tooltip_layer);

    // 悬停 BVH 射线拾取（拖拽旋转期间自动让路并收起 Tooltip，避免遮挡操作）
    let hover_scene = scene.clone();
    let hover_cam = camera.clone();
    let hover_handle = handle.clone();
    let on_hover_down = Rc::clone(&cfg.on_hover_hit);
    let on_hover_leave = Rc::clone(&cfg.on_hover_hit);
    let on_hover_hit = cfg.on_hover_hit;
    let drag_down = cfg.on_drag_state.clone();
    let drag_up = cfg.on_drag_state.clone();
    let drag_cancel = cfg.on_drag_state.clone();
    let drag_leave = cfg.on_drag_state;

    let vp_el = vp
        .full_size(true)
        .on_pointer_down(move |_: &PointerEvent| {
            state.hover.set(None);
            let _ = on_hover_down(None, [0.0, 0.0]);
            if let Some(ref cb) = drag_down {
                cb(true);
            }
        })
        .on_pointer_up(move |_: &PointerEvent| {
            if let Some(ref cb) = drag_up {
                cb(false);
            }
        })
        .on_pointer_cancel(move |_: &PointerEvent| {
            if let Some(ref cb) = drag_cancel {
                cb(false);
            }
        })
        .on_pointer_move(move |e: &PointerEvent| {
            if !e.buttons.is_empty() {
                if state.hover.get_untracked().is_some() {
                    state.hover.set(None);
                }
                return;
            }
            let sz = hover_handle.logical_size();
            if sz[0] <= 1.0 || sz[1] <= 1.0 {
                return;
            }
            let snap = hover_cam.snapshot();
            let ray = snap.screen_to_ray(Vec2::new(e.position[0], e.position[1]), sz);
            let hit = hover_scene.pick_ray(ray);
            let next_hover = on_hover_hit(hit, e.position);
            state.hover.set(next_hover);
        })
        .on_pointer_leave(move |_: &PointerEvent| {
            state.hover.set(None);
            let _ = on_hover_leave(None, [0.0, 0.0]);
            if let Some(ref cb) = drag_leave {
                cb(false);
            }
        });

    let stage_bg = cfg.stage_bg;
    let stage = rect()
        .name("charts3d:stage")
        .full_width(true)
        .height(cfg.height)
        .clip(true)
        .background(move || {
            let _ = aureole::theme::theme();
            let p = palette();
            let dark = p.background.is_dark() || aureole::appearance() == Appearance::Dark;
            if let Some(ref f) = stage_bg {
                f(dark)
            } else if p.surface.0[3] > 0 {
                p.surface
            } else if dark {
                Color::hex(0x181818)
            } else {
                Color::WHITE
            }
        })
        .radius(move || {
            let m = reactive_metrics();
            if m.panel_radius > 0.0 { m.panel_radius.min(10.0) } else { 0.0 }
        })
        .child(vp_el);

    let mut root = column().name("charts3d:root").full_width(true).style(&parts::ROOT.style());

    let has_header = cfg.title.is_some() || cfg.subtitle.is_some();
    let has_legend = !cfg.legend_entries.is_empty() && cfg.legend_position != LegendPosition::None;

    if has_header || (has_legend && cfg.legend_position == LegendPosition::Top) {
        let mut header = column().style(&parts::HEADER.style()).full_width(true);
        if let Some(t) = cfg.title {
            header = header.child(text(t).style(&parts::TITLE.style()));
        }
        if let Some(st) = cfg.subtitle {
            header = header.child(text(st).style(&parts::SUBTITLE.style()));
        }
        if has_legend && cfg.legend_position == LegendPosition::Top {
            header = header.child(build_legend_for_3d(&cfg.legend_entries, state));
        }
        root = root.child(header);
    }

    root = root.child(stage);

    if has_legend && cfg.legend_position == LegendPosition::Bottom {
        root = root.child(build_legend_for_3d(&cfg.legend_entries, state));
    }

    if let Some(rs) = &cfg.root_style {
        root = root.style(rs);
    }
    root
}

fn build_legend_for_3d(entries: &[LegendEntry], state: Chart3DState) -> Element {
    let base: Vec<(usize, String, Color)> = entries.iter().map(|e| (e.index, e.name.clone(), e.color)).collect();
    let hover_sig = signal(None::<usize>);
    build_legend(
        move || {
            base.iter()
                .map(|(index, name, color)| LegendEntry {
                    index: *index,
                    name: name.clone(),
                    color: *color,
                    visible: !state.is_series_hidden(*index),
                })
                .collect()
        },
        Style::new(),
        Style::new(),
        move |idx| state.toggle_series(idx),
        move |idx| hover_sig.set(idx),
    )
}

/// 找出当前视角下投影到屏幕最左侧的竖直箱体棱角及其纯水平向左偏移向量，保证 Y 轴刻度不与底边刻度碰撞。
fn leftmost_vertical_corner(cam: &Camera3D, hw: f32, hd: f32) -> (f32, f32, Vec3) {
    let forward = (cam.target - cam.position).normalize_or_zero();
    let right = forward.cross(Vec3::Y).normalize_or_zero();
    let left = if right.length_squared() > 0.25 { -right } else { Vec3::new(-1.0, 0.0, 0.0) };
    let corners = [(-hw, -hd), (hw, -hd), (-hw, hd), (hw, hd)];
    let mut best = (-hw, hd);
    let mut min_dot = f32::INFINITY;
    for (cx, cz) in corners {
        let d = Vec3::new(cx, 0.0, cz).dot(right);
        if d < min_dot {
            min_dot = d;
            best = (cx, cz);
        }
    }
    (best.0, best.1, left)
}

/// 视口右上角紧凑克制的视角预设胶囊（透视 / 等轴 / 俯视 / 重置）。
fn build_camera_toolbar(state: Chart3DState, handle: GpuSurfaceHandle) -> Element {
    let wake = move |h: &GpuSurfaceHandle| {
        h.set_continuous(true);
        h.request_redraw();
    };
    let pill_btn = move |label: &'static str, name: &'static str, on_click: Box<dyn Fn()>| -> Element {
        let st = Style::new()
            .background(Color::TRANSPARENT)
            .hovered(|s| {
                s.background(|| {
                    if palette().background.is_dark() {
                        Color::rgba(255, 255, 255, 0.10)
                    } else {
                        Color::rgba(15, 23, 42, 0.07)
                    }
                })
            });
        rect()
            .name(name)
            .height(22)
            .padding_x(7)
            .radius(5)
            .align(Align::Center)
            .justify(Justify::Center)
            .cursor(Cursor::Pointer)
            .style(&st)
            .on_pointer_down(|e: &PointerEvent| e.stop_propagation())
            .on_click(move |e: &ClickEvent| {
                e.stop_propagation();
                on_click();
            })
            .child(
                text(label)
                    .font_size(11.0)
                    .color(|| ChartPalette::from_theme().label),
            )
    };

    let h1 = handle.clone();
    let h2 = handle.clone();
    let h3 = handle.clone();
    let h4 = handle;

    let toolbar_bg = move || {
        if palette().background.is_dark() {
            Color::rgba(28, 28, 30, 0.82)
        } else {
            Color::rgba(255, 255, 255, 0.86)
        }
    };
    let toolbar_border = move || {
        if palette().background.is_dark() {
            Color::rgba(255, 255, 255, 0.10)
        } else {
            Color::rgba(15, 23, 42, 0.09)
        }
    };

    row()
        .name("charts3d:toolbar")
        .inset_right(px(10))
        .inset_top(px(10))
        .stack_order(15)
        .padding(3)
        .gap(2)
        .radius(8)
        .background(toolbar_bg)
        .border(1.0, toolbar_border)
        .on_pointer_down(|e: &PointerEvent| e.stop_propagation())
        .child(pill_btn("透视", "charts3d:preset-persp", Box::new(move || {
            state.set_preset(ViewPreset::Perspective);
            wake(&h1);
        })))
        .child(pill_btn("等轴", "charts3d:preset-iso", Box::new(move || {
            state.set_preset(ViewPreset::Isometric);
            wake(&h2);
        })))
        .child(pill_btn("俯视", "charts3d:preset-top", Box::new(move || {
            state.set_preset(ViewPreset::Top);
            wake(&h3);
        })))
        .child(pill_btn("重置", "charts3d:preset-reset", Box::new(move || {
            state.reset_camera();
            wake(&h4);
        })))
}

/// 视口右下角连续 Oklab 色阶标尺（展示低值 → 高值配色映射）。
fn build_colorbar_overlay(cb: ColorBarSpec) -> Element {
    let scale = cb.scale.clone();
    let grad_bar = canvas(move |cx| {
        let [w, h] = cx.size();
        if w <= 1.0 || h <= 1.0 {
            return;
        }
        let steps = 28usize;
        let seg_w = w / (steps as f32);
        for i in 0..steps {
            let t = (i as f32 + 0.5) / (steps as f32);
            let col = scale.sample(t);
            cx.fill_rect((i as f32) * seg_w, 0.0, seg_w + 0.6, h, col);
        }
    })
    .size(104, 8)
    .radius(4)
    .clip(true);

    let bg = move || {
        if palette().background.is_dark() {
            Color::rgba(28, 28, 30, 0.78)
        } else {
            Color::rgba(255, 255, 255, 0.82)
        }
    };
    let border = move || {
        if palette().background.is_dark() {
            Color::rgba(255, 255, 255, 0.08)
        } else {
            Color::rgba(15, 23, 42, 0.08)
        }
    };

    let mut card = column()
        .name("charts3d:colorbar")
        .inset_right(px(10))
        .inset_bottom(px(10))
        .stack_order(14)
        .padding_x(8)
        .padding_y(6)
        .gap(4)
        .radius(7)
        .background(bg)
        .border(1.0, border)
        .hit_test(HitTest::None);

    if let Some(title) = cb.title {
        card = card.child(text(title).font_size(10.0).color(|| ChartPalette::from_theme().label));
    }

    card.child(
        row()
            .align(Align::Center)
            .gap(6)
            .child(text(cb.min_label).font_size(10.0).tabular_numbers(true).color(|| ChartPalette::from_theme().label))
            .child(grad_bar)
            .child(text(cb.max_label).font_size(10.0).tabular_numbers(true).color(|| ChartPalette::from_theme().label)),
    )
}

/// 将 `Color` 转为线性 RGBA（便于实例颜色与逐顶点颜色直接复用）。
#[inline]
pub(crate) fn to_linear(color: Color) -> [f32; 4] {
    color_to_linear_rgba(color)
}

/// 缎面质感图表实体 PBR 材质（高光柔和不刺眼，同时保留立体边缘层次）。
pub(crate) fn satin_chart_mat3d(base_color: Color, double_sided: bool) -> Material3D {
    let mut m = Material3D::standard(base_color);
    m.metallic = 0.04;
    m.roughness = 0.36;
    m.reflectance = 0.45;
    m.clearcoat = 0.14;
    m.clearcoat_roughness = 0.28;
    m.double_sided = double_sided;
    m
}

/// 构造将 `+Y` 单位轴精确旋转对齐到目标单位向量 `dir` 的无奇异四元数。
pub(crate) fn quat_from_y_to(dir: Vec3) -> Quat {
    let d = dir.normalize_or_zero();
    if d.length_squared() < 0.25 {
        return Quat::IDENTITY;
    }
    let dot = Vec3::Y.dot(d).clamp(-1.0, 1.0);
    if dot > 0.999_95 {
        return Quat::IDENTITY;
    }
    if dot < -0.999_95 {
        return Quat::from_axis_angle(Vec3::X, std::f32::consts::PI);
    }
    let axis = Vec3::Y.cross(d).normalize_or_zero();
    Quat::from_axis_angle(axis, dot.acos())
}

/// 构造沿 `+Y` 方向（`y ∈ [0, 1]`）的流线型三维单位锥箭网格（圆柱箭杆 + 圆锥箭头），用于向量场单次实例化渲染。
pub(crate) fn build_arrow_mesh() -> MeshData {
    let segs = 14usize;
    let shaft_r = 0.058_f32;
    let head_r = 0.165_f32;
    let head_y = 0.64_f32;
    let tip_y = 1.0_f32;

    let mut vertices = Vec::with_capacity(segs * 10);
    let mut indices = Vec::with_capacity(segs * 18);

    // 1. 圆柱箭杆（y = 0..head_y）
    let shaft_base = vertices.len() as u32;
    for s in 0..=segs {
        let u = s as f32 / segs as f32;
        let (st, ct) = (u * TAU).sin_cos();
        let n = [ct, 0.0, st];
        vertices.push(Vertex3D::new([ct * shaft_r, 0.0, st * shaft_r], n, [u, 0.0]));
        vertices.push(Vertex3D::new([ct * shaft_r, head_y, st * shaft_r], n, [u, 1.0]));
    }
    for s in 0..(segs as u32) {
        let a = shaft_base + s * 2;
        let b = a + 1;
        let c = a + 2;
        let d = a + 3;
        // (b - a) = +Y, (c - a) = (-sin, 0, cos) => (+Y) × (+tangent) = +radial
        indices.extend_from_slice(&[a, b, d, a, d, c]);
    }

    // 2. 箭杆底面圆盘（-Y）
    let bot_c = vertices.len() as u32;
    vertices.push(Vertex3D::new([0.0, 0.0, 0.0], [0.0, -1.0, 0.0], [0.5, 0.5]));
    let bot_ring = vertices.len() as u32;
    for s in 0..=segs {
        let (st, ct) = ((s as f32 / segs as f32) * TAU).sin_cos();
        vertices.push(Vertex3D::new([ct * shaft_r, 0.0, st * shaft_r], [0.0, -1.0, 0.0], [0.5 + 0.5 * ct, 0.5 + 0.5 * st]));
    }
    for s in 0..(segs as u32) {
        indices.extend_from_slice(&[bot_c, bot_ring + s, bot_ring + s + 1]);
    }

    // 3. 箭头底座环形台阶（-Y，连接 shaft_r 到 head_r）
    let collar_base = vertices.len() as u32;
    for s in 0..=segs {
        let u = s as f32 / segs as f32;
        let (st, ct) = (u * TAU).sin_cos();
        vertices.push(Vertex3D::new([ct * shaft_r, head_y, st * shaft_r], [0.0, -1.0, 0.0], [u, 0.0]));
        vertices.push(Vertex3D::new([ct * head_r, head_y, st * head_r], [0.0, -1.0, 0.0], [u, 1.0]));
    }
    for s in 0..(segs as u32) {
        let a = collar_base + s * 2;
        let b = a + 1;
        let c = a + 2;
        let d = a + 3;
        indices.extend_from_slice(&[a, b, d, a, d, c]);
    }

    // 4. 圆锥箭头斜面（head_y..tip_y）
    let slope_h = tip_y - head_y;
    let cone_len = (head_r * head_r + slope_h * slope_h).sqrt();
    let ny = head_r / cone_len;
    let nr = slope_h / cone_len;
    for s in 0..segs {
        let th0 = (s as f32 / segs as f32) * TAU;
        let th1 = ((s + 1) as f32 / segs as f32) * TAU;
        let thm = (th0 + th1) * 0.5;
        let (s0, c0) = th0.sin_cos();
        let (s1, c1) = th1.sin_cos();
        let (sm, cm) = thm.sin_cos();
        let base = vertices.len() as u32;
        vertices.push(Vertex3D::new([c0 * head_r, head_y, s0 * head_r], [c0 * nr, ny, s0 * nr], [0.0, 0.0]));
        vertices.push(Vertex3D::new([0.0, tip_y, 0.0], [cm * nr, ny, sm * nr], [0.5, 1.0]));
        vertices.push(Vertex3D::new([c1 * head_r, head_y, s1 * head_r], [c1 * nr, ny, s1 * nr], [1.0, 0.0]));
        indices.extend_from_slice(&[base, base + 1, base + 2]);
    }

    MeshData::new(vertices, indices)
}

/// 构造带顶部微倒角的真实 3D 立体扇环体（支持实心饼图 `inner_r == 0` 与中空环形图 `inner_r > 0`），
/// 角度范围 `[start_angle, end_angle]` 按 XZ 平面顺时针展开（底面紧贴 `y = 0`）。
pub(crate) fn build_sector_prism_mesh(
    start_angle: f32,
    end_angle: f32,
    inner_r: f32,
    outer_r: f32,
    height: f32,
    bevel: f32,
    segments: usize,
) -> MeshData {
    let span = (end_angle - start_angle).max(0.01);
    let segs = segments.max(6);
    let h = height.max(0.05);
    let r_out = outer_r.max(0.15);
    let r_in = inner_r.clamp(0.0, (r_out - 0.08).max(0.0));
    let hollow = r_in > 1e-3;
    let b = bevel.clamp(0.0, ((r_out - r_in) * 0.25).min(h * 0.28));
    let y0 = 0.0_f32;
    let y1 = (h - b).max(0.02);
    let y2 = h;
    let top_out_r = (r_out - b).max(r_in + 0.02);
    let top_in_r = if hollow { (r_in + b).min(top_out_r - 0.01) } else { 0.0 };

    let mut vertices = Vec::with_capacity(segs * 24 + 48);
    let mut indices = Vec::with_capacity(segs * 36 + 72);

    fn push_quad_oriented(
        vertices: &mut Vec<Vertex3D>,
        indices: &mut Vec<u32>,
        p0: Vec3,
        p1: Vec3,
        p2: Vec3,
        p3: Vec3,
        expected_n: Vec3,
    ) {
        let mut n = (p1 - p0).cross(p2 - p0).normalize_or_zero();
        if n.length_squared() < 0.25 {
            n = expected_n.normalize_or_zero();
        }
        let flip = n.dot(expected_n) < 0.0;
        let norm = if flip { -n } else { n };
        let base = vertices.len() as u32;
        vertices.push(Vertex3D::new(p0.to_array(), norm.to_array(), [0.0, 0.0]));
        vertices.push(Vertex3D::new(p1.to_array(), norm.to_array(), [1.0, 0.0]));
        vertices.push(Vertex3D::new(p2.to_array(), norm.to_array(), [1.0, 1.0]));
        vertices.push(Vertex3D::new(p3.to_array(), norm.to_array(), [0.0, 1.0]));
        if flip {
            indices.extend_from_slice(&[base, base + 2, base + 1, base, base + 3, base + 2]);
        } else {
            indices.extend_from_slice(&[base, base + 1, base + 2, base, base + 2, base + 3]);
        }
    }

    fn push_smooth_strip(
        vertices: &mut Vec<Vertex3D>,
        indices: &mut Vec<u32>,
        pts_a: &[(Vec3, Vec3)],
        pts_b: &[(Vec3, Vec3)],
        expected_out_sign: f32,
    ) {
        let base = vertices.len() as u32;
        let n = pts_a.len();
        for i in 0..n {
            let u = i as f32 / (n - 1).max(1) as f32;
            vertices.push(Vertex3D::new(pts_a[i].0.to_array(), pts_a[i].1.to_array(), [u, 0.0]));
            vertices.push(Vertex3D::new(pts_b[i].0.to_array(), pts_b[i].1.to_array(), [u, 1.0]));
        }
        for i in 0..(n.saturating_sub(1) as u32) {
            let a = base + i * 2;
            let b_idx = a + 1;
            let c = a + 2;
            let d = a + 3;
            if expected_out_sign >= 0.0 {
                indices.extend_from_slice(&[a, b_idx, d, a, d, c]);
            } else {
                indices.extend_from_slice(&[a, d, b_idx, a, c, d]);
            }
        }
    }

    let mut outer_bot = Vec::with_capacity(segs + 1);
    let mut outer_mid = Vec::with_capacity(segs + 1);
    let mut outer_bev_low = Vec::with_capacity(segs + 1);
    let mut outer_bev_top = Vec::with_capacity(segs + 1);

    let mut inner_bot = Vec::with_capacity(segs + 1);
    let mut inner_mid = Vec::with_capacity(segs + 1);
    let mut inner_bev_low = Vec::with_capacity(segs + 1);
    let mut inner_bev_top = Vec::with_capacity(segs + 1);

    for i in 0..=segs {
        let t = i as f32 / segs as f32;
        let th = start_angle + span * t;
        let (st, ct) = th.sin_cos();
        let rad = Vec3::new(ct, 0.0, st);
        let bev_out_n = (rad + Vec3::Y).normalize_or_zero();
        let bev_in_n = (-rad + Vec3::Y).normalize_or_zero();

        outer_bot.push((Vec3::new(ct * r_out, y0, st * r_out), rad));
        outer_mid.push((Vec3::new(ct * r_out, y1, st * r_out), rad));
        outer_bev_low.push((Vec3::new(ct * r_out, y1, st * r_out), bev_out_n));
        outer_bev_top.push((Vec3::new(ct * top_out_r, y2, st * top_out_r), bev_out_n));

        if hollow {
            inner_bot.push((Vec3::new(ct * r_in, y0, st * r_in), -rad));
            inner_mid.push((Vec3::new(ct * r_in, y1, st * r_in), -rad));
            inner_bev_low.push((Vec3::new(ct * r_in, y1, st * r_in), bev_in_n));
            inner_bev_top.push((Vec3::new(ct * top_in_r, y2, st * top_in_r), bev_in_n));
        }
    }

    // 1. 外弧壁与外顶倒角带
    push_smooth_strip(&mut vertices, &mut indices, &outer_bot, &outer_mid, 1.0);
    if b > 1e-4 {
        push_smooth_strip(&mut vertices, &mut indices, &outer_bev_low, &outer_bev_top, 1.0);
    }

    // 2. 内弧壁与内顶倒角带（环形图）
    if hollow {
        push_smooth_strip(&mut vertices, &mut indices, &inner_bot, &inner_mid, -1.0);
        if b > 1e-4 {
            push_smooth_strip(&mut vertices, &mut indices, &inner_bev_low, &inner_bev_top, -1.0);
        }
    }

    // 3. 顶面 (+Y) 与底面 (-Y)
    if hollow {
        for i in 0..segs {
            let t0 = outer_bev_top[i].0;
            let t1 = outer_bev_top[i + 1].0;
            let i0 = inner_bev_top[i].0;
            let i1 = inner_bev_top[i + 1].0;
            push_quad_oriented(&mut vertices, &mut indices, i0, i1, t1, t0, Vec3::Y);

            let bo0 = outer_bot[i].0;
            let bo1 = outer_bot[i + 1].0;
            let bi0 = inner_bot[i].0;
            let bi1 = inner_bot[i + 1].0;
            push_quad_oriented(&mut vertices, &mut indices, bi0, bo0, bo1, bi1, -Vec3::Y);
        }
    } else {
        let top_c = vertices.len() as u32;
        vertices.push(Vertex3D::new([0.0, y2, 0.0], [0.0, 1.0, 0.0], [0.5, 0.5]));
        let top_ring = vertices.len() as u32;
        for &(p, _) in &outer_bev_top {
            vertices.push(Vertex3D::new(p.to_array(), [0.0, 1.0, 0.0], [0.5 + p.x / (2.0 * r_out), 0.5 + p.z / (2.0 * r_out)]));
        }
        for i in 0..(segs as u32) {
            indices.extend_from_slice(&[top_c, top_ring + i + 1, top_ring + i]);
        }

        let bot_c = vertices.len() as u32;
        vertices.push(Vertex3D::new([0.0, y0, 0.0], [0.0, -1.0, 0.0], [0.5, 0.5]));
        let bot_ring = vertices.len() as u32;
        for &(p, _) in &outer_bot {
            vertices.push(Vertex3D::new(p.to_array(), [0.0, -1.0, 0.0], [0.5 + p.x / (2.0 * r_out), 0.5 + p.z / (2.0 * r_out)]));
        }
        for i in 0..(segs as u32) {
            indices.extend_from_slice(&[bot_c, bot_ring + i, bot_ring + i + 1]);
        }
    }

    // 4. 起止两侧径向端壁（若为整圆 360° 扇区则省略）
    if span < TAU - 0.002 {
        for (th, dir_sign) in [(start_angle, -1.0_f32), (end_angle, 1.0_f32)] {
            let (st, ct) = th.sin_cos();
            let cap_n = Vec3::new(-st, 0.0, ct) * dir_sign;
            let p_in_bot = Vec3::new(ct * r_in, y0, st * r_in);
            let p_out_bot = Vec3::new(ct * r_out, y0, st * r_out);
            let p_out_mid = Vec3::new(ct * r_out, y1, st * r_out);
            let p_in_mid = Vec3::new(ct * r_in, y1, st * r_in);
            push_quad_oriented(&mut vertices, &mut indices, p_in_bot, p_out_bot, p_out_mid, p_in_mid, cap_n);
            if b > 1e-4 {
                let p_out_top = Vec3::new(ct * top_out_r, y2, st * top_out_r);
                let p_in_top = Vec3::new(ct * top_in_r, y2, st * top_in_r);
                push_quad_oriented(&mut vertices, &mut indices, p_in_mid, p_out_mid, p_out_top, p_in_top, cap_n);
            }
        }
    }

    MeshData::new(vertices, indices)
}
