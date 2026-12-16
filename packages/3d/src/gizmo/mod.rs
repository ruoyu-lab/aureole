//! 专业三维变换操控器（[`GizmoState`] / [`GizmoMode`] / [`GizmoAxis`]）：
//! - 完整支持 **移动（Translate）**、**旋转（Rotate）** 与 **缩放（Scale）** 三大建模变换模式；
//! - 自动维持屏幕恒定像素视觉尺寸，无论相机拉近还是拉远都能精准抓握；
//! - 解析级射线-轴线 / 射线-平面 / 射线-圆环命中检测与无漂移拖拽求交，支持步长吸附（Snap）；
//! - 采用第 3 层无头状态设计：可直接传入 [`crate::Viewport3D::gizmo`] 开箱交互，也可脱离默认视口自行驱动。
//!
//! 它是用公开的扩展口接进视口的：交互是一个 [`ViewportTool`]，绘制是一个只属于这个视口的自定义通道
//! （[`CustomPassHook`]，第一次画时才建管线）。应用自己的工具也照这个样子写。

pub(crate) mod pass;

use std::f32::consts::TAU;
use std::sync::{Arc, Mutex};

use aureole::Cursor;
#[cfg(feature = "editing")]
use aureole::Modifiers;

use crate::camera::{Camera3D, Projection3D};
#[cfg(feature = "editing")]
use crate::editing::{OVERLAY_SLOT_SNAP, SnapHit, SnapSubject, Snapper, show_snap_marker};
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
    /// 拖的是哪个场景里的节点（取消拖动时把变换放回去）
    scene: Scene3D,
    node: NodeId,
    axis: GizmoAxis,
    mode: GizmoMode,
    origin_world: Vec3,
    initial_local: Transform3D,
    parent_inv: Mat4,
    start_param: f32,
    start_plane_pt: Vec3,
    ring: RingDrag,
    plane_normal: Vec3,
    gizmo_scale: f32,
}

struct GizmoInner {
    selected: Option<NodeId>,
    mode: GizmoMode,
    visible: bool,
    hovered: Option<GizmoAxis>,
    drag: Option<DragSession>,
    /// 拖拽期间打开的场景历史合并会话（释放锁后结束合并，避免锁序冲突）
    #[cfg(feature = "editing")]
    merge_scene: Option<Scene3D>,
    /// 可选三维吸附器（移动吸附点/边/中点/面/网格，旋转缩放按步进）
    #[cfg(feature = "editing")]
    snapper: Option<Snapper>,
    /// 最近一次拖拽吸附命中（供状态栏或测试读取）
    #[cfg(feature = "editing")]
    last_snap_hit: Option<SnapHit>,
    snap_translate: Option<f32>,
    snap_rotate_deg: Option<f32>,
    snap_scale: Option<f32>,
    size_factor: f32,
    /// 单击物体时自动选中它（点空了取消选中）
    auto_select: bool,
    /// 手柄挂在场景选中的节点上（[`Scene3D::selection`] 的最后一个），不自己记选中
    follow_selection: bool,
}

#[cfg(feature = "editing")]
impl Drop for GizmoInner {
    fn drop(&mut self) {
        if let Some(scene) = self.merge_scene.take() {
            scene.clear_overlay_shapes(OVERLAY_SLOT_SNAP);
            scene.end_merge();
        }
    }
}

/// 跨线程无头 3D 变换操控器句柄（`Clone + Send + Sync`）
#[derive(Clone)]
pub struct GizmoState {
    inner: Arc<Mutex<GizmoInner>>,
    viewports: crate::ViewportWake,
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
    /// 从手柄看向相机的单位方向（正交相机为视线反方向）
    pub(crate) view: Vec3,
}

impl GizmoRenderSnapshot {
    pub(crate) fn new(origin: Vec3, scale: f32, mode: GizmoMode, highlight: Option<GizmoAxis>, camera: &Camera3D) -> Self {
        let view = match camera.projection {
            Projection3D::Perspective { .. } => (camera.position - origin).normalize_or_zero(),
            Projection3D::Orthographic { .. } => (camera.position - camera.target).normalize_or_zero(),
        };
        Self { origin, scale, mode, highlight, view }
    }

    /// 手柄某部分此刻的可见度（0 看不见、1 完全可见）：轴几乎正对相机、平面块几乎侧对相机时，
    /// 屏幕上指针挪一点就要换算成世界里很远，拖起来会乱跳，所以淡出并且不给按
    pub(crate) fn visibility(&self, axis: GizmoAxis) -> f32 {
        let facing = |v: Vec3| v.dot(self.view).abs();
        match (self.mode, axis) {
            (GizmoMode::Translate | GizmoMode::Scale, GizmoAxis::X | GizmoAxis::Y | GizmoAxis::Z) => {
                1.0 - smoothstep(0.95, 0.985, facing(axis.direction().unwrap_or(Vec3::X)))
            }
            (GizmoMode::Translate, GizmoAxis::Xy | GizmoAxis::Yz | GizmoAxis::Xz) => {
                smoothstep(0.1, 0.22, facing(axis.plane_normal().unwrap_or(Vec3::Y)))
            }
            _ => 1.0,
        }
    }

    /// 能不能按住拖（淡到一半以下就不给按）
    pub(crate) fn grabbable(&self, axis: GizmoAxis) -> bool {
        self.visibility(axis) > 0.5
    }
}

fn smoothstep(edge0: f32, edge1: f32, x: f32) -> f32 {
    let t = ((x - edge0) / (edge1 - edge0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

impl GizmoState {
    /// 创建一个新的 3D 变换操控器（默认平移模式、可见、未选中任何节点）
    pub fn new() -> Self {
        Self {
            viewports: Default::default(),
            inner: Arc::new(Mutex::new(GizmoInner {
                selected: None,
                mode: GizmoMode::Translate,
                visible: true,
                hovered: None,
                drag: None,
                #[cfg(feature = "editing")]
                merge_scene: None,
                #[cfg(feature = "editing")]
                snapper: None,
                #[cfg(feature = "editing")]
                last_snap_hit: None,
                snap_translate: None,
                snap_rotate_deg: None,
                snap_scale: None,
                size_factor: 0.19,
                auto_select: true,
                follow_selection: false,
            })),
        }
    }

    // 切换选中、模式和可见性时结束旧交互。场景操作和视口通知都在释放手柄锁之后。
    fn change(&self, update: impl FnOnce(&mut GizmoInner) -> bool) {
        let mut g = crate::lock(&self.inner);
        if !update(&mut g) {
            return;
        }
        g.hovered = None;
        g.drag = None;
        #[cfg(feature = "editing")]
        let finish_scene = g.merge_scene.take();
        drop(g);
        #[cfg(feature = "editing")]
        if let Some(scene) = finish_scene {
            scene.clear_overlay_shapes(OVERLAY_SLOT_SNAP);
            scene.end_merge();
        }
        self.viewports.wake(false);
    }

    /// 选中或取消选中要操控的场景节点
    pub fn select(&self, node: Option<NodeId>) {
        self.change(|g| std::mem::replace(&mut g.selected, node) != node);
    }

    /// 单击物体时要不要自动选中它（默认要；点空了取消选中）。关掉以后由应用自己调 [`Self::select`]
    pub fn set_auto_select(&self, auto_select: bool) {
        crate::lock(&self.inner).auto_select = auto_select;
    }

    /// 手柄跟着场景选中走（默认不跟）：挂在 [`Scene3D::selection`] 的最后一个节点上，场景选中变了
    /// （点选、撤销、重做、应用自己改）手柄跟着挪或消失，选中清空时不显示。
    /// 开着时 [`Self::select`] 和单击自动选中不再起作用，选谁由场景选中决定
    pub fn set_follow_selection(&self, follow: bool) {
        let changed = std::mem::replace(&mut crate::lock(&self.inner).follow_selection, follow) != follow;
        if changed {
            self.viewports.wake(false);
        }
    }

    /// 手柄是否跟着场景选中走
    pub fn follows_selection(&self) -> bool {
        crate::lock(&self.inner).follow_selection
    }

    /// 跟着场景选中时，把手柄挂到场景当前选中的节点上
    fn sync_with_scene(&self, scene: &Scene3D) {
        if !self.follows_selection() {
            return;
        }
        // 场景的选中变化已经通知了对应的视口。读取时同步本次绘制的目标，
        // 不向共享手柄的其他场景回传通知，也不打断读取场景期间开始的拖动。
        let wanted = scene.selection().last().copied();
        let mut g = crate::lock(&self.inner);
        if g.follow_selection && g.drag.is_none() && g.selected != wanted {
            g.selected = wanted;
            g.hovered = None;
        }
    }

    /// 当前选中的节点编号
    pub fn selected(&self) -> Option<NodeId> {
        crate::lock(&self.inner).selected
    }

    /// 切换变换模式（平移 / 旋转 / 缩放）
    pub fn set_mode(&self, mode: GizmoMode) {
        self.change(|g| std::mem::replace(&mut g.mode, mode) != mode);
    }

    /// 读取当前变换模式
    pub fn mode(&self) -> GizmoMode {
        crate::lock(&self.inner).mode
    }

    /// 开关操控器绘制与命中响应
    pub fn set_visible(&self, visible: bool) {
        self.change(|g| std::mem::replace(&mut g.visible, visible) != visible);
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

    /// 绑定三维吸附器（[`Snapper`]）：移动时自动吸附到网格/点/边/中点/面并绘制吸附标记，
    /// 旋转与缩放按步进吸附；交互拖动时按住 `Ctrl`/`Command` 可临时开关吸附。
    #[cfg(feature = "editing")]
    pub fn set_snapper(&self, snapper: Option<Snapper>) {
        let mut g = crate::lock(&self.inner);
        g.snapper = snapper;
        if g.snapper.is_none() {
            g.last_snap_hit = None;
        }
    }

    /// 读取当前绑定的三维吸附器
    #[cfg(feature = "editing")]
    pub fn snapper(&self) -> Option<Snapper> {
        crate::lock(&self.inner).snapper.clone()
    }

    /// 读取最近一次拖拽中的吸附命中结果
    #[cfg(feature = "editing")]
    pub fn last_snap_hit(&self) -> Option<SnapHit> {
        crate::lock(&self.inner).last_snap_hit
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
        self.sync_with_scene(scene);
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
        Some(GizmoRenderSnapshot::new(origin, scale, mode, highlight, camera))
    }

    /// 对给定世界空间射线做手柄命中检测并更新悬停高亮，返回命中的手柄轴（以及高亮是否发生变化）
    pub fn update_hover(&self, ray: Ray, scene: &Scene3D, camera: &Camera3D) -> (Option<GizmoAxis>, bool) {
        let hit = self.hit_test(ray, scene, camera);
        let mut g = crate::lock(&self.inner);
        let changed = g.hovered != hit;
        g.hovered = hit;
        drop(g);
        if changed {
            self.viewports.wake(false);
        }
        (hit, changed)
    }

    /// 纯只读手柄命中测试
    pub fn hit_test(&self, ray: Ray, scene: &Scene3D, camera: &Camera3D) -> Option<GizmoAxis> {
        let snap = self.render_snapshot(scene, camera)?;
        hit_test_gizmo(ray, &snap)
    }

    /// 在鼠标按下位置尝试抓住操控器手柄开始拖拽；命中手柄时返回 `true`（调用方应阻止相机旋转）
    pub fn begin_drag(&self, ray: Ray, scene: &Scene3D, camera: &Camera3D) -> bool {
        let Some(snap) = self.render_snapshot(scene, camera) else { return false };
        let Some(axis) = hit_test_gizmo(ray, &snap) else { return false };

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
        let (plane_normal, start_plane_pt, start_param, _) = match snap.mode {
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
                    let (right, up) = screen_right_up(camera);
                    let s0 = (p0 - snap.origin).dot(right + up);
                    (pn, p0, s0, 0.0)
                }
            },
        };

        #[cfg(feature = "editing")]
        let prev_merge = {
            let mut g = crate::lock(&self.inner);
            g.hovered = Some(axis);
            g.drag = Some(DragSession {
                scene: scene.clone(),
                node,
                axis,
                mode: snap.mode,
                origin_world: snap.origin,
                initial_local,
                parent_inv,
                start_param,
                start_plane_pt,
                ring: RingDrag::begin(ray, snap.origin, plane_normal, snap.view, snap.scale * 0.92),
                plane_normal,
                gizmo_scale: snap.scale,
            });
            g.merge_scene.replace(scene.clone())
        };
        #[cfg(not(feature = "editing"))]
        {
            let mut g = crate::lock(&self.inner);
            g.hovered = Some(axis);
            g.drag = Some(DragSession {
                scene: scene.clone(),
                node,
                axis,
                mode: snap.mode,
                origin_world: snap.origin,
                initial_local,
                parent_inv,
                start_param,
                start_plane_pt,
                ring: RingDrag::begin(ray, snap.origin, plane_normal, snap.view, snap.scale * 0.92),
                plane_normal,
                gizmo_scale: snap.scale,
            });
        }
        #[cfg(feature = "editing")]
        {
            if let Some(prev) = prev_merge {
                prev.end_merge();
            }
            let label = match snap.mode {
                GizmoMode::Translate => "移动",
                GizmoMode::Rotate => "旋转",
                GizmoMode::Scale => "缩放",
            };
            scene.begin_merge(label);
        }
        self.viewports.wake(false);
        true
    }

    /// 拖拽移动时根据最新世界空间射线实时更新节点变换；若正处于拖拽中返回 `true`
    pub fn update_drag(&self, ray: Ray, scene: &Scene3D, camera: &Camera3D) -> bool {
        #[cfg(feature = "editing")]
        {
            self.update_drag_inner(ray, scene, camera, None, false)
        }
        #[cfg(not(feature = "editing"))]
        {
            self.update_drag_plain(ray, scene, camera)
        }
    }

    /// 带屏幕吸附支持的拖拽更新（`toggle_snap` 为 `true` 时临时反转吸附开关，对应按住 `Ctrl`/`Command`）
    #[cfg(feature = "editing")]
    pub fn update_drag_with_snap(
        &self,
        ray: Ray,
        scene: &Scene3D,
        camera: &Camera3D,
        viewport_size: [f32; 2],
        toggle_snap: bool,
    ) -> bool {
        self.update_drag_inner(ray, scene, camera, Some(viewport_size), toggle_snap)
    }

    #[cfg(feature = "editing")]
    fn update_drag_inner(
        &self,
        ray: Ray,
        scene: &Scene3D,
        camera: &Camera3D,
        viewport_size: Option<[f32; 2]>,
        toggle_snap: bool,
    ) -> bool {
        let (session, snap_t, snap_r, snap_s, snapper, merge_scene) = {
            let g = crate::lock(&self.inner);
            let Some(d) = g.drag.clone() else { return false };
            (d, g.snap_translate, g.snap_rotate_deg, g.snap_scale, g.snapper.clone(), g.merge_scene.clone())
        };
        if merge_scene.is_some_and(|s| s.merge_closed_externally()) {
            // 拖动途中撤销或重做了：这次拖动已经收尾，不再跟着指针走
            let mut g = crate::lock(&self.inner);
            g.drag = None;
            g.merge_scene = None;
            g.last_snap_hit = None;
            drop(g);
            scene.clear_overlay_shapes(OVERLAY_SLOT_SNAP);
            self.viewports.wake(false);
            return false;
        }

        let snap_active = match &snapper {
            Some(sp) => sp.options().enabled ^ toggle_snap,
            None => toggle_snap && (snap_t.is_some() || snap_r.is_some() || snap_s.is_some()),
        };
        let mut active_hit: Option<SnapHit> = None;
        let mut next = session.initial_local;

        match session.mode {
            GizmoMode::Translate => {
                let mut world_delta_override: Option<Vec3> = None;
                if snap_active
                    && let (Some(sp), Some(vp)) = (&snapper, viewport_size)
                    && let Some(hit) = sp.snap_point_forced(scene, ray, camera, vp, &SnapSubject::node(session.node))
                    && usable_translate_snap(hit.kind, session.axis)
                {
                    active_hit = Some(hit);
                    let rel = hit.position - session.origin_world;
                    world_delta_override = match session.axis {
                        GizmoAxis::X | GizmoAxis::Y | GizmoAxis::Z => {
                            let dir = session.axis.direction().unwrap_or(Vec3::X);
                            Some(dir * rel.dot(dir))
                        }
                        GizmoAxis::Xy | GizmoAxis::Yz | GizmoAxis::Xz => {
                            let pn = session.plane_normal;
                            Some(rel - pn * rel.dot(pn))
                        }
                        GizmoAxis::Uniform => Some(rel),
                    };
                }
                let world_delta = if let Some(d) = world_delta_override {
                    d
                } else {
                    let Some(hit) = ray_plane(ray, session.origin_world, session.plane_normal) else {
                        return true;
                    };
                    let step_t = if snap_active {
                        snapper.as_ref().and_then(|s| s.options().grid_step).or(snap_t)
                    } else if snapper.is_none() {
                        snap_t
                    } else {
                        None
                    };
                    match session.axis {
                        GizmoAxis::X | GizmoAxis::Y | GizmoAxis::Z => {
                            let dir = session.axis.direction().unwrap_or(Vec3::X);
                            let mut amount = (hit - session.origin_world).dot(dir) - session.start_param;
                            if let Some(step) = step_t {
                                amount = (amount / step).round() * step;
                            }
                            dir * amount
                        }
                        GizmoAxis::Xy | GizmoAxis::Yz | GizmoAxis::Xz => {
                            let mut d = hit - session.start_plane_pt;
                            if let Some(step) = step_t {
                                d = Vec3::new((d.x / step).round() * step, (d.y / step).round() * step, (d.z / step).round() * step);
                            }
                            d
                        }
                        GizmoAxis::Uniform => Vec3::ZERO,
                    }
                };
                let local_delta = session.parent_inv.transform_vector3(world_delta);
                next.translation = session.initial_local.translation + local_delta;
            }
            GizmoMode::Rotate => {
                let mut ring = session.ring;
                let mut delta = ring.update(ray);
                if let Some(d) = crate::lock(&self.inner).drag.as_mut() {
                    d.ring = ring;
                }
                let step_r = if snap_active {
                    snapper.as_ref().and_then(|s| s.options().angle_step_deg).or(snap_r)
                } else if snapper.is_none() {
                    snap_r
                } else {
                    None
                };
                if let Some(step_deg) = step_r {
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
                let step_s = if snap_active {
                    snapper.as_ref().and_then(|s| s.options().scale_step).or(snap_s)
                } else if snapper.is_none() {
                    snap_s
                } else {
                    None
                };
                match session.axis {
                    GizmoAxis::X | GizmoAxis::Y | GizmoAxis::Z => {
                        let dir = session.axis.direction().unwrap_or(Vec3::X);
                        let cur = (hit - session.origin_world).dot(dir);
                        let mut factor = (1.0 + (cur - session.start_param) / denom).clamp(0.08, 12.0);
                        if let Some(step) = step_s {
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
                        let (right, up) = screen_right_up(camera);
                        let cur = (hit - session.origin_world).dot(right + up);
                        let mut factor = (1.0 + (cur - session.start_param) / denom).clamp(0.08, 12.0);
                        if let Some(step) = step_s {
                            factor = ((factor / step).round() * step).max(step);
                        }
                        next.scale = session.initial_local.scale * factor;
                    }
                }
            }
        }

        crate::lock(&self.inner).last_snap_hit = active_hit;
        if let Some(vp) = viewport_size {
            show_snap_marker(scene, active_hit, camera, vp);
        }
        scene.set_transform(session.node, next);
        true
    }

    #[cfg(not(feature = "editing"))]
    fn update_drag_plain(&self, ray: Ray, scene: &Scene3D, camera: &Camera3D) -> bool {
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
                let mut ring = session.ring;
                let mut delta = ring.update(ray);
                if let Some(d) = crate::lock(&self.inner).drag.as_mut() {
                    d.ring = ring;
                }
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
                        let (right, up) = screen_right_up(camera);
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

    /// 结束当前拖拽会话（开启历史记录时自动将本次拖拽合并为单步历史）
    /// 取消正在进行的拖动：节点变换放回按下时的样子，这次拖动不进撤销历史（拖动中按 `Esc`、拖动被打断时用）。
    /// 没在拖时什么都不做
    pub fn cancel_drag(&self) {
        let (session, merge_scene) = {
            let mut g = crate::lock(&self.inner);
            let Some(session) = g.drag.take() else { return };
            #[cfg(feature = "editing")]
            {
                g.last_snap_hit = None;
            }
            #[cfg(feature = "editing")]
            let merge_scene = g.merge_scene.take();
            #[cfg(not(feature = "editing"))]
            let merge_scene: Option<Scene3D> = None;
            (session, merge_scene)
        };
        self.viewports.wake(false);
        session.scene.set_transform(session.node, session.initial_local);
        if let Some(scene) = merge_scene {
            #[cfg(feature = "editing")]
            {
                scene.clear_overlay_shapes(OVERLAY_SLOT_SNAP);
                scene.cancel_merge();
            }
            #[cfg(not(feature = "editing"))]
            let _ = scene;
        }
    }

    /// 结束拖动，这次拖动合成一步撤销
    pub fn end_drag(&self) {
        let mut g = crate::lock(&self.inner);
        if g.drag.take().is_none() {
            return;
        }
        #[cfg(feature = "editing")]
        let finish_scene = {
            g.last_snap_hit = None;
            g.merge_scene.take()
        };
        drop(g);
        self.viewports.wake(false);
        #[cfg(feature = "editing")]
        if let Some(scene) = finish_scene {
            scene.clear_overlay_shapes(OVERLAY_SLOT_SNAP);
            scene.end_merge();
        }
    }
}

/// 视口里的变换手柄：悬停高亮、按住手柄拖动、单击选中、`Esc` 取消选中、双击聚焦选中的物体
impl ViewportTool for GizmoState {
    fn wake_source(&self) -> Option<&crate::ViewportWake> {
        Some(&self.viewports)
    }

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
        #[cfg(feature = "editing")]
        let updated = {
            let toggle = cx.modifiers.contains(Modifiers::CONTROL) || cx.modifiers.contains(Modifiers::SUPER);
            self.update_drag_with_snap(cx.ray, cx.scene, cx.camera, cx.viewport_size, toggle)
        };
        #[cfg(not(feature = "editing"))]
        let updated = self.update_drag(cx.ray, cx.scene, cx.camera);
        if updated {
            cx.request_redraw();
        }
    }

    fn release(&self, cx: &ToolContext<'_>) {
        self.end_drag();
        cx.request_redraw();
    }

    fn cancel(&self) {
        self.cancel_drag();
    }

    fn click(&self, cx: &ToolContext<'_>, hit: Option<PickHit>) {
        let node = hit.map(|h| h.node);
        let changed = {
            let g = crate::lock(&self.inner);
            g.auto_select && !g.follow_selection && g.selected != node
        };
        if changed {
            self.select(node);
            cx.request_redraw();
        }
    }

    fn escape(&self) -> bool {
        if self.selected().is_none() || self.follows_selection() {
            return false;
        }
        self.select(None);
        true
    }

    fn focus_bounds(&self, scene: &Scene3D) -> Option<Aabb> {
        self.sync_with_scene(scene);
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
    /// 挂一个变换手柄：悬停高亮、拖动手柄移动 / 旋转 / 缩放、单击选中物体、`Esc` 取消选中、双击聚焦选中的物体。
    /// 在视口外修改手柄的选中、模式或可见性会自动请求重画。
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

/// 沿轴、在平面上移动时不用网格吸附点：网格交点在地面上，投影到轴上就是“挪到地面的高度”
/// （往上拖一个面，指针甩出模型、只剩网格可吸，面就一下子陷到底）。这时网格吸附改由按网格步长取整拖动量来做；
/// 自由移动（`Uniform`）照旧吸到网格交点
#[cfg(feature = "editing")]
pub(crate) fn usable_translate_snap(kind: crate::editing::SnapKind, axis: GizmoAxis) -> bool {
    kind != crate::editing::SnapKind::Grid || axis == GizmoAxis::Uniform
}

pub(crate) fn best_axis_plane_normal(axis: Vec3, view_dir: Vec3) -> Vec3 {
    let side = axis.cross(view_dir);
    if side.length_squared() < 1e-5 {
        let fallback = if axis.y.abs() < 0.9 { Vec3::Y } else { Vec3::X };
        return axis.cross(fallback).normalize_or_zero();
    }
    side.cross(axis).normalize_or_zero()
}

pub(crate) fn ray_plane(ray: Ray, plane_origin: Vec3, plane_normal: Vec3) -> Option<Vec3> {
    let denom = ray.direction.dot(plane_normal);
    if denom.abs() < 1e-5 {
        return None;
    }
    let t = (plane_origin - ray.origin).dot(plane_normal) / denom;
    if t >= 0.0 && t.is_finite() { Some(ray.at(t)) } else { None }
}

/// 拖旋转环时的转角跟踪：环正对相机时用射线打到环所在平面上的角度，逐帧累加（转过半圈也不折回）；
/// 环侧对相机（平面几乎和视线平行）时射线打到环平面的点会跑到很远，改按指针沿环切线方向在屏幕上挪了多远算，
/// 挪一个环半径算转一弧度
#[derive(Clone, Copy, Debug)]
pub(crate) struct RingDrag {
    pivot: Vec3,
    normal: Vec3,
    view: Vec3,
    radius: f32,
    /// 侧对时：按下处在视平面上的点、环切线在视平面里的单位方向
    tangent: Option<(Vec3, Vec3)>,
    last_angle: f32,
    total: f32,
}

impl RingDrag {
    pub(crate) fn begin(ray: Ray, pivot: Vec3, normal: Vec3, view: Vec3, radius: f32) -> Self {
        let mut drag = Self { pivot, normal, view, radius: radius.max(1e-6), tangent: None, last_angle: 0.0, total: 0.0 };
        let ring_point = ray_plane(ray, pivot, normal).filter(|_| normal.dot(view).abs() >= 0.3);
        match ring_point {
            Some(p) => drag.last_angle = angle_on_plane(p - pivot, normal),
            None => {
                let start = ray_plane(ray, pivot, view).unwrap_or(pivot);
                let mut radial = start - pivot;
                radial = radial - normal * radial.dot(normal);
                let radial = if radial.length_squared() > 1e-10 { radial.normalize_or_zero() } else { basis_from_dir(normal).0 };
                let t = normal.cross(radial);
                let along_view = t - view * t.dot(view);
                let dir = if along_view.length_squared() > 1e-6 { along_view.normalize_or_zero() } else { view.cross(normal).normalize_or_zero() };
                drag.tangent = Some((start, dir));
            }
        }
        drag
    }

    /// 按最新的指针射线更新，返回从按下到现在一共转了多少弧度（绕 `normal`）
    pub(crate) fn update(&mut self, ray: Ray) -> f32 {
        match self.tangent {
            Some((start, dir)) => {
                if let Some(h) = ray_plane(ray, self.pivot, self.view) {
                    self.total = (h - start).dot(dir) / self.radius;
                }
            }
            None => {
                if let Some(h) = ray_plane(ray, self.pivot, self.normal) {
                    let a = angle_on_plane(h - self.pivot, self.normal);
                    self.total += wrap_angle(a - self.last_angle);
                    self.last_angle = a;
                }
            }
        }
        self.total
    }
}

/// 相机画面的右方向和上方向（世界空间单位向量）：等比缩放按指针往画面右上挪了多远算。
/// 从相机自己的朝向取，不用“视线叉乘世界上方”：那样从正上方往下看时叉出来是零，左右还反了
pub(crate) fn screen_right_up(camera: &Camera3D) -> (Vec3, Vec3) {
    let forward = (camera.target - camera.position).normalize_or_zero();
    let mut right = forward.cross(camera.up).normalize_or_zero();
    if right.length_squared() < 0.5 {
        right = basis_from_dir(forward).0;
    }
    let up = right.cross(forward).normalize_or_zero();
    (right, up)
}

pub(crate) fn angle_on_plane(v: Vec3, normal: Vec3) -> f32 {
    let ref_a = if normal.y.abs() < 0.9 { Vec3::Y } else { Vec3::X };
    let u = normal.cross(ref_a).normalize_or_zero();
    let w = normal.cross(u).normalize_or_zero();
    v.dot(w).atan2(v.dot(u))
}

pub(crate) fn wrap_angle(mut a: f32) -> f32 {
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

    // 线段和射线平行（或线段退化成一个点）：先在线段上取离射线起点最近的点，再求射线上对应的点。
    // 不能把射线上的点直接取成起点（相机），那样退化成点的中心块永远按不中
    let (s, t) = if denom.abs() < 1e-6 * a * c.max(1e-12) || c < 1e-12 {
        let t = (e / c.max(1e-12)).clamp(0.0, 1.0);
        ((b * t - d) / a.max(1e-6), t)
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

pub(crate) fn hit_test_gizmo(ray: Ray, snap: &GizmoRenderSnapshot) -> Option<GizmoAxis> {
    let (origin, scale, mode) = (snap.origin, snap.scale, snap.mode);
    let mut best: Option<(GizmoAxis, f32)> = None;
    let consider = |best: &mut Option<(GizmoAxis, f32)>, axis: GizmoAxis, ray_t: f32| {
        if snap.grabbable(axis) && best.is_none_or(|(_, bt)| ray_t < bt) {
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
        let [r, g, b, a] = if snap.highlight == Some(axis) { [1.0, 0.72, 0.04, 1.0] } else { base };
        [r, g, b, a * snap.visibility(axis)]
    };
    let shown = |c: [f32; 4]| c[3] > 0.01;
    // 线性空间高饱和三原色（经 sRGB 输出目标硬件编码后呈现锐利纯净的红/绿/蓝/金）
    let c_x = col(GizmoAxis::X, [0.92, 0.035, 0.035, 1.0]);
    let c_y = col(GizmoAxis::Y, [0.03, 0.74, 0.08, 1.0]);
    let c_z = col(GizmoAxis::Z, [0.035, 0.22, 0.96, 1.0]);

    let s = snap.scale;
    let o = snap.origin;

    match snap.mode {
        GizmoMode::Translate => {
            for (dir, color) in [(Vec3::X, c_x), (Vec3::Y, c_y), (Vec3::Z, c_z)] {
                if shown(color) {
                    push_cylinder(&mut out, o + dir * (s * 0.06), o + dir * (s * 0.78), s * 0.028, 12, color);
                    push_cone(&mut out, o + dir * (s * 0.78), o + dir * (s * 1.05), s * 0.075, 14, color);
                }
            }
            // 三个平面滑块
            for (axis, u, v, base) in [
                (GizmoAxis::Xy, Vec3::X, Vec3::Y, [0.05, 0.24, 0.95, 0.78]),
                (GizmoAxis::Yz, Vec3::Y, Vec3::Z, [0.92, 0.04, 0.04, 0.78]),
                (GizmoAxis::Xz, Vec3::X, Vec3::Z, [0.03, 0.74, 0.09, 0.78]),
            ] {
                let color = col(axis, base);
                if shown(color) {
                    push_plane_quad(&mut out, o, u * s, v * s, 0.23, 0.44, color);
                }
            }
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
                if shown(color) {
                    push_cylinder(&mut out, o + dir * (s * 0.12), o + dir * (s * 0.86), s * 0.028, 12, color);
                    push_box(&mut out, o + dir * (s * 0.92), Vec3::splat(s * 0.085), color);
                }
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
