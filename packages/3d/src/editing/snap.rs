//! 建模与编辑吸附系统（[`Snapper`]、[`SnapTargets`]、[`SnapOptions`]、[`SnapHit`]）及纯线/点吸附标记。
//!
//! - 优先顺序：顶点 > 边中点 > 边最近点 > 面（贴面带法线） > 参考网格；
//! - 所有几何查询通过只读 [`crate::SceneQuery`] 快照与缓存的 BVH 在场景锁外执行，不长时间持锁；
//! - 吸附标记使用现有 [`LineSet`] / [`PointSet`] 瞬态叠加绘制，不新建任何 GPU 管线。

use std::collections::HashSet;
use std::f32::consts::TAU;
use std::ops::{BitAnd, BitAndAssign, BitOr, BitOrAssign};
use super::EditSource;

use aureole::Color;

use crate::camera::{Camera3D, Projection3D};
use crate::lines::{LineSet, LineStyle, PointSet, PointStyle};
use crate::math::{Aabb, Mat4, Ray, Vec2, Vec3};
use crate::picking::PickItem;
use crate::scene::{MeshId, NodeId, Scene3D};

use super::convert::tangent_basis;
use super::mesh::{EdgeId, EditMesh, FaceId, VertId};
use super::selection::{
    clip_segment_to_camera_near, closest_point_on_segment_to_ray, edge_avg_normal, point_to_segment_2d, ray_to_screen, vertex_avg_normal,
};

/// 场景瞬态辅助层中吸附标记使用的固定槽位
pub(crate) const OVERLAY_SLOT_SNAP: u32 = 1;

/// 吸附目标位标志（可用 `|` / `&` 自由组合）
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct SnapTargets(u32);

impl SnapTargets {
    /// 不吸附任何目标
    pub const NONE: Self = Self(0);
    /// 场景参考网格交点
    pub const GRID: Self = Self(1 << 0);
    /// 网格顶点
    pub const VERTEX: Self = Self(1 << 1);
    /// 边上的最近点
    pub const EDGE: Self = Self(1 << 2);
    /// 边中点
    pub const EDGE_MIDPOINT: Self = Self(1 << 3);
    /// 表面贴面（返回世界法线）
    pub const FACE: Self = Self(1 << 4);
    /// 全部吸附目标（网格 + 点 + 边 + 边中点 + 面）
    pub const ALL: Self = Self(0b1_1111);

    /// 是否包含指定标志位
    #[inline]
    pub const fn contains(self, other: Self) -> bool {
        (self.0 & other.0) == other.0
    }

    /// 是否为空
    #[inline]
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    /// 合并两组标志位
    #[inline]
    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    /// 移除指定标志位
    #[inline]
    pub const fn without(self, other: Self) -> Self {
        Self(self.0 & !other.0)
    }
}

impl Default for SnapTargets {
    fn default() -> Self {
        Self::ALL
    }
}

impl BitOr for SnapTargets {
    type Output = Self;
    #[inline]
    fn bitor(self, rhs: Self) -> Self {
        Self(self.0 | rhs.0)
    }
}

impl BitOrAssign for SnapTargets {
    #[inline]
    fn bitor_assign(&mut self, rhs: Self) {
        self.0 |= rhs.0;
    }
}

impl BitAnd for SnapTargets {
    type Output = Self;
    #[inline]
    fn bitand(self, rhs: Self) -> Self {
        Self(self.0 & rhs.0)
    }
}

impl BitAndAssign for SnapTargets {
    #[inline]
    fn bitand_assign(&mut self, rhs: Self) {
        self.0 &= rhs.0;
    }
}

/// 吸附配置选项
#[derive(Clone, Debug, PartialEq)]
pub struct SnapOptions {
    /// 是否启用吸附（默认 `true`）
    pub enabled: bool,
    /// 启用的吸附目标组合（默认全部开启）
    pub targets: SnapTargets,
    /// 屏幕空间吸附半径（逻辑像素，默认 `14.0`）
    pub radius_px: f32,
    /// 参考网格吸附步长（`None` 时沿用场景 [`crate::GroundGrid::cell_size`]）
    pub grid_step: Option<f32>,
    /// 旋转吸附角度步进（度数，默认 `Some(15.0)`）
    pub angle_step_deg: Option<f32>,
    /// 缩放吸附步进（默认 `Some(0.1)`）
    pub scale_step: Option<f32>,
    /// 吸附时始终排除的节点列表
    pub exclude_nodes: Vec<NodeId>,
}

impl Default for SnapOptions {
    fn default() -> Self {
        Self {
            enabled: true,
            targets: SnapTargets::ALL,
            radius_px: 14.0,
            grid_step: None,
            angle_step_deg: Some(15.0),
            scale_step: Some(0.1),
            exclude_nodes: Vec::new(),
        }
    }
}

impl SnapOptions {
    /// 构造默认吸附配置
    pub fn new() -> Self {
        Self::default()
    }

    /// 链式设置启用状态
    pub fn with_enabled(mut self, enabled: bool) -> Self {
        self.enabled = enabled;
        self
    }

    /// 链式设置吸附目标位标志
    pub fn with_targets(mut self, targets: SnapTargets) -> Self {
        self.targets = targets;
        self
    }

    /// 链式设置屏幕吸附像素半径
    pub fn with_radius_px(mut self, radius_px: f32) -> Self {
        self.radius_px = radius_px.max(1.0);
        self
    }

    /// 链式覆盖网格吸附步长（`None` 跟随场景参考网格）
    pub fn with_grid_step(mut self, step: Option<f32>) -> Self {
        self.grid_step = step.filter(|v| v.is_finite() && *v > 1e-5);
        self
    }

    /// 链式设置旋转角度步进（度数）
    pub fn with_angle_step_deg(mut self, deg: Option<f32>) -> Self {
        self.angle_step_deg = deg.filter(|v| v.is_finite() && *v > 1e-3);
        self
    }

    /// 链式设置缩放步进
    pub fn with_scale_step(mut self, step: Option<f32>) -> Self {
        self.scale_step = step.filter(|v| v.is_finite() && *v > 1e-4);
        self
    }

    /// 链式设置排除节点列表
    pub fn with_exclude_nodes(mut self, nodes: Vec<NodeId>) -> Self {
        self.exclude_nodes = nodes;
        self
    }
}

/// 吸附命中的目标种类
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SnapKind {
    /// 场景参考网格交点
    Grid,
    /// 顶点
    Vertex,
    /// 边上最近点
    Edge,
    /// 边中点
    EdgeMidpoint,
    /// 表面贴面
    Face,
}

impl SnapKind {
    /// 吸附优先级（数值越小优先级越高：点 > 边中点 > 边 > 面 > 网格）
    #[inline]
    const fn priority(self) -> u8 {
        match self {
            Self::Vertex => 0,
            Self::EdgeMidpoint => 1,
            Self::Edge => 2,
            Self::Face => 3,
            Self::Grid => 4,
        }
    }
}

/// 吸附命中的具体来源元素
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SnapSource {
    /// 场景参考网格
    Grid,
    /// 网格顶点
    Vertex {
        /// 所属节点或实例
        item: PickItem,
        /// 若该网格缓存有 [`EditMesh`]，给出其稳定顶点编号
        vert: Option<VertId>,
        /// 网格顶点下标
        index: u32,
    },
    /// 网格边（用于边最近点与边中点）
    Edge {
        /// 所属节点或实例
        item: PickItem,
        /// 若该网格缓存有 [`EditMesh`]，给出其稳定边编号
        edge: Option<EdgeId>,
        /// 两个端点下标
        vertices: [u32; 2],
    },
    /// 网格表面
    Face {
        /// 所属节点或实例
        item: PickItem,
        /// 若该网格缓存有 [`EditMesh`]，给出其稳定面编号
        face: Option<FaceId>,
        /// 命中的三角形下标（来自 `MeshData`；若由 `EditMeshBvh` 命中则为面序号）
        triangle: u32,
    },
}

impl SnapSource {
    /// 所属节点或实例，参考网格没有所属物体。
    pub fn item(self) -> Option<PickItem> {
        match self {
            Self::Vertex { item, .. } | Self::Edge { item, .. } | Self::Face { item, .. } => Some(item),
            Self::Grid => None,
        }
    }
}

/// 单次吸附查询结果
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SnapHit {
    /// 吸附后的世界坐标
    pub position: Vec3,
    /// 吸附点的世界法线（贴面时为面法线，参考网格为 `Vec3::Y`，点/边为邻面平均法线）
    pub normal: Vec3,
    /// 吸附种类
    pub kind: SnapKind,
    /// 吸附到的来源元素
    pub source: SnapSource,
    /// 吸附点到指针的屏幕逻辑像素距离
    pub screen_distance_px: f32,
}

/// 正在拖动的对象描述：用于在吸附时排除自身节点或正在移动的顶点
#[derive(Clone, Debug, Default)]
pub struct SnapSubject {
    /// 正在拖动的整个节点（吸附时自动排除）
    pub exclude_nodes: Vec<NodeId>,
    /// 正在编辑的节点中被拖动的顶点（允许吸附到同一网格上未动的其余顶点/边/面）
    pub exclude_vertices: Option<(NodeId, Vec<VertId>)>,
}

impl SnapSubject {
    /// 无排除目标（如测量工具取点）
    pub fn none() -> Self {
        Self::default()
    }

    /// 排除单个正在拖动的节点
    pub fn node(id: NodeId) -> Self {
        Self { exclude_nodes: vec![id], exclude_vertices: None }
    }

    /// 排除多个正在拖动的节点
    pub fn nodes(ids: Vec<NodeId>) -> Self {
        Self { exclude_nodes: ids, exclude_vertices: None }
    }

    /// 排除编辑节点中正在拖动的若干顶点
    pub fn edit_vertices(node: NodeId, vertices: Vec<VertId>) -> Self {
        Self { exclude_nodes: Vec::new(), exclude_vertices: Some((node, vertices)) }
    }
}

/// 三维吸附查询器：可在变换手柄、元素编辑工具、测量工具或自定义工具中直接复用
#[derive(Clone, Debug, Default)]
pub struct Snapper {
    options: SnapOptions,
}

impl Snapper {
    /// 按配置构造吸附查询器
    pub fn new(options: SnapOptions) -> Self {
        Self { options }
    }

    /// 读取当前吸附配置
    pub fn options(&self) -> &SnapOptions {
        &self.options
    }

    /// 修改吸附配置
    pub fn options_mut(&mut self) -> &mut SnapOptions {
        &mut self.options
    }

    /// 将旋转角（弧度）按 `angle_step_deg` 步进吸附
    pub fn snap_angle_rad(&self, angle_rad: f32) -> f32 {
        if !self.options.enabled {
            return angle_rad;
        }
        if let Some(step_deg) = self.options.angle_step_deg
            && step_deg > 1e-3
        {
            let step = step_deg.to_radians();
            return (angle_rad / step).round() * step;
        }
        angle_rad
    }

    /// 将缩放因子按 `scale_step` 步进吸附
    pub fn snap_scale(&self, factor: f32) -> f32 {
        if !self.options.enabled {
            return factor;
        }
        if let Some(step) = self.options.scale_step
            && step > 1e-4
        {
            return ((factor / step).round() * step).max(step);
        }
        factor
    }

    /// 在屏幕像素半径内查找优先级最高、距离最近的吸附点：
    /// 点优先于边中点、边中点优先于边、边优先于面、面优先于参考网格。
    pub fn snap_point(
        &self,
        scene: &Scene3D,
        ray: Ray,
        camera: &Camera3D,
        viewport_size: [f32; 2],
        subject: &SnapSubject,
    ) -> Option<SnapHit> {
        if !self.options.enabled || self.options.targets.is_empty() || viewport_size[0] <= 1.0 || viewport_size[1] <= 1.0 {
            return None;
        }
        self.snap_point_forced(scene, ray, camera, viewport_size, subject)
    }

    /// 忽略 `options.enabled` 标志强制执行一次吸附（供按住修饰键临时开启吸附时使用）
    pub(crate) fn snap_point_forced(
        &self,
        scene: &Scene3D,
        ray: Ray,
        camera: &Camera3D,
        viewport_size: [f32; 2],
        subject: &SnapSubject,
    ) -> Option<SnapHit> {
        if self.options.targets.is_empty() || viewport_size[0] <= 1.0 || viewport_size[1] <= 1.0 {
            return None;
        }
        let pointer = ray_to_screen(ray, camera, viewport_size)?;
        let radius = self.options.radius_px.max(1.0);
        let targets = self.options.targets;

        // 1. 只读场景查询快照（锁外缓存，场景未变零锁）
        let query = scene.query();

        // 2. 一次性极短锁抄出涉及网格已缓存的 EditMesh 引用（不建新数据）
        let cached_edits = collect_cached_edit_meshes(scene, &query)?;
        let excluded_verts: Option<(NodeId, HashSet<VertId>)> = subject
            .exclude_vertices
            .as_ref()
            .map(|(nid, vs)| (*nid, vs.iter().copied().collect()));

        // 看不见的不吸：点、边、边中点被更近的非排除表面挡住时直接丢掉，免得拖动时指针扫过模型背后的线就跳过去；
        // X 光着色或编辑笼子穿透显示时那些点、边看得见，不做这项检查
        let is_occluded = |wp: Vec3, screen_p: Vec2| -> bool {
            let r = camera.screen_to_ray(screen_p, viewport_size);
            let dist = (wp - r.origin).dot(r.direction);
            if !dist.is_finite() || dist <= 1e-4 {
                return false;
            }
            // 余量按屏幕两像素算（不按距离的百分比：那样离远了薄的部分挡不住背后的点）
            let margin = 2.0 * world_units_per_pixel(wp, camera, viewport_size) + dist * 1e-4;
            query.pick_ray(r).is_some_and(|hit| {
                !self.options.exclude_nodes.contains(&hit.node)
                    && !subject.exclude_nodes.contains(&hit.node)
                    && hit.distance < dist - margin
            })
        };

        // 元组：(命中结果, 距射线起点深度)
        let mut best: Option<(SnapHit, f32)> = None;
        let consider = |best: &mut Option<(SnapHit, f32)>, hit: SnapHit, depth: f32| {
            let better = match *best {
                None => true,
                Some((prev, prev_depth)) => {
                    let pa = hit.kind.priority();
                    let pb = prev.kind.priority();
                    if pa != pb {
                        pa < pb
                    } else if (hit.screen_distance_px - prev.screen_distance_px).abs() > 1.0 {
                        hit.screen_distance_px < prev.screen_distance_px
                    } else {
                        depth < prev_depth
                    }
                }
            };
            if !better {
                return;
            }
            let node = hit.source.item().map(|item| item.node);
            let hidden = !matches!(hit.kind, SnapKind::Face | SnapKind::Grid)
                && !node.is_some_and(|n| scene.hidden_elements_visible(n))
                && camera
                    .world_to_screen(hit.position, viewport_size)
                    .is_some_and(|sp| is_occluded(hit.position, sp));
            if !hidden {
                *best = Some((hit, depth));
            }
        };

        let want_geom = targets.contains(SnapTargets::VERTEX)
            || targets.contains(SnapTargets::EDGE)
            || targets.contains(SnapTargets::EDGE_MIDPOINT)
            || targets.contains(SnapTargets::FACE);

        if want_geom {
            let mut test_instance = |item: PickItem, mesh_id: MeshId, world: Mat4, clippable: bool| {
                let node_id = item.node;
                if self.options.exclude_nodes.contains(&node_id) || subject.exclude_nodes.contains(&node_id) {
                    return;
                }
                let Some(qmesh) = query.mesh(mesh_id) else { return };
                let source = cached_edits.get(&mesh_id);
                let edit_mesh = source.map(|s| s.mesh.as_ref());
                let excl_set = excluded_verts.as_ref().and_then(|(nid, set)| (*nid == node_id).then_some(set));
                let mut accept = |hit: SnapHit, depth| {
                    if !clippable || !query.clipped(hit.position) {
                        consider(&mut best, hit, depth);
                    }
                };
                // 屏幕空间包围盒粗筛：不在指针吸附半径内直接跳过整个节点
                let world_aabb = qmesh.data().bounds.transform(world);
                if edit_mesh.is_none() && !screen_aabb_contains_pointer(world_aabb, camera, viewport_size, pointer, radius + 2.0) {
                    return;
                }
                let normal_mat = world.normal_matrix_mat4();

                // 点 / 边 / 边中点
                if targets.contains(SnapTargets::VERTEX)
                    || targets.contains(SnapTargets::EDGE)
                    || targets.contains(SnapTargets::EDGE_MIDPOINT)
                {
                    if let Some(em) = edit_mesh {
                        snap_on_edit_mesh(
                            em,
                            item,
                            world,
                            normal_mat,
                            ray,
                            camera,
                            viewport_size,
                            pointer,
                            radius,
                            targets,
                            excl_set,
                            &mut accept,
                        );
                    } else {
                        snap_on_mesh_data(
                            qmesh.data(),
                            qmesh.bvh(),
                            item,
                            world,
                            normal_mat,
                            ray,
                            camera,
                            viewport_size,
                            pointer,
                            radius,
                            targets,
                            &mut accept,
                        );
                    }
                }

                // 面贴合（始终用 BVH 精确射线求交）
                if targets.contains(SnapTargets::FACE) {
                    let Some(inv) = world.inverse() else { return };
                    let local_origin = inv.transform_point3(ray.origin);
                    let local_dir = inv.transform_vector3(ray.direction);
                    let dir_len = local_dir.length();
                    if dir_len <= 1e-8 {
                        return;
                    }
                    let local_ray = Ray { origin: local_origin, direction: local_dir / dir_len };
                    if let Some(hit) = qmesh.bvh().intersect_filtered(qmesh.data(), local_ray, f32::INFINITY, |p| {
                        !clippable || !query.clipped(world.transform_point3(p))
                    }) {
                        let wp = world.transform_point3(local_ray.at(hit.t));
                        let depth = (wp - ray.origin).length();
                        let mut wn = normal_mat.transform_vector3(hit.normal).normalize_or_zero();
                        if wn.dot(ray.direction) > 0.0 {
                            wn = -wn;
                        }
                        let face_id = source.and_then(|s| {
                            if let Some(map) = s.faces.as_ref().or(s.layout.as_ref()) {
                                map.owner(hit.triangle)
                            } else {
                                let (_, tree) = scene.edit_mesh_with_bvh(mesh_id)?;
                                tree.intersect_face(local_ray, f32::INFINITY).map(|hit| hit.0)
                            }
                        });
                        if let Some(excl) = excl_set {
                            let (Some(em), Some(face)) = (edit_mesh, face_id) else { return };
                            if em.face_vertices(face).map_or(true, |vs| vs.iter().any(|v| excl.contains(v))) {
                                return;
                            }
                        }
                        accept(
                            SnapHit {
                                position: wp,
                                normal: wn,
                                kind: SnapKind::Face,
                                source: SnapSource::Face { item, face: face_id, triangle: hit.triangle },
                                screen_distance_px: 0.0,
                            },
                            depth,
                        );
                    }
                }
            };

            // 编辑笼可能突出显示曲面的包围盒，保留每个普通节点的局部精判。
            for n in query.nodes() {
                if n.instances().is_empty() {
                    test_instance(PickItem::for_node(n.id(), None), n.mesh(), n.world(), n.is_clippable());
                } else {
                    for (i, inst) in n.instances().iter().enumerate() {
                        test_instance(PickItem::for_node(n.id(), Some(i)), n.mesh(), n.world() * inst.transform.to_mat4(), n.is_clippable());
                    }
                }
            }
            let region = super::spatial::pointer_region(camera, viewport_size, Mat4::IDENTITY, pointer, radius + 2.0);
            query.visit_batches(&|bounds| region.intersects_aabb(bounds), &mut Vec::new(), |mesh, c| {
                test_instance(c.item, mesh, c.world, c.clippable);
            });
        }

        // 3. 场景参考网格交点吸附
        if targets.contains(SnapTargets::GRID) && best.as_ref().is_none_or(|(h, _)| h.kind == SnapKind::Grid) {
            let grid = scene.view_options().grid.unwrap_or_else(|| scene.grid());
            let step = self.options.grid_step.unwrap_or(grid.cell_size).max(1e-4);
            if ray.direction.y.abs() > 1e-5 {
                let t = (grid.y - ray.origin.y) / ray.direction.y;
                if t > 0.0 && t.is_finite() {
                    let hit_p = ray.at(t);
                    let gx = (hit_p.x / step).round() * step;
                    let gz = (hit_p.z / step).round() * step;
                    let gp = Vec3::new(gx, grid.y, gz);
                    if let Some(sp) = camera.world_to_screen(gp, viewport_size) {
                        let dist_px = (sp - pointer).length();
                        if dist_px <= radius {
                            consider(
                                &mut best,
                                SnapHit {
                                    position: gp,
                                    normal: Vec3::Y,
                                    kind: SnapKind::Grid,
                                    source: SnapSource::Grid,
                                    screen_distance_px: dist_px,
                                },
                                (gp - ray.origin).length(),
                            );
                        }
                    }
                }
            }
        }

        best.map(|(h, _)| h)
    }
}

fn collect_cached_edit_meshes(scene: &Scene3D, query: &crate::scene::SceneQuery) -> Option<std::collections::HashMap<MeshId, EditSource>> {
    let mut out = std::collections::HashMap::new();
    let s = scene.lock();
    if s.revision + crate::lock(&scene.view_state).revision != query.revision() {
        return None;
    }
    for mid in query.nodes().iter().map(|n| n.mesh()).chain(query.instance_batches().iter().map(|b| b.mesh())) {
        if out.contains_key(&mid) {
            continue;
        }
        if let Some(src) = s.meshes.get(&mid).and_then(|r| r.edit_mesh.as_ref()) {
            out.insert(mid, src.clone());
        }
    }
    Some(out)
}

fn screen_aabb_contains_pointer(world_aabb: Aabb, camera: &Camera3D, viewport_size: [f32; 2], pointer: Vec2, pad_px: f32) -> bool {
    if world_aabb.is_empty() {
        return false;
    }
    // 相机在包围盒内部时必然覆盖当前视口
    let expanded = Aabb::new(world_aabb.min - Vec3::splat(0.1), world_aabb.max + Vec3::splat(0.1));
    if camera.position.x >= expanded.min.x
        && camera.position.x <= expanded.max.x
        && camera.position.y >= expanded.min.y
        && camera.position.y <= expanded.max.y
        && camera.position.z >= expanded.min.z
        && camera.position.z <= expanded.max.z
    {
        return true;
    }
    let corners = [
        Vec3::new(world_aabb.min.x, world_aabb.min.y, world_aabb.min.z),
        Vec3::new(world_aabb.max.x, world_aabb.min.y, world_aabb.min.z),
        Vec3::new(world_aabb.min.x, world_aabb.max.y, world_aabb.min.z),
        Vec3::new(world_aabb.max.x, world_aabb.max.y, world_aabb.min.z),
        Vec3::new(world_aabb.min.x, world_aabb.min.y, world_aabb.max.z),
        Vec3::new(world_aabb.max.x, world_aabb.min.y, world_aabb.max.z),
        Vec3::new(world_aabb.min.x, world_aabb.max.y, world_aabb.max.z),
        Vec3::new(world_aabb.max.x, world_aabb.max.y, world_aabb.max.z),
    ];
    let mut min_x = f32::INFINITY;
    let mut min_y = f32::INFINITY;
    let mut max_x = f32::NEG_INFINITY;
    let mut max_y = f32::NEG_INFINITY;
    let mut any = false;
    for c in corners {
        if let Some(p) = camera.world_to_screen(c, viewport_size) {
            any = true;
            min_x = min_x.min(p.x);
            min_y = min_y.min(p.y);
            max_x = max_x.max(p.x);
            max_y = max_y.max(p.y);
        }
    }
    // 若有部分角落在相机背后，保守放行给精确阶段
    if !any {
        return false;
    }
    if corners.iter().any(|&c| camera.world_to_screen(c, viewport_size).is_none()) {
        return true;
    }
    pointer.x >= min_x - pad_px && pointer.x <= max_x + pad_px && pointer.y >= min_y - pad_px && pointer.y <= max_y + pad_px
}

#[allow(clippy::too_many_arguments)]
fn snap_on_edit_mesh(
    em: &EditMesh,
    item: PickItem,
    world: Mat4,
    normal_mat: Mat4,
    ray: Ray,
    camera: &Camera3D,
    viewport_size: [f32; 2],
    pointer: Vec2,
    radius: f32,
    targets: SnapTargets,
    excl: Option<&HashSet<VertId>>,
    consider: &mut impl FnMut(SnapHit, f32),
) {
    let region = super::spatial::pointer_region(camera, viewport_size, world, pointer, radius);
    if targets.contains(SnapTargets::VERTEX) {
        for v in em.near_vertices(&region) {
            if excl.is_some_and(|s| s.contains(&v)) {
                continue;
            }
            let Some(lp) = em.vertex_position(v) else { continue };
            let wp = world.transform_point3(lp);
            let depth = (wp - ray.origin).dot(ray.direction);
            if depth <= 0.0 {
                continue;
            }
            let Some(sp) = camera.world_to_screen(wp, viewport_size) else { continue };
            let dist_px = (sp - pointer).length();
            if dist_px <= radius {
                let n = normal_mat.transform_vector3(vertex_avg_normal(em, v)).normalize_or_zero();
                let normal = if n.length_squared() > 0.25 { n } else { Vec3::Y };
                consider(
                    SnapHit {
                        position: wp,
                        normal,
                        kind: SnapKind::Vertex,
                        source: SnapSource::Vertex { item, vert: Some(v), index: v.index() },
                        screen_distance_px: dist_px,
                    },
                    (wp - ray.origin).length(),
                );
            }
        }
    }

    if targets.contains(SnapTargets::EDGE) || targets.contains(SnapTargets::EDGE_MIDPOINT) {
        for e in em.near_edges(&region) {
            let Ok([u, v]) = em.edge_vertices(e) else { continue };
            if excl.is_some_and(|s| s.contains(&u) || s.contains(&v)) {
                continue;
            }
            let (Some(pa), Some(pb)) = (em.vertex_position(u), em.vertex_position(v)) else { continue };
            let wa = world.transform_point3(pa);
            let wb = world.transform_point3(pb);

            if targets.contains(SnapTargets::EDGE_MIDPOINT) {
                let mid = (wa + wb) * 0.5;
                if (mid - ray.origin).dot(ray.direction) > 0.0
                    && let Some(sm) = camera.world_to_screen(mid, viewport_size)
                {
                    let dist_px = (sm - pointer).length();
                    if dist_px <= radius {
                        let n = normal_mat.transform_vector3(edge_avg_normal(em, e)).normalize_or_zero();
                        let normal = if n.length_squared() > 0.25 { n } else { Vec3::Y };
                        consider(
                            SnapHit {
                                position: mid,
                                normal,
                                kind: SnapKind::EdgeMidpoint,
                                source: SnapSource::Edge { item, edge: Some(e), vertices: [u.index(), v.index()] },
                                screen_distance_px: dist_px,
                            },
                            (mid - ray.origin).length(),
                        );
                    }
                }
            }

            if targets.contains(SnapTargets::EDGE)
                && let Some((ca, cb)) = clip_segment_to_camera_near(camera, wa, wb)
                && let (Some(sa), Some(sb)) = (camera.world_to_screen(ca, viewport_size), camera.world_to_screen(cb, viewport_size))
            {
                let (dist_px, _) = point_to_segment_2d(pointer, sa, sb);
                if dist_px <= radius {
                    let (wp, _) = closest_point_on_segment_to_ray(ray, wa, wb);
                    let n = normal_mat.transform_vector3(edge_avg_normal(em, e)).normalize_or_zero();
                    let normal = if n.length_squared() > 0.25 { n } else { Vec3::Y };
                    consider(
                        SnapHit {
                            position: wp,
                            normal,
                            kind: SnapKind::Edge,
                            source: SnapSource::Edge { item, edge: Some(e), vertices: [u.index(), v.index()] },
                            screen_distance_px: dist_px,
                        },
                        (wp - ray.origin).length(),
                    );
                }
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn snap_on_mesh_data(
    mesh: &crate::geometry::MeshData,
    bvh: &crate::picking::MeshBvh,
    item: PickItem,
    world: Mat4,
    normal_mat: Mat4,
    ray: Ray,
    camera: &Camera3D,
    viewport_size: [f32; 2],
    pointer: Vec2,
    radius: f32,
    targets: SnapTargets,
    consider: &mut impl FnMut(SnapHit, f32),
) {
    // 超过中等规模时借助 BVH 粗筛局部候选项，避免大网格线性扫全表
    let tri_count = mesh.indices.len() / 3;
    let candidate_tris: Vec<u32> = if tri_count > 2048 {
        if let Some(inv) = world.inverse() {
            let local_origin = inv.transform_point3(ray.origin);
            let local_dir = inv.transform_vector3(ray.direction);
            let dir_len = local_dir.length();
            if dir_len <= 1e-8 {
                return;
            }
            let local_ray = Ray { origin: local_origin, direction: local_dir / dir_len };
            if let Some(hit) = bvh.intersect(mesh, local_ray, f32::INFINITY) {
                let p = local_ray.at(hit.t);
                let world_p = world.transform_point3(p);
                let w_per_px = world_units_per_pixel(world_p, camera, viewport_size);
                let pad = (w_per_px * radius * 2.5).max(0.05);
                let query_box = Aabb::new(p - Vec3::splat(pad), p + Vec3::splat(pad));
                let mut tris = Vec::new();
                bvh.query_aabb(query_box, |t| tris.push(t));
                tris
            } else {
                // 射线擦边时沿包围盒中心距离估算局部圆柱范围
                let center_w = mesh.bounds.transform(world).center();
                let dist = (center_w - ray.origin).dot(ray.direction).max(0.5);
                let probe_w = ray.at(dist);
                let w_per_px = world_units_per_pixel(probe_w, camera, viewport_size);
                let pad = (w_per_px * radius * 3.0).max(0.1);
                let p = inv.transform_point3(probe_w);
                let query_box = Aabb::new(p - Vec3::splat(pad), p + Vec3::splat(pad));
                let mut tris = Vec::new();
                bvh.query_aabb(query_box, |t| tris.push(t));
                tris
            }
        } else {
            return;
        }
    } else {
        (0..tri_count as u32).collect()
    };

    let mut tested_verts = HashSet::new();
    let mut tested_edges = HashSet::new();
    for tri_i in candidate_tris {
        let base = (tri_i as usize) * 3;
        if base + 2 >= mesh.indices.len() {
            continue;
        }
        let idx = [mesh.indices[base], mesh.indices[base + 1], mesh.indices[base + 2]];
        if idx.iter().any(|&i| (i as usize) >= mesh.vertices.len()) {
            continue;
        }
        if targets.contains(SnapTargets::VERTEX) {
            for &vi in &idx {
                if !tested_verts.insert(vi) {
                    continue;
                }
                let v = &mesh.vertices[vi as usize];
                let wp = world.transform_point3(Vec3::from(v.position));
                if (wp - ray.origin).dot(ray.direction) <= 0.0 {
                    continue;
                }
                let Some(sp) = camera.world_to_screen(wp, viewport_size) else { continue };
                let dist_px = (sp - pointer).length();
                if dist_px <= radius {
                    let wn = normal_mat.transform_vector3(Vec3::from(v.normal)).normalize_or_zero();
                    consider(
                        SnapHit {
                            position: wp,
                            normal: if wn.length_squared() > 0.25 { wn } else { Vec3::Y },
                            kind: SnapKind::Vertex,
                            source: SnapSource::Vertex { item, vert: None, index: vi },
                            screen_distance_px: dist_px,
                        },
                        (wp - ray.origin).length(),
                    );
                }
            }
        }
        if targets.contains(SnapTargets::EDGE) || targets.contains(SnapTargets::EDGE_MIDPOINT) {
            let pairs = [(idx[0], idx[1]), (idx[1], idx[2]), (idx[2], idx[0])];
            for (a, b) in pairs {
                let key = if a <= b { (a, b) } else { (b, a) };
                if !tested_edges.insert(key) {
                    continue;
                }
                let va = &mesh.vertices[a as usize];
                let vb = &mesh.vertices[b as usize];
                let wa = world.transform_point3(Vec3::from(va.position));
                let wb = world.transform_point3(Vec3::from(vb.position));
                let wn = normal_mat
                    .transform_vector3((Vec3::from(va.normal) + Vec3::from(vb.normal)) * 0.5)
                    .normalize_or_zero();
                let normal = if wn.length_squared() > 0.25 { wn } else { Vec3::Y };

                if targets.contains(SnapTargets::EDGE_MIDPOINT) {
                    let mid = (wa + wb) * 0.5;
                    if (mid - ray.origin).dot(ray.direction) > 0.0
                        && let Some(sm) = camera.world_to_screen(mid, viewport_size)
                    {
                        let dist_px = (sm - pointer).length();
                        if dist_px <= radius {
                            consider(
                                SnapHit {
                                    position: mid,
                                    normal,
                                    kind: SnapKind::EdgeMidpoint,
                                    source: SnapSource::Edge { item, edge: None, vertices: [a, b] },
                                    screen_distance_px: dist_px,
                                },
                                (mid - ray.origin).length(),
                            );
                        }
                    }
                }
                if targets.contains(SnapTargets::EDGE)
                    && let Some((ca, cb)) = clip_segment_to_camera_near(camera, wa, wb)
                    && let (Some(sa), Some(sb)) = (camera.world_to_screen(ca, viewport_size), camera.world_to_screen(cb, viewport_size))
                {
                    let (dist_px, _) = point_to_segment_2d(pointer, sa, sb);
                    if dist_px <= radius {
                        let (wp, _) = closest_point_on_segment_to_ray(ray, wa, wb);
                        consider(
                            SnapHit {
                                position: wp,
                                normal,
                                kind: SnapKind::Edge,
                                source: SnapSource::Edge { item, edge: None, vertices: [a, b] },
                                screen_distance_px: dist_px,
                            },
                            (wp - ray.origin).length(),
                        );
                    }
                }
            }
        }
    }
}

/// 估算在世界点 `world_pos` 处，1 个屏幕逻辑像素对应的世界空间长度（用于屏幕恒定尺寸的吸附标记）
pub(crate) fn world_units_per_pixel(world_pos: Vec3, camera: &Camera3D, viewport_size: [f32; 2]) -> f32 {
    let h = viewport_size[1].max(1.0);
    match camera.projection {
        Projection3D::Perspective { fov_y, .. } => {
            let forward = (camera.target - camera.position).normalize_or_zero();
            let depth = (world_pos - camera.position).dot(forward).abs().max(0.2);
            (2.0 * depth * (fov_y * 0.5).tan()) / h
        }
        Projection3D::Orthographic { half_height, .. } => (2.0 * half_height) / h,
    }
}

/// 按吸附种类构造屏幕恒定大小的纯线/点吸附标记：
/// - 顶点：方块 + 中心点
/// - 边最近点：三角形
/// - 边中点：菱形
/// - 表面贴面：贴面圆 + 法线短线
/// - 参考网格：十字
pub fn build_snap_marker(hit: SnapHit, camera: &Camera3D, viewport_size: [f32; 2]) -> (LineSet, PointSet) {
    let mut lines = LineSet::new();
    let mut points = PointSet::new();
    let w_px = world_units_per_pixel(hit.position, camera, viewport_size);
    let r = (w_px * 7.5).max(1e-3);

    let view_fwd = (camera.target - camera.position).normalize_or_zero();
    let view_fwd = if view_fwd.length_squared() > 0.25 { view_fwd } else { -Vec3::Z };
    let up_hint = if view_fwd.y.abs() < 0.95 { camera.up.normalize_or_zero() } else { Vec3::X };
    let right = view_fwd.cross(up_hint).normalize_or_zero();
    let up = right.cross(view_fwd).normalize_or_zero();
    let c = hit.position;

    let col = match hit.kind {
        SnapKind::Vertex => Color::hex(0x22c55e).to_linear(),
        SnapKind::Edge => Color::hex(0x38bdf8).to_linear(),
        SnapKind::EdgeMidpoint => Color::hex(0x06b6d4).to_linear(),
        SnapKind::Face => Color::hex(0xf59e0b).to_linear(),
        SnapKind::Grid => Color::hex(0xa855f7).to_linear(),
    };

    match hit.kind {
        SnapKind::Vertex => {
            // 方块
            let corners = [
                c - right * r - up * r,
                c + right * r - up * r,
                c + right * r + up * r,
                c - right * r + up * r,
            ];
            lines.push_polyline(&corners, true, col);
            points.push(c, col);
        }
        SnapKind::Edge => {
            // 三角形
            let tri = [
                c + up * (r * 1.15),
                c - right * (r * 1.0) - up * (r * 0.7),
                c + right * (r * 1.0) - up * (r * 0.7),
            ];
            lines.push_polyline(&tri, true, col);
        }
        SnapKind::EdgeMidpoint => {
            // 菱形
            let diamond = [c + up * r, c + right * r, c - up * r, c - right * r];
            lines.push_polyline(&diamond, true, col);
            points.push(c, col);
        }
        SnapKind::Face => {
            // 贴面圆 + 法线短线
            let n = if hit.normal.length_squared() > 0.25 { hit.normal.normalize_or_zero() } else { -view_fwd };
            let (u, v) = tangent_basis(n);
            const SEGS: usize = 16;
            let mut ring = Vec::with_capacity(SEGS);
            for i in 0..SEGS {
                let ang = (i as f32 / SEGS as f32) * TAU;
                ring.push(c + (u * ang.cos() + v * ang.sin()) * r);
            }
            lines.push_polyline(&ring, true, col);
            lines.push_segment(c, c + n * (r * 2.2), Color::hex(0xfef08a).to_linear());
            points.push(c, col);
        }
        SnapKind::Grid => {
            // 十字
            lines.push_segment(c - right * r, c + right * r, col);
            lines.push_segment(c - up * r, c + up * r, col);
        }
    }
    (lines, points)
}

/// 在场景瞬态辅助层中显示或清除吸附标记（零额外管线、不进撤销历史）
pub(crate) fn show_snap_marker(scene: &Scene3D, hit: Option<SnapHit>, camera: &Camera3D, viewport_size: [f32; 2]) {
    if let Some(hit) = hit {
        let (lines, points) = build_snap_marker(hit, camera, viewport_size);
        let l_style = LineStyle::new(2.0, [1.0, 1.0, 1.0, 1.0]).on_top();
        let p_style = PointStyle::new(5.0, [1.0, 1.0, 1.0, 1.0]).on_top();
        let p_opt = (!points.positions.is_empty()).then_some((points, p_style));
        scene.set_overlay_shapes(OVERLAY_SLOT_SNAP, Some((lines, l_style)), p_opt);
    } else {
        scene.clear_overlay_shapes(OVERLAY_SLOT_SNAP);
    }
}
