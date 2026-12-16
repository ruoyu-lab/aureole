//! 场景只读查询快照（[`SceneQuery`]）、射线/线点拾取、层级世界矩阵缓存与蒙皮调色板求值。
//! 由 `scene` 拆出，使所有锁外空间查询与层级求值集中在一处。

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, OnceLock};
use super::spatial::BoundsTree;

use crate::camera::Camera3D;
use crate::geometry::MeshData;
use crate::lines::{LineSet, PointSet};
use crate::math::{Mat4, Ray, Vec2, Vec3};
use crate::picking::{MeshBvh, PickItem, pick_box_cpu};

#[cfg(doc)]
use super::Scene3D;
use super::types::{InstanceData, InstancesId, MeshId, Node3D, NodeId, ResolvedClipPlane, Skin3D, SkinId};

/// 取快照时抄出来的网格：（几何的版本 [`MeshRecord::geometry_key`], 数据, 已经建好的包围盒层次结构）
pub(super) type PendingQueryMesh = ((u64, u64), Arc<MeshData>, Option<Arc<MeshBvh>>);

/// 场景的查询快照（[`Scene3D::query`]）：某一个版本里看得见的网格节点（带世界矩阵）和它们用到的网格（带包围盒层次结构）。
///
/// 拾取、框选、碰撞都在它上面算，算的时候不锁着场景；场景没改时 [`Scene3D::query`] 直接给同一份。
/// 应用自己的空间查询（吸附、测量、碰撞）也可以拿它来做：节点和网格都是只读的引用，不复制数据。
#[derive(Clone)]
pub struct SceneQuery {
    pub(super) origin: crate::DVec3,
    pub(super) versions: super::SceneVersions,
    pub(super) node_transform_seq: u64,
    pub(super) node_tree: Arc<OnceLock<BoundsTree>>,
    pub(super) revision: u64,
    pub(super) nodes: Arc<[QueryNode]>,
    pub(super) instance_batches: Arc<[QueryInstanceBatch]>,
    pub(super) meshes: Arc<HashMap<MeshId, QueryMesh>>,
    pub(super) lines: Arc<[QueryShape<LineSet>]>,
    pub(super) points: Arc<[QueryShape<PointSet>]>,
    pub(super) clip_planes: Vec<ResolvedClipPlane>,
}

/// 查询快照里的一个独立实例批次（[`Scene3D::add_instances`]）
pub struct QueryInstanceBatch {
    pub(super) tree: Arc<OnceLock<BoundsTree>>,
    pub(super) id: InstancesId,
    pub(super) mesh: MeshId,
    pub(super) transforms: super::InstanceTransforms,
    pub(super) collidable: bool,
    pub(super) clippable: bool,
}

impl QueryInstanceBatch {
    pub(super) fn capture(id: InstancesId, batch: &super::InstanceBatch3D) -> Self {
        Self {
            tree: Default::default(), id, mesh: batch.mesh, transforms: batch.transforms.clone(),
            collidable: batch.collidable, clippable: batch.clippable,
        }
    }

    /// 实例批次编号
    pub fn id(&self) -> InstancesId {
        self.id
    }

    /// 使用的主网格
    pub fn mesh(&self) -> MeshId {
        self.mesh
    }

    /// 全部实例变换的只读快照
    pub fn transforms(&self) -> &super::InstanceTransforms {
        &self.transforms
    }

    /// 是否参与碰撞
    pub fn is_collidable(&self) -> bool {
        self.collidable
    }

    /// 是否受剖切影响
    pub fn is_clippable(&self) -> bool {
        self.clippable
    }
}

/// 查询快照里的一个线节点或点节点
pub(super) struct QueryShape<T> {
    pub(super) node: NodeId,
    pub(super) world: Mat4,
    pub(super) data: Arc<T>,
    pub(super) clippable: bool,
}

/// 拾取到的线：哪个节点的第几段、线上离指针最近的点
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LineHit {
    /// 线节点
    pub node: NodeId,
    /// 第几条线段（[`LineSet::segments`] 的下标）
    pub segment: usize,
    /// 线段上离指针射线最近的点（世界坐标）
    pub point: Vec3,
    /// 这个点离指针多少屏幕逻辑像素
    pub distance_px: f32,
}

/// 拾取到的点：哪个节点的第几个点
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PointHit {
    /// 点节点
    pub node: NodeId,
    /// 第几个点（[`PointSet::positions`] 的下标）
    pub index: usize,
    /// 点的世界坐标
    pub point: Vec3,
    /// 离指针多少屏幕逻辑像素
    pub distance_px: f32,
}

/// 查询快照里的一个网格节点
#[derive(Clone)]
pub struct QueryNode {
    pub(super) id: NodeId,
    pub(super) world: Mat4,
    pub(super) mesh: MeshId,
    pub(super) instances: Arc<[InstanceData]>,
    pub(super) collidable: bool,
    pub(super) clippable: bool,
}

impl QueryNode {
    /// 节点编号
    pub fn id(&self) -> NodeId {
        self.id
    }

    /// 世界矩阵（父链已经乘好）
    pub fn world(&self) -> Mat4 {
        self.world
    }

    /// 用的网格
    pub fn mesh(&self) -> MeshId {
        self.mesh
    }

    /// 实例（空的是没有实例化：整个节点就是一份）；每个实例的矩阵是 `world * 实例变换`
    pub fn instances(&self) -> &[InstanceData] {
        &self.instances
    }

    /// 参不参与碰撞（[`Scene3D::set_collidable`]）
    pub fn is_collidable(&self) -> bool {
        self.collidable
    }

    /// 受不受场景剖切影响（[`Scene3D::set_clippable`]）
    pub fn is_clippable(&self) -> bool {
        self.clippable
    }
}

/// 查询快照里的一个网格：顶点数据和它的包围盒层次结构
pub struct QueryMesh {
    pub(super) data: Arc<MeshData>,
    pub(super) bvh: Arc<MeshBvh>,
}

impl QueryMesh {
    /// 网格数据（局部坐标）
    pub fn data(&self) -> &MeshData {
        &self.data
    }

    /// 包围盒层次结构（局部坐标）
    pub fn bvh(&self) -> &MeshBvh {
        &self.bvh
    }
}

impl SceneQuery {
    /// 这份快照对应的场景版本
    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// 看得见的网格节点（隐藏的、挂在隐藏分组下的不在里面）
    pub fn nodes(&self) -> &[QueryNode] {
        &self.nodes
    }

    /// 看得见的独立实例批次（隐藏的或空批次不在里面）
    pub fn instance_batches(&self) -> &[QueryInstanceBatch] {
        &self.instance_batches
    }

    /// 节点用到的网格
    pub fn mesh(&self, id: MeshId) -> Option<&QueryMesh> {
        self.meshes.get(&id)
    }

    /// 节点表面上某个 UV 处的世界坐标（[`crate::PickHit::uv`] 反过来）：贴在表面上的界面里的一点在三维里的位置，
    /// 纹理上标的点放回场景。UV 落在几个三角形上时取第一个；节点看不见、没有网格、是实例化的、UV 不在表面上时是 `None`
    pub fn point_at_uv(&self, node: NodeId, uv: Vec2) -> Option<Vec3> {
        let i = self.nodes.binary_search_by_key(&node, |n| n.id).ok()?;
        let node = &self.nodes[i];
        if !node.instances.is_empty() {
            return None;
        }
        let data = &self.meshes.get(&node.mesh)?.data;
        let vertex = |i: u32| data.vertices.get(i as usize);
        for tri in data.indices.as_chunks::<3>().0 {
            let (Some(a), Some(b), Some(c)) = (vertex(tri[0]), vertex(tri[1]), vertex(tri[2])) else { continue };
            let (ta, tb, tc) = (Vec2::from(a.uv), Vec2::from(b.uv), Vec2::from(c.uv));
            let (e0, e1, p) = (tb - ta, tc - ta, uv - ta);
            let det = e0.x * e1.y - e1.x * e0.y;
            if det.abs() < 1e-12 {
                continue;
            }
            // uv = ta + s·e0 + t·e1：s、t 和 1 − s − t 都不小于零时在这个三角形里
            let s = (p.x * e1.y - e1.x * p.y) / det;
            let t = (e0.x * p.y - p.x * e0.y) / det;
            const EDGE: f32 = -1e-5;
            if s >= EDGE && t >= EDGE && 1.0 - s - t >= EDGE {
                let local = Vec3::from(a.position) * (1.0 - s - t) + Vec3::from(b.position) * s + Vec3::from(c.position) * t;
                return Some(node.world.transform_point3(local));
            }
        }
        None
    }

    /// 拾取线：指针（视口里的逻辑坐标）周围 `tolerance_px` 像素内最近的线段；一样近时取离相机近的。
    /// 不管有没有被物体挡住（吸附到被挡住的边也常用）；只要看得见的，配合 [`Self::pick_ray`] 比一下距离
    pub fn pick_line(&self, camera: &Camera3D, viewport_size: [f32; 2], pointer: Vec2, tolerance_px: f32) -> Option<LineHit> {
        let ray = camera.screen_to_ray(pointer, viewport_size);
        let mut best: Option<(LineHit, f32)> = None;
        for shape in self.lines.iter() {
            let set = &*shape.data;
            for (i, seg) in set.segments.iter().enumerate() {
                let a = shape.world.transform_point3(set.positions[seg[0] as usize]);
                let b = shape.world.transform_point3(set.positions[seg[1] as usize]);
                let point = closest_point_on_segment_to_ray(ray, a, b);
                if shape.clippable && !self.clip_planes.is_empty() && ResolvedClipPlane::is_clipped(&self.clip_planes, point) {
                    continue;
                }
                let Some(screen) = camera.world_to_screen(point, viewport_size) else { continue };
                let distance_px = (screen - pointer).length();
                if distance_px > tolerance_px {
                    continue;
                }
                let depth = (point - camera.position).length();
                let closer = best.is_none_or(|(b, d)| distance_px < b.distance_px - 0.5 || (distance_px <= b.distance_px + 0.5 && depth < d));
                if closer {
                    best = Some((LineHit { node: shape.node, segment: i, point, distance_px }, depth));
                }
            }
        }
        best.map(|(hit, _)| hit)
    }

    /// 拾取点：指针周围 `tolerance_px` 像素内最近的点；一样近时取离相机近的。不管有没有被物体挡住
    pub fn pick_point(&self, camera: &Camera3D, viewport_size: [f32; 2], pointer: Vec2, tolerance_px: f32) -> Option<PointHit> {
        let mut best: Option<(PointHit, f32)> = None;
        for shape in self.points.iter() {
            for (i, &p) in shape.data.positions.iter().enumerate() {
                let point = shape.world.transform_point3(p);
                if shape.clippable && !self.clip_planes.is_empty() && ResolvedClipPlane::is_clipped(&self.clip_planes, point) {
                    continue;
                }
                let Some(screen) = camera.world_to_screen(point, viewport_size) else { continue };
                let distance_px = (screen - pointer).length();
                if distance_px > tolerance_px {
                    continue;
                }
                let depth = (point - camera.position).length();
                let closer = best.is_none_or(|(b, d)| distance_px < b.distance_px - 0.5 || (distance_px <= b.distance_px + 0.5 && depth < d));
                if closer {
                    best = Some((PointHit { node: shape.node, index: i, point, distance_px }, depth));
                }
            }
        }
        best.map(|(hit, _)| hit)
    }

    /// 矩形框选：投影包围盒，返回和选框相交的节点与实例
    pub fn pick_box(&self, camera: &Camera3D, viewport_size: [f32; 2], rect_min: [f32; 2], rect_max: [f32; 2]) -> Vec<PickItem> {
        pick_box_cpu(self, camera, viewport_size, rect_min, rect_max)
    }
}

/// 线段 `[a, b]` 上离射线最近的点（两条直线的公垂线落在线段上的那一端；平行时取离射线起点近的端点）
fn closest_point_on_segment_to_ray(ray: Ray, a: Vec3, b: Vec3) -> Vec3 {
    let d = b - a;
    let r = ray.direction;
    let w = a - ray.origin;
    let (dd, dr, rr) = (d.dot(d), d.dot(r), r.dot(r));
    let denom = dd * rr - dr * dr;
    if dd <= 1e-12 {
        return a;
    }
    let t = if denom.abs() <= 1e-9 * dd * rr {
        // 平行：端点里离射线近的
        if (a - ray.origin).cross(r).length_squared() <= (b - ray.origin).cross(r).length_squared() { 0.0 } else { 1.0 }
    } else {
        ((dr * r.dot(w) - rr * d.dot(w)) / denom).clamp(0.0, 1.0)
    };
    a + d * t
}

/// 父子层级最多这么深：再深当成断开（`set_parent` 已经不让挂成环，这里再兜一层底，防止循环卡死）。
/// 装配体嵌套几十层很常见，上限留得很宽
pub(super) const MAX_DEPTH: usize = 1024;

/// 一次算好的世界矩阵和实际可见性（自己和祖先都可见）：每个节点只沿父链算一次
pub(crate) struct WorldCache<'a> {
    nodes: &'a BTreeMap<NodeId, Node3D>,
    memo: HashMap<NodeId, (Mat4, bool)>,
}

impl<'a> WorldCache<'a> {
    pub(crate) fn sparse(nodes: &'a BTreeMap<NodeId, Node3D>) -> Self {
        Self { nodes, memo: HashMap::new() }
    }

    pub(crate) fn new(nodes: &'a BTreeMap<NodeId, Node3D>) -> Self {
        Self { nodes, memo: HashMap::with_capacity(nodes.len()) }
    }

    /// 节点的世界矩阵和实际可见性；节点不存在时为 `None`
    pub(crate) fn get(&mut self, id: NodeId) -> Option<(Mat4, bool)> {
        if let Some(&hit) = self.memo.get(&id) {
            return Some(hit);
        }
        // 往上找到第一个算过的祖先（或根），再从上往下算回来
        let mut chain = Vec::new();
        let mut cur = Some(id);
        let mut base = (Mat4::IDENTITY, true);
        while let Some(cid) = cur {
            if let Some(&known) = self.memo.get(&cid) {
                base = known;
                break;
            }
            let node = self.nodes.get(&cid)?;
            chain.push(cid);
            cur = node.parent;
            if chain.len() > MAX_DEPTH {
                break;
            }
        }
        let mut acc = base;
        for cid in chain.into_iter().rev() {
            let node = &self.nodes[&cid];
            acc = (acc.0 * node.transform.to_mat4(), acc.1 && node.visible);
            self.memo.insert(cid, acc);
        }
        Some(acc)
    }
}

pub(crate) fn compute_skin_palette_inner(
    worlds: &mut WorldCache<'_>,
    skins: &BTreeMap<SkinId, Skin3D>,
    mesh_node: NodeId,
    skin_id: SkinId,
) -> Vec<Mat4> {
    let Some(skin) = skins.get(&skin_id) else {
        return Vec::new();
    };
    let inv_mesh = worlds.get(mesh_node).and_then(|(m, _)| m.inverse()).unwrap_or(Mat4::IDENTITY);
    skin.joints
        .iter()
        .enumerate()
        .map(|(i, &joint_id)| {
            let joint_world = worlds.get(joint_id).map_or(Mat4::IDENTITY, |(m, _)| m);
            let ibm = skin.inverse_bind_matrices.get(i).copied().unwrap_or(Mat4::IDENTITY);
            inv_mesh * joint_world * ibm
        })
        .collect()
}
