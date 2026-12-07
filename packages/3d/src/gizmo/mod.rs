//! 专业三维变换操控器（[`GizmoState`] / [`GizmoMode`] / [`GizmoAxis`]）：
//! - 完整支持 **移动（Translate）**、**旋转（Rotate）** 与 **缩放（Scale）** 三大建模变换模式；
//! - 自动维持屏幕恒定像素视觉尺寸，无论相机拉近还是拉远都能精准抓握；
//! - 解析级射线-轴线 / 射线-平面 / 射线-圆环命中检测与无漂移拖拽求交，支持步长吸附（Snap）；
//! - 采用第 3 层无头状态设计：可直接传入 [`crate::Viewport3D::gizmo`] 开箱交互，也可脱离默认视口自行驱动。
//!
//! 它是用公开的扩展口接进视口的：交互是一个 [`ViewportTool`]，绘制是一个只属于这个视口的自定义通道
//! （[`CustomPassHook`]，第一次画时才建管线）。应用自己的工具也照这个样子写。

mod pass;

use std::f32::consts::TAU;
use std::sync::{Arc, Mutex};

use aureole::Cursor;

use crate::camera::{Camera3D, Projection3D};
use crate::extend::{CustomPassContext, CustomPassHook, CustomPassStage};
use crate::math::{Aabb, Mat4, Quat, Ray, Transform3D, Vec3};
use crate::renderer::Renderer3D;
use crate::scene::{NodeId, PickHit, Scene3D};
use crate::view::{Hover, ToolContext, Viewport3D, ViewportTool};

/// 三维变换操控器模式
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum GizmoMode {
    /// 平移（X/Y/Z 箭头 + XY/YZ/XZ 平面滑块）
    #[default]
    Translate,
    /// 旋转（X/Y/Z 三轴圆环）
    Rotate,
    /// 缩放（X/Y/Z 立方手柄 + 中心等比缩放块）
    Scale,
}

/// 三维操控器单个可交互手柄轴
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum GizmoAxis {
    /// X 轴（红）
    X,
    /// Y 轴（绿）
    Y,
    /// Z 轴（蓝）
    Z,
    /// XY 平面滑块
    Xy,
    /// YZ 平面滑块
    Yz,
    /// XZ 平面滑块
    Xz,
    /// 三轴等比缩放中心块
    Uniform,
}

impl GizmoAxis {
    /// 单轴手柄对应的单位方向向量
    pub fn direction(self) -> Option<Vec3> {
        match self {
            Self::X => Some(Vec3::X),
            Self::Y => Some(Vec3::Y),
            Self::Z => Some(Vec3::Z),
            _ => None,
        }
    }

    /// 平面手柄或旋转环对应的法线方向
    pub fn plane_normal(self) -> Option<Vec3> {
        match self {
            Self::X | Self::Yz => Some(Vec3::X),
            Self::Y | Self::Xz => Some(Vec3::Y),
            Self::Z | Self::Xy => Some(Vec3::Z),
            Self::Uniform => None,
        }
    }
}

#[derive(Clone, Debug)]
struct DragSession {
    node: NodeId,
    axis: GizmoAxis,
    mode: GizmoMode,
    origin_world: Vec3,
    initial_local: Transform3D,
    parent_inv: Mat4,
    start_param: f32,
    start_plane_pt: Vec3,
    start_angle: f32,
    plane_normal: Vec3,
    gizmo_scale: f32,
}

struct GizmoInner {
    selected: Option<NodeId>,
    mode: GizmoMode,
    visible: bool,
    hovered: Option<GizmoAxis>,
    drag: Option<DragSession>,
    snap_translate: Option<f32>,
    snap_rotate_deg: Option<f32>,
    snap_scale: Option<f32>,
    size_factor: f32,
    /// 单击物体时自动选中它（点空了取消选中）
    auto_select: bool,
}

/// 跨线程无头 3D 变换操控器句柄（`Clone + Send + Sync`）
#[derive(Clone)]
pub struct GizmoState {
    inner: Arc<Mutex<GizmoInner>>,
}

impl Default for GizmoState {
    fn default() -> Self {
        Self::new()
    }
}

impl std::fmt::Debug for GizmoState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let g = crate::lock(&self.inner);
        f.debug_struct("GizmoState")
            .field("selected", &g.selected)
            .field("mode", &g.mode)
            .field("hovered", &g.hovered)
            .field("dragging", &g.drag.is_some())
            .finish()
    }
}

/// 传给渲染通道的只读操控器快照
#[derive(Clone, Copy, Debug)]
pub(crate) struct GizmoRenderSnapshot {
    pub(crate) origin: Vec3,
    pub(crate) scale: f32,
    pub(crate) mode: GizmoMode,
    pub(crate) highlight: Option<GizmoAxis>,
}

impl GizmoState {
    /// 创建一个新的 3D 变换操控器（默认平移模式、可见、未选中任何节点）
    pub fn new() -> Self {
        Self {
            inner: Arc::new(Mutex::new(GizmoInner {
                selected: None,
                mode: GizmoMode::Translate,
                visible: true,
                hovered: None,
                drag: None,
                snap_translate: None,
                snap_rotate_deg: None,
                snap_scale: None,
                size_factor: 0.19,
                auto_select: true,
            })),
        }
    }

    /// 选中或取消选中要操控的场景节点
    pub fn select(&self, node: Option<NodeId>) {
        let mut g = crate::lock(&self.inner);
        if g.selected != node {
            g.selected = node;
            g.hovered = None;
            g.drag = None;
        }
    }

    /// 单击物体时要不要自动选中它（默认要；点空了取消选中）。关掉以后由应用自己调 [`Self::select`]
    pub fn set_auto_select(&self, auto_select: bool) {
        crate::lock(&self.inner).auto_select = auto_select;
    }

    /// 当前选中的节点编号
    pub fn selected(&self) -> Option<NodeId> {
        crate::lock(&self.inner).selected
    }

    /// 切换变换模式（平移 / 旋转 / 缩放）
    pub fn set_mode(&self, mode: GizmoMode) {
        let mut g = crate::lock(&self.inner);
        if g.mode != mode {
            g.mode = mode;
            g.hovered = None;
            g.drag = None;
        }
    }

    /// 读取当前变换模式
    pub fn mode(&self) -> GizmoMode {
        crate::lock(&self.inner).mode
    }

    /// 开关操控器绘制与命中响应
    pub fn set_visible(&self, visible: bool) {
        let mut g = crate::lock(&self.inner);
        g.visible = visible;
        if !visible {
            g.hovered = None;
            g.drag = None;
        }
    }

    /// 操控器是否处于可见状态
    pub fn is_visible(&self) -> bool {
        crate::lock(&self.inner).visible
    }

    /// 设置平移/旋转（角度）/缩放吸附步长（`None` 表示自由连续变换）
    pub fn set_snap(&self, translate: Option<f32>, rotate_deg: Option<f32>, scale: Option<f32>) {
        let mut g = crate::lock(&self.inner);
        g.snap_translate = translate.filter(|&v| v > 1e-4);
        g.snap_rotate_deg = rotate_deg.filter(|&v| v > 1e-3);
        g.snap_scale = scale.filter(|&v| v > 1e-4);
    }

    /// 当前悬停的手柄轴
    pub fn hovered_axis(&self) -> Option<GizmoAxis> {
        crate::lock(&self.inner).hovered
    }

    /// 当前是否正在拖拽操控器手柄
    pub fn is_dragging(&self) -> bool {
        crate::lock(&self.inner).drag.is_some()
    }

    /// 查询操控器在当前相机下的恒定屏幕尺寸世界缩放半径（便于外部精确对齐交互测试与辅助线）
    pub fn world_scale(&self, scene: &Scene3D, camera: &Camera3D) -> Option<f32> {
        self.render_snapshot(scene, camera).map(|s| s.scale)
    }

    /// 计算操控器在当前相机下的恒定屏幕尺寸世界缩放
    pub(crate) fn render_snapshot(&self, scene: &Scene3D, camera: &Camera3D) -> Option<GizmoRenderSnapshot> {
        let (selected, mode, visible, highlight, size_factor) = {
            let g = crate::lock(&self.inner);
            (g.selected, g.mode, g.visible, g.drag.as_ref().map(|d| d.axis).or(g.hovered), g.size_factor)
        };
        if !visible {
            return None;
        }
        let node = selected?;
        let origin = scene.node_world_position(node)?;
        let scale = gizmo_world_scale(origin, camera, size_factor);
        Some(GizmoRenderSnapshot { origin, scale, mode, highlight })
    }

    /// 对给定世界空间射线做手柄命中检测并更新悬停高亮，返回命中的手柄轴（以及高亮是否发生变化）
    pub fn update_hover(&self, ray: Ray, scene: &Scene3D, camera: &Camera3D) -> (Option<GizmoAxis>, bool) {
        let hit = self.hit_test(ray, scene, camera);
        let mut g = crate::lock(&self.inner);
        let changed = g.hovered != hit;
        g.hovered = hit;
        (hit, changed)
    }

    /// 纯只读手柄命中测试
    pub fn hit_test(&self, ray: Ray, scene: &Scene3D, camera: &Camera3D) -> Option<GizmoAxis> {
        let snap = self.render_snapshot(scene, camera)?;
        hit_test_gizmo(ray, snap.origin, snap.scale, snap.mode)
    }

    /// 在鼠标按下位置尝试抓住操控器手柄开始拖拽；命中手柄时返回 `true`（调用方应阻止相机旋转）
    pub fn begin_drag(&self, ray: Ray, scene: &Scene3D, camera: &Camera3D) -> bool {
        let Some(snap) = self.render_snapshot(scene, camera) else { return false };
        let Some(axis) = hit_test_gizmo(ray, snap.origin, snap.scale, snap.mode) else { return false };

        let node = {
            let g = crate::lock(&self.inner);
            let Some(n) = g.selected else { return false };
            n
        };
        let Some(initial_local) = scene.node_transform(node) else { return false };
        let parent_inv = scene
            .node_parent(node)
            .and_then(|p| scene.world_matrix(p))
            .and_then(Mat4::inverse)
            .unwrap_or(Mat4::IDENTITY);

        let view_dir = (camera.position - snap.origin).normalize_or_zero();
        let (plane_normal, start_plane_pt, start_param, start_angle) = match snap.mode {
            GizmoMode::Translate => match axis {
                GizmoAxis::X | GizmoAxis::Y | GizmoAxis::Z => {
                    let dir = axis.direction().unwrap_or(Vec3::X);
                    let pn = best_axis_plane_normal(dir, view_dir);
                    let p0 = ray_plane(ray, snap.origin, pn).unwrap_or(snap.origin);
                    (pn, p0, (p0 - snap.origin).dot(dir), 0.0)
                }
                GizmoAxis::Xy | GizmoAxis::Yz | GizmoAxis::Xz => {
                    let pn = axis.plane_normal().unwrap_or(Vec3::Y);
                    let p0 = ray_plane(ray, snap.origin, pn).unwrap_or(snap.origin);
                    (pn, p0, 0.0, 0.0)
                }
                GizmoAxis::Uniform => (view_dir, snap.origin, 0.0, 0.0),
            },
            GizmoMode::Rotate => {
                let pn = axis.plane_normal().unwrap_or(Vec3::Y);
                let p0 = ray_plane(ray, snap.origin, pn).unwrap_or(snap.origin + Vec3::X);
                let angle = angle_on_plane(p0 - snap.origin, pn);
                (pn, p0, 0.0, angle)
            }
            GizmoMode::Scale => match axis {
                GizmoAxis::X | GizmoAxis::Y | GizmoAxis::Z => {
                    let dir = axis.direction().unwrap_or(Vec3::X);
                    let pn = best_axis_plane_normal(dir, view_dir);
                    let p0 = ray_plane(ray, snap.origin, pn).unwrap_or(snap.origin + dir * snap.scale);
                    (pn, p0, (p0 - snap.origin).dot(dir), 0.0)
                }
                _ => {
                    let pn = if view_dir.length_squared() > 1e-4 { view_dir } else { Vec3::Z };
                    let p0 = ray_plane(ray, snap.origin, pn).unwrap_or(snap.origin);
                    let right = view_dir.cross(Vec3::Y).normalize_or_zero();
                    let up = right.cross(view_dir).normalize_or_zero();
                    let s0 = (p0 - snap.origin).dot(right + up);
                    (pn, p0, s0, 0.0)
                }
            },
        };

        let mut g = crate::lock(&self.inner);
        g.hovered = Some(axis);
        g.drag = Some(DragSession {
            node,
            axis,
            mode: snap.mode,
            origin_world: snap.origin,
            initial_local,
            parent_inv,
            start_param,
            start_plane_pt,
            start_angle,
            plane_normal,
            gizmo_scale: snap.scale,
        });
        true
    }

    /// 拖拽移动时根据最新世界空间射线实时更新节点变换；若正处于拖拽中返回 `true`
    pub fn update_drag(&self, ray: Ray, scene: &Scene3D, camera: &Camera3D) -> bool {
        let (session, snap_t, snap_r, snap_s) = {
            let g = crate::lock(&self.inner);
            let Some(d) = g.drag.clone() else { return false };
            (d, g.snap_translate, g.snap_rotate_deg, g.snap_scale)
        };

        let mut next = session.initial_local;
        match session.mode {
            GizmoMode::Translate => {
                let Some(hit) = ray_plane(ray, session.origin_world, session.plane_normal) else {
                    return true;
                };
                let world_delta = match session.axis {
                    GizmoAxis::X | GizmoAxis::Y | GizmoAxis::Z => {
                        let dir = session.axis.direction().unwrap_or(Vec3::X);
                        let mut amount = (hit - session.origin_world).dot(dir) - session.start_param;
                        if let Some(step) = snap_t {
                            amount = (amount / step).round() * step;
                        }
                        dir * amount
                    }
                    GizmoAxis::Xy | GizmoAxis::Yz | GizmoAxis::Xz => {
                        let mut d = hit - session.start_plane_pt;
                        if let Some(step) = snap_t {
                            d = Vec3::new((d.x / step).round() * step, (d.y / step).round() * step, (d.z / step).round() * step);
                        }
                        d
                    }
                    GizmoAxis::Uniform => Vec3::ZERO,
                };
                let local_delta = session.parent_inv.transform_vector3(world_delta);
                next.translation = session.initial_local.translation + local_delta;
            }
            GizmoMode::Rotate => {
                let Some(hit) = ray_plane(ray, session.origin_world, session.plane_normal) else {
                    return true;
                };
                let cur_angle = angle_on_plane(hit - session.origin_world, session.plane_normal);
                let mut delta = wrap_angle(cur_angle - session.start_angle);
                if let Some(step_deg) = snap_r {
                    let step = step_deg.to_radians();
                    delta = (delta / step).round() * step;
                }
                let q = Quat::from_axis_angle(session.plane_normal, delta);
                next.rotation = (q * session.initial_local.rotation).normalize();
            }
            GizmoMode::Scale => {
                let Some(hit) = ray_plane(ray, session.origin_world, session.plane_normal) else {
                    return true;
                };
                let denom = session.gizmo_scale.max(0.15);
                match session.axis {
                    GizmoAxis::X | GizmoAxis::Y | GizmoAxis::Z => {
                        let dir = session.axis.direction().unwrap_or(Vec3::X);
                        let cur = (hit - session.origin_world).dot(dir);
                        let mut factor = (1.0 + (cur - session.start_param) / denom).clamp(0.08, 12.0);
                        if let Some(step) = snap_s {
                            factor = ((factor / step).round() * step).max(step);
                        }
                        match session.axis {
                            GizmoAxis::X => next.scale.x = session.initial_local.scale.x * factor,
                            GizmoAxis::Y => next.scale.y = session.initial_local.scale.y * factor,
                            GizmoAxis::Z => next.scale.z = session.initial_local.scale.z * factor,
                            _ => {}
                        }
                    }
                    _ => {
                        let view_dir = (camera.position - session.origin_world).normalize_or_zero();
                        let right = view_dir.cross(Vec3::Y).normalize_or_zero();
                        let up = right.cross(view_dir).normalize_or_zero();
                        let cur = (hit - session.origin_world).dot(right + up);
                        let mut factor = (1.0 + (cur - session.start_param) / denom).clamp(0.08, 12.0);
                        if let Some(step) = snap_s {
                            factor = ((factor / step).round() * step).max(step);
                        }
                        next.scale = session.initial_local.scale * factor;
                    }
                }
            }
        }

        scene.set_transform(session.node, next);
        true
    }

    /// 结束当前拖拽会话
    pub fn end_drag(&self) {
        crate::lock(&self.inner).drag = None;
    }
}

/// 视口里的变换手柄：悬停高亮、按住手柄拖动、单击选中、`Esc` 取消选中、双击聚焦选中的物体
impl ViewportTool for GizmoState {
    fn hover(&self, cx: &ToolContext<'_>) -> Hover {
        let (hit, changed) = self.update_hover(cx.ray, cx.scene, cx.camera);
        if changed {
            cx.request_redraw();
        }
        if hit.is_some() { Hover::Over(Cursor::Pointer) } else { Hover::Pass }
    }

    fn press(&self, cx: &ToolContext<'_>) -> bool {
        let grabbed = self.begin_drag(cx.ray, cx.scene, cx.camera);
        if grabbed {
            cx.request_redraw();
        }
        grabbed
    }

    fn drag(&self, cx: &ToolContext<'_>) {
        if self.update_drag(cx.ray, cx.scene, cx.camera) {
            cx.request_redraw();
        }
    }

    fn release(&self, cx: &ToolContext<'_>) {
        self.end_drag();
        cx.request_redraw();
    }

    fn cancel(&self) {
        self.end_drag();
    }

    fn click(&self, cx: &ToolContext<'_>, hit: Option<PickHit>) {
        let node = hit.map(|h| h.node);
        let changed = {
            let g = crate::lock(&self.inner);
            g.auto_select && g.selected != node
        };
        if changed {
            self.select(node);
            cx.request_redraw();
        }
    }

    fn escape(&self) -> bool {
        if self.selected().is_none() {
            return false;
        }
        self.select(None);
        true
    }

    fn focus_bounds(&self, scene: &Scene3D) -> Option<Aabb> {
        let center = scene.node_world_position(self.selected()?)?;
        Some(Aabb::new(center - Vec3::splat(1.2), center + Vec3::splat(1.2)))
    }
}

/// 画手柄的通道：色调映射以后画在视口最上面，自带深度，不被场景挡住。第一次画时才建管线
struct GizmoOverlay {
    state: GizmoState,
    pass: Option<pass::GizmoPass>,
}

impl CustomPassHook for GizmoOverlay {
    fn stage(&self) -> CustomPassStage {
        CustomPassStage::AfterTonemap
    }

    fn encode(&mut self, cx: &mut CustomPassContext<'_>) {
        let Some(snap) = self.state.render_snapshot(cx.scene, &cx.camera) else { return };
        let pass = self.pass.get_or_insert_with(|| pass::GizmoPass::new(cx.device, cx.color_format));
        pass.ensure_target_format(cx.device, cx.color_format);
        pass.encode(cx.device, cx.queue, cx.encoder, cx.color_view, cx.size, cx.view_proj, cx.camera.position, snap);
    }
}

impl Renderer3D {
    /// 画这个变换手柄（只画；交互要自己调 [`GizmoState`] 的方法，或者用 [`Viewport3D::gizmo`]）
    pub fn with_gizmo(self, gizmo: GizmoState) -> Self {
        self.with_pass(GizmoOverlay { state: gizmo, pass: None })
    }
}

impl Viewport3D {
    /// 挂一个变换手柄：悬停高亮、拖动手柄移动 / 旋转 / 缩放、单击选中物体、`Esc` 取消选中、双击聚焦选中的物体
    pub fn gizmo(self, gizmo: GizmoState) -> Self {
        self.tool(gizmo.clone()).pass(GizmoOverlay { state: gizmo, pass: None })
    }
}

pub(crate) fn gizmo_world_scale(origin: Vec3, camera: &Camera3D, size_factor: f32) -> f32 {
    match camera.projection {
        Projection3D::Perspective { fov_y, .. } => {
            let dist = (camera.position - origin).length().max(0.25);
            (dist * (fov_y * 0.5).tan() * size_factor * 2.0).max(0.18)
        }
        Projection3D::Orthographic { half_height, .. } => (half_height * size_factor * 2.0).max(0.18),
    }
}

fn best_axis_plane_normal(axis: Vec3, view_dir: Vec3) -> Vec3 {
    let side = axis.cross(view_dir);
    if side.length_squared() < 1e-5 {
        let fallback = if axis.y.abs() < 0.9 { Vec3::Y } else { Vec3::X };
        return axis.cross(fallback).normalize_or_zero();
    }
    side.cross(axis).normalize_or_zero()
}

fn ray_plane(ray: Ray, plane_origin: Vec3, plane_normal: Vec3) -> Option<Vec3> {
    let denom = ray.direction.dot(plane_normal);
    if denom.abs() < 1e-5 {
        return None;
    }
    let t = (plane_origin - ray.origin).dot(plane_normal) / denom;
    if t >= 0.0 && t.is_finite() { Some(ray.at(t)) } else { None }
}

fn angle_on_plane(v: Vec3, normal: Vec3) -> f32 {
    let ref_a = if normal.y.abs() < 0.9 { Vec3::Y } else { Vec3::X };
    let u = normal.cross(ref_a).normalize_or_zero();
    let w = normal.cross(u).normalize_or_zero();
    v.dot(w).atan2(v.dot(u))
}

fn wrap_angle(mut a: f32) -> f32 {
    while a > std::f32::consts::PI {
        a -= TAU;
    }
    while a < -std::f32::consts::PI {
        a += TAU;
    }
    a
}

/// 射线到线段的最短距离（返回 `(距离, 射线参数 t)`）
fn ray_segment_distance(ray: Ray, p0: Vec3, p1: Vec3) -> Option<(f32, f32)> {
    let u = ray.direction;
    let v = p1 - p0;
    let w = ray.origin - p0;
    let a = u.dot(u);
    let b = u.dot(v);
    let c = v.dot(v);
    let d = u.dot(w);
    let e = v.dot(w);
    let denom = a * c - b * b;

    let (s, t) = if denom.abs() < 1e-6 {
        (0.0, (e / c.max(1e-6)).clamp(0.0, 1.0))
    } else {
        let t = ((a * e - b * d) / denom).clamp(0.0, 1.0);
        let s = (b * t - d) / a.max(1e-6);
        (s, t)
    };
    if s < 0.0 {
        return None;
    }
    let pt_ray = ray.origin + u * s;
    let pt_seg = p0 + v * t;
    Some(((pt_ray - pt_seg).length(), s))
}

fn hit_test_gizmo(ray: Ray, origin: Vec3, scale: f32, mode: GizmoMode) -> Option<GizmoAxis> {
    let mut best: Option<(GizmoAxis, f32)> = None;
    let consider = |best: &mut Option<(GizmoAxis, f32)>, axis: GizmoAxis, ray_t: f32| {
        if best.is_none_or(|(_, bt)| ray_t < bt) {
            *best = Some((axis, ray_t));
        }
    };

    match mode {
        GizmoMode::Translate => {
            // 1. 优先检查三个平面小方块（角部 [0.22..0.46]）
            let planes = [
                (GizmoAxis::Xy, Vec3::Z, Vec3::X, Vec3::Y),
                (GizmoAxis::Yz, Vec3::X, Vec3::Y, Vec3::Z),
                (GizmoAxis::Xz, Vec3::Y, Vec3::X, Vec3::Z),
            ];
            for (axis, n, u, v) in planes {
                if let Some(p) = ray_plane(ray, origin, n) {
                    let rel = (p - origin) / scale;
                    let cu = rel.dot(u);
                    let cv = rel.dot(v);
                    if (0.20..=0.48).contains(&cu) && (0.20..=0.48).contains(&cv) {
                        let t = (p - ray.origin).dot(ray.direction);
                        consider(&mut best, axis, t);
                    }
                }
            }
            if best.is_some() {
                return best.map(|(a, _)| a);
            }
            // 2. 检查三条主轴箭头
            let tol = scale * 0.11;
            for (axis, dir) in [(GizmoAxis::X, Vec3::X), (GizmoAxis::Y, Vec3::Y), (GizmoAxis::Z, Vec3::Z)] {
                if let Some((dist, t)) = ray_segment_distance(ray, origin + dir * (scale * 0.08), origin + dir * (scale * 1.06))
                    && dist <= tol
                {
                    consider(&mut best, axis, t);
                }
            }
        }
        GizmoMode::Rotate => {
            let radius = scale * 0.92;
            let ring_tol = scale * 0.13;
            for (axis, normal) in [(GizmoAxis::X, Vec3::X), (GizmoAxis::Y, Vec3::Y), (GizmoAxis::Z, Vec3::Z)] {
                if let Some(p) = ray_plane(ray, origin, normal) {
                    let dist_r = ((p - origin).length() - radius).abs();
                    if dist_r <= ring_tol {
                        let t = (p - ray.origin).dot(ray.direction);
                        consider(&mut best, axis, t);
                    }
                }
            }
        }
        GizmoMode::Scale => {
            // 1. 中心等比缩放块
            let center_r = scale * 0.16;
            if let Some((dist, _t)) = ray_segment_distance(ray, origin, origin + Vec3::new(1e-4, 0.0, 0.0))
                && dist <= center_r
            {
                return Some(GizmoAxis::Uniform);
            }
            // 2. 三轴缩放手柄
            let tol = scale * 0.11;
            for (axis, dir) in [(GizmoAxis::X, Vec3::X), (GizmoAxis::Y, Vec3::Y), (GizmoAxis::Z, Vec3::Z)] {
                if let Some((dist, t)) = ray_segment_distance(ray, origin + dir * (scale * 0.12), origin + dir * (scale * 1.04))
                    && dist <= tol
                {
                    consider(&mut best, axis, t);
                }
            }
        }
    }
    best.map(|(a, _)| a)
}

/// 渲染通道使用的轻量操控器顶点（位置 + 法线 + 线性 RGBA）
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub(crate) struct GizmoVertex {
    pub(crate) position: [f32; 3],
    pub(crate) normal: [f32; 3],
    pub(crate) color: [f32; 4],
}

impl GizmoVertex {
    pub(crate) fn to_bytes(verts: &[Self]) -> Vec<u8> {
        let mut out = Vec::with_capacity(verts.len() * 40);
        for v in verts {
            for f in v.position {
                out.extend_from_slice(&f.to_ne_bytes());
            }
            for f in v.normal {
                out.extend_from_slice(&f.to_ne_bytes());
            }
            for f in v.color {
                out.extend_from_slice(&f.to_ne_bytes());
            }
        }
        out
    }
}

/// 生成当前操控器快照对应的全套 3D 实心阴影网格顶点（直接以世界坐标提交，屏幕尺寸已恒定化）
pub(crate) fn build_gizmo_vertices(snap: GizmoRenderSnapshot) -> Vec<GizmoVertex> {
    let mut out = Vec::with_capacity(2048);
    let col = |axis: GizmoAxis, base: [f32; 4]| -> [f32; 4] {
        if snap.highlight == Some(axis) {
            [1.0, 0.72, 0.04, 1.0]
        } else {
            base
        }
    };
    // 线性空间高饱和三原色（经 sRGB 输出目标硬件编码后呈现锐利纯净的红/绿/蓝/金）
    let c_x = col(GizmoAxis::X, [0.92, 0.035, 0.035, 1.0]);
    let c_y = col(GizmoAxis::Y, [0.03, 0.74, 0.08, 1.0]);
    let c_z = col(GizmoAxis::Z, [0.035, 0.22, 0.96, 1.0]);

    let s = snap.scale;
    let o = snap.origin;

    match snap.mode {
        GizmoMode::Translate => {
            for (dir, color) in [(Vec3::X, c_x), (Vec3::Y, c_y), (Vec3::Z, c_z)] {
                push_cylinder(&mut out, o + dir * (s * 0.06), o + dir * (s * 0.78), s * 0.028, 12, color);
                push_cone(&mut out, o + dir * (s * 0.78), o + dir * (s * 1.05), s * 0.075, 14, color);
            }
            // 三个平面滑块
            push_plane_quad(&mut out, o, Vec3::X * s, Vec3::Y * s, 0.23, 0.44, col(GizmoAxis::Xy, [0.05, 0.24, 0.95, 0.78]));
            push_plane_quad(&mut out, o, Vec3::Y * s, Vec3::Z * s, 0.23, 0.44, col(GizmoAxis::Yz, [0.92, 0.04, 0.04, 0.78]));
            push_plane_quad(&mut out, o, Vec3::X * s, Vec3::Z * s, 0.23, 0.44, col(GizmoAxis::Xz, [0.03, 0.74, 0.09, 0.78]));
            // 中心亮银球枢轴
            push_box(&mut out, o, Vec3::splat(s * 0.065), [0.85, 0.85, 0.90, 1.0]);
        }
        GizmoMode::Rotate => {
            push_torus_ring(&mut out, o, Vec3::X, s * 0.92, s * 0.028, 40, 8, c_x);
            push_torus_ring(&mut out, o, Vec3::Y, s * 0.92, s * 0.028, 40, 8, c_y);
            push_torus_ring(&mut out, o, Vec3::Z, s * 0.92, s * 0.028, 40, 8, c_z);
        }
        GizmoMode::Scale => {
            for (dir, color) in [(Vec3::X, c_x), (Vec3::Y, c_y), (Vec3::Z, c_z)] {
                push_cylinder(&mut out, o + dir * (s * 0.12), o + dir * (s * 0.86), s * 0.028, 12, color);
                push_box(&mut out, o + dir * (s * 0.92), Vec3::splat(s * 0.085), color);
            }
            push_box(&mut out, o, Vec3::splat(s * 0.115), col(GizmoAxis::Uniform, [0.92, 0.92, 0.95, 1.0]));
        }
    }
    out
}

fn basis_from_dir(dir: Vec3) -> (Vec3, Vec3) {
    let ref_v = if dir.y.abs() < 0.9 { Vec3::Y } else { Vec3::X };
    let u = dir.cross(ref_v).normalize_or_zero();
    let v = dir.cross(u).normalize_or_zero();
    (u, v)
}

fn push_tri(out: &mut Vec<GizmoVertex>, a: Vec3, b: Vec3, c: Vec3, n: Vec3, color: [f32; 4]) {
    let na = n.normalize_or_zero().to_array();
    out.push(GizmoVertex { position: a.to_array(), normal: na, color });
    out.push(GizmoVertex { position: b.to_array(), normal: na, color });
    out.push(GizmoVertex { position: c.to_array(), normal: na, color });
}

fn push_cylinder(out: &mut Vec<GizmoVertex>, p0: Vec3, p1: Vec3, radius: f32, segs: usize, color: [f32; 4]) {
    let dir = (p1 - p0).normalize_or_zero();
    let (u, v) = basis_from_dir(dir);
    for i in 0..segs {
        let a0 = (i as f32 / segs as f32) * TAU;
        let a1 = ((i + 1) as f32 / segs as f32) * TAU;
        let n0 = u * a0.cos() + v * a0.sin();
        let n1 = u * a1.cos() + v * a1.sin();
        let b0 = p0 + n0 * radius;
        let b1 = p0 + n1 * radius;
        let t0 = p1 + n0 * radius;
        let t1 = p1 + n1 * radius;
        let n = (n0 + n1).normalize_or_zero();
        push_tri(out, b0, b1, t1, n, color);
        push_tri(out, b0, t1, t0, n, color);
    }
}

fn push_cone(out: &mut Vec<GizmoVertex>, base: Vec3, tip: Vec3, radius: f32, segs: usize, color: [f32; 4]) {
    let dir = (tip - base).normalize_or_zero();
    let (u, v) = basis_from_dir(dir);
    for i in 0..segs {
        let a0 = (i as f32 / segs as f32) * TAU;
        let a1 = ((i + 1) as f32 / segs as f32) * TAU;
        let n0 = u * a0.cos() + v * a0.sin();
        let n1 = u * a1.cos() + v * a1.sin();
        let b0 = base + n0 * radius;
        let b1 = base + n1 * radius;
        let side_n = ((n0 + n1) * 0.5 + dir * 0.35).normalize_or_zero();
        push_tri(out, b0, b1, tip, side_n, color);
        push_tri(out, base, b1, b0, -dir, color);
    }
}

fn push_plane_quad(out: &mut Vec<GizmoVertex>, o: Vec3, u: Vec3, v: Vec3, a: f32, b: f32, color: [f32; 4]) {
    let p00 = o + u * a + v * a;
    let p10 = o + u * b + v * a;
    let p11 = o + u * b + v * b;
    let p01 = o + u * a + v * b;
    let n = u.cross(v).normalize_or_zero();
    push_tri(out, p00, p10, p11, n, color);
    push_tri(out, p00, p11, p01, n, color);
    push_tri(out, p00, p11, p10, -n, color);
    push_tri(out, p00, p01, p11, -n, color);
}

fn push_box(out: &mut Vec<GizmoVertex>, center: Vec3, half: Vec3, color: [f32; 4]) {
    let faces = [
        (Vec3::X, Vec3::Y, Vec3::Z),
        (-Vec3::X, Vec3::Y, -Vec3::Z),
        (Vec3::Y, Vec3::Z, Vec3::X),
        (-Vec3::Y, Vec3::Z, -Vec3::X),
        (Vec3::Z, Vec3::X, Vec3::Y),
        (-Vec3::Z, Vec3::X, -Vec3::Y),
    ];
    for (n, u, v) in faces {
        let c = center + n * Vec3::new(n.x.abs() * half.x, n.y.abs() * half.y, n.z.abs() * half.z).length();
        let hu = u * Vec3::new(u.x.abs() * half.x, u.y.abs() * half.y, u.z.abs() * half.z).length();
        let hv = v * Vec3::new(v.x.abs() * half.x, v.y.abs() * half.y, v.z.abs() * half.z).length();
        let p00 = c - hu - hv;
        let p10 = c + hu - hv;
        let p11 = c + hu + hv;
        let p01 = c - hu + hv;
        push_tri(out, p00, p10, p11, n, color);
        push_tri(out, p00, p11, p01, n, color);
    }
}

fn push_torus_ring(
    out: &mut Vec<GizmoVertex>,
    center: Vec3,
    normal: Vec3,
    major_r: f32,
    minor_r: f32,
    major_segs: usize,
    minor_segs: usize,
    color: [f32; 4],
) {
    let (u, v) = basis_from_dir(normal);
    for i in 0..major_segs {
        let t0 = (i as f32 / major_segs as f32) * TAU;
        let t1 = ((i + 1) as f32 / major_segs as f32) * TAU;
        let r0 = u * t0.cos() + v * t0.sin();
        let r1 = u * t1.cos() + v * t1.sin();
        let c0 = center + r0 * major_r;
        let c1 = center + r1 * major_r;
        for j in 0..minor_segs {
            let p0 = (j as f32 / minor_segs as f32) * TAU;
            let p1 = ((j + 1) as f32 / minor_segs as f32) * TAU;
            let n00 = r0 * p0.cos() + normal * p0.sin();
            let n01 = r0 * p1.cos() + normal * p1.sin();
            let n10 = r1 * p0.cos() + normal * p0.sin();
            let n11 = r1 * p1.cos() + normal * p1.sin();
            let v00 = c0 + n00 * minor_r;
            let v01 = c0 + n01 * minor_r;
            let v10 = c1 + n10 * minor_r;
            let v11 = c1 + n11 * minor_r;
            let fn0 = (n00 + n10 + n11).normalize_or_zero();
            let fn1 = (n00 + n11 + n01).normalize_or_zero();
            push_tri(out, v00, v10, v11, fn0, color);
            push_tri(out, v00, v11, v01, fn1, color);
        }
    }
}
