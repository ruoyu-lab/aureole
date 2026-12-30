//! 3D 凹凸地形地球 / 球面飞线与数据光柱图（[`Globe3DChart`] / [`globe_3d`]）：
//! 内置纯 Rust 高精度三维物理地形置换球体（真实隆起的大陆架与喜马拉雅/安第斯/落基/阿尔卑斯等立体山脉）、
//! 3D 球面分形无接缝海岸线 SDF、1024×512 三通道 PBR 贴图套件（高程地貌反照率 + 切线空间物理法线 + 海陆粗糙度）、
//! 柔和大气边缘光晕、大圆高空飞线与 120Hz 渲染线程离手独立驱动的彗尾流光脉冲与轻柔自转、
//! 沿球面法向紧贴地形表面竖起的 GPU 实例化数据柱与背面自动隐退的 2D 清晰城市锚标。

use std::cell::Cell;
use std::collections::HashMap;
use std::f32::consts::{PI, TAU};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use aureole::prelude::*;
use aureole::theme::palette;
use aureole::Appearance;
use aureole_3d::prelude::*;

use crate::chart3d::core::{
    Anchor3D, BoxSize3D, Chart3DShellConfig, Chart3DState, ClickHitFn, ColorBarSpec, DragStateFn, FrameAnimFn,
    HoverHitFn, SceneSyncFn, build_beveled_bar_mesh, build_chart3d_shell, build_tube_mesh, quat_from_y_to,
    satin_chart_mat3d,
};
use crate::color_scale::ColorScale;
use crate::legend::LegendPosition;
use crate::parts::ChartPalette;
use crate::scale::format_compact_number;
use crate::state::{ChartHover, ChartHoverItem};
use crate::tooltip::TooltipViewFn;

/// 3D 地球表面的单个经纬度数据标点 / 光柱条目。
#[derive(Clone, Debug, PartialEq)]
pub struct GlobePoint {
    /// 纬度（`-90.0..=90.0`，北纬为正）。
    pub lat: f64,
    /// 经度（`-180.0..=180.0`，东经为正）。
    pub lon: f64,
    /// 数值（决定柱体高度与 Oklab 色阶颜色）。
    pub value: f64,
    /// 城市或节点名称（用于 2D 锚标与悬停提示）。
    pub label: Option<String>,
    /// 可选自定义颜色（未设置时由色阶或主题色映射）。
    pub color: Option<Color>,
    /// 是否在地球正面显示 2D 清晰城市锚标（默认当 `label` 非空时显示）。
    pub show_label: bool,
}

impl GlobePoint {
    /// 按纬度、经度与数值构造地球标点。
    pub fn new(lat: f64, lon: f64, value: f64) -> Self {
        Self { lat, lon, value, label: None, color: None, show_label: false }
    }

    /// 设置城市/节点名称并默认开启正面 2D 锚标。
    pub fn label(mut self, label: impl Into<String>) -> Self {
        self.label = Some(label.into());
        self.show_label = true;
        self
    }

    /// 设置自定义颜色。
    pub fn color(mut self, color: Color) -> Self {
        self.color = Some(color);
        self
    }

    /// 显式控制是否显示 2D 城市锚标。
    pub fn show_label(mut self, show: bool) -> Self {
        self.show_label = show;
        self
    }
}

/// 3D 地球上的单条跨地域大圆飞线弧（起点经纬度 → 终点经纬度）。
#[derive(Clone, Debug, PartialEq)]
pub struct GlobeArc {
    /// 起点 `(lat, lon)`。
    pub from: (f64, f64),
    /// 终点 `(lat, lon)`。
    pub to: (f64, f64),
    /// 流量/权重数值（用于悬停读数与色阶映射）。
    pub value: f64,
    /// 航线或链路名称（如 `"上海 → 法兰克福"`）。
    pub label: Option<String>,
    /// 可选自定义颜色。
    pub color: Option<Color>,
    /// 可选自定义最高拱高系数（默认随球面跨度自动推导）。
    pub altitude: Option<f32>,
}

impl GlobeArc {
    /// 按起止经纬度与数值构造 3D 球面飞线。
    pub fn new(from: (f64, f64), to: (f64, f64), value: f64) -> Self {
        Self { from, to, value, label: None, color: None, altitude: None }
    }

    /// 设置飞线名称。
    pub fn label(mut self, label: impl Into<String>) -> Self {
        self.label = Some(label.into());
        self
    }

    /// 设置自定义飞线颜色。
    pub fn color(mut self, color: Color) -> Self {
        self.color = Some(color);
        self
    }

    /// 显式设定飞线拱高（世界单位）。
    pub fn altitude(mut self, altitude: f32) -> Self {
        self.altitude = Some(altitude.max(0.08));
        self
    }
}

/// 求解后的单个地球标点几何结果。
#[derive(Clone, Debug)]
pub struct SolvedGlobePoint {
    /// 原始数据索引。
    pub index: usize,
    /// `(lat, lon)` 坐标。
    pub lat_lon: (f64, f64),
    /// 原始数值。
    pub value: f64,
    /// 单位球面外法线方向。
    pub normal: Vec3,
    /// 柱底在球面上的世界坐标。
    pub surface_pos: Vec3,
    /// 柱顶世界坐标。
    pub tip_pos: Vec3,
    /// 柱体法向伸出高度。
    pub height: f32,
    /// 柱体横截面宽度。
    pub width: f32,
    /// 实例颜色。
    pub color: Color,
    /// 标签文字。
    pub label: Option<String>,
    /// 是否显示 2D 锚标。
    pub show_label: bool,
}

/// 求解后的单条球面飞线轨迹结果。
#[derive(Clone, Debug)]
pub struct SolvedGlobeArc {
    /// 原始飞线索引。
    pub index: usize,
    /// 起止经纬度。
    pub from: (f64, f64),
    /// 终点经纬度。
    pub to: (f64, f64),
    /// 流量数值。
    pub value: f64,
    /// 沿大圆弧均匀采样的 3D 轨迹点（供静态管线与 120Hz 流光脉冲复用）。
    pub path: Vec<Vec3>,
    /// 对应每个采样点的线性颜色。
    pub path_colors: Vec<[f32; 4]>,
    /// 主色。
    pub color: Color,
    /// 标签文字。
    pub label: Option<String>,
}

/// [`solve_globe3d`] 的完整无头球面求解结果。
#[derive(Clone, Debug)]
pub struct Globe3DLayout {
    /// 地球半径。
    pub radius: f32,
    /// 全部求解后的地球数据柱。
    pub points: Vec<SolvedGlobePoint>,
    /// 全部求解后的大圆飞线。
    pub arcs: Vec<SolvedGlobeArc>,
    /// 数值范围 `(min, max)`。
    pub value_range: (f64, f64),
}

/// 将经纬度 `(lat, lon)`（角度制，北纬/东经为正）映射为与 `MeshData::sphere` UV 严格对齐的单位球面向量。
#[inline]
pub fn lat_lon_to_unit_vec(lat_deg: f64, lon_deg: f64) -> Vec3 {
    let phi = (90.0 - lat_deg.clamp(-90.0, 90.0)).to_radians() as f32;
    let theta = (180.0 - lon_deg).to_radians() as f32;
    let (sp, cp) = phi.sin_cos();
    let (st, ct) = theta.sin_cos();
    Vec3::new(sp * ct, cp, sp * st)
}

/// 无头求解 3D 地球标点法向光柱与大圆飞线几何。
pub fn solve_globe3d(
    points: &[GlobePoint],
    arcs: &[GlobeArc],
    radius: f32,
    max_spike_height: f32,
    color_scale: &ColorScale,
) -> Globe3DLayout {
    solve_globe3d_with_relief(points, arcs, radius, max_spike_height, color_scale, None, 0.0)
}

fn solve_globe3d_with_relief(
    points: &[GlobePoint],
    arcs: &[GlobeArc],
    radius: f32,
    max_spike_height: f32,
    color_scale: &ColorScale,
    terrain: Option<&EarthTerrain>,
    relief_scale: f32,
) -> Globe3DLayout {
    let r = radius.max(0.6);
    let max_h = max_spike_height.clamp(0.15, r * 0.9);
    let (mut v_min, mut v_max) = (f64::INFINITY, f64::NEG_INFINITY);
    for p in points {
        if p.value.is_finite() {
            v_min = v_min.min(p.value);
            v_max = v_max.max(p.value);
        }
    }
    for a in arcs {
        if a.value.is_finite() {
            v_min = v_min.min(a.value);
            v_max = v_max.max(a.value);
        }
    }
    if !v_min.is_finite() {
        v_min = 0.0;
        v_max = 1.0;
    }
    let span = (v_max - v_min).max(1e-9);
    let surface_r = |lat: f64, lon: f64| -> f32 {
        let lift = terrain.map_or(0.0, |t| t.sample_displacement(lat as f32, lon as f32) * r * relief_scale);
        r + lift
    };

    let solved_points: Vec<SolvedGlobePoint> = points
        .iter()
        .enumerate()
        .map(|(i, p)| {
            let normal = lat_lon_to_unit_vec(p.lat, p.lon);
            let t = ((p.value - v_min) / span).clamp(0.0, 1.0) as f32;
            let h = 0.08 + t * (max_h - 0.08);
            let width = (r * 0.025).clamp(0.032, 0.064);
            let sr = surface_r(p.lat, p.lon);
            let surface_pos = normal * (sr - 0.008);
            let tip_pos = normal * (sr + h);
            let color = p.color.unwrap_or_else(|| color_scale.sample(0.22 + t * 0.78));
            SolvedGlobePoint {
                index: i,
                lat_lon: (p.lat, p.lon),
                value: p.value,
                normal,
                surface_pos,
                tip_pos,
                height: h,
                width,
                color,
                label: p.label.clone(),
                show_label: p.show_label && p.label.is_some(),
            }
        })
        .collect();

    let arc_samples = 48usize;
    let solved_arcs: Vec<SolvedGlobeArc> = arcs
        .iter()
        .enumerate()
        .map(|(i, a)| {
            let n0 = lat_lon_to_unit_vec(a.from.0, a.from.1);
            let n1 = lat_lon_to_unit_vec(a.to.0, a.to.1);
            let sr0 = surface_r(a.from.0, a.from.1);
            let sr1 = surface_r(a.to.0, a.to.1);
            let dot = n0.dot(n1).clamp(-1.0, 1.0);
            let omega = dot.acos();
            let sin_o = omega.sin();
            let auto_alt = (r * 0.13 + (omega / PI) * r * 0.34).clamp(0.18, r * 0.48);
            let alt = a.altitude.unwrap_or(auto_alt);
            let t_val = ((a.value - v_min) / span).clamp(0.0, 1.0) as f32;
            let main_col = a.color.unwrap_or_else(|| color_scale.sample(0.55 + t_val * 0.43));
            let start_col = a.color.unwrap_or_else(|| color_scale.sample(0.68));
            let end_col = a.color.unwrap_or_else(|| color_scale.sample(0.98));

            let fallback_axis = if n0.y.abs() < 0.9 { Vec3::Y } else { Vec3::X };
            let ortho = n0.cross(fallback_axis).normalize_or_zero();

            let mut path = Vec::with_capacity(arc_samples + 1);
            let mut path_colors = Vec::with_capacity(arc_samples + 1);
            for s in 0..=arc_samples {
                let u = s as f32 / arc_samples as f32;
                let dir = if sin_o > 1e-4 {
                    (n0 * ((1.0 - u) * omega).sin() + n1 * (u * omega).sin()) / sin_o
                } else if dot < 0.0 {
                    let ang = u * PI;
                    n0 * ang.cos() + ortho * ang.sin()
                } else {
                    n0.lerp(n1, u).normalize_or_zero()
                };
                let base_r = sr0 + (sr1 - sr0) * u;
                let lift = (u * PI).sin().powf(0.86) * alt;
                path.push(dir.normalize_or_zero() * (base_r + 0.008 + lift));
                let c0 = start_col.to_linear();
                let c1 = end_col.to_linear();
                let col = if a.color.is_some() {
                    let bright = 0.85 + 0.25 * (u * PI).sin();
                    let base = main_col.to_linear();
                    [base[0] * bright, base[1] * bright, base[2] * bright, 1.0]
                } else {
                    [
                        c0[0] + (c1[0] - c0[0]) * u,
                        c0[1] + (c1[1] - c0[1]) * u,
                        c0[2] + (c1[2] - c0[2]) * u,
                        1.0,
                    ]
                };
                path_colors.push(col);
            }

            SolvedGlobeArc {
                index: i,
                from: a.from,
                to: a.to,
                value: a.value,
                path,
                path_colors,
                color: main_col,
                label: a.label.clone(),
            }
        })
        .collect();

    Globe3DLayout { radius: r, points: solved_points, arcs: solved_arcs, value_range: (v_min, v_max) }
}

type GlobeSelectFn = Rc<dyn Fn(usize, &GlobePoint)>;

/// 3D 凹凸地形地球 / 球面飞线与数据光柱图构建器，实现 [`View`] 与 [`ElementMethods`]。
pub struct Globe3DChart {
    points: Vec<GlobePoint>,
    arcs: Vec<GlobeArc>,
    title: Option<String>,
    subtitle: Option<String>,
    value_title: Option<String>,
    unit: String,
    color_scale: Option<ColorScale>,
    radius: f32,
    relief_scale: f32,
    max_spike_height: f32,
    arc_radius: f32,
    auto_rotate: bool,
    animate_pulses: bool,
    show_clouds: bool,
    show_atmosphere: bool,
    show_toolbar: bool,
    show_colorbar: bool,
    height: f32,
    state: Option<Chart3DState>,
    tooltip_view: Option<TooltipViewFn>,
    tooltip_style: Style,
    root_style: Option<Style>,
    on_select: Option<GlobeSelectFn>,
    after: Vec<Box<dyn FnOnce(Element) -> Element>>,
}

/// 构造 3D 凹凸地形地球 / 球面飞线图构建器。
pub fn globe_3d() -> Globe3DChart {
    Globe3DChart::new()
}

impl Globe3DChart {
    /// 创建默认 3D 凹凸地球图构建器。
    pub fn new() -> Self {
        Self {
            points: Vec::new(),
            arcs: Vec::new(),
            title: None,
            subtitle: None,
            value_title: None,
            unit: String::new(),
            color_scale: None,
            radius: 1.85,
            relief_scale: 0.068,
            max_spike_height: 0.64,
            arc_radius: 0.015,
            auto_rotate: true,
            animate_pulses: true,
            show_clouds: true,
            show_atmosphere: true,
            show_toolbar: true,
            show_colorbar: true,
            height: 460.0,
            state: None,
            tooltip_view: None,
            tooltip_style: Style::new(),
            root_style: None,
            on_select: None,
            after: Vec::new(),
        }
    }

    /// 批量设置地球表面标点与数据柱。
    pub fn points(mut self, points: impl Into<Vec<GlobePoint>>) -> Self {
        self.points = points.into();
        self
    }

    /// 追加单个地球标点。
    pub fn point(mut self, point: GlobePoint) -> Self {
        self.points.push(point);
        self
    }

    /// 批量设置球面大圆飞线弧。
    pub fn arcs(mut self, arcs: impl Into<Vec<GlobeArc>>) -> Self {
        self.arcs = arcs.into();
        self
    }

    /// 追加单条球面飞线弧。
    pub fn arc(mut self, arc: GlobeArc) -> Self {
        self.arcs.push(arc);
        self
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

    /// 设置指标名称与单位（用于色条与悬停读数）。
    pub fn value_label(mut self, title: impl Into<String>, unit: impl Into<String>) -> Self {
        self.value_title = Some(title.into());
        self.unit = unit.into();
        self
    }

    /// 设置连续 Oklab 色阶（默认采用热力渐变）。
    pub fn color_scale(mut self, scale: ColorScale) -> Self {
        self.color_scale = Some(scale);
        self
    }

    /// 设置地球基础海平面半径（默认 `1.85`）。
    pub fn radius(mut self, radius: f32) -> Self {
        self.radius = radius.clamp(0.8, 3.6);
        self
    }

    /// 设置真实三维地形起伏幅度比例（占地球半径比例，默认 `0.068`，设为 `0.0` 切回纯平滑球体）。
    pub fn relief_scale(mut self, scale: f32) -> Self {
        self.relief_scale = scale.clamp(0.0, 0.14);
        self
    }

    /// 设置数据柱最大法向伸出高度（默认 `0.64`）。
    pub fn max_spike_height(mut self, height: f32) -> Self {
        self.max_spike_height = height.clamp(0.15, 1.6);
        self
    }

    /// 设置飞线管径半径（默认 `0.015`）。
    pub fn arc_radius(mut self, radius: f32) -> Self {
        self.arc_radius = radius.clamp(0.008, 0.05);
        self
    }

    /// 开关离手自动慢速自转（鼠标拖拽时自动暂停，松手自动恢复，默认 `true`）。
    pub fn auto_rotate(mut self, enabled: bool) -> Self {
        self.auto_rotate = enabled;
        self
    }

    /// 开关沿飞线循环飞行的 120Hz 彗尾流光脉冲（默认 `true`）。
    pub fn animate_pulses(mut self, enabled: bool) -> Self {
        self.animate_pulses = enabled;
        self
    }

    /// 开关独立漂移的 3D 半透明云层球壳（默认 `true`）。
    pub fn show_clouds(mut self, show: bool) -> Self {
        self.show_clouds = show;
        self
    }

    /// 开关外层柔和大气边缘光晕壳层（默认 `true`）。
    pub fn show_atmosphere(mut self, show: bool) -> Self {
        self.show_atmosphere = show;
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

    /// 设置 3D 视口逻辑高度（默认 `460.0`）。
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

    /// 注册单击选中地球标点回调。
    pub fn on_select(mut self, f: impl Fn(usize, &GlobePoint) + 'static) -> Self {
        self.on_select = Some(Rc::new(f));
        self
    }

    /// 构建 3D 凹凸地球图元素。
    pub fn build(self) -> Element {
        let dark = palette().background.is_dark() || aureole::appearance() == Appearance::Dark;
        let scale = self.color_scale.unwrap_or_else(ColorScale::thermal);

        // 1. 生成高分辨率球面分形海岸线 + 真实山脉高程场（供 3D 置换网格、法线贴图、粗糙度贴图与光柱底座共享）
        let terrain = EarthTerrain::generate(1024, 512);
        let layout = solve_globe3d_with_relief(
            &self.points,
            &self.arcs,
            self.radius,
            self.max_spike_height,
            &scale,
            Some(&terrain),
            self.relief_scale,
        );

        // 默认面向东经 ~115°（亚太核心居中：中国/喜马拉雅/日本/东南亚/澳洲立体山脉与欧亚飞线完整入画）
        let dist = (self.radius * 3.55).max(6.4);
        let default_yaw = 0.44_f32;
        let default_pitch = 0.28_f32;
        let state = self
            .state
            .unwrap_or_else(|| Chart3DState::with_orbit(Vec3::ZERO, default_yaw, default_pitch, dist));
        state.set_default_orbit(Vec3::ZERO, default_yaw, default_pitch, dist);
        let scene = state.scene();
        apply_globe_environment(&scene, dark);

        // 2. 构建真实三维物理凹凸置换地球网格（160×88 高密经纬网格 + 真实几何法线与切线）
        let light_tex = scene.add_texture(terrain.build_albedo_texture(false));
        let dark_tex = scene.add_texture(terrain.build_albedo_texture(true));
        let normal_tex = scene.add_texture(terrain.build_normal_texture());
        let mr_tex = scene.add_texture(terrain.build_metallic_roughness_texture());
        let globe_mat = scene.add_material3d(globe_surface_mat3d(
            if dark { dark_tex } else { light_tex },
            normal_tex,
            mr_tex,
            dark,
        ));
        let globe_mesh = scene.add_mesh(build_relief_earth_mesh(self.radius, 160, 88, &terrain, self.relief_scale));
        let globe_node = scene.add_mesh_node("charts3d:globe-body", globe_mesh, globe_mat, Transform3D::IDENTITY);
        scene.set_cast_shadows(globe_node, false);

        // 3. 独立漂移的 3D 半透明云层球壳（在山脉之上轻轻飘移，为活地球注入真实空气感与视差层次）
        let cloud_node_opt = if self.show_clouds {
            let cloud_tex = scene.add_texture(generate_cloud_texture(768, 384));
            let cloud_mat = scene.add_material3d(cloud_layer_mat3d(cloud_tex, dark));
            let cloud_mesh = scene.add_mesh(MeshData::sphere(self.radius * (1.016 + self.relief_scale * 0.45), 64, 36));
            let node = scene.add_mesh_node("charts3d:globe-clouds", cloud_mesh, cloud_mat, Transform3D::IDENTITY);
            scene.set_cast_shadows(node, false);
            Some((node, cloud_mat, cloud_tex))
        } else {
            None
        };

        // 4. 柔和外层大气边缘光晕薄壳（紧贴地形轮廓，避免宽灰圈）
        let atmo_mat_opt = if self.show_atmosphere {
            let m = scene.add_material3d(atmosphere_mat3d(dark));
            let mesh = scene.add_mesh(MeshData::sphere(self.radius * (1.028 + self.relief_scale * 0.48), 48, 32));
            let node = scene.add_mesh_node("charts3d:globe-atmosphere", mesh, m, Transform3D::IDENTITY);
            scene.set_cast_shadows(node, false);
            Some(m)
        } else {
            None
        };

        // 4. 单次 GPU 实例化法向数据柱 + 贴地发光底环
        let spike_mat = scene.add_material3d(satin_chart_mat3d(Color::WHITE, false));
        let spike_mesh = scene.add_mesh(build_beveled_bar_mesh(0.18));
        let spike_node = scene.add_mesh_node("charts3d:globe-spikes", spike_mesh, spike_mat, Transform3D::IDENTITY);
        scene.set_cast_shadows(spike_node, false);
        let spike_insts: Vec<InstanceData> = layout
            .points
            .iter()
            .map(|p| {
                InstanceData::new(Transform3D {
                    translation: p.surface_pos,
                    rotation: quat_from_y_to(p.normal),
                    scale: Vec3::new(p.width, p.height, p.width),
                })
                .with_color(p.color.to_linear())
            })
            .collect();
        scene.set_node_instances(spike_node, spike_insts);

        let base_dot_mesh = scene.add_mesh(MeshData::cylinder(1.0, 0.25, 16));
        let base_dot_mat = scene.add_material3d(globe_glow_mat3d(dark));
        let base_dot_node =
            scene.add_mesh_node("charts3d:globe-dots", base_dot_mesh, base_dot_mat, Transform3D::IDENTITY);
        scene.set_cast_shadows(base_dot_node, false);
        let dot_insts: Vec<InstanceData> = layout
            .points
            .iter()
            .map(|p| {
                InstanceData::new(Transform3D {
                    translation: p.surface_pos + p.normal * 0.016,
                    rotation: quat_from_y_to(p.normal),
                    scale: Vec3::new(p.width * 1.25, 0.012, p.width * 1.25),
                })
                .with_color(p.color.to_linear())
            })
            .collect();
        scene.set_node_instances(base_dot_node, dot_insts);

        // 5. 球面大圆飞线管网（每条飞线独立节点支持精准 BVH 悬停）
        let arc_mat = scene.add_material3d(globe_arc_mat3d(dark));
        let mut arc_node_map: HashMap<NodeId, usize> = HashMap::new();
        for (ai, arc) in layout.arcs.iter().enumerate() {
            let mesh = scene.add_mesh(build_tube_mesh(&arc.path, &arc.path_colors, self.arc_radius, 10));
            let node = scene.add_mesh_node(format!("charts3d:globe-arc-{ai}"), mesh, arc_mat, Transform3D::IDENTITY);
            scene.set_cast_shadows(node, false);
            arc_node_map.insert(node, ai);
        }

        // 6. 沿飞线滑行的 120Hz 彗尾渐变流光脉冲（单次 GPU 实例化批次，由渲染线程 on_frame 独立驱动）
        let pulse_node_opt = if self.animate_pulses && !layout.arcs.is_empty() {
            let pulse_mat = scene.add_material3d(globe_glow_mat3d(dark));
            let pulse_mesh = scene.add_mesh(MeshData::sphere(1.0, 12, 8));
            let node = scene.add_mesh_node("charts3d:globe-pulses", pulse_mesh, pulse_mat, Transform3D::IDENTITY);
            scene.set_cast_shadows(node, false);
            let initial = build_comet_instances(&layout.arcs, 0.0, self.arc_radius);
            scene.set_node_instances(node, initial);
            Some((node, pulse_mat))
        } else {
            None
        };

        // 7. 2D 清晰城市锚标（实时检测相机方向，转至地球背面时自动平滑隐去，绝不穿透球体）
        let cam_for_anchors = state.camera();
        let mut extra_anchors = Vec::new();
        for pt in &layout.points {
            if !pt.show_label {
                continue;
            }
            let Some(ref lbl) = pt.label else { continue };
            let cam_c = cam_for_anchors.clone();
            let normal = pt.normal;
            let anchor_world = pt.tip_pos + pt.normal * 0.10;
            let lbl_text = lbl.clone();
            let dot_color = pt.color;
            extra_anchors.push(Anchor3D {
                world_pos: Box::new(move || {
                    let cam_dir = cam_c.snapshot().position.normalize_or_zero();
                    (normal.dot(cam_dir) > 0.14).then_some(anchor_world)
                }),
                content: row()
                    .align(Align::Center)
                    .gap(4)
                    .padding_x(5)
                    .padding_y(2)
                    .radius(if aureole::theme::is_unstyled() { 0 } else { 4 })
                    .background(move || {
                        if aureole::theme::is_unstyled() {
                            palette().surface
                        } else if palette().background.is_dark() || aureole::appearance() == Appearance::Dark {
                            Color::rgba(16, 20, 28, 0.78)
                        } else {
                            Color::rgba(255, 255, 255, 0.88)
                        }
                    })
                    .translation(-18.0, -10.0)
                    .hit_test(HitTest::None)
                    .child(rect().size(5, 5).radius(2.5).background(dot_color))
                    .child(
                        text(lbl_text)
                            .font_size(10.0)
                            .font_weight(500.0)
                            .max_lines(1)
                            .color(|| ChartPalette::from_theme().text),
                    )
                    .into_element(),
            });
        }

        // 8. 悬停与点击 BVH 拾取解析（同时支持数据柱与球面飞线）
        let pts_rc = Rc::new(layout.points);
        let arcs_arc = Arc::new(layout.arcs);
        let raw_pts_rc = Rc::new(self.points);
        let arc_map_rc = Rc::new(arc_node_map);
        let unit = self.unit;
        let value_title = self.value_title.clone().unwrap_or_else(|| "数值".to_owned());

        let pts_hover = Rc::clone(&pts_rc);
        let arcs_hover = Arc::clone(&arcs_arc);
        let unit_h = unit.clone();
        let val_title_h = value_title.clone();
        let on_hover_hit: HoverHitFn = Rc::new(move |hit, anchor| {
            let h = hit?;
            if h.node == spike_node || h.node == base_dot_node {
                let idx = h.instance?;
                let pt = pts_hover.get(idx)?;
                let title = pt
                    .label
                    .clone()
                    .unwrap_or_else(|| format!("{:.1}°, {:.1}°", pt.lat_lon.0, pt.lat_lon.1));
                let formatted = format!("{}{}", format_compact_number(pt.value), unit_h);
                return Some(ChartHover {
                    title,
                    x_value: pt.lat_lon.1,
                    anchor,
                    items: vec![ChartHoverItem {
                        series_index: 0,
                        name: val_title_h.clone(),
                        color: pt.color,
                        value: pt.value,
                        formatted_value: formatted,
                        point: anchor,
                        point_label: Some(format!("{:.1}°N, {:.1}°E", pt.lat_lon.0, pt.lat_lon.1)),
                    }],
                });
            }
            if let Some(&ai) = arc_map_rc.get(&h.node)
                && let Some(arc) = arcs_hover.get(ai)
            {
                let title = arc.label.clone().unwrap_or_else(|| format!("飞线 #{}", ai + 1));
                let formatted = format!("{}{}", format_compact_number(arc.value), unit_h);
                return Some(ChartHover {
                    title,
                    x_value: arc.value,
                    anchor,
                    items: vec![ChartHoverItem {
                        series_index: 1,
                        name: val_title_h.clone(),
                        color: arc.color,
                        value: arc.value,
                        formatted_value: formatted,
                        point: anchor,
                        point_label: None,
                    }],
                });
            }
            None
        });

        let on_select = self.on_select;
        let pts_click = Rc::clone(&pts_rc);
        let on_click_hit = Some(Rc::new(move |hit: Option<PickHit>| {
            if let Some(h) = hit
                && (h.node == spike_node || h.node == base_dot_node)
                && let Some(idx) = h.instance
                && let Some(pt) = pts_click.get(idx)
            {
                state.selected.set(Some(pt.index));
                if let Some(ref cb) = on_select
                    && let Some(raw) = raw_pts_rc.get(pt.index)
                {
                    cb(pt.index, raw);
                }
            } else {
                state.selected.set(None);
            }
        }) as ClickHitFn);

        // 9. 离手 120Hz 独立渲染线程动效：鼠标松开后自转与飞线彗尾流光持续丝滑运转，拖拽时瞬时让路
        let dragging = Arc::new(AtomicBool::new(false));
        let dragging_cb = Arc::clone(&dragging);
        let on_drag_state = Some(Rc::new(move |is_down: bool| {
            dragging_cb.store(is_down, Ordering::Relaxed);
        }) as DragStateFn);

        let pulse_node_id = pulse_node_opt.map(|(n, _)| n);
        let cloud_node_id = cloud_node_opt.map(|(n, _, _)| n);
        let arcs_frame = Arc::clone(&arcs_arc);
        let auto_rotate = self.auto_rotate;
        let arc_radius = self.arc_radius;
        let animate_any = auto_rotate || pulse_node_id.is_some();

        let on_frame: Option<FrameAnimFn> = if animate_any {
            let mut local_elapsed = 0.0_f32;
            Some(Box::new(move |sc, cam, dt, _time| {
                local_elapsed += dt;
                if let Some(p_node) = pulse_node_id {
                    sc.set_node_instances(p_node, build_comet_instances(&arcs_frame, local_elapsed, arc_radius));
                }
                if let Some(c_node) = cloud_node_id {
                    sc.set_transform(c_node, Transform3D::IDENTITY.with_rotation(Quat::from_axis_angle(Vec3::Y, local_elapsed * 0.022)));
                }
                if auto_rotate && !dragging.load(Ordering::Relaxed) && dt > 1e-6 {
                    cam.orbit(-dt * 0.14, 0.0);
                }
                true
            }))
        } else {
            None
        };

        // 主线程仅响应明暗主题切换并瞬切贴图与材质（平时零开销）
        let last_dark_sync = Rc::new(Cell::new(dark));
        let extra_sync: Option<SceneSyncFn> = Some(Rc::new(move |sc, is_dark| {
            if last_dark_sync.get() != is_dark {
                last_dark_sync.set(is_dark);
                apply_globe_environment(sc, is_dark);
                let g_mat = globe_surface_mat3d(
                    if is_dark { dark_tex } else { light_tex },
                    normal_tex,
                    mr_tex,
                    is_dark,
                );
                sc.update_material3d(globe_mat, |m| *m = g_mat);
                if let Some((_, c_mat, c_tex)) = cloud_node_opt {
                    let cm = cloud_layer_mat3d(c_tex, is_dark);
                    sc.update_material3d(c_mat, |m| *m = cm);
                }
                if let Some(a_mat) = atmo_mat_opt {
                    let am = atmosphere_mat3d(is_dark);
                    sc.update_material3d(a_mat, |m| *m = am);
                }
                let dm = globe_glow_mat3d(is_dark);
                sc.update_material3d(base_dot_mat, |m| *m = dm);
                let arm = globe_arc_mat3d(is_dark);
                sc.update_material3d(arc_mat, |m| *m = arm);
                if let Some((_, p_mat)) = pulse_node_opt {
                    let pm = globe_glow_mat3d(is_dark);
                    sc.update_material3d(p_mat, |m| *m = pm);
                }
            }
        }));

        let colorbar = self.show_colorbar.then(|| ColorBarSpec {
            scale,
            min_label: format!("{}{}", format_compact_number(layout.value_range.0), unit),
            max_label: format!("{}{}", format_compact_number(layout.value_range.1), unit),
            title: self.value_title,
        });

        let mut el = build_chart3d_shell(Chart3DShellConfig {
            state,
            box_size: BoxSize3D::default(),
            walls: None,
            labels: None,
            extra_anchors,
            title: self.title,
            subtitle: self.subtitle,
            legend_entries: Vec::new(),
            legend_position: LegendPosition::None,
            colorbar,
            show_toolbar: self.show_toolbar,
            continuous: animate_any,
            surface_handle: None,
            auto_studio_env: false,
            stage_bg: None,
            tooltip_view: self.tooltip_view,
            tooltip_style: self.tooltip_style,
            root_style: self.root_style,
            height: self.height,
            on_hover_hit,
            on_click_hit,
            on_drag_state,
            on_frame,
            extra_sync,
        });
        for f in self.after {
            el = f(el);
        }
        el
    }
}

impl Default for Globe3DChart {
    fn default() -> Self {
        Self::new()
    }
}

impl View for Globe3DChart {
    fn into_element(self) -> Element {
        self.build()
    }
}

impl ElementMethods for Globe3DChart {
    fn element(mut self, f: impl FnOnce(Element) -> Element + 'static) -> Self {
        self.after.push(Box::new(f));
        self
    }
}

/// 为 3D 凹凸地球定制低角度侧逆棚拍主光与柔和冷色轮廓补光，凸显山脉起伏、大陆架陡坎与明暗交界立体感。
fn apply_globe_environment(scene: &Scene3D, dark: bool) {
    scene.set_environment(|env| {
        env.backdrop = EnvironmentBackdrop::Transparent;
        env.dark_backdrop = dark;
        env.dark_studio_color = Color::hex(0x141821);
        env.light_studio_color = Color::WHITE;
        env.ibl_intensity = if dark { 0.85 } else { 0.96 };
        env.exposure = if dark { 1.12 } else { 1.06 };
        env.tone_mapping = ToneMapping::AgX;
        env.bloom = BloomOptions {
            enabled: dark,
            threshold: 1.30,
            intensity: if dark { 0.14 } else { 0.0 },
            soft_knee: 0.45,
        };
        env.ssao = SsaoOptions { enabled: true, radius: 0.18, intensity: if dark { 0.45 } else { 0.36 }, bias: 0.014 };
    });
    scene.set_grid(|g| {
        g.visible = false;
        g.shadow_catcher = false;
    });
    // 清朗微侧太阳主光，清晰刻画翠绿大陆、金色沙漠、雪峰与海面弧光
    scene.set_directional_light(Some(DirectionalLight {
        direction: Vec3::new(-0.70, -0.36, -0.62).normalize_or_zero(),
        color: [1.0, 0.99, 0.97],
        intensity: if dark { 3.05 } else { 2.95 },
        cast_shadows: false,
        shadow_distance: 10.0,
    }));
    scene.set_point_lights(vec![
        PointLight::new(Vec3::new(4.2, -1.6, -4.4), Color::hex(0x6eb8ff), if dark { 16.0 } else { 12.0 }, 18.0),
    ]);
}

fn globe_surface_mat3d(albedo_tex: TextureId, normal_tex: TextureId, mr_tex: TextureId, dark: bool) -> Material3D {
    let mut m = Material3D::standard(Color::WHITE);
    m.base_color_texture = Some(albedo_tex);
    m.normal_texture = Some(normal_tex);
    m.normal_scale = if dark { 1.95 } else { 1.85 };
    m.metallic_roughness_texture = Some(mr_tex);
    m.metallic = 1.0;
    m.roughness = 1.0;
    m.reflectance = 0.36;
    m.clearcoat = 0.0;
    m
}

fn cloud_layer_mat3d(cloud_tex: TextureId, dark: bool) -> Material3D {
    let tint = if dark { Color::rgba(220, 236, 255, 0.82) } else { Color::rgba(255, 255, 255, 0.90) };
    let mut m = Material3D::standard(tint);
    m.base_color_texture = Some(cloud_tex);
    m.alpha_mode = AlphaMode::Blend;
    m.metallic = 0.0;
    m.roughness = 0.95;
    m.reflectance = 0.1;
    m
}

fn atmosphere_mat3d(dark: bool) -> Material3D {
    let col = if dark { Color::rgba(56, 168, 255, 0.075) } else { Color::rgba(56, 156, 255, 0.055) };
    let mut m = Material3D::standard(col);
    m.alpha_mode = AlphaMode::Blend;
    m.unlit = true;
    m
}

fn globe_arc_mat3d(dark: bool) -> Material3D {
    let mut m = Material3D::standard(Color::WHITE);
    m.metallic = 0.04;
    m.roughness = 0.28;
    m.clearcoat = 0.16;
    m.unlit = dark;
    m
}

fn globe_glow_mat3d(dark: bool) -> Material3D {
    let mut m = Material3D::standard(if dark { Color::hex(0xfff6e5) } else { Color::WHITE });
    m.unlit = true;
    m
}

/// 生成每条飞线的彗尾渐变流光脉冲（2 组错相彗星，每组 1 颗亮核 + 3 颗渐小拖尾星点）。
fn build_comet_instances(arcs: &[SolvedGlobeArc], elapsed_s: f32, arc_radius: f32) -> Vec<InstanceData> {
    let tail_steps = 4usize;
    let mut out = Vec::with_capacity(arcs.len() * 2 * tail_steps);
    let head_r = (arc_radius * 2.35).clamp(0.028, 0.072);
    for (ai, arc) in arcs.iter().enumerate() {
        let n = arc.path.len();
        if n < 2 {
            continue;
        }
        let speed = 0.28 + ((ai % 4) as f32) * 0.045;
        let phase_base = (ai as f32) * 0.37;
        for comet in 0..2 {
            let head_u = (elapsed_s * speed + phase_base + (comet as f32) * 0.5).rem_euclid(1.0);
            for t_i in 0..tail_steps {
                let u = head_u - (t_i as f32) * 0.022;
                if u <= 0.0 || u >= 1.0 {
                    continue;
                }
                let f_idx = u * ((n - 1) as f32);
                let i0 = (f_idx.floor() as usize).min(n - 2);
                let frac = f_idx - i0 as f32;
                let pos = arc.path[i0].lerp(arc.path[i0 + 1], frac);
                let c0 = arc.path_colors[i0];
                let c1 = arc.path_colors[i0 + 1];
                let decay = 1.0 - (t_i as f32) / (tail_steps as f32);
                let boost = 0.72 + decay * 0.75;
                let col = [
                    ((c0[0] + (c1[0] - c0[0]) * frac) * boost).min(1.5),
                    ((c0[1] + (c1[1] - c0[1]) * frac) * boost).min(1.5),
                    ((c0[2] + (c1[2] - c0[2]) * frac) * boost).min(1.5),
                    1.0,
                ];
                let env = (u * PI).sin().powf(0.45);
                let sz = head_r * (0.38 + 0.62 * decay) * (0.65 + 0.42 * env);
                out.push(
                    InstanceData::new(Transform3D {
                        translation: pos,
                        rotation: Quat::IDENTITY,
                        scale: Vec3::splat(sz),
                    })
                    .with_color(col),
                );
            }
        }
    }
    out
}

/// 高分辨率纯 Rust 全球物理地形场（带分形海岸线 SDF 与真实世界山脉高程）。
struct EarthTerrain {
    w: usize,
    h: usize,
    /// 归一化陆地掩码与海岸过渡（`<= 0` 为海洋，`> 0` 为陆地深入程度）。
    sdf: Vec<f32>,
    /// 最终物理高程（`< 0` 为海底地形深度，`0..=1` 为陆地大陆架与山脉海拔）。
    elev: Vec<f32>,
}

impl EarthTerrain {
    fn generate(width: usize, height: usize) -> Self {
        let w = width.max(256);
        let h = height.max(128);
        let n = w * h;

        // 1. 基础精细大洲多边形栅格化（0 = 海洋, 1 = 陆地）
        let mut mask = vec![0u8; n];
        for py in 0..h {
            let v = (py as f32 + 0.5) / h as f32;
            let lat = 90.0 - v * 180.0;
            for px in 0..w {
                let u = (px as f32 + 0.5) / w as f32;
                let lon = 180.0 - u * 360.0;
                if is_earth_land(lat, lon) {
                    mask[py * w + px] = 1;
                }
            }
        }

        // 2. 双遍快速倒角距离场（< 4ms 计算全图到最近海岸线的像素距离，陆地正值、海洋负值）
        let max_d = 48.0_f32;
        let mut d_out = vec![max_d; n];
        let mut d_in = vec![max_d; n];
        for i in 0..n {
            if mask[i] != 0 {
                d_out[i] = 0.0;
            } else {
                d_in[i] = 0.0;
            }
        }
        chamfer_distance(&mut d_out, w, h);
        chamfer_distance(&mut d_in, w, h);

        // 3. 在 3D 单位球面上叠加多倍频分形 fBm 扰动，把多边形边缘雕琢成自然湾岬、半岛与群岛，同时叠加真实山脉隆起
        let mut sdf = vec![0.0_f32; n];
        let mut elev = vec![0.0_f32; n];
        let scale_px = (w as f32) / 512.0;

        for py in 0..h {
            let v = (py as f32 + 0.5) / h as f32;
            let lat = 90.0 - v * 180.0;
            let phi = v * PI;
            let (sp, cp) = phi.sin_cos();

            for px in 0..w {
                let u = (px as f32 + 0.5) / w as f32;
                let lon = 180.0 - u * 360.0;
                let theta = u * TAU;
                let (st, ct) = theta.sin_cos();
                let dir = Vec3::new(sp * ct, cp, sp * st);
                let idx = py * w + px;

                // 原始有符号距离（像素单位归一化到 512 基准宽度）
                let raw_sdf = (d_in[idx] - d_out[idx]) / scale_px;
                // 3D 球面分形扰动（零接缝、零极点拉伸），让海岸线拥有精细自然曲折
                let coast_warp = fbm3(dir * 7.5) * 3.1 + fbm3(dir * 18.0) * 1.45 + fbm3(dir * 42.0) * 0.55;
                let s = raw_sdf + coast_warp;
                sdf[idx] = s;

                if s > 0.0 {
                    // 陆地：陡峭清晰的大陆架台阶 + 丘陵微起伏 + 真实构造带山脉脊线
                    let shelf = smoothstep(0.0, 2.2, s) * 0.24;
                    let inland = smoothstep(0.0, 14.0, s);
                    let macro_hills = (fbm3(dir * 6.0) * 0.5 + 0.5) * 0.14 * inland;
                    let ridge_detail = ridged_fbm3(dir * 15.0);
                    let fine_crag = ridged_fbm3(dir * 34.0);
                    let mtn_belt = tectonic_mountain_weight(lat, lon);
                    let mountain = mtn_belt * (0.36 + 0.64 * ridge_detail) * 0.72 + fine_crag * 0.09 * inland;
                    // 南极与格陵兰冰盖微隆起
                    let polar_cap = if lat < -68.0 {
                        smoothstep(-68.0, -78.0, lat) * 0.30
                    } else if lat > 64.0 && (-58.0..=-18.0).contains(&lon) {
                        0.22 * inland
                    } else {
                        0.0
                    };
                    elev[idx] = (shelf + macro_hills + mountain + polar_cap).clamp(0.04, 1.0);
                } else {
                    // 海洋：大陆坡与洋中脊海底地形（供色彩与柔和海底法线层次，实际水面网格保持平滑球面）
                    let depth = -smoothstep(0.0, 18.0, -s);
                    let abyss = (fbm3(dir * 8.5) * 0.5 + 0.5) * 0.25;
                    elev[idx] = (depth * (0.78 + abyss)).clamp(-1.0, 0.0);
                }
            }
        }

        Self { w, h, sdf, elev }
    }

    /// 按经纬度双线性采样正向物理位移高程（海洋返回 `0.0`，陆地与山脉返回 `0.0..=1.0`）。
    fn sample_displacement(&self, lat: f32, lon: f32) -> f32 {
        let u = ((180.0 - lon) / 360.0).rem_euclid(1.0);
        let v = ((90.0 - lat) / 180.0).clamp(0.0, 1.0);
        self.sample_uv(u, v).max(0.0)
    }

    fn sample_uv(&self, u: f32, v: f32) -> f32 {
        let fx = u.rem_euclid(1.0) * (self.w as f32) - 0.5;
        let fy = v.clamp(0.0, 1.0) * (self.h as f32) - 0.5;
        let x0 = fx.floor() as isize;
        let y0 = fy.floor() as isize;
        let tx = fx - x0 as f32;
        let ty = fy - y0 as f32;
        let sx0 = x0.rem_euclid(self.w as isize) as usize;
        let sx1 = (x0 + 1).rem_euclid(self.w as isize) as usize;
        let sy0 = y0.clamp(0, self.h as isize - 1) as usize;
        let sy1 = (y0 + 1).clamp(0, self.h as isize - 1) as usize;
        let e00 = self.elev[sy0 * self.w + sx0];
        let e10 = self.elev[sy0 * self.w + sx1];
        let e01 = self.elev[sy1 * self.w + sx0];
        let e11 = self.elev[sy1 * self.w + sx1];
        let a = e00 + (e10 - e00) * tx;
        let b = e01 + (e11 - e01) * tx;
        a + (b - a) * ty
    }

    /// 生成鲜活的卫星实景生态反照率贴图（深钴蓝大洋 + 翡翠青浅海大陆架 + 热带雨林/温带森林/暖金沙漠/雪峰冰盖 + 深色暖金城市灯火）。
    fn build_albedo_texture(&self, dark: bool) -> TextureData {
        let mut rgba = Vec::with_capacity(self.w * self.h * 4);
        for py in 0..self.h {
            let v = (py as f32 + 0.5) / self.h as f32;
            let lat = 90.0 - v * 180.0;
            let phi = v * PI;
            let (sp, cp) = phi.sin_cos();
            let lat_grid = ((lat + 90.0) % 15.0).min(15.0 - ((lat + 90.0) % 15.0));
            let on_lat_grid = lat_grid < 0.22;
            let on_equator = lat.abs() < 0.26;

            for px in 0..self.w {
                let u = (px as f32 + 0.5) / self.w as f32;
                let lon = 180.0 - u * 360.0;
                let theta = u * TAU;
                let (st, ct) = theta.sin_cos();
                let dir = Vec3::new(sp * ct, cp, sp * st);
                let idx = py * self.w + px;
                let s = self.sdf[idx];
                let e = self.elev[idx];

                let rgb = if s > 0.0 {
                    // 1. 真实气候生态带：热带雨林 → 温带森绿 → 寒带针叶林 + 真实干旱荒漠带 + 岩山雪峰 + 极地冰盖
                    let abs_lat = lat.abs();
                    let moisture_n = fbm3(dir * 5.2 + Vec3::new(4.1, -2.7, 8.3)) * 0.5 + 0.5;
                    let micro_n = fbm3(dir * 22.0 + Vec3::new(-3.2, 6.4, 1.9)) * 0.5 + 0.5;

                    let rainforest = [22.0_f32, 106.0, 48.0];
                    let lush_forest = [46.0_f32, 136.0, 58.0];
                    let meadow = [94.0_f32, 158.0, 68.0];
                    let taiga = [34.0_f32, 84.0, 58.0];
                    let savanna = [148.0_f32, 156.0, 74.0];
                    let desert_gold = [224.0_f32, 182.0, 114.0];
                    let desert_ochre = [196.0_f32, 140.0, 82.0];
                    let alpine_rock = [132.0_f32, 116.0, 98.0];
                    let snow_peak = [242.0_f32, 248.0, 255.0];

                    // 按纬度过渡森林基底色
                    let trop_t = 1.0 - smoothstep(10.0, 28.0, abs_lat);
                    let boreal_t = smoothstep(48.0, 66.0, abs_lat);
                    let veg_base = lerp3(
                        lerp3(lush_forest, meadow, micro_n * 0.65),
                        rainforest,
                        trop_t * (0.65 + 0.35 * moisture_n),
                    );
                    let veg_base = lerp3(veg_base, taiga, boreal_t);

                    // 叠加撒哈拉、阿拉伯、塔克拉玛干/戈壁、澳洲内陆与美西干旱带
                    let arid = (desert_belt_weight(lat, lon) * (0.72 + 0.50 * (1.0 - moisture_n))).clamp(0.0, 1.0);
                    let desert_col = lerp3(desert_gold, desert_ochre, micro_n);
                    let mut c = if arid < 0.45 {
                        lerp3(veg_base, savanna, (arid / 0.45) * 0.85)
                    } else {
                        lerp3(savanna, desert_col, ((arid - 0.45) / 0.55).clamp(0.0, 1.0))
                    };

                    // 中高海拔裸岩与雪峰（喜马拉雅、青藏高原、安第斯、落基山、阿尔卑斯）
                    let rock_t = smoothstep(0.42, 0.64, e);
                    let snow_t = smoothstep(0.65, 0.84, e + (abs_lat - 25.0).max(0.0) * 0.0025);
                    c = lerp3(c, alpine_rock, rock_t * 0.72);
                    c = lerp3(c, snow_peak, snow_t * 0.92);

                    // 极地冰盖（南极洲 & 格陵兰）
                    let polar_ice = if lat < -64.0 {
                        smoothstep(-64.0, -72.0, lat)
                    } else if lat > 60.0 && (-64.0..=-18.0).contains(&lon) {
                        smoothstep(60.0, 71.0, lat) * 0.94
                    } else {
                        smoothstep(68.0, 80.0, abs_lat) * 0.82
                    };
                    c = lerp3(c, [238.0, 246.0, 255.0], polar_ice);

                    // 沿海沙滩与湿润绿岸细微收边
                    let coast_sand = (1.0 - smoothstep(0.0, 1.4, s)) * (1.0 - polar_ice);
                    c = lerp3(c, [192.0, 184.0, 138.0], coast_sand * 0.28);

                    if dark {
                        // 深色卫星遥感：保留饱满的森林绿、沙金与冰白，仅适度压低明度并叠加暖金沿海城市群灯火
                        let mut dc = [c[0] * 0.72, c[1] * 0.75, c[2] * 0.82];
                        let urban = urban_night_light(lat, lon, s, e, dir);
                        if urban > 0.02 {
                            dc = lerp3(dc, [255.0, 214.0, 126.0], (urban * 0.88).clamp(0.0, 0.92));
                        }
                        dc
                    } else {
                        c
                    }
                } else {
                    // 2. 蔚蓝活力大洋：深钴蓝洋盆 → 澄澈海蓝 → 翡翠青绿浅海珊瑚礁大陆架
                    let reef_glow = 1.0 - smoothstep(0.0, 2.4, -s);
                    let shelf_glow = 1.0 - smoothstep(0.0, 9.0, -s);
                    let depth_t = (-e).clamp(0.0, 1.0);
                    let mut c = if dark {
                        let reef = [34.0_f32, 148.0, 176.0];
                        let shallow = [18.0_f32, 86.0, 148.0];
                        let mid_sea = [12.0_f32, 52.0, 108.0];
                        let deep = [7.0_f32, 28.0, 68.0];
                        let base = lerp3(mid_sea, deep, depth_t);
                        let base = lerp3(base, shallow, shelf_glow * 0.68);
                        lerp3(base, reef, reef_glow * 0.58)
                    } else {
                        let reef = [68.0_f32, 198.0, 212.0];
                        let shallow = [34.0_f32, 136.0, 198.0];
                        let mid_sea = [22.0_f32, 92.0, 168.0];
                        let deep = [14.0_f32, 60.0, 128.0];
                        let base = lerp3(mid_sea, deep, depth_t);
                        let base = lerp3(base, shallow, shelf_glow * 0.68);
                        lerp3(base, reef, reef_glow * 0.62)
                    };

                    // 极克制的 15° 航图细经纬线（隐约可见，不破坏蔚蓝海面）
                    let lon_mod = (lon + 180.0).rem_euclid(15.0);
                    let lon_grid = lon_mod.min(15.0 - lon_mod) * lat.to_radians().cos().max(0.24);
                    let on_lon_grid = lon_grid < 0.22;
                    if on_lat_grid || on_lon_grid || on_equator {
                        let grid_c = if dark { [58.0_f32, 134.0, 196.0] } else { [130.0_f32, 192.0, 238.0] };
                        let a = if on_equator { 0.24 } else { 0.13 };
                        c = lerp3(c, grid_c, a);
                    }
                    c
                };

                rgba.push(rgb[0].clamp(0.0, 255.0) as u8);
                rgba.push(rgb[1].clamp(0.0, 255.0) as u8);
                rgba.push(rgb[2].clamp(0.0, 255.0) as u8);
                rgba.push(255);
            }
        }
        TextureData::new(self.w as u32, self.h as u32, rgba, true)
    }

    /// 基于 1024×512 高程场 Sobel 梯度生成切线空间物理法线贴图（海面保持平静光滑，聚焦雕刻海岸崖壁与山脊受光）。
    fn build_normal_texture(&self) -> TextureData {
        let mut rgba = Vec::with_capacity(self.w * self.h * 4);
        let h_at = |x: usize, y: usize| -> f32 { self.elev[y * self.w + x].max(0.0) };
        let strength = 6.6_f32;

        for py in 0..self.h {
            let v = (py as f32 + 0.5) / self.h as f32;
            let lat_cos = (90.0 - v * 180.0).to_radians().cos().abs().max(0.22);
            let ym = py.saturating_sub(1);
            let yp = (py + 1).min(self.h - 1);

            for px in 0..self.w {
                let xm = (px + self.w - 1) % self.w;
                let xp = (px + 1) % self.w;

                let hl = h_at(xm, py);
                let hr = h_at(xp, py);
                let hu = h_at(px, ym);
                let hd = h_at(px, yp);

                let dh_du = (hr - hl) * strength / lat_cos;
                let dh_dv = (hd - hu) * strength;
                let n = Vec3::new(-dh_du, -dh_dv, 1.0).normalize_or_zero();
                rgba.push(((n.x * 0.5 + 0.5).clamp(0.0, 1.0) * 255.0) as u8);
                rgba.push(((n.y * 0.5 + 0.5).clamp(0.0, 1.0) * 255.0) as u8);
                rgba.push(((n.z * 0.5 + 0.5).clamp(0.0, 1.0) * 255.0) as u8);
                rgba.push(255);
            }
        }
        TextureData::new(self.w as u32, self.h as u32, rgba, false)
    }

    /// 生成海陆分域金属度-粗糙度贴图（G=粗糙度，B=金属度）：海面丝缎微反光，陆地山脉哑光浮雕质感。
    fn build_metallic_roughness_texture(&self) -> TextureData {
        let mut rgba = Vec::with_capacity(self.w * self.h * 4);
        for i in 0..(self.w * self.h) {
            let s = self.sdf[i];
            let e = self.elev[i];
            let (rough, metal) = if s > 0.0 {
                // 陆地哑光浮雕，高海拔雪峰微带冷润反光
                let r = if e > 0.72 { 0.68_f32 } else { 0.90_f32 };
                (r, 0.0_f32)
            } else {
                // 海洋平静深邃缎面质感（干净无斑驳反光，衬托立体隆起的陆地山脉）
                (0.62_f32, 0.02_f32)
            };
            rgba.push(0);
            rgba.push((rough * 255.0) as u8);
            rgba.push((metal * 255.0) as u8);
            rgba.push(255);
        }
        TextureData::new(self.w as u32, self.h as u32, rgba, false)
    }
}

/// 生成真实三维物理凹凸置换的高密经纬地球网格（海洋保持平滑球面，陆地与山脉向外物理隆起并重算真实几何法线与切线）。
fn build_relief_earth_mesh(radius: f32, segments: u32, rings: u32, terrain: &EarthTerrain, relief_scale: f32) -> MeshData {
    let segs = segments.max(32);
    let rings = rings.max(16);
    let mut vertices = Vec::with_capacity(((rings + 1) * (segs + 1)) as usize);
    let mut indices = Vec::with_capacity((rings * segs * 6) as usize);

    for r in 0..=rings {
        let v = r as f32 / rings as f32;
        let phi = v * PI;
        let (sp, cp) = phi.sin_cos();
        for s in 0..=segs {
            let u = s as f32 / segs as f32;
            let theta = u * TAU;
            let (st, ct) = theta.sin_cos();
            let nx = sp * ct;
            let ny = cp;
            let nz = sp * st;
            let disp = terrain.sample_uv(u, v).max(0.0);
            let rad = radius * (1.0 + disp * relief_scale);
            let pos = [nx * rad, ny * rad, nz * rad];
            let tangent = [-st, 0.0, ct, 1.0];
            vertices.push(Vertex3D::new(pos, [nx, ny, nz], [u, v]).with_tangent(tangent));
        }
    }

    let stride = segs + 1;
    for r in 0..rings {
        for s in 0..segs {
            let a = r * stride + s;
            let b = a + 1;
            let c = a + stride;
            let d = c + 1;
            indices.extend_from_slice(&[a, b, c, b, d, c]);
        }
    }

    let mut mesh = MeshData::new(vertices, indices);
    if relief_scale > 1e-4 {
        mesh.recompute_normals_and_tangents();
        // 缝合 u=0 与 u=1 经度接缝处法线，避免 ±180° 出现接缝明暗线
        let stride_u = (segs + 1) as usize;
        for r in 0..=(rings as usize) {
            let i0 = r * stride_u;
            let i1 = i0 + segs as usize;
            let avg = (Vec3::from(mesh.vertices[i0].normal) + Vec3::from(mesh.vertices[i1].normal)).normalize_or_zero();
            if avg.length_squared() > 0.25 {
                let arr = avg.to_array();
                mesh.vertices[i0].normal = arr;
                mesh.vertices[i1].normal = arr;
            }
        }
    }
    mesh
}

/// 真实世界主要山脉与高原构造带隆起权重（`0.0..=1.0`）：
/// 喜马拉雅/青藏高原、天山/昆仑/横断山、安第斯、落基山、阿尔卑斯/高加索/扎格罗斯、东非高原与大分水岭。
fn tectonic_mountain_weight(lat: f32, lon: f32) -> f32 {
    let gauss = |clat: f32, clon: f32, slat: f32, slon: f32, amp: f32| -> f32 {
        let dlat = (lat - clat) / slat;
        let mut dlon = lon - clon;
        if dlon > 180.0 {
            dlon -= 360.0;
        } else if dlon < -180.0 {
            dlon += 360.0;
        }
        let dlon = dlon / slon;
        amp * (-0.5 * (dlat * dlat + dlon * dlon)).exp()
    };

    // 1. 青藏高原与喜马拉雅弧
    let mut w = gauss(32.5, 88.0, 5.2, 11.5, 1.0);
    // 2. 喜马拉雅南缘高峰脊
    w = w.max(gauss(28.5, 86.0, 2.2, 8.5, 1.05));
    // 3. 天山 / 帕米尔 / 昆仑 / 阿尔泰
    w = w.max(gauss(41.5, 77.0, 3.8, 9.5, 0.85));
    w = w.max(gauss(48.0, 91.0, 3.5, 8.0, 0.62));
    // 4. 横断山脉 / 秦岭 / 台湾与日本阿尔卑斯
    w = w.max(gauss(29.0, 101.0, 4.5, 3.2, 0.78));
    w = w.max(gauss(36.2, 138.0, 3.2, 2.2, 0.58));
    // 5. 伊朗高原 / 高加索 / 阿尔卑斯 / 乌拉尔 / 斯堪的纳维亚
    w = w.max(gauss(34.5, 51.0, 4.5, 7.5, 0.66));
    w = w.max(gauss(42.5, 44.0, 2.5, 4.5, 0.72));
    w = w.max(gauss(46.5, 10.5, 2.4, 5.5, 0.76));
    w = w.max(gauss(61.5, 59.5, 9.0, 2.2, 0.48));
    w = w.max(gauss(64.5, 13.5, 5.5, 3.2, 0.56));
    // 6. 东非埃塞俄比亚高原 / 东非裂谷 / 阿特拉斯山脉 / 南非高原
    w = w.max(gauss(9.0, 39.0, 5.0, 4.2, 0.74));
    w = w.max(gauss(-4.0, 34.5, 8.0, 3.8, 0.56));
    w = w.max(gauss(32.5, -4.5, 2.2, 5.5, 0.58));
    w = w.max(gauss(-27.0, 26.5, 5.0, 4.5, 0.48));
    // 7. 落基山脉与北美科迪勒拉（斜向西北-东南走向）
    if (16.0..=64.0).contains(&lat) && (-150.0..=-95.0).contains(&lon) {
        let spine_lon = -104.0 - (lat - 28.0) * 0.68;
        let dist = (lon - spine_lon).abs() / 5.2;
        w = w.max(0.84 * (-0.5 * dist * dist).exp());
    }
    // 8. 南美安第斯山脉（沿西海岸高耸连绵）
    if (-54.0..=11.0).contains(&lat) && (-82.0..=-62.0).contains(&lon) {
        let spine_lon = if lat > -18.0 { -75.0 + (lat + 10.0) * 0.15 } else { -70.5 - (lat + 22.0) * 0.08 };
        let dist = (lon - spine_lon).abs() / 2.6;
        w = w.max(0.95 * (-0.5 * dist * dist).exp());
    }
    // 9. 澳大利亚大分水岭 & 新西兰南阿尔卑斯
    w = w.max(gauss(-29.0, 149.0, 8.5, 2.6, 0.44));
    w = w.max(gauss(-43.5, 170.5, 3.0, 1.8, 0.66));

    w.clamp(0.0, 1.0)
}

/// 真实世界主要干旱与沙漠生态带权重（撒哈拉、阿拉伯、中亚/塔克拉玛干/戈壁、澳洲内陆、美西、喀拉哈里与阿塔卡马）。
fn desert_belt_weight(lat: f32, lon: f32) -> f32 {
    let gauss = |clat: f32, clon: f32, slat: f32, slon: f32, amp: f32| -> f32 {
        let dlat = (lat - clat) / slat;
        let mut dlon = lon - clon;
        if dlon > 180.0 {
            dlon -= 360.0;
        } else if dlon < -180.0 {
            dlon += 360.0;
        }
        let dlon = dlon / slon;
        amp * (-0.5 * (dlat * dlat + dlon * dlon)).exp()
    };
    let mut w = gauss(23.5, 11.0, 7.2, 20.0, 1.05); // 撒哈拉
    w = w.max(gauss(24.0, 46.0, 7.5, 11.5, 1.0)); // 阿拉伯与叙利亚
    w = w.max(gauss(41.5, 74.0, 5.5, 18.0, 0.88)); // 中亚与塔克拉玛干
    w = w.max(gauss(42.5, 102.0, 4.2, 10.5, 0.82)); // 戈壁与河西走廊
    w = w.max(gauss(-25.0, 131.0, 6.2, 12.0, 0.96)); // 澳大利亚内陆红土荒漠
    w = w.max(gauss(33.5, -112.0, 6.0, 8.0, 0.80)); // 美西莫哈韦/索诺拉
    w = w.max(gauss(-24.5, 18.5, 5.2, 5.0, 0.78)); // 纳米布与喀拉哈里
    w = w.max(gauss(-22.0, -69.5, 5.5, 2.5, 0.75)); // 阿塔卡马
    w.clamp(0.0, 1.0)
}

/// 深色卫星夜光城市群强度（沿东亚、欧洲、印度、北美、东南亚与南美沿海人口稠密带分布点状暖金灯火）。
fn urban_night_light(lat: f32, lon: f32, sdf: f32, elev: f32, dir: Vec3) -> f32 {
    if elev > 0.56 || lat.abs() > 62.0 {
        return 0.0;
    }
    let gauss = |clat: f32, clon: f32, slat: f32, slon: f32, amp: f32| -> f32 {
        let dlat = (lat - clat) / slat;
        let dlon = (lon - clon) / slon;
        amp * (-0.5 * (dlat * dlat + dlon * dlon)).exp()
    };
    let mut pop = gauss(34.5, 116.5, 8.5, 7.5, 1.0); // 中国东部沿海与华北/长三角/珠三角
    pop = pop.max(gauss(35.8, 137.5, 3.8, 4.5, 0.95)); // 日本太平洋带
    pop = pop.max(gauss(23.5, 79.5, 9.0, 7.5, 0.88)); // 印度次大陆
    pop = pop.max(gauss(49.0, 9.5, 7.5, 14.0, 0.95)); // 西欧与中欧城市群
    pop = pop.max(gauss(39.5, -79.0, 6.5, 11.5, 0.95)); // 美东与五大湖
    pop = pop.max(gauss(35.5, -119.5, 5.0, 4.5, 0.85)); // 美西加州
    pop = pop.max(gauss(-22.5, -45.5, 5.0, 5.0, 0.72)); // 巴西东南部
    pop = pop.max(gauss(-6.5, 108.5, 3.2, 6.5, 0.78)); // 爪哇与新加坡海峡
    pop = pop.max(gauss(29.8, 31.2, 3.2, 2.2, 0.80)); // 尼罗河三角洲
    if pop < 0.08 {
        return 0.0;
    }
    let coast_boost = 0.65 + 0.55 * (1.0 - smoothstep(0.0, 7.5, sdf));
    let sparkle = (value_noise3(dir * 58.0) * 0.5 + 0.5).powf(2.6) * 0.75
        + (value_noise3(dir * 124.0) * 0.5 + 0.5).powf(3.2) * 0.65;
    (pop * coast_boost * sparkle * 1.45).clamp(0.0, 1.0)
}

/// 纯 Rust 3D 球面域扭曲生成轻盈写实的气旋与信风带半透明云层贴图（清透稀薄，不遮挡下方鲜艳大洲）。
fn generate_cloud_texture(width: u32, height: u32) -> TextureData {
    let w = width as usize;
    let h = height as usize;
    let mut rgba = Vec::with_capacity(w * h * 4);
    for py in 0..h {
        let v = (py as f32 + 0.5) / h as f32;
        let phi = v * PI;
        let (sp, cp) = phi.sin_cos();
        let lat = 90.0 - v * 180.0;
        // 热带辐合带与中纬度西风带云量略高，副热带晴空更多，还原真实行星气象格局
        let belt = 0.82
            + 0.22 * (-((lat / 14.0).powi(2))).exp()
            + 0.24 * (-(((lat.abs() - 48.0) / 14.0).powi(2))).exp();
        for px in 0..w {
            let u = (px as f32 + 0.5) / w as f32;
            let theta = u * TAU;
            let (st, ct) = theta.sin_cos();
            let dir = Vec3::new(sp * ct, cp, sp * st);
            // 3D 域扭曲制造自然旋转气旋拉丝感
            let warp = Vec3::new(
                fbm3(dir * 3.4 + Vec3::new(2.1, -1.7, 4.3)),
                fbm3(dir * 3.4 + Vec3::new(-5.2, 3.8, -1.1)),
                fbm3(dir * 3.4 + Vec3::new(1.4, 6.2, -3.9)),
            );
            let warped = dir * 4.8 + warp * 1.15;
            let n = fbm3(warped) * 0.5 + 0.5;
            let fine = fbm3(warped * 2.7) * 0.5 + 0.5;
            let density = ((n * 0.72 + fine * 0.28) * belt - 0.54) * 3.1;
            let alpha = smoothstep(0.0, 1.0, density) * 0.74;
            rgba.push(250);
            rgba.push(253);
            rgba.push(255);
            rgba.push((alpha.clamp(0.0, 1.0) * 255.0) as u8);
        }
    }
    TextureData::new(width, height, rgba, true)
}

/// 快速 3-4 倒角双遍距离变换（支持水平 360° 经度环绕）。
fn chamfer_distance(dist: &mut [f32], w: usize, h: usize) {
    let diag = std::f32::consts::SQRT_2;
    for y in 0..h {
        for x in 0..w {
            let i = y * w + x;
            let mut d = dist[i];
            let xm = (x + w - 1) % w;
            let xp = (x + 1) % w;
            d = d.min(dist[y * w + xm] + 1.0);
            if y > 0 {
                let r = (y - 1) * w;
                d = d.min(dist[r + x] + 1.0);
                d = d.min(dist[r + xm] + diag);
                d = d.min(dist[r + xp] + diag);
            }
            dist[i] = d;
        }
    }
    for y in (0..h).rev() {
        for x in (0..w).rev() {
            let i = y * w + x;
            let mut d = dist[i];
            let xm = (x + w - 1) % w;
            let xp = (x + 1) % w;
            d = d.min(dist[y * w + xp] + 1.0);
            if y + 1 < h {
                let r = (y + 1) * w;
                d = d.min(dist[r + x] + 1.0);
                d = d.min(dist[r + xm] + diag);
                d = d.min(dist[r + xp] + diag);
            }
            dist[i] = d;
        }
    }
}

#[inline]
fn smoothstep(edge0: f32, edge1: f32, x: f32) -> f32 {
    let t = ((x - edge0) / (edge1 - edge0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

#[inline]
fn lerp3(a: [f32; 3], b: [f32; 3], t: f32) -> [f32; 3] {
    [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t, a[2] + (b[2] - a[2]) * t]
}

#[inline]
fn hash3(ix: i32, iy: i32, iz: i32) -> f32 {
    let mut n = ix.wrapping_mul(374_761_393)
        ^ iy.wrapping_mul(668_265_263)
        ^ iz.wrapping_mul(2_147_483_647_u32 as i32);
    n = (n ^ (n >> 13)).wrapping_mul(1_274_126_177);
    let u = (n ^ (n >> 16)) as u32;
    (u as f32) * (1.0 / 4_294_967_295.0)
}

/// 3D 连续平滑值噪声（`-1.0..=1.0`，在单位球面上天然无缝无极点畸变）。
fn value_noise3(p: Vec3) -> f32 {
    let fx = p.x.floor();
    let fy = p.y.floor();
    let fz = p.z.floor();
    let ix = fx as i32;
    let iy = fy as i32;
    let iz = fz as i32;
    let tx = p.x - fx;
    let ty = p.y - fy;
    let tz = p.z - fz;
    let ux = tx * tx * (3.0 - 2.0 * tx);
    let uy = ty * ty * (3.0 - 2.0 * ty);
    let uz = tz * tz * (3.0 - 2.0 * tz);

    let c000 = hash3(ix, iy, iz);
    let c100 = hash3(ix + 1, iy, iz);
    let c010 = hash3(ix, iy + 1, iz);
    let c110 = hash3(ix + 1, iy + 1, iz);
    let c001 = hash3(ix, iy, iz + 1);
    let c101 = hash3(ix + 1, iy, iz + 1);
    let c011 = hash3(ix, iy + 1, iz + 1);
    let c111 = hash3(ix + 1, iy + 1, iz + 1);

    let x00 = c000 + (c100 - c000) * ux;
    let x10 = c010 + (c110 - c010) * ux;
    let x01 = c001 + (c101 - c001) * ux;
    let x11 = c011 + (c111 - c011) * ux;
    let y0 = x00 + (x10 - x00) * uy;
    let y1 = x01 + (x11 - x01) * uy;
    (y0 + (y1 - y0) * uz) * 2.0 - 1.0
}

fn fbm3(mut p: Vec3) -> f32 {
    let mut sum = 0.0_f32;
    let mut amp = 0.5_f32;
    for _ in 0..4 {
        sum += amp * value_noise3(p);
        p = p * 2.03 + Vec3::new(13.7, -7.3, 5.1);
        amp *= 0.5;
    }
    sum
}

/// 尖脊型分形噪声（`0.0..=1.0`），专门雕刻山脉峰脊与河谷折痕。
fn ridged_fbm3(mut p: Vec3) -> f32 {
    let mut sum = 0.0_f32;
    let mut amp = 0.52_f32;
    let mut norm = 0.0_f32;
    for _ in 0..4 {
        let r = 1.0 - value_noise3(p).abs();
        sum += amp * r * r;
        norm += amp;
        p = p * 2.12 + Vec3::new(-9.4, 17.2, -3.8);
        amp *= 0.48;
    }
    (sum / norm).clamp(0.0, 1.0)
}

/// 精细化全球主要大陆与岛屿轮廓（叠加 3D 球面分形 SDF 后呈现高精自然海岸线）。
fn is_earth_land(lat: f32, lon: f32) -> bool {
    if lat < -67.5 {
        return lat < -71.5 + 3.2 * (lon * 0.065).sin() + 1.8 * (lon * 0.14).cos();
    }
    const CONTINENTS: &[&[(f32, f32)]] = &[
        // 欧亚大陆（细化伊比利亚、法国、北欧、西伯利亚、堪察加、辽东/山东/东南沿海、中南/马来半岛、印度、阿拉伯、地中海诸半岛）
        &[
            (36.0, -9.0), (43.2, -9.2), (43.4, -1.8), (48.4, -4.6), (49.6, 0.2), (51.2, 2.8),
            (53.5, 7.2), (55.5, 8.2), (57.5, 10.6), (55.5, 13.0), (59.2, 10.5), (62.5, 5.5),
            (68.8, 15.0), (71.0, 26.0), (69.5, 33.5), (65.5, 40.5), (68.5, 44.5), (69.5, 60.5),
            (72.5, 72.0), (74.5, 92.0), (73.5, 122.0), (70.5, 152.0), (66.5, 176.0), (61.5, 172.0),
            (59.8, 162.5), (51.5, 157.0), (59.5, 150.0), (54.5, 138.0), (45.0, 136.5),
            (42.5, 130.8), (38.5, 128.5), (35.1, 129.2), (34.6, 126.4), (37.8, 125.6),
            (39.8, 124.2), (38.9, 121.2), (40.7, 121.8), (39.0, 117.8), (37.5, 122.5),
            (35.2, 119.5), (31.4, 121.9), (28.0, 121.2), (24.5, 118.4), (22.3, 114.2),
            (20.3, 110.2), (21.5, 108.0), (16.2, 108.2), (11.5, 109.2), (8.7, 105.0),
            (13.5, 100.5), (7.5, 100.4), (1.3, 103.9), (5.5, 100.2), (10.5, 98.5), (16.5, 96.5),
            (22.2, 91.5), (21.5, 87.5), (16.0, 81.2), (8.2, 77.5), (15.5, 73.8), (22.5, 69.0),
            (25.2, 66.5), (25.4, 57.5), (27.0, 56.2), (29.8, 48.5), (26.2, 50.5), (24.5, 55.2),
            (22.5, 59.6), (17.0, 54.0), (12.8, 43.5), (20.5, 40.0), (28.5, 34.8), (31.2, 34.2),
            (36.2, 36.1), (36.8, 27.2), (40.5, 26.2), (41.2, 29.0), (43.5, 28.0), (46.2, 30.8),
            (45.2, 36.5), (41.6, 41.5), (41.0, 29.5), (40.2, 23.8), (36.8, 22.5), (40.5, 19.5),
            (45.4, 13.6), (40.2, 18.4), (38.0, 15.8), (41.8, 12.2), (44.4, 8.8), (43.2, 5.2),
            (42.5, 3.1), (38.5, 0.1), (36.1, -5.4),
        ],
        // 非洲
        &[
            (35.8, -5.8), (37.2, 10.2), (33.5, 11.2), (31.8, 15.8), (32.8, 22.2), (31.2, 32.5),
            (27.5, 33.8), (22.0, 37.0), (15.5, 40.0), (11.8, 43.4), (11.8, 51.2), (4.5, 47.8),
            (-2.0, 41.0), (-10.8, 40.5), (-18.5, 36.5), (-26.0, 32.8), (-33.8, 26.0),
            (-34.4, 18.5), (-28.5, 16.5), (-18.0, 11.8), (-12.5, 13.4), (-5.5, 12.2),
            (1.0, 9.4), (4.5, 8.8), (6.2, 3.0), (4.8, -3.5), (4.8, -7.8), (10.5, -14.8),
            (14.8, -17.4), (21.0, -17.0), (28.0, -12.8), (33.5, -7.8),
        ],
        // 北美洲与中美洲
        &[
            (60.0, -166.0), (66.0, -166.0), (71.2, -156.5), (70.0, -135.0), (68.5, -110.0),
            (67.5, -88.0), (62.5, -92.0), (55.0, -82.0), (52.0, -78.5), (62.0, -77.5),
            (59.0, -64.0), (52.5, -55.8), (47.0, -60.5), (44.5, -63.5), (45.0, -67.0),
            (41.5, -70.2), (39.0, -74.8), (35.2, -75.5), (30.5, -81.4), (25.2, -80.4),
            (27.5, -82.6), (30.2, -85.5), (29.2, -94.8), (25.8, -97.2), (19.0, -96.0),
            (21.4, -89.8), (21.2, -86.8), (15.8, -88.2), (15.0, -83.2), (9.0, -78.5),
            (7.5, -80.5), (10.5, -85.8), (14.5, -92.2), (16.5, -99.5), (20.4, -105.6),
            (24.5, -108.0), (31.5, -114.2), (23.0, -110.0), (28.0, -114.5), (32.8, -117.2),
            (37.8, -122.6), (42.0, -124.4), (48.5, -124.8), (55.0, -131.0), (59.5, -139.5),
            (60.5, -150.5), (55.2, -162.5),
        ],
        // 南美洲
        &[
            (11.2, -74.8), (10.6, -66.5), (8.8, -60.2), (5.2, -52.5), (0.0, -49.5),
            (-2.5, -44.0), (-5.8, -35.2), (-13.0, -38.5), (-22.8, -42.2), (-25.5, -48.5),
            (-34.8, -53.8), (-38.8, -61.5), (-45.5, -67.2), (-52.4, -68.4), (-55.4, -67.5),
            (-52.5, -74.6), (-46.0, -75.2), (-36.5, -73.2), (-23.5, -70.5), (-18.4, -70.6),
            (-12.0, -77.2), (-4.8, -81.2), (1.0, -79.8), (7.5, -78.0),
        ],
        // 澳大利亚
        &[
            (-12.2, 130.8), (-11.2, 136.8), (-15.5, 136.5), (-17.5, 140.8), (-10.8, 142.5),
            (-16.5, 145.8), (-23.5, 151.0), (-28.0, 153.6), (-34.0, 151.2), (-38.2, 146.5),
            (-38.0, 140.8), (-34.8, 138.4), (-32.0, 132.2), (-34.0, 122.0), (-34.8, 115.2),
            (-28.0, 114.0), (-21.8, 114.2), (-19.8, 119.5), (-15.5, 124.2),
        ],
        // 塔斯马尼亚
        &[(-40.8, 144.8), (-41.0, 148.2), (-43.5, 147.0), (-43.0, 145.2)],
        // 格陵兰
        &[
            (59.8, -44.0), (65.5, -37.5), (70.5, -22.0), (77.0, -18.5), (82.5, -28.0),
            (82.0, -50.0), (77.5, -69.5), (71.5, -55.0), (65.0, -52.5),
        ],
        // 英国与爱尔兰、冰岛
        &[(50.1, -5.6), (50.8, 1.3), (52.8, 1.7), (55.8, -2.0), (58.6, -3.1), (58.2, -5.6), (54.5, -4.8), (51.5, -5.0)],
        &[(51.5, -9.8), (52.2, -6.2), (55.2, -6.0), (55.1, -8.5), (53.2, -10.0)],
        &[(63.4, -22.6), (64.2, -14.2), (66.4, -15.2), (66.0, -23.8)],
        // 日本列岛（北海道 + 本州 + 九州）
        &[(41.4, 140.0), (43.2, 145.6), (45.4, 141.8), (43.0, 140.2)],
        &[(33.6, 135.8), (35.4, 140.5), (38.5, 141.5), (41.3, 141.3), (40.5, 139.8), (37.2, 136.8), (35.5, 133.0), (34.0, 131.0), (34.4, 134.8)],
        &[(31.0, 130.3), (32.0, 131.8), (33.8, 131.0), (33.4, 129.6)],
        // 台湾、海南、斯里兰卡、菲律宾、苏门答腊、爪哇、婆罗洲、苏拉威西、新几内亚、新西兰、马达加斯加、古巴
        &[(21.9, 120.7), (23.6, 121.6), (25.3, 121.6), (24.5, 120.6), (22.6, 120.2)],
        &[(18.2, 109.5), (19.3, 110.8), (20.1, 110.3), (19.2, 108.6)],
        &[(6.0, 80.2), (7.5, 81.8), (9.8, 80.2), (7.8, 79.8)],
        &[(12.5, 121.0), (14.5, 122.8), (18.5, 122.2), (18.2, 120.5), (14.0, 120.2)],
        &[(6.0, 124.0), (9.8, 126.2), (9.5, 123.5), (6.8, 122.0)],
        &[(5.6, 95.3), (1.0, 102.0), (-5.8, 105.8), (-4.0, 102.2), (2.2, 97.6)],
        &[(-6.0, 105.6), (-6.8, 112.5), (-8.4, 114.6), (-8.2, 108.2)],
        &[(7.0, 116.8), (4.5, 118.8), (1.0, 118.6), (-3.6, 116.0), (-3.2, 110.4), (1.5, 109.2), (4.5, 113.8)],
        &[(1.5, 125.0), (-1.2, 122.5), (-5.4, 122.2), (-5.2, 119.4), (0.8, 120.2)],
        &[(-0.8, 131.0), (-2.8, 141.0), (-6.2, 147.8), (-10.2, 150.5), (-8.2, 142.0), (-5.2, 136.5), (-2.5, 132.5)],
        &[(-34.5, 173.0), (-37.8, 178.5), (-41.5, 175.4), (-39.2, 173.8)],
        &[(-40.8, 172.8), (-42.2, 174.0), (-46.6, 168.6), (-45.2, 166.6)],
        &[(-12.0, 49.3), (-16.0, 50.2), (-25.2, 47.0), (-25.0, 44.0), (-16.5, 44.5)],
        &[(21.8, -84.8), (23.2, -82.0), (22.2, -77.5), (20.1, -74.2), (19.9, -77.6), (21.6, -82.0)],
    ];

    for poly in CONTINENTS {
        if point_in_poly(lat, lon, poly) {
            return true;
        }
    }
    false
}

fn point_in_poly(lat: f32, lon: f32, poly: &[(f32, f32)]) -> bool {
    let n = poly.len();
    if n < 3 {
        return false;
    }
    let mut inside = false;
    let mut j = n - 1;
    for i in 0..n {
        let (yi, xi) = poly[i];
        let (yj, xj) = poly[j];
        let crosses = (yi > lat) != (yj > lat);
        if crosses {
            let x_int = xj + (lat - yj) * (xi - xj) / (yi - yj);
            if lon < x_int {
                inside = !inside;
            }
        }
        j = i;
    }
    inside
}
