//! 子元素选择与变换交互工具（[`ElementSelectTool`]）：
//! - 点选（普通替换、`Shift` 加选、`Ctrl`/`Command` 减选）；
//! - 框选（支持可见过滤与穿透两种模式，复用视口选框）；
//! - 快捷键：`1`/`2`/`3` 切点/边/面模式、`A` 全选、`Alt+A` 全不选、`B` 切换一次性框选；
//! - 结合变换手柄（开启 `gizmo` 特性时）：手柄自动置于选中元素中心，拖动修改 [`crate::EditMesh`] 顶点位置，
//!   支持 [`Snapper`] 吸附与 `Ctrl`/`Command` 临时开关，整个拖动合并为一步撤销历史。

use std::sync::{Arc, Mutex};

use aureole::{Cursor, Key, KeyEvent, Modifiers};

use crate::camera::Camera3D;
#[cfg(feature = "gizmo")]
use crate::math::{Mat4, Quat};
use crate::math::{Aabb, Ray, Vec2, Vec3};
#[cfg(feature = "gizmo")]
use crate::scene::MeshId;
use crate::scene::{NodeId, PickHit, Scene3D};
use crate::view::{Hover, ToolContext, Viewport3D, ViewportTool};

#[cfg(feature = "gizmo")]
use crate::extend::{CustomPassContext, CustomPassHook, CustomPassStage};
#[cfg(feature = "gizmo")]
use crate::gizmo::{
    GizmoAxis, GizmoMode, GizmoRenderSnapshot, angle_on_plane, best_axis_plane_normal, gizmo_world_scale, hit_test_gizmo, pass::GizmoPass,
    ray_plane, screen_right_up,
};
#[cfg(feature = "gizmo")]
use crate::renderer::Renderer3D;

#[cfg(feature = "gizmo")]
use super::mesh::VertId;
use super::selection::{BoxSelectFilter, ElementHit, ElementHitKind, ElementMode, ElementSelection};
use super::snap::{SnapHit, Snapper};
#[cfg(feature = "gizmo")]
use super::snap::{OVERLAY_SLOT_SNAP, SnapSubject, show_snap_marker};

#[cfg(feature = "gizmo")]
#[derive(Clone, Debug)]
struct ElementDragSession {
    node: NodeId,
    mesh: MeshId,
    axis: GizmoAxis,
    mode: GizmoMode,
    pivot_world: Vec3,
    world: Mat4,
    inv_world: Mat4,
    initial_verts: Vec<(VertId, Vec3)>,
    start_param: f32,
    start_plane_pt: Vec3,
    ring: crate::gizmo::RingDrag,
    plane_normal: Vec3,
    gizmo_scale: f32,
}

#[derive(Clone, Copy, Debug)]
struct BoxDrag {
    start: Vec2,
    cur: Vec2,
    modifiers: Modifiers,
}

struct SelectToolInner {
    scene: Scene3D,
    target: Option<NodeId>,
    mode: ElementMode,
    tolerance_px: f32,
    box_filter: BoxSelectFilter,
    box_select_active: bool,
    box_one_shot: bool,
    box_drag: Option<BoxDrag>,
    snapper: Option<Snapper>,
    last_snap_hit: Option<SnapHit>,
    #[cfg(feature = "gizmo")]
    gizmo_mode: GizmoMode,
    #[cfg(feature = "gizmo")]
    gizmo_visible: bool,
    #[cfg(feature = "gizmo")]
    gizmo_hovered: Option<GizmoAxis>,
    #[cfg(feature = "gizmo")]
    gizmo_drag: Option<ElementDragSession>,
    #[cfg(feature = "gizmo")]
    gizmo_size_factor: f32,
    #[cfg(feature = "gizmo")]
    merging: bool,
}

impl Drop for SelectToolInner {
    fn drop(&mut self) {
        #[cfg(feature = "gizmo")]
        if self.merging {
            self.scene.clear_overlay_shapes(OVERLAY_SLOT_SNAP);
            self.scene.end_merge();
            self.merging = false;
        }
    }
}

/// 面向可编辑网格的子元素选择与变换交互工具（`Clone + Send + Sync`，实现 [`ViewportTool`]）
#[derive(Clone)]
pub struct ElementSelectTool {
    inner: Arc<Mutex<SelectToolInner>>,
    wake: crate::ViewportWake,
}

impl std::fmt::Debug for ElementSelectTool {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let g = crate::lock(&self.inner);
        f.debug_struct("ElementSelectTool")
            .field("target", &g.target)
            .field("mode", &g.mode)
            .field("box_select_active", &g.box_select_active)
            .finish()
    }
}

impl ElementSelectTool {
    /// 创建一个绑定到场景的元素选择与编辑工具（默认处于 [`ElementMode::Object`]）
    pub fn new(scene: Scene3D) -> Self {
        Self {
            wake: Default::default(),
            inner: Arc::new(Mutex::new(SelectToolInner {
                scene,
                target: None,
                mode: ElementMode::Object,
                tolerance_px: 10.0,
                box_filter: BoxSelectFilter::VisibleOnly,
                box_select_active: false,
                box_one_shot: false,
                box_drag: None,
                snapper: None,
                last_snap_hit: None,
                #[cfg(feature = "gizmo")]
                gizmo_mode: GizmoMode::Translate,
                #[cfg(feature = "gizmo")]
                gizmo_visible: true,
                #[cfg(feature = "gizmo")]
                gizmo_hovered: None,
                #[cfg(feature = "gizmo")]
                gizmo_drag: None,
                #[cfg(feature = "gizmo")]
                gizmo_size_factor: 0.19,
                #[cfg(feature = "gizmo")]
                merging: false,
            })),
        }
    }

    /// 设置当前编辑的目标节点，并同步更新场景编辑模式与编辑笼子
    pub fn set_target(&self, node: Option<NodeId>) {
        let (scene, mode) = {
            let mut g = crate::lock(&self.inner);
            g.target = node;
            #[cfg(feature = "gizmo")]
            {
                g.gizmo_hovered = None;
            }
            (g.scene.clone(), g.mode)
        };
        scene.show_candidate(None);
        scene.set_edit_mode(node, mode);
    }

    /// 读取当前编辑目标节点
    pub fn target(&self) -> Option<NodeId> {
        crate::lock(&self.inner).target
    }

    /// 切换元素编辑模式（`Object` / `Vertex` / `Edge` / `Face`），同步开关编辑笼子。
    /// 从对象模式进点、边、面模式时，场景有选中节点就编辑它（[`Scene3D::selection`] 的最后一个），
    /// 这样撤销、重做改了选中以后进编辑模式，编辑的还是看得见被选中的那个
    pub fn set_mode(&self, mode: ElementMode) {
        let scene = crate::lock(&self.inner).scene.clone();
        let picked = scene.selection().last().copied();
        let target = {
            let mut g = crate::lock(&self.inner);
            if g.mode == ElementMode::Object
                && mode.is_edit_mode()
                && picked.is_some()
            {
                g.target = picked;
            }
            g.mode = mode;
            #[cfg(feature = "gizmo")]
            {
                g.gizmo_hovered = None;
            }
            g.target
        };
        scene.show_candidate(None);
        scene.set_edit_mode(target, mode);
    }

    /// 读取当前元素编辑模式
    pub fn mode(&self) -> ElementMode {
        crate::lock(&self.inner).mode
    }

    /// 设置点/边拾取的屏幕逻辑像素容差（默认 `10.0`）
    pub fn set_tolerance_px(&self, px: f32) {
        crate::lock(&self.inner).tolerance_px = px.max(1.0);
    }

    /// 读取当前点/边拾取容差（像素）
    pub fn tolerance_px(&self) -> f32 {
        crate::lock(&self.inner).tolerance_px
    }

    /// 设置框选可见性模式（[`BoxSelectFilter::VisibleOnly`] 或 [`BoxSelectFilter::XRay`]）
    pub fn set_box_select_filter(&self, filter: BoxSelectFilter) {
        crate::lock(&self.inner).box_filter = filter;
    }

    /// 读取当前框选可见性模式
    pub fn box_select_filter(&self) -> BoxSelectFilter {
        crate::lock(&self.inner).box_filter
    }

    /// 开关持续框选模式（开启后左键拖拽直接拉框选择元素）
    pub fn set_box_select_active(&self, active: bool) {
        let mut g = crate::lock(&self.inner);
        g.box_select_active = active;
        g.box_one_shot = false;
        if !active {
            g.box_drag = None;
        }
    }

    /// 是否处于框选模式
    pub fn is_box_select_active(&self) -> bool {
        let g = crate::lock(&self.inner);
        g.box_select_active || g.box_one_shot
    }

    /// 绑定三维吸附器（拖动元素时自动吸附并绘制吸附标记，按住 `Ctrl`/`Command` 临时反转开关）
    pub fn set_snapper(&self, snapper: Option<Snapper>) {
        let mut g = crate::lock(&self.inner);
        g.snapper = snapper;
        if g.snapper.is_none() {
            g.last_snap_hit = None;
        }
    }

    /// 读取当前绑定的三维吸附器
    pub fn snapper(&self) -> Option<Snapper> {
        crate::lock(&self.inner).snapper.clone()
    }

    /// 最近一次拖动元素时的吸附命中结果
    pub fn last_snap_hit(&self) -> Option<SnapHit> {
        crate::lock(&self.inner).last_snap_hit
    }

    /// 切换选中元素的变换手柄模式（移动 / 旋转 / 缩放）
    #[cfg(feature = "gizmo")]
    pub fn set_gizmo_mode(&self, mode: GizmoMode) {
        let mut g = crate::lock(&self.inner);
        if g.gizmo_mode != mode {
            g.gizmo_mode = mode;
            g.gizmo_hovered = None;
            drop(g);
            self.wake.request_redraw();
        }
    }

    /// 读取当前元素变换手柄模式
    #[cfg(feature = "gizmo")]
    pub fn gizmo_mode(&self) -> GizmoMode {
        crate::lock(&self.inner).gizmo_mode
    }

    /// 开关选中元素上的变换手柄显示与交互（默认 `true`）
    #[cfg(feature = "gizmo")]
    pub fn set_gizmo_visible(&self, visible: bool) {
        let mut g = crate::lock(&self.inner);
        if g.gizmo_visible == visible {
            return;
        }
        g.gizmo_visible = visible;
        if !visible {
            g.gizmo_hovered = None;
        }
        drop(g);
        self.wake.request_redraw();
    }

    /// 全选当前编辑节点在当前模式下的全部元素
    pub fn select_all(&self) {
        let (scene, node, mode) = {
            let g = crate::lock(&self.inner);
            (g.scene.clone(), g.target, g.mode)
        };
        let Some(node) = node else { return };
        if !mode.is_edit_mode() {
            return;
        }
        let Some(mesh_id) = scene.lock().nodes.get(&node).and_then(|n| n.mesh) else { return };
        let Some(em) = scene.edit_mesh_snapshot(mesh_id) else { return };
        let mut sel = scene.element_selection(node);
        sel.select_all(&em, mode);
        scene.set_element_selection(node, sel);
    }

    /// 清空当前编辑节点的全部元素选中状态
    pub fn deselect_all(&self) {
        let (scene, node) = {
            let g = crate::lock(&self.inner);
            (g.scene.clone(), g.target)
        };
        let Some(node) = node else { return };
        scene.set_element_selection(node, ElementSelection::new());
    }

    /// 无头执行一次点选操作（`Shift` 加选、`Ctrl`/`Command` 减选、其余替换）
    pub fn pick_click(&self, ray: Ray, camera: &Camera3D, viewport_size: [f32; 2], modifiers: Modifiers) -> Option<ElementHit> {
        let (scene, node, mode, tol) = {
            let g = crate::lock(&self.inner);
            (g.scene.clone(), g.target, g.mode, g.tolerance_px)
        };
        let node = node?;
        if !mode.is_edit_mode() {
            return None;
        }
        let hit = scene.pick_element(node, ray, mode, tol, camera, viewport_size);
        let add = modifiers.contains(Modifiers::SHIFT);
        let sub = modifiers.contains(Modifiers::CONTROL) || modifiers.contains(Modifiers::SUPER);

        let mut sel = if add || sub { scene.element_selection(node) } else { ElementSelection::new() };
        if let Some(h) = hit {
            match h.kind {
                ElementHitKind::Vertex(v) => {
                    if sub {
                        sel.deselect_vertex(v);
                    } else {
                        sel.select_vertex(v);
                    }
                }
                ElementHitKind::Edge(e) => {
                    if sub {
                        sel.deselect_edge(e);
                    } else {
                        sel.select_edge(e);
                    }
                }
                ElementHitKind::Face(f) => {
                    if sub {
                        sel.deselect_face(f);
                    } else {
                        sel.select_face(f);
                    }
                }
            }
        }
        scene.set_element_selection(node, sel);
        hit
    }

    /// 无头执行一次屏幕矩形框选并更新节点选区（`Shift` 加选、`Ctrl`/`Command` 减选、其余替换）
    pub fn pick_box(
        &self,
        camera: &Camera3D,
        viewport_size: [f32; 2],
        rect_min: [f32; 2],
        rect_max: [f32; 2],
        modifiers: Modifiers,
    ) -> ElementSelection {
        let (scene, node, mode, filter) = {
            let g = crate::lock(&self.inner);
            (g.scene.clone(), g.target, g.mode, g.box_filter)
        };
        let Some(node) = node else { return ElementSelection::new() };
        if !mode.is_edit_mode() {
            return ElementSelection::new();
        }
        let boxed = scene.pick_elements_box(node, mode, camera, viewport_size, rect_min, rect_max, filter);
        let add = modifiers.contains(Modifiers::SHIFT);
        let sub = modifiers.contains(Modifiers::CONTROL) || modifiers.contains(Modifiers::SUPER);
        let next = if add {
            let mut cur = scene.element_selection(node);
            cur.union_with(&boxed);
            cur
        } else if sub {
            let mut cur = scene.element_selection(node);
            cur.subtract(&boxed);
            cur
        } else {
            boxed.clone()
        };
        scene.set_element_selection(node, next);
        boxed
    }

    /// 当前选中元素在世界空间中的几何中心（手柄放置位置）
    pub fn selection_center_world(&self) -> Option<Vec3> {
        let (scene, node, mode) = {
            let g = crate::lock(&self.inner);
            (g.scene.clone(), g.target?, g.mode)
        };
        if !mode.is_edit_mode() {
            return None;
        }
        let mesh_id = scene.lock().nodes.get(&node)?.mesh?;
        let world = scene.world_matrix(node)?;
        let em = scene.edit_mesh_snapshot(mesh_id)?;
        let sel = scene.element_selection(node);
        let local_center = sel.local_center(&em)?;
        Some(world.transform_point3(local_center))
    }

    /// 是否正处于元素变换手柄拖动中
    #[cfg(feature = "gizmo")]
    pub fn is_dragging_elements(&self) -> bool {
        crate::lock(&self.inner).gizmo_drag.is_some()
    }

    /// 当前元素变换手柄的渲染快照（放在选中元素中心）
    #[cfg(feature = "gizmo")]
    pub(crate) fn gizmo_snapshot(&self, camera: &Camera3D) -> Option<GizmoRenderSnapshot> {
        let (visible, mode, highlight, size_factor, active_mode) = {
            let g = crate::lock(&self.inner);
            (
                g.gizmo_visible,
                g.gizmo_mode,
                g.gizmo_drag.as_ref().map(|d| d.axis).or(g.gizmo_hovered),
                g.gizmo_size_factor,
                g.mode,
            )
        };
        if !visible || !active_mode.is_edit_mode() {
            return None;
        }
        let origin = self.selection_center_world()?;
        let scale = gizmo_world_scale(origin, camera, size_factor);
        Some(GizmoRenderSnapshot::new(origin, scale, mode, highlight, camera))
    }

    /// 在选中元素手柄上尝试开始拖拽（命中返回 `true`，并自动打开历史合并组使整次拖拽合成一步撤销）
    #[cfg(feature = "gizmo")]
    pub fn begin_element_drag(&self, ray: Ray, camera: &Camera3D) -> bool {
        let Some(snap) = self.gizmo_snapshot(camera) else { return false };
        let Some(axis) = hit_test_gizmo(ray, &snap) else { return false };

        let (scene, node) = {
            let g = crate::lock(&self.inner);
            (g.scene.clone(), g.target)
        };
        let Some(node) = node else { return false };
        let Some(mesh_id) = scene.lock().nodes.get(&node).and_then(|n| n.mesh) else { return false };
        let Some(world) = scene.world_matrix(node) else { return false };
        let Some(inv_world) = world.inverse() else { return false };
        let Some(em) = scene.edit_mesh_snapshot(mesh_id) else { return false };
        let sel = scene.element_selection(node);
        let affected = sel.affected_vertices(&em);
        if affected.is_empty() {
            return false;
        }
        let initial_verts: Vec<(VertId, Vec3)> = affected
            .into_iter()
            .filter_map(|v| em.vertex_position(v).map(|p| (v, p)))
            .collect();
        if initial_verts.is_empty() {
            return false;
        }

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

        let prev_merging = {
            let mut g = crate::lock(&self.inner);
            let prev = g.merging;
            g.gizmo_hovered = Some(axis);
            g.gizmo_drag = Some(ElementDragSession {
                node,
                mesh: mesh_id,
                axis,
                mode: snap.mode,
                pivot_world: snap.origin,
                world,
                inv_world,
                initial_verts,
                start_param,
                start_plane_pt,
                ring: crate::gizmo::RingDrag::begin(ray, snap.origin, plane_normal, snap.view, snap.scale * 0.92),
                plane_normal,
                gizmo_scale: snap.scale,
            });
            g.merging = true;
            prev
        };
        if prev_merging {
            scene.end_merge();
        }
        let label = match snap.mode {
            GizmoMode::Translate => "移动元素",
            GizmoMode::Rotate => "旋转元素",
            GizmoMode::Scale => "缩放元素",
        };
        scene.begin_merge(label);
        true
    }

    /// 拖动选中元素手柄时实时更新 [`crate::EditMesh`] 顶点位置（支持吸附与 `toggle_snap` 临时反转开关）
    #[cfg(feature = "gizmo")]
    pub fn update_element_drag(&self, ray: Ray, camera: &Camera3D, viewport_size: [f32; 2], toggle_snap: bool) -> bool {
        let (scene, session, snapper, merging) = {
            let g = crate::lock(&self.inner);
            let Some(d) = g.gizmo_drag.clone() else { return false };
            (g.scene.clone(), d, g.snapper.clone(), g.merging)
        };
        if merging && scene.merge_closed_externally() {
            // 拖动途中撤销或重做了：这次拖动已经收尾，不再跟着指针走
            let mut g = crate::lock(&self.inner);
            g.gizmo_drag = None;
            g.merging = false;
            g.last_snap_hit = None;
            drop(g);
            scene.clear_overlay_shapes(OVERLAY_SLOT_SNAP);
            return false;
        }

        let snap_active = snapper.as_ref().is_some_and(|s| s.options().enabled ^ toggle_snap);
        let mut active_hit: Option<SnapHit> = None;

        let new_positions: Option<Vec<(VertId, Vec3)>> = match session.mode {
            GizmoMode::Translate => {
                let mut world_delta: Option<Vec3> = None;
                if snap_active
                    && let Some(sp) = &snapper
                {
                    let excluded: Vec<VertId> = session.initial_verts.iter().map(|&(v, _)| v).collect();
                    let subject = SnapSubject::edit_vertices(session.node, excluded);
                    if let Some(hit) = sp.snap_point_forced(&scene, ray, camera, viewport_size, &subject)
                        && crate::gizmo::usable_translate_snap(hit.kind, session.axis)
                    {
                        active_hit = Some(hit);
                        let rel = hit.position - session.pivot_world;
                        world_delta = match session.axis {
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
                }
                let delta = match world_delta {
                    Some(d) => d,
                    None => {
                        let Some(hit) = ray_plane(ray, session.pivot_world, session.plane_normal) else {
                            return true;
                        };
                        let step_t = if snap_active {
                            snapper.as_ref().and_then(|s| s.options().grid_step)
                        } else {
                            None
                        };
                        match session.axis {
                            GizmoAxis::X | GizmoAxis::Y | GizmoAxis::Z => {
                                let dir = session.axis.direction().unwrap_or(Vec3::X);
                                let mut amount = (hit - session.pivot_world).dot(dir) - session.start_param;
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
                    }
                };
                Some(
                    session
                        .initial_verts
                        .iter()
                        .map(|&(v, lp)| {
                            let wp = session.world.transform_point3(lp) + delta;
                            (v, session.inv_world.transform_point3(wp))
                        })
                        .collect(),
                )
            }
            GizmoMode::Rotate => {
                let mut ring = session.ring;
                let mut delta = ring.update(ray);
                if let Some(d) = crate::lock(&self.inner).gizmo_drag.as_mut() {
                    d.ring = ring;
                }
                if snap_active
                    && let Some(step_deg) = snapper.as_ref().and_then(|s| s.options().angle_step_deg)
                {
                    let step = step_deg.to_radians();
                    delta = (delta / step).round() * step;
                }
                let q = Quat::from_axis_angle(session.plane_normal, delta);
                Some(
                    session
                        .initial_verts
                        .iter()
                        .map(|&(v, lp)| {
                            let wp = session.world.transform_point3(lp);
                            let rotated = session.pivot_world + q.rotate_vec3(wp - session.pivot_world);
                            (v, session.inv_world.transform_point3(rotated))
                        })
                        .collect(),
                )
            }
            GizmoMode::Scale => {
                let Some(hit) = ray_plane(ray, session.pivot_world, session.plane_normal) else {
                    return true;
                };
                let denom = session.gizmo_scale.max(0.15);
                let step_s = if snap_active {
                    snapper.as_ref().and_then(|s| s.options().scale_step)
                } else {
                    None
                };
                let scale_vec = match session.axis {
                    GizmoAxis::X | GizmoAxis::Y | GizmoAxis::Z => {
                        let dir = session.axis.direction().unwrap_or(Vec3::X);
                        let cur = (hit - session.pivot_world).dot(dir);
                        let mut factor = (1.0 + (cur - session.start_param) / denom).clamp(0.05, 12.0);
                        if let Some(step) = step_s {
                            factor = ((factor / step).round() * step).max(step);
                        }
                        match session.axis {
                            GizmoAxis::X => Vec3::new(factor, 1.0, 1.0),
                            GizmoAxis::Y => Vec3::new(1.0, factor, 1.0),
                            GizmoAxis::Z => Vec3::new(1.0, 1.0, factor),
                            _ => Vec3::ONE,
                        }
                    }
                    _ => {
                        let (right, up) = screen_right_up(camera);
                        let cur = (hit - session.pivot_world).dot(right + up);
                        let mut factor = (1.0 + (cur - session.start_param) / denom).clamp(0.05, 12.0);
                        if let Some(step) = step_s {
                            factor = ((factor / step).round() * step).max(step);
                        }
                        Vec3::splat(factor)
                    }
                };
                Some(
                    session
                        .initial_verts
                        .iter()
                        .map(|&(v, lp)| {
                            let wp = session.world.transform_point3(lp);
                            let rel = wp - session.pivot_world;
                            let scaled = session.pivot_world + Vec3::new(rel.x * scale_vec.x, rel.y * scale_vec.y, rel.z * scale_vec.z);
                            (v, session.inv_world.transform_point3(scaled))
                        })
                        .collect(),
                )
            }
        };

        crate::lock(&self.inner).last_snap_hit = active_hit;
        show_snap_marker(&scene, active_hit, camera, viewport_size);

        if let Some(updates) = new_positions {
            return scene.preview_vertices(session.mesh, &updates, 2048).is_ok();
        }
        true
    }

    /// 取消元素手柄拖拽：顶点放回按下时的位置，这次拖动不进撤销历史（拖动中按 `Esc`、拖动被打断时用）
    #[cfg(feature = "gizmo")]
    pub fn cancel_element_drag(&self) {
        let (scene, session, was_merging) = {
            let mut g = crate::lock(&self.inner);
            let Some(session) = g.gizmo_drag.take() else { return };
            g.last_snap_hit = None;
            let m = g.merging;
            g.merging = false;
            (g.scene.clone(), session, m)
        };
        if !was_merging || !scene.cancel_merge() {
            let _ = scene.move_vertices(session.mesh, &session.initial_verts);
        }
        scene.clear_overlay_shapes(OVERLAY_SLOT_SNAP);
    }

    /// 结束元素手柄拖拽，提交单步撤销历史并清除吸附标记
    #[cfg(feature = "gizmo")]
    pub fn end_element_drag(&self) {
        let (scene, mesh, was_merging) = {
            let mut g = crate::lock(&self.inner);
            let mesh = g.gizmo_drag.take().map(|d| d.mesh);
            g.last_snap_hit = None;
            let m = g.merging;
            g.merging = false;
            (g.scene.clone(), mesh, m)
        };
        scene.clear_overlay_shapes(OVERLAY_SLOT_SNAP);
        if was_merging {
            scene.end_merge();
        }
        if let Some(id) = mesh {
            scene.refine_subdivision(id);
        }
    }
}

impl ViewportTool for ElementSelectTool {
    fn wake_source(&self) -> Option<&crate::ViewportWake> {
        Some(&self.wake)
    }

    fn hover(&self, cx: &ToolContext<'_>) -> Hover {
        #[cfg(not(feature = "gizmo"))]
        let _ = cx;
        #[cfg(feature = "gizmo")]
        if let Some(snap) = self.gizmo_snapshot(cx.camera) {
            let hit = hit_test_gizmo(cx.ray, &snap);
            let mut g = crate::lock(&self.inner);
            if g.gizmo_hovered != hit {
                g.gizmo_hovered = hit;
                cx.request_redraw();
            }
            if hit.is_some() {
                drop(g);
                cx.scene.show_candidate(None);
                return Hover::Over(Cursor::Pointer);
            }
        }
        if cx.scene.edit_cage_style().density_fade {
            let candidate = match (self.target(), self.mode()) {
                (Some(node), mode @ (ElementMode::Vertex | ElementMode::Edge)) => cx.scene
                    .pick_element(node, cx.ray, mode, self.tolerance_px(), cx.camera, cx.viewport_size)
                    .map(|hit| hit.kind),
                _ => None,
            };
            cx.scene.show_candidate(candidate);
        }
        if self.is_box_select_active() && self.mode().is_edit_mode() {
            return Hover::Over(Cursor::Crosshair);
        }
        Hover::Pass
    }

    fn press(&self, cx: &ToolContext<'_>) -> bool {
        cx.scene.show_candidate(None);
        #[cfg(feature = "gizmo")]
        if self.begin_element_drag(cx.ray, cx.camera) {
            cx.request_redraw();
            return true;
        }
        let mut g = crate::lock(&self.inner);
        if g.mode.is_edit_mode() && (g.box_select_active || g.box_one_shot) {
            g.box_drag = Some(BoxDrag { start: cx.position, cur: cx.position, modifiers: cx.modifiers });
            return true;
        }
        false
    }

    fn drag(&self, cx: &ToolContext<'_>) {
        #[cfg(feature = "gizmo")]
        if self.is_dragging_elements() {
            let toggle = cx.modifiers.contains(Modifiers::CONTROL) || cx.modifiers.contains(Modifiers::SUPER);
            if self.update_element_drag(cx.ray, cx.camera, cx.viewport_size, toggle) {
                cx.request_redraw();
            }
            return;
        }
        let mut g = crate::lock(&self.inner);
        if let Some(b) = g.box_drag.as_mut() {
            b.cur = cx.position;
            b.modifiers = cx.modifiers;
        }
    }

    fn release(&self, cx: &ToolContext<'_>) {
        #[cfg(feature = "gizmo")]
        if self.is_dragging_elements() {
            self.end_element_drag();
            cx.request_redraw();
            return;
        }
        let finished = {
            let mut g = crate::lock(&self.inner);
            let drag = g.box_drag.take();
            if drag.is_some() && g.box_one_shot {
                g.box_one_shot = false;
            }
            drag
        };
        if let Some(b) = finished {
            let dx = b.cur.x - b.start.x;
            let dy = b.cur.y - b.start.y;
            if dx * dx + dy * dy >= 16.0 {
                self.pick_box(cx.camera, cx.viewport_size, [b.start.x, b.start.y], [b.cur.x, b.cur.y], b.modifiers);
            } else {
                self.pick_click(cx.ray, cx.camera, cx.viewport_size, b.modifiers);
            }
            cx.request_redraw();
        }
    }

    fn cancel(&self) {
        #[cfg(feature = "gizmo")]
        self.cancel_element_drag();
        let mut g = crate::lock(&self.inner);
        g.box_drag = None;
        g.box_one_shot = false;
    }

    fn click(&self, cx: &ToolContext<'_>, hit: Option<PickHit>) {
        let mode = self.mode();
        if mode == ElementMode::Object {
            let node = hit.map(|h| h.node);
            self.set_target(node);
            if let Some(n) = node {
                cx.scene.set_selection(&[n]);
            } else {
                cx.scene.set_selection(&[]);
            }
            cx.request_redraw();
            return;
        }
        self.pick_click(cx.ray, cx.camera, cx.viewport_size, cx.modifiers);
        cx.request_redraw();
    }

    fn escape(&self) -> bool {
        let mut g = crate::lock(&self.inner);
        if g.box_one_shot || g.box_drag.is_some() {
            g.box_one_shot = false;
            g.box_drag = None;
            return true;
        }
        let (scene, target, mode) = (g.scene.clone(), g.target, g.mode);
        drop(g);
        if mode.is_edit_mode()
            && let Some(node) = target
            && !scene.element_selection(node).is_empty()
        {
            scene.set_element_selection(node, ElementSelection::new());
            return true;
        }
        false
    }

    fn key_down(&self, _scene: &Scene3D, event: &KeyEvent) -> bool {
        let ctrl_or_cmd = event.modifiers.contains(Modifiers::CONTROL) || event.modifiers.contains(Modifiers::SUPER);
        if ctrl_or_cmd {
            return false;
        }
        let alt = event.modifiers.contains(Modifiers::ALT);
        match &event.key {
            Key::Character(s) if !alt && s.as_str() == "1" => {
                self.set_mode(ElementMode::Vertex);
                true
            }
            Key::Character(s) if !alt && s.as_str() == "2" => {
                self.set_mode(ElementMode::Edge);
                true
            }
            Key::Character(s) if !alt && s.as_str() == "3" => {
                self.set_mode(ElementMode::Face);
                true
            }
            Key::Character(s) if s.eq_ignore_ascii_case("a") && self.mode().is_edit_mode() => {
                if alt {
                    self.deselect_all();
                } else {
                    self.select_all();
                }
                true
            }
            Key::Character(s) if !alt && s.eq_ignore_ascii_case("b") && self.mode().is_edit_mode() => {
                let mut g = crate::lock(&self.inner);
                g.box_one_shot = !g.box_one_shot;
                true
            }
            _ => false,
        }
    }

    fn marquee(&self) -> Option<[f32; 4]> {
        let b = crate::lock(&self.inner).box_drag?;
        let x = b.start.x.min(b.cur.x);
        let y = b.start.y.min(b.cur.y);
        Some([x, y, (b.start.x - b.cur.x).abs(), (b.start.y - b.cur.y).abs()])
    }

    fn focus_bounds(&self, scene: &Scene3D) -> Option<Aabb> {
        let (node, mode) = {
            let g = crate::lock(&self.inner);
            (g.target?, g.mode)
        };
        if !mode.is_edit_mode() {
            return None;
        }
        let mesh_id = scene.lock().nodes.get(&node)?.mesh?;
        let world = scene.world_matrix(node)?;
        let em = scene.edit_mesh_snapshot(mesh_id)?;
        let sel = scene.element_selection(node);
        let verts = sel.affected_vertices(&em);
        if verts.is_empty() {
            return None;
        }
        let mut aabb = Aabb::EMPTY;
        for v in verts {
            if let Some(lp) = em.vertex_position(v) {
                aabb.include(world.transform_point3(lp));
            }
        }
        if aabb.is_empty() {
            return None;
        }
        let pad = Vec3::splat(0.35);
        Some(Aabb::new(aabb.min - pad, aabb.max + pad))
    }
}

/// 在选中元素中心绘制变换手柄的通道（色调映射之后叠加，零新增着色器，直接复用 `GizmoPass`）
#[cfg(feature = "gizmo")]
struct ElementGizmoOverlay {
    tool: ElementSelectTool,
    pass: Option<GizmoPass>,
}

#[cfg(feature = "gizmo")]
impl CustomPassHook for ElementGizmoOverlay {
    fn stage(&self) -> CustomPassStage {
        CustomPassStage::AfterTonemap
    }

    fn encode(&mut self, cx: &mut CustomPassContext<'_>) {
        let Some(snap) = self.tool.gizmo_snapshot(&cx.camera) else { return };
        let pass = self.pass.get_or_insert_with(|| GizmoPass::new(cx.device, cx.color_format));
        pass.ensure_target_format(cx.device, cx.color_format);
        pass.encode(cx.device, cx.queue, cx.encoder, cx.color_view, cx.size, cx.view_proj, cx.camera.position, snap);
    }
}

#[cfg(feature = "gizmo")]
impl Renderer3D {
    /// 绘制元素选择工具在选中元素中心挂载的变换手柄
    pub fn with_element_select_tool(self, tool: ElementSelectTool) -> Self {
        self.with_pass(ElementGizmoOverlay { tool, pass: None })
    }
}

impl Viewport3D {
    /// 挂载子元素选择与编辑工具（点选、框选、快捷键与选中元素中心的变换手柄）
    pub fn element_select_tool(self, tool: ElementSelectTool) -> Self {
        #[cfg(feature = "gizmo")]
        {
            self.tool(tool.clone()).pass(ElementGizmoOverlay { tool, pass: None })
        }
        #[cfg(not(feature = "gizmo"))]
        {
            self.tool(tool)
        }
    }
}
