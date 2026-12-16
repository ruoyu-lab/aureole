//! 高性能拾取加速（[`MeshBvh`]）、框选拾取（[`PickItem`]）与按需 GPU 整数 ID 缓冲查询（[`GpuPickQueue`]）。
//!
//! - **CPU BVH 加速**：对网格三角形构建层次包围盒树（`MeshBvh`），在主线程同步射线检测中以 $O(\log N)$ 复杂度快速完成数万三角面精确求交，零堆分配迭代遍历；
//! - **GPU 整数 ID 像素/框选拾取**：通过 [`GpuPickQueue`] 按需提交单像素或矩形框选查询，渲染器仅在存在待处理查询的帧中执行一次离屏 `Rg32Uint` ID 通道并回读唯一命中列表，平时零开销。

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};

use crate::camera::Camera3D;
use crate::geometry::MeshData;
use crate::math::{Aabb, Frustum, Mat4, Ray, Vec2, Vec3};
use crate::scene::{InstancesId, NodeId, SceneQuery};

/// 单个框选或 GPU ID 缓冲命中项（节点或独立实例批次编号 + 可选实例化序号）
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[non_exhaustive]
pub struct PickItem {
    /// 命中的场景节点编号（若命中独立实例批次 [`InstancesId`]，此字段为 `NodeId(0)`，请看 [`Self::instances`]）
    pub node: NodeId,
    /// 若命中独立实例批次（[`crate::Scene3D::add_instances`]），为对应批次编号；普通节点为 `None`
    pub instances: Option<InstancesId>,
    /// 若命中实例化节点或独立实例批次中的某个实例，则为实例下标；普通单节点网格为 `None`
    pub instance: Option<usize>,
}

impl PickItem {
    /// 构造普通节点（或节点级实例）命中项
    pub const fn for_node(node: NodeId, instance: Option<usize>) -> Self {
        Self { node, instances: None, instance }
    }

    /// 构造独立实例批次命中项
    pub const fn for_instances(instances: InstancesId, index: usize) -> Self {
        Self { node: NodeId(0), instances: Some(instances), instance: Some(index) }
    }
}

/// CPU 端单网格三角形局部命中结果
#[derive(Clone, Copy, Debug)]
pub(crate) struct LocalTriHit {
    pub(crate) t: f32,
    pub(crate) normal: Vec3,
    pub(crate) uv: Vec2,
    pub(crate) triangle: u32,
}

#[derive(Clone, Debug)]
struct BvhNode {
    bounds: Aabb,
    /// 叶子节点为三角形索引列表起点；内部节点为左子节点下标（右子节点为 `left + 1`）
    first: u32,
    /// `> 0` 表示叶子节点包含的三角形数量；`0` 表示内部节点
    count: u32,
}

/// 针对单个 [`MeshData`] 构建的层次包围盒树（BVH）：
/// 自动由 [`crate::Scene3D`] 懒构建并缓存，在万级三角面模型与大型体素岛屿上实现极速射线拾取。
#[derive(Clone, Debug)]
pub struct MeshBvh {
    nodes: Vec<BvhNode>,
    tri_indices: Vec<u32>,
}

/// 仅编辑时按需建立三角形到叶节点、子节点到父节点的反向索引。
#[cfg(feature = "editing")]
#[derive(Default)]
pub(crate) struct Refit {
    leaf: Vec<u32>,
    parent: Vec<u32>,
}

#[cfg(feature = "editing")]
impl Refit {
    pub(crate) fn dirty(
        &mut self,
        nodes: impl ExactSizeIterator<Item = (u32, u32)>,
        items: &[u32],
        changed: &[usize],
    ) -> std::collections::BTreeSet<usize> {
        if self.parent.is_empty() {
            self.parent.resize(nodes.len(), 0);
            self.leaf.resize(items.len(), 0);
            for (i, (first, count)) in nodes.enumerate() {
                let first = first as usize;
                if count == 0 {
                    self.parent[first..first + 2].fill(i as u32);
                } else {
                    for &t in &items[first..first + count as usize] {
                        self.leaf[t as usize] = i as u32;
                    }
                }
            }
        }
        let mut dirty = std::collections::BTreeSet::new();
        for &tri in changed {
            let mut i = self.leaf[tri] as usize;
            while dirty.insert(i) && i != 0 {
                i = self.parent[i] as usize;
            }
        }
        dirty
    }
}

#[cfg(feature = "editing")]
impl MeshBvh {
    pub(crate) fn refit(&mut self, data: &MeshData, triangles: &[usize], map: &mut Refit) {
        if self.nodes.is_empty() || triangles.is_empty() {
            return;
        }
        let dirty = map.dirty(self.nodes.iter().map(|n| (n.first, n.count)), &self.tri_indices, triangles);
        // 子节点总在父节点之后分配，反序保证每个父节点只合并一次。
        for i in dirty.into_iter().rev() {
            let node = &self.nodes[i];
            let first = node.first as usize;
            let mut bounds = Aabb::EMPTY;
            if node.count == 0 {
                bounds = self.nodes[first].bounds.union(self.nodes[first + 1].bounds);
            } else {
                for &tri in &self.tri_indices[first..first + node.count as usize] {
                    for &v in &data.indices[3 * tri as usize..3 * tri as usize + 3] {
                        bounds.include(Vec3::from(data.vertices[v as usize].position));
                    }
                }
            }
            self.nodes[i].bounds = bounds;
        }
    }
}

impl MeshBvh {
    /// 基于网格顶点与三角形索引构建 BVH 树
    pub fn build(mesh: &MeshData) -> Self {
        let tri_count = mesh.indices.len() / 3;
        if tri_count == 0 || mesh.vertices.is_empty() {
            return Self { nodes: Vec::new(), tri_indices: Vec::new() };
        }

        let mut tri_aabbs = Vec::with_capacity(tri_count);
        let mut tri_centroids = Vec::with_capacity(tri_count);
        let mut tri_indices = Vec::with_capacity(tri_count);

        for (tri_i, tri) in mesh.indices.as_chunks::<3>().0.iter().enumerate() {
            let (i0, i1, i2) = (tri[0] as usize, tri[1] as usize, tri[2] as usize);
            if i0 >= mesh.vertices.len() || i1 >= mesh.vertices.len() || i2 >= mesh.vertices.len() {
                continue;
            }
            let v0 = Vec3::from(mesh.vertices[i0].position);
            let v1 = Vec3::from(mesh.vertices[i1].position);
            let v2 = Vec3::from(mesh.vertices[i2].position);
            let mut b = Aabb::EMPTY;
            b.include(v0);
            b.include(v1);
            b.include(v2);
            tri_aabbs.push(b);
            tri_centroids.push((v0 + v1 + v2) * (1.0 / 3.0));
            tri_indices.push(tri_i as u32);
        }

        if tri_indices.is_empty() {
            return Self { nodes: Vec::new(), tri_indices: Vec::new() };
        }

        let mut nodes = Vec::with_capacity(tri_indices.len().min(65536) * 2);
        nodes.push(BvhNode { bounds: Aabb::EMPTY, first: 0, count: tri_indices.len() as u32 });
        let total = tri_indices.len();
        subdivide(&mut nodes, &mut tri_indices, &tri_aabbs, &tri_centroids, 0, 0, total, 0);

        Self { nodes, tri_indices }
    }

    /// 树节点总数（供性能测试与统计检查）
    pub fn node_count(&self) -> usize {
        self.nodes.len()
    }

    /// 找出包围盒和 `query`（网格的局部坐标）相交的三角形，每个三角形的编号交给 `f` 一次（不分配内存）。
    /// 碰撞、吸附、框选三角形这类空间查询用它先粗筛
    pub fn query_aabb(&self, query: Aabb, mut f: impl FnMut(u32)) {
        if self.nodes.is_empty() || !self.nodes[0].bounds.intersects(query) {
            return;
        }
        let mut stack = [0u32; 64];
        let mut sp = 0usize;
        stack[sp] = 0;
        sp += 1;

        while sp > 0 {
            sp -= 1;
            let node = &self.nodes[stack[sp] as usize];
            if node.count > 0 {
                let start = node.first as usize;
                let end = start + node.count as usize;
                for &tri_i in &self.tri_indices[start..end] {
                    f(tri_i);
                }
            } else {
                let left = node.first;
                let right = left + 1;
                if self.nodes[right as usize].bounds.intersects(query) && sp < stack.len() {
                    stack[sp] = right;
                    sp += 1;
                }
                if self.nodes[left as usize].bounds.intersects(query) && sp < stack.len() {
                    stack[sp] = left;
                    sp += 1;
                }
            }
        }
    }

    /// 在局部空间中对射线执行前到后有序 BVH 遍历，返回距离小于 `max_t` 的最近三角形命中
    pub(crate) fn intersect(&self, mesh: &MeshData, ray: Ray, max_t: f32) -> Option<LocalTriHit> {
        self.intersect_filtered(mesh, ray, max_t, |_| true)
    }

    /// 在局部空间中执行有序 BVH 遍历，仅保留满足 `accept(局部命中点)` 的最近三角形命中（供剖切过滤复用）
    pub(crate) fn intersect_filtered(&self, mesh: &MeshData, ray: Ray, max_t: f32, mut accept: impl FnMut(Vec3) -> bool) -> Option<LocalTriHit> {
        if self.nodes.is_empty() {
            return None;
        }
        let root_t = ray.intersect_aabb(self.nodes[0].bounds)?;
        if root_t >= max_t {
            return None;
        }

        let verts = &mesh.vertices;
        let indices = &mesh.indices;
        let mut best_t = max_t;
        let mut best: Option<LocalTriHit> = None;

        // 零堆分配固定栈遍历，按最近子节点优先压栈剪枝
        let mut stack = [0u32; 64];
        let mut sp = 0usize;
        stack[sp] = 0;
        sp += 1;

        while sp > 0 {
            sp -= 1;
            let node = &self.nodes[stack[sp] as usize];
            if node.count > 0 {
                let start = node.first as usize;
                let end = start + node.count as usize;
                for &tri_i in &self.tri_indices[start..end] {
                    let base = (tri_i as usize) * 3;
                    let i0 = indices[base] as usize;
                    let i1 = indices[base + 1] as usize;
                    let i2 = indices[base + 2] as usize;
                    let v0 = Vec3::from(verts[i0].position);
                    let v1 = Vec3::from(verts[i1].position);
                    let v2 = Vec3::from(verts[i2].position);
                    if let Some((t, bu, bv, normal)) = ray_triangle(ray, v0, v1, v2)
                        && t < best_t
                        && accept(ray.at(t))
                    {
                        let bw = 1.0 - bu - bv;
                        let uv0 = verts[i0].uv;
                        let uv1 = verts[i1].uv;
                        let uv2 = verts[i2].uv;
                        let uv = Vec2::new(
                            uv0[0] * bw + uv1[0] * bu + uv2[0] * bv,
                            uv0[1] * bw + uv1[1] * bu + uv2[1] * bv,
                        );
                        best_t = t;
                        best = Some(LocalTriHit { t, normal, uv, triangle: tri_i });
                    }
                }
            } else {
                let left = node.first;
                let right = left + 1;
                let tl = ray.intersect_aabb(self.nodes[left as usize].bounds).filter(|&t| t < best_t);
                let tr = ray.intersect_aabb(self.nodes[right as usize].bounds).filter(|&t| t < best_t);
                match (tl, tr) {
                    (Some(a), Some(b)) => {
                        // 较远的子节点先压栈，确保较近的子节点优先访问以尽早收敛 best_t
                        if a <= b {
                            if sp + 2 <= stack.len() {
                                stack[sp] = right;
                                stack[sp + 1] = left;
                                sp += 2;
                            }
                        } else if sp + 2 <= stack.len() {
                            stack[sp] = left;
                            stack[sp + 1] = right;
                            sp += 2;
                        }
                    }
                    (Some(_), None) => {
                        if sp < stack.len() {
                            stack[sp] = left;
                            sp += 1;
                        }
                    }
                    (None, Some(_)) => {
                        if sp < stack.len() {
                            stack[sp] = right;
                            sp += 1;
                        }
                    }
                    (None, None) => {}
                }
            }
        }
        best
    }
}

fn subdivide(
    nodes: &mut Vec<BvhNode>,
    tri_indices: &mut [u32],
    tri_aabbs: &[Aabb],
    tri_centroids: &[Vec3],
    node_idx: usize,
    start: usize,
    count: usize,
    depth: u32,
) {
    let mut bounds = Aabb::EMPTY;
    let mut centroid_bounds = Aabb::EMPTY;
    for &idx in &tri_indices[start..start + count] {
        let i = idx as usize;
        bounds = bounds.union(tri_aabbs[i]);
        centroid_bounds.include(tri_centroids[i]);
    }
    nodes[node_idx].bounds = bounds;

    if count <= 8 || depth >= 28 {
        nodes[node_idx].first = start as u32;
        nodes[node_idx].count = count as u32;
        return;
    }

    let extent = centroid_bounds.max - centroid_bounds.min;
    let axis = if extent.x >= extent.y && extent.x >= extent.z {
        0
    } else if extent.y >= extent.z {
        1
    } else {
        2
    };
    let axis_len = match axis {
        0 => extent.x,
        1 => extent.y,
        _ => extent.z,
    };
    if axis_len <= 1e-6 {
        nodes[node_idx].first = start as u32;
        nodes[node_idx].count = count as u32;
        return;
    }

    let split_pos = match axis {
        0 => centroid_bounds.center().x,
        1 => centroid_bounds.center().y,
        _ => centroid_bounds.center().z,
    };

    // 原地按质心分割左右两半
    let slice = &mut tri_indices[start..start + count];
    let mut left_n = 0usize;
    let mut i = 0usize;
    while i < slice.len() {
        let c = tri_centroids[slice[i] as usize];
        let v = match axis {
            0 => c.x,
            1 => c.y,
            _ => c.z,
        };
        if v < split_pos {
            slice.swap(i, left_n);
            left_n += 1;
        }
        i += 1;
    }

    if left_n == 0 || left_n == count {
        left_n = count / 2;
    }

    let left_child = nodes.len();
    nodes.push(BvhNode { bounds: Aabb::EMPTY, first: 0, count: 0 });
    nodes.push(BvhNode { bounds: Aabb::EMPTY, first: 0, count: 0 });
    nodes[node_idx].first = left_child as u32;
    nodes[node_idx].count = 0;

    subdivide(nodes, tri_indices, tri_aabbs, tri_centroids, left_child, start, left_n, depth + 1);
    subdivide(nodes, tri_indices, tri_aabbs, tri_centroids, left_child + 1, start + left_n, count - left_n, depth + 1);
}

#[inline]
pub(crate) fn ray_triangle(ray: Ray, v0: Vec3, v1: Vec3, v2: Vec3) -> Option<(f32, f32, f32, Vec3)> {
    let e1 = v1 - v0;
    let e2 = v2 - v0;
    let h = ray.direction.cross(e2);
    let a = e1.dot(h);
    if a.abs() < 1e-7 {
        return None;
    }
    let f = 1.0 / a;
    let s = ray.origin - v0;
    let u = f * s.dot(h);
    if !(0.0..=1.0).contains(&u) {
        return None;
    }
    let q = s.cross(e1);
    let v = f * ray.direction.dot(q);
    if v < 0.0 || u + v > 1.0 {
        return None;
    }
    let t = f * e2.dot(q);
    if t > 1e-5 {
        let mut n = e1.cross(e2).normalize_or_zero();
        if n.dot(ray.direction) > 0.0 {
            n = -n;
        }
        Some((t, u, v, n))
    } else {
        None
    }
}

/// CPU 端视口矩形框选（通过将包围盒 8 顶点与中心投影到屏幕并与选框求交，零 GPU 停顿、同步即时返回）
pub(crate) fn pick_box_cpu(
    view: &SceneQuery,
    camera: &Camera3D,
    viewport_size: [f32; 2],
    rect_min: [f32; 2],
    rect_max: [f32; 2],
) -> Vec<PickItem> {
    let min_x = rect_min[0].min(rect_max[0]);
    let max_x = rect_min[0].max(rect_max[0]);
    let min_y = rect_min[1].min(rect_max[1]);
    let max_y = rect_min[1].max(rect_max[1]);
    if viewport_size[0] <= 1.0 || viewport_size[1] <= 1.0 {
        return Vec::new();
    }

    let mut out = BTreeSet::new();
    let test_aabb = |world_aabb: Aabb| -> bool {
        if world_aabb.is_empty() {
            return false;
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
            world_aabb.center(),
        ];
        let mut sx_min = f32::INFINITY;
        let mut sy_min = f32::INFINITY;
        let mut sx_max = f32::NEG_INFINITY;
        let mut sy_max = f32::NEG_INFINITY;
        let mut any_in_front = false;
        for c in corners {
            if let Some(p) = camera.world_to_screen(c, viewport_size) {
                any_in_front = true;
                sx_min = sx_min.min(p.x);
                sy_min = sy_min.min(p.y);
                sx_max = sx_max.max(p.x);
                sy_max = sy_max.max(p.y);
            }
        }
        any_in_front && sx_max >= min_x && sx_min <= max_x && sy_max >= min_y && sy_min <= max_y
    };

    let region = screen_region(camera, viewport_size, Mat4::IDENTITY, Vec2::new(min_x, min_y), Vec2::new(max_x, max_y));
    view.visit_candidates(|b| region.intersects_aabb(b), |c| {
        if (!c.clippable || !view.clipped_bounds(c.bounds)) && test_aabb(c.bounds) {
            out.insert(c.item);
        }
    });
    out.into_iter().collect()
}

pub(crate) fn screen_region(camera: &Camera3D, size: [f32; 2], world: Mat4, min: Vec2, max: Vec2) -> Frustum {
    // 将屏幕矩形映射到整个裁剪空间，略微外扩以覆盖恰好在边界上的浮点误差。
    let w = max.x - min.x + 0.02;
    let h = max.y - min.y + 0.02;
    let mut crop = Mat4::IDENTITY;
    crop.cols[0][0] = size[0] / w;
    crop.cols[1][1] = size[1] / h;
    crop.cols[3][0] = (size[0] - min.x - max.x) / w;
    crop.cols[3][1] = (min.y + max.y - size[1]) / h;
    Frustum::from_view_proj_reverse_z(crop * camera.view_projection(size[0] / size[1]) * world)
}

/// GPU 整数 ID 缓冲拾取请求类型（逻辑像素坐标，渲染器内部按当前 `scale_factor` 换算为物理像素）
#[derive(Clone, Copy, Debug)]
pub enum GpuPickQuery {
    /// 单个逻辑像素精确拾取（含蒙皮与实例化）
    Pixel(Vec2),
    /// 矩形框选区域逻辑像素拾取（去重返回框内所有可见物体与实例）
    Box {
        /// 选框左上/起点逻辑坐标
        min: Vec2,
        /// 选框右下/终点逻辑坐标
        max: Vec2,
    },
}

pub(crate) struct PendingGpuPick {
    pub(crate) id: u64,
    pub(crate) query: GpuPickQuery,
    pub(crate) callback: Option<Box<dyn FnOnce(Vec<PickItem>) + Send>>,
}

/// 跨线程按需 GPU 整数 ID 缓冲拾取队列（`Clone + Send + Sync`）：
/// 绑定到 [`crate::Renderer3D`] 或 [`crate::Viewport3D::pick_queue`] 后，只在有查询时于下一帧画一次离屏 ID 图并排上回读；
/// 回读不阻塞渲染，结果一般在之后一两帧送到（回调或 [`Self::take_result`]），等待期间视口自己连续出帧。
#[derive(Clone, Default)]
pub struct GpuPickQueue {
    inner: Arc<Mutex<PickQueueInner>>,
    pub(crate) wake: crate::ViewportWake,
}

#[derive(Default)]
struct PickQueueInner {
    next_id: u64,
    pending: Vec<PendingGpuPick>,
    completed: Vec<(u64, Vec<PickItem>)>,
}

impl std::fmt::Debug for GpuPickQueue {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let g = crate::lock(&self.inner);
        f.debug_struct("GpuPickQueue")
            .field("pending", &g.pending.len())
            .field("completed", &g.completed.len())
            .finish()
    }
}

impl GpuPickQueue {
    /// 创建新的按需 GPU ID 拾取队列
    pub fn new() -> Self {
        Self::default()
    }

    /// 请求在下一帧通过 GPU 整数 ID 缓冲精确拾取指定逻辑像素坐标，返回查询编号
    pub fn request_pixel(&self, logical_pos: [f32; 2], on_done: impl FnOnce(Option<PickItem>) + Send + 'static) -> u64 {
        self.push_query(
            GpuPickQuery::Pixel(Vec2::new(logical_pos[0], logical_pos[1])),
            Some(Box::new(move |items| on_done(items.into_iter().next()))),
        )
    }

    /// 请求在下一帧通过 GPU 整数 ID 缓冲框选逻辑矩形区域内的全部可见对象与实例
    pub fn request_box(&self, min: [f32; 2], max: [f32; 2], on_done: impl FnOnce(Vec<PickItem>) + Send + 'static) -> u64 {
        self.push_query(
            GpuPickQuery::Box { min: Vec2::new(min[0], min[1]), max: Vec2::new(max[0], max[1]) },
            Some(Box::new(on_done)),
        )
    }

    /// 提交无回调的轮询式查询（配合 [`Self::take_result`] 在测试或同步循环中读取）
    pub fn enqueue(&self, query: GpuPickQuery) -> u64 {
        self.push_query(query, None)
    }

    fn push_query(&self, query: GpuPickQuery, callback: Option<Box<dyn FnOnce(Vec<PickItem>) + Send>>) -> u64 {
        let mut g = crate::lock(&self.inner);
        g.next_id += 1;
        let id = g.next_id;
        g.pending.push(PendingGpuPick { id, query, callback });
        let first = g.pending.len() == 1;
        drop(g);
        if first {
            self.wake.request_redraw();
        }
        id
    }

    /// 取出指定编号的已完成拾取结果
    pub fn take_result(&self, query_id: u64) -> Option<Vec<PickItem>> {
        let mut g = crate::lock(&self.inner);
        let pos = g.completed.iter().position(|(id, _)| *id == query_id)?;
        Some(g.completed.remove(pos).1)
    }

    pub(crate) fn has_pending(&self) -> bool {
        !crate::lock(&self.inner).pending.is_empty()
    }

    pub(crate) fn drain_pending(&self) -> Vec<PendingGpuPick> {
        let mut g = crate::lock(&self.inner);
        std::mem::take(&mut g.pending)
    }

    pub(crate) fn finish(&self, id: u64, items: Vec<PickItem>, callback: Option<Box<dyn FnOnce(Vec<PickItem>) + Send>>) {
        if let Some(cb) = callback {
            cb(items);
        } else {
            let mut g = crate::lock(&self.inner);
            if g.completed.len() > 64 {
                g.completed.remove(0);
            }
            g.completed.push((id, items));
        }
    }
}
