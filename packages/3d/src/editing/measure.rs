//! 三维测量工具（[`MeasureTool`]、[`MeasureMode`]、[`MeasureUnit`]、[`MeasureOptions`]、[`Measurement`]）：
//! - 支持两点距离（总长度 + X/Y/Z 轴向分量）、三点夹角与选中面面积和；
//! - 取点自动使用 [`Snapper`] 吸附，辅助线与圆弧通过瞬态线/点叠加绘制（不建新管线、不进撤销历史）；
//! - 挂载到 [`Viewport3D::measure_tool`] 后，自动用原生 `.anchor_opt(...)` 把二维文字标签锚定在三维测量点上，
//!   被物体遮挡时严格遵循 [`crate::AnchorOcclusion`] 与避让规则。

mod binding;

use binding::{Binding, Record, Sample};
use std::f32::consts::PI;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use aureole::prelude::*;
use aureole::{Color, Cursor};

use crate::camera::Camera3D;
use crate::lines::{LineSet, LineStyle, PointSet, PointStyle};
use crate::math::{Ray, Vec3};
use crate::scene::{NodeId, PickHit, Scene3D};
use crate::view::{Hover, ToolContext, ViewportTool};

use super::convert::{newell_normal, triangulate_polygon_3d};
use super::mesh::FaceId;
use super::snap::{OVERLAY_SLOT_SNAP, SnapHit, SnapOptions, SnapSubject, Snapper, show_snap_marker};

/// 场景瞬态辅助层中测量线与端点使用的固定槽位
pub(crate) const OVERLAY_SLOT_MEASURE: u32 = 2;
/// 视口内同时锚定显示的最大测量标签数
pub(crate) const MAX_MEASURE_ANCHORS: usize = 24;

/// 测量显示单位（场景 1 单位按 1 米换算）
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum MeasureUnit {
    /// 毫米（`mm`，1 单位 = 1000 mm）
    Millimeter,
    /// 厘米（`cm`，1 单位 = 100 cm）
    Centimeter,
    /// 米（`m`，默认，1 单位 = 1 m）
    #[default]
    Meter,
    /// 英寸（`in`，1 单位 ≈ 39.37008 in）
    Inch,
}

impl MeasureUnit {
    /// 从场景单位（米）换算到当前长度单位的乘数
    #[inline]
    pub const fn length_scale(self) -> f32 {
        match self {
            Self::Millimeter => 1000.0,
            Self::Centimeter => 100.0,
            Self::Meter => 1.0,
            Self::Inch => 39.370_08,
        }
    }

    /// 从平方米换算到当前面积单位的乘数
    #[inline]
    pub const fn area_scale(self) -> f32 {
        let s = self.length_scale();
        s * s
    }

    /// 长度单位后缀
    #[inline]
    pub const fn suffix(self) -> &'static str {
        match self {
            Self::Millimeter => "mm",
            Self::Centimeter => "cm",
            Self::Meter => "m",
            Self::Inch => "in",
        }
    }

    /// 面积单位后缀
    #[inline]
    pub const fn area_suffix(self) -> &'static str {
        match self {
            Self::Millimeter => "mm²",
            Self::Centimeter => "cm²",
            Self::Meter => "m²",
            Self::Inch => "in²",
        }
    }
}

/// 测量模式
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum MeasureMode {
    /// 两点距离（显示总长与 X/Y/Z 轴向分量）
    #[default]
    Distance,
    /// 三点夹角（起点 → 角顶点 → 终点）
    Angle,
    /// 选中面的面积和
    Area,
}

/// 测量显示与吸附配置
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MeasureOptions {
    /// 长度与面积显示单位（默认米）
    pub unit: MeasureUnit,
    /// 数值保留的小数位数（默认 `2`，上限 `6`）
    pub decimals: usize,
    /// 取点时是否启用吸附（默认 `true`）
    pub snap_enabled: bool,
}

impl Default for MeasureOptions {
    fn default() -> Self {
        Self { unit: MeasureUnit::Meter, decimals: 2, snap_enabled: true }
    }
}

impl MeasureOptions {
    /// 构造默认测量配置（米、2 位小数、开启吸附）
    pub fn new() -> Self {
        Self::default()
    }

    /// 链式设置显示单位
    pub fn with_unit(mut self, unit: MeasureUnit) -> Self {
        self.unit = unit;
        self
    }

    /// 链式设置保留小数位（`0..=6`）
    pub fn with_decimals(mut self, decimals: usize) -> Self {
        self.decimals = decimals.min(6);
        self
    }

    /// 链式设置取点是否启用吸附
    pub fn with_snap_enabled(mut self, enabled: bool) -> Self {
        self.snap_enabled = enabled;
        self
    }
}

/// 单条已完成的测量结果
#[derive(Clone, Debug, PartialEq)]
pub enum Measurement {
    /// 两点距离测量
    Distance {
        /// 起点（世界坐标）
        a: Vec3,
        /// 终点（世界坐标）
        b: Vec3,
        /// 欧氏总距离（场景单位 / 米）
        distance: f32,
        /// 三个轴向分量 `b - a`（场景单位 / 米）
        delta: Vec3,
    },
    /// 三点夹角测量（射线 `vertex -> a` 与 `vertex -> b` 的夹角）
    Angle {
        /// 第一条臂的端点
        a: Vec3,
        /// 角顶点
        vertex: Vec3,
        /// 第二条臂的端点
        b: Vec3,
        /// 夹角（弧度，`0..=PI`）
        radians: f32,
        /// 夹角（度数，`0..=180`）
        degrees: f32,
    },
    /// 选中面的面积和测量
    Area {
        /// 目标节点
        node: NodeId,
        /// 参与统计的面编号列表
        faces: Vec<FaceId>,
        /// 世界空间面积和（平方场景单位 / 平方米）
        area: f32,
        /// 标注显示中心（世界坐标）
        center: Vec3,
    },
}

impl Measurement {
    /// 按给定单位与小数位格式化成展示文本
    pub fn format_label(&self, options: MeasureOptions) -> String {
        let dec = options.decimals.min(6);
        match self {
            Self::Distance { distance, delta, .. } => {
                let s = options.unit.length_scale();
                let u = options.unit.suffix();
                format!(
                    "{:.dec$} {u} (X {:.dec$}, Y {:.dec$}, Z {:.dec$})",
                    distance * s,
                    delta.x.abs() * s,
                    delta.y.abs() * s,
                    delta.z.abs() * s,
                )
            }
            Self::Angle { degrees, .. } => format!("{degrees:.dec$}°"),
            Self::Area { area, .. } => {
                let s = options.unit.area_scale();
                let u = options.unit.area_suffix();
                format!("{:.dec$} {u}", area * s)
            }
        }
    }

    /// 该条测量结果的二维标注锚点世界坐标
    pub fn anchor_position(&self) -> Vec3 {
        match *self {
            Self::Distance { a, b, .. } => (a + b) * 0.5,
            Self::Angle { a, vertex, b, .. } => {
                let da = a - vertex;
                let db = b - vertex;
                let la = da.length();
                let lb = db.length();
                let ua = if la > 1e-6 { da / la } else { Vec3::X };
                let ub = if lb > 1e-6 { db / lb } else { Vec3::Z };
                let bisector = (ua + ub).normalize_or_zero();
                let dir = if bisector.length_squared() > 0.25 {
                    bisector
                } else {
                    ua.cross(Vec3::Y).normalize_or_zero()
                };
                let offset = la.min(lb).max(0.1) * 0.34;
                vertex + dir * offset
            }
            Self::Area { center, .. } => center,
        }
    }
}

struct MeasureInner {
    active: bool,
    mode: MeasureMode,
    options: MeasureOptions,
    snapper: Snapper,
    results: Vec<Record>,
    spatial: Option<[u64; 4]>,
    /// 正在取点过程中的已采点（距离最多 1 个，角度最多 2 个）
    pending: Vec<Sample>,
    /// 指针悬停时的实时预览点
    hover_point: Option<Vec3>,
    last_snap: Option<SnapHit>,
}

/// 三维测量交互工具与数据句柄（`Clone + Send + Sync`，实现 [`ViewportTool`]）
#[derive(Clone)]
pub struct MeasureTool {
    inner: Arc<Mutex<MeasureInner>>,
    revision: Arc<AtomicU64>,
    wake: crate::ViewportWake,
}

impl Default for MeasureTool {
    fn default() -> Self {
        Self::new()
    }
}

impl std::fmt::Debug for MeasureTool {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let g = crate::lock(&self.inner);
        f.debug_struct("MeasureTool")
            .field("active", &g.active)
            .field("mode", &g.mode)
            .field("results", &g.results.len())
            .finish()
    }
}

impl MeasureTool {
    /// 创建一个新的测量工具（默认开启交互、距离模式、米单位、2 位小数、全目标吸附）
    pub fn new() -> Self {
        Self {
            inner: Arc::new(Mutex::new(MeasureInner {
                active: true,
                mode: MeasureMode::Distance,
                options: MeasureOptions::default(),
                snapper: Snapper::new(SnapOptions::default()),
                results: Vec::new(),
                spatial: None,
                pending: Vec::new(),
                hover_point: None,
                last_snap: None,
            })),
            revision: Arc::new(AtomicU64::new(1)),
            wake: Default::default(),
        }
    }

    fn bump(&self) {
        self.revision.fetch_add(1, Ordering::Relaxed);
        self.wake.request_redraw();
    }

    /// 内部状态版本号（供视口同步测量标注文本与位置）
    pub(crate) fn revision(&self) -> u64 {
        self.revision.load(Ordering::Relaxed)
    }

    /// 开关交互测量模式（关闭后不影响已保存测量线与标注显示，指针交回其他工具和相机）
    pub fn set_active(&self, active: bool) {
        let mut g = crate::lock(&self.inner);
        if g.active != active {
            g.active = active;
            if !active {
                g.pending.clear();
                g.hover_point = None;
                g.last_snap = None;
            }
            drop(g);
            self.bump();
        }
    }

    /// 是否处于交互测量激活状态
    pub fn is_active(&self) -> bool {
        crate::lock(&self.inner).active
    }

    /// 切换测量模式（距离 / 角度 / 面积）
    pub fn set_mode(&self, mode: MeasureMode) {
        let mut g = crate::lock(&self.inner);
        if g.mode != mode {
            g.mode = mode;
            g.pending.clear();
            g.hover_point = None;
            drop(g);
            self.bump();
        }
    }

    /// 读取当前测量模式
    pub fn mode(&self) -> MeasureMode {
        crate::lock(&self.inner).mode
    }

    /// 设置测量显示单位、小数位与吸附开关
    pub fn set_options(&self, options: MeasureOptions) {
        let mut g = crate::lock(&self.inner);
        let sanitized = MeasureOptions { decimals: options.decimals.min(6), ..options };
        if g.options != sanitized {
            g.options = sanitized;
            g.snapper.options_mut().enabled = sanitized.snap_enabled;
            drop(g);
            self.bump();
        }
    }

    /// 读取当前测量配置
    pub fn options(&self) -> MeasureOptions {
        crate::lock(&self.inner).options
    }

    /// 设置测量取点使用的吸附器（和原来一样时什么都不做：应用常在每帧的同步回调里调它，
    /// 每次都算“变了”会让视口不停重画）
    pub fn set_snapper(&self, snapper: Snapper) {
        let mut g = crate::lock(&self.inner);
        if g.snapper.options() == snapper.options() && g.options.snap_enabled == snapper.options().enabled {
            return;
        }
        g.options.snap_enabled = snapper.options().enabled;
        g.snapper = snapper;
        drop(g);
        self.bump();
    }

    /// 读取当前测量吸附器
    pub fn snapper(&self) -> Snapper {
        crate::lock(&self.inner).snapper.clone()
    }

    /// 读取上次同步后可见的测量结果。无视口时用 [`Self::results_in`] 主动求值。
    pub fn results(&self) -> Vec<Measurement> {
        crate::lock(&self.inner).visible().cloned().collect()
    }

    /// 清除全部测量结果与进行中的采点，并刷新场景辅助线
    pub fn clear(&self, scene: &Scene3D) {
        {
            let mut g = crate::lock(&self.inner);
            g.results.clear();
            g.pending.clear();
            g.hover_point = None;
            g.last_snap = None;
        }
        self.bump();
        scene.clear_overlay_shapes(OVERLAY_SLOT_MEASURE);
        scene.clear_overlay_shapes(OVERLAY_SLOT_SNAP);
    }

    /// 移除指定下标的测量结果
    pub fn remove(&self, index: usize, scene: &Scene3D) -> bool {
        let removed = {
            let mut g = crate::lock(&self.inner);
            let slot = g.results.iter().enumerate().filter(|(_, r)| r.result.is_some()).nth(index).map(|(i, _)| i);
            if let Some(slot) = slot {
                g.results.remove(slot);
                true
            } else {
                false
            }
        };
        if removed {
            self.bump();
            self.sync_visuals(scene);
        }
        removed
    }

    /// 取消当前尚未完成的取点
    pub fn cancel_pending(&self, scene: &Scene3D) {
        let changed = {
            let mut g = crate::lock(&self.inner);
            let had = !g.pending.is_empty() || g.hover_point.is_some();
            g.pending.clear();
            g.hover_point = None;
            g.last_snap = None;
            had
        };
        if changed {
            self.bump();
            scene.clear_overlay_shapes(OVERLAY_SLOT_SNAP);
            self.sync_visuals(scene);
        }
    }

    /// 直接添加一条两点距离测量（纯数据接口，返回计算后的结果；需要画面显示时配合 [`Self::sync_visuals`]）
    pub fn add_distance(&self, a: Vec3, b: Vec3) -> Measurement {
        self.record(None, Measurement::distance(a, b))
    }

    /// 直接添加一条三点角度测量（`vertex` 为角顶点，计算 `vertex -> a` 与 `vertex -> b` 夹角）
    pub fn add_angle(&self, a: Vec3, vertex: Vec3, b: Vec3) -> Measurement {
        self.record(None, Measurement::angle(a, vertex, b))
    }

    /// 计算节点上当前选中的全部多边形面的世界空间面积和，并登记为一条 [`Measurement::Area`] 结果
    pub fn measure_selected_faces(&self, scene: &Scene3D, node: NodeId) -> Option<Measurement> {
        let sel = scene.element_selection(node);
        if sel.faces.is_empty() {
            return None;
        }
        let value = self.bind(scene, Binding::Area(node, sel.faces.into_iter().collect()))?;
        self.sync_visuals(scene);
        Some(value)
    }

    fn face_area(scene: &Scene3D, node: NodeId, world: crate::Mat4, faces: &[FaceId]) -> Option<Measurement> {
        let (em, data, map) = {
            let s = scene.lock();
            let rec = s.meshes.get(&s.nodes.get(&node)?.mesh?)?;
            let src = rec.edit_mesh.as_ref();
            (src.map(|s| s.mesh.clone()), rec.data.clone(), src.and_then(|s| s.faces.clone()))
        };
        let em = em.unwrap_or_else(|| std::sync::Arc::new(super::EditMesh::from_mesh(&data)));

        let mut total_area = 0.0_f32;
        let mut center_sum = Vec3::ZERO;
        let mut valid_faces = Vec::with_capacity(faces.len());

        for &f in faces {
            if let Some(map) = &map {
                let mut sum = Vec3::ZERO;
                let mut area = 0.0;
                for i in map.triangles(f) {
                    let [a, b, c] = super::FaceMap::triangle(&data, i).map(|p| world.transform_point3(p));
                    let weight = (b - a).cross(c - a).length() * 0.5;
                    area += weight;
                    sum += (a + b + c) * (weight / 3.0);
                }
                if area > 0.0 {
                    center_sum += sum / area;
                    total_area += area;
                    valid_faces.push(f);
                }
                continue;
            }
            let Ok(vs) = em.face_vertices(f) else { continue };
            if vs.len() < 3 {
                continue;
            }
            let mut lpts = Vec::with_capacity(vs.len());
            let mut wpts = Vec::with_capacity(vs.len());
            for v in vs {
                if let Some(lp) = em.vertex_position(v) {
                    lpts.push(lp);
                    wpts.push(world.transform_point3(lp));
                }
            }
            if wpts.len() < 3 {
                continue;
            }
            let ln = newell_normal(&lpts).normalize_or_zero();
            let tris = triangulate_polygon_3d(&lpts, if ln.length_squared() > 0.5 { ln } else { Vec3::Y });
            let mut f_area = 0.0_f32;
            for tri in tris {
                let p0 = wpts[tri[0]];
                let p1 = wpts[tri[1]];
                let p2 = wpts[tri[2]];
                f_area += (p1 - p0).cross(p2 - p0).length() * 0.5;
            }
            let f_center = wpts.iter().copied().fold(Vec3::ZERO, |acc, p| acc + p) / wpts.len() as f32;
            total_area += f_area;
            center_sum += f_center;
            valid_faces.push(f);
        }

        if valid_faces.is_empty() {
            return None;
        }
        let center = center_sum / valid_faces.len() as f32;
        Some(Measurement::Area { node, faces: valid_faces, area: total_area, center })
    }

    /// 将当前全部测量结果与进行中的预览线同步到场景瞬态辅助线/点层（零新管线、不进撤销历史）
    pub fn sync_visuals(&self, scene: &Scene3D) {
        self.refresh_bindings(scene);
        let (results, pending, hover_point, mode) = {
            let g = crate::lock(&self.inner);
            let positions: Vec<_> = g.pending.iter().map(|p| p.position).collect();
            (g.visible().cloned().collect::<Vec<_>>(), positions, g.hover_point, g.mode)
        };
        if results.is_empty() && pending.is_empty() {
            scene.clear_overlay_shapes(OVERLAY_SLOT_MEASURE);
            return;
        }

        let mut lines = LineSet::new();
        let mut points = PointSet::new();

        let dist_col = Color::hex(0x06b6d4).to_linear();
        let axis_x_col = [0.95, 0.25, 0.25, 0.55];
        let axis_y_col = [0.22, 0.85, 0.35, 0.55];
        let axis_z_col = [0.25, 0.55, 0.98, 0.55];
        let angle_col = Color::hex(0xf59e0b).to_linear();
        let arc_col = Color::hex(0xfbbf24).to_linear();
        let area_col = Color::hex(0x10b981).to_linear();
        let preview_col = [0.35, 0.9, 0.95, 0.85];

        for m in &results {
            match *m {
                Measurement::Distance { a, b, delta, .. } => {
                    lines.push_segment(a, b, dist_col);
                    points.push(a, dist_col);
                    points.push(b, dist_col);
                    // 绘制 X/Y/Z 三个轴向分量投影折线（仅当存在多轴分量时显示，避免与主线重合）
                    let non_zero_axes = usize::from(delta.x.abs() > 1e-4)
                        + usize::from(delta.y.abs() > 1e-4)
                        + usize::from(delta.z.abs() > 1e-4);
                    if non_zero_axes >= 2 {
                        let px = Vec3::new(b.x, a.y, a.z);
                        let pxy = Vec3::new(b.x, b.y, a.z);
                        if delta.x.abs() > 1e-4 {
                            lines.push_segment(a, px, axis_x_col);
                        }
                        if delta.y.abs() > 1e-4 {
                            lines.push_segment(px, pxy, axis_y_col);
                        }
                        if delta.z.abs() > 1e-4 {
                            lines.push_segment(pxy, b, axis_z_col);
                        }
                    }
                }
                Measurement::Angle { a, vertex, b, radians, .. } => {
                    lines.push_segment(vertex, a, angle_col);
                    lines.push_segment(vertex, b, angle_col);
                    points.push(a, angle_col);
                    points.push(vertex, angle_col);
                    points.push(b, angle_col);
                    push_angle_arc(&mut lines, a, vertex, b, radians, arc_col);
                }
                Measurement::Area { center, .. } => {
                    points.push(center, area_col);
                }
            }
        }

        // 进行中的实时预览
        for &p in &pending {
            points.push(p, preview_col);
        }
        if let Some(hp) = hover_point {
            match (mode, pending.as_slice()) {
                (MeasureMode::Distance, [a]) => {
                    lines.push_segment(*a, hp, preview_col);
                    points.push(hp, preview_col);
                }
                (MeasureMode::Angle, [a]) => {
                    lines.push_segment(*a, hp, preview_col);
                    points.push(hp, preview_col);
                }
                (MeasureMode::Angle, [a, v]) => {
                    lines.push_segment(*v, *a, preview_col);
                    lines.push_segment(*v, hp, preview_col);
                    let va = (*a - *v).normalize_or_zero();
                    let vb = (hp - *v).normalize_or_zero();
                    if va.length_squared() > 0.25 && vb.length_squared() > 0.25 {
                        let rad = va.dot(vb).clamp(-1.0, 1.0).acos();
                        push_angle_arc(&mut lines, *a, *v, hp, rad, preview_col);
                    }
                    points.push(hp, preview_col);
                }
                _ => {}
            }
        }

        let l_style = LineStyle::new(2.2, [1.0, 1.0, 1.0, 1.0]).on_top();
        let p_style = PointStyle::new(6.5, [1.0, 1.0, 1.0, 1.0]).on_top();
        let l_opt = (!lines.segments.is_empty()).then_some((lines, l_style));
        let p_opt = (!points.positions.is_empty()).then_some((points, p_style));
        scene.set_overlay_shapes(OVERLAY_SLOT_MEASURE, l_opt, p_opt);
    }

    /// 读取第 `index` 条测量结果的标注世界坐标（越界返回 `None`）
    pub(crate) fn anchor_for(&self, index: usize) -> Option<Vec3> {
        crate::lock(&self.inner).visible().nth(index).map(Measurement::anchor_position)
    }

    /// 读取第 `index` 条测量结果的格式化文本
    pub(crate) fn label_for(&self, index: usize) -> String {
        let g = crate::lock(&self.inner);
        g.visible().nth(index).map_or_else(String::new, |m| m.format_label(g.options))
    }

    /// 读取进行中实时预览标注的 `(世界坐标, 文本)`
    pub(crate) fn preview_anchor(&self) -> Option<(Vec3, String)> {
        let g = crate::lock(&self.inner);
        let hp = g.hover_point?;
        let m = match (g.mode, g.pending.as_slice()) {
            (MeasureMode::Distance, [a]) => Measurement::distance(a.position, hp),
            (MeasureMode::Angle, [a, v]) => Measurement::angle(a.position, v.position, hp),
            _ => return None,
        };
        Some((m.anchor_position(), m.format_label(g.options)))
    }

    /// 指针取点：优先通过 [`Snapper`] 吸附，其次交于场景参考网格平面
    fn sample_point(
        &self,
        scene: &Scene3D,
        ray: Ray,
        camera: &Camera3D,
        viewport_size: [f32; 2],
        toggle_snap: bool,
    ) -> Option<(Sample, Option<SnapHit>)> {
        let (snapper, snap_enabled) = {
            let g = crate::lock(&self.inner);
            (g.snapper.clone(), g.options.snap_enabled)
        };
        let use_snap = snap_enabled ^ toggle_snap;
        let query = scene.query();
        if use_snap
            && let Some(hit) = snapper.snap_point_forced(scene, ray, camera, viewport_size, &SnapSubject::none())
        {
            let point = match hit.source.item() {
                Some(item) => query.bind_point(item, hit.position)?,
                None => query.absolute_point(hit.position),
            };
            return Some((Sample { point, position: hit.position }, Some(hit)));
        }
        if let Some(hit) = query.pick_ray(ray) {
            let point = query.bind_point(hit.item(), hit.point)?;
            return Some((Sample { point, position: hit.point }, None));
        }
        let grid = scene.view_options().grid.unwrap_or_else(|| scene.grid());
        if ray.direction.y.abs() > 1e-5 {
            let t = (grid.y - ray.origin.y) / ray.direction.y;
            if t > 0.0 && t.is_finite() {
                let position = ray.at(t);
                return Some((Sample { point: query.absolute_point(position), position }, None));
            }
        }
        None
    }
}

/// 在角顶点 `vertex` 处绘制两条臂之间的角度圆弧折线
fn push_angle_arc(lines: &mut LineSet, a: Vec3, vertex: Vec3, b: Vec3, radians: f32, color: [f32; 4]) {
    let da = a - vertex;
    let db = b - vertex;
    let la = da.length();
    let lb = db.length();
    if la <= 1e-5 || lb <= 1e-5 || radians <= 1e-3 || radians >= PI - 1e-3 {
        return;
    }
    let ua = da / la;
    let ub = db / lb;
    let axis = ua.cross(ub).normalize_or_zero();
    if axis.length_squared() < 0.25 {
        return;
    }
    let ortho = axis.cross(ua).normalize_or_zero();
    let radius = la.min(lb) * 0.28;
    const SEGS: usize = 16;
    let mut arc = Vec::with_capacity(SEGS + 1);
    for i in 0..=SEGS {
        let ang = (i as f32 / SEGS as f32) * radians;
        arc.push(vertex + (ua * ang.cos() + ortho * ang.sin()) * radius);
    }
    lines.push_polyline(&arc, false, color);
}

impl ViewportTool for MeasureTool {
    fn wake_source(&self) -> Option<&crate::ViewportWake> {
        Some(&self.wake)
    }

    fn hover(&self, cx: &ToolContext<'_>) -> Hover {
        if !self.is_active() {
            return Hover::Pass;
        }
        let toggle = cx.modifiers.contains(Modifiers::CONTROL) || cx.modifiers.contains(Modifiers::SUPER);
        let sampled = self.sample_point(cx.scene, cx.ray, cx.camera, cx.viewport_size, toggle);
        let (pt, snap_hit) = match sampled {
            Some((p, h)) => (Some(p.position), h),
            None => (None, None),
        };
        let need_visual = {
            let mut g = crate::lock(&self.inner);
            let had_pending = !g.pending.is_empty();
            let changed = g.hover_point != pt || g.last_snap != snap_hit;
            g.hover_point = pt;
            g.last_snap = snap_hit;
            changed && had_pending
        };
        show_snap_marker(cx.scene, snap_hit, cx.camera, cx.viewport_size);
        if need_visual {
            self.bump();
            self.sync_visuals(cx.scene);
            cx.request_redraw();
        } else if snap_hit.is_some() {
            cx.request_redraw();
        }
        Hover::Over(Cursor::Crosshair)
    }

    fn click(&self, cx: &ToolContext<'_>, _hit: Option<PickHit>) {
        if !self.is_active() {
            return;
        }
        let mode = self.mode();
        if mode == MeasureMode::Area {
            if let (Some(node), _) = cx.scene.edit_mode() {
                let _ = self.measure_selected_faces(cx.scene, node);
                cx.request_redraw();
            }
            return;
        }
        let toggle = cx.modifiers.contains(Modifiers::CONTROL) || cx.modifiers.contains(Modifiers::SUPER);
        let Some((pt, snap_hit)) = self.sample_point(cx.scene, cx.ray, cx.camera, cx.viewport_size, toggle) else {
            return;
        };
        let completed = {
            let mut g = crate::lock(&self.inner);
            g.last_snap = snap_hit;
            g.pending.push(pt);
            let binding = match (mode, g.pending.as_slice()) {
                (MeasureMode::Distance, [a, b]) => Some(Binding::Distance(a.point, b.point)),
                (MeasureMode::Angle, [a, v, b]) => Some(Binding::Angle(a.point, v.point, b.point)),
                _ => None,
            };
            if binding.is_some() {
                g.pending.clear();
                g.hover_point = None;
            }
            binding
        };
        if let Some(binding) = completed {
            self.bind(cx.scene, binding);
        }
        self.bump();
        self.sync_visuals(cx.scene);
        cx.request_redraw();
    }

    fn escape(&self) -> bool {
        let mut g = crate::lock(&self.inner);
        if g.pending.is_empty() {
            return false;
        }
        g.pending.clear();
        g.hover_point = None;
        g.last_snap = None;
        drop(g);
        self.bump();
        true
    }
}

/// 构造一条精致紧凑的测量文字标签（遵循等距留白与不拦指针约定）
pub(crate) fn measure_anchor_badge(label: impl Fn() -> String + 'static) -> Element {
    row()
        .padding_x(8)
        .padding_y(3)
        .radius(6)
        .background(Color::rgba(15, 23, 42, 0.86))
        .border(1.0, Color::rgba(148, 163, 184, 0.35))
        .hit_test(HitTest::None)
        .child(text(label).font_size(11).color(Color::rgb(241, 245, 249)))
        .into_element()
}
