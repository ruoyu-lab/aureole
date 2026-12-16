//! 路径追踪软件求交加速结构：
//!
//! - 静态网格底层包围盒树（BLAS）：在后台线程用 12 桶表面积启发式（SAH）构建，保证每个叶子 `<= 4` 个三角形，
//!   打包成 GPU 友好的扁平 [`GpuBvhNode`]（48 字节）与图元重排下标数组；
//! - 后台线程不阻塞渲染线程：构建未完成时返回 [`SwBvhStatus::Building`]，渲染器先出光栅画面，建完通过
//!   [`GpuSurfaceHandle::request_redraw`] 唤醒后无缝切换到软件路径追踪；
//! - 场景仅改变换时复用已缓存的静态 BLAS，只重建实例的顶层包围盒树（TLAS）并局部写回动态尾部；
//! - 骨骼蒙皮与变形目标动画网格：顶点变形仍在 GPU 计算着色器中完成，每帧为动画网格重算整棵 SAH 包围盒树太慢，
//!   因此在软件路径上退化为"整个网格一个保守局部包围盒、叶子内线性遍历全部三角形"（`flags = 1`）。

use std::collections::{BTreeSet, HashMap};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};

use aureole::gpu::{GpuSurfaceHandle, wgpu};

use crate::geometry::MeshData;
use crate::math::{Aabb, Mat4, Vec3};
use crate::raytrace::accel::{INSTANCE_RECORD_STRIDE, mat4_differs, push_instance_record, swept_world_aabb};
use crate::raytrace::geometry_pool::GeometryPool;
use crate::raytrace::light_accel::EmissiveInstanceRef;
use crate::renderer::frame::{FrameData, FrameNode};
use crate::renderer::{GpuMaterial, create_buffer_init};
use crate::scene::{INSTANCE_BATCH_ID_BIT, MaterialId, MeshId, NodeId};

/// 单个 `BvhNode` 在 GPU 存储缓冲中的字节步长（3 个 `vec4` = 48 字节）
pub(crate) const BVH_NODE_STRIDE: u64 = 48;

/// SAH 分桶数
const SAH_BINS: usize = 12;
/// 底层 BLAS 每个叶子最多包含的三角形数
const MAX_BLAS_LEAF_PRIMS: usize = 4;
/// 顶层 TLAS 每个叶子最多包含的实例数
const MAX_TLAS_LEAF_PRIMS: usize = 1;
/// 限制最大递归深度以保证 GPU 64 槽栈遍历绝不溢出
const MAX_BVH_DEPTH: usize = 56;
/// 叶子标记：常规重排图元数组叶子
pub(crate) const BVH_LEAF_INDEXED: u32 = 0;
/// 叶子标记：动画网格退化单包围盒叶子（直接线性遍历 `[first_prim .. first_prim + prim_count)` 原始三角形）
pub(crate) const BVH_LEAF_LINEAR: u32 = 1;

/// 扁平 GPU 包围盒树节点（与 WGSL `struct BvhNode` 逐字段对齐，48 字节）
#[derive(Clone, Copy, Debug)]
pub(crate) struct GpuBvhNode {
    pub(crate) aabb_min: [f32; 3],
    pub(crate) left: u32,
    pub(crate) aabb_max: [f32; 3],
    pub(crate) right: u32,
    pub(crate) first_prim: u32,
    pub(crate) prim_count: u32,
    pub(crate) flags: u32,
    pub(crate) _pad: u32,
}

impl GpuBvhNode {
    #[inline]
    pub(crate) fn write_bytes(self, out: &mut Vec<u8>) {
        for f in self.aabb_min {
            out.extend_from_slice(&f.to_ne_bytes());
        }
        out.extend_from_slice(&self.left.to_ne_bytes());
        for f in self.aabb_max {
            out.extend_from_slice(&f.to_ne_bytes());
        }
        out.extend_from_slice(&self.right.to_ne_bytes());
        for u in [self.first_prim, self.prim_count, self.flags, self._pad] {
            out.extend_from_slice(&u.to_ne_bytes());
        }
    }
}

/// 单个静态网格已建好的底层 SAH 包围盒树
#[derive(Clone)]
pub(crate) struct CachedMeshBlas {
    pub(crate) version: u64,
    pub(crate) write_seq: u64,
    pub(crate) local_aabb: Aabb,
    pub(crate) nodes: Vec<GpuBvhNode>,
    pub(crate) prims: Vec<u32>,
}

/// 动画网格保守包围盒预计算信息（每网格只算一次，帧内 O(骨骼数 + 变形目标数) 求保守局部 AABB）
struct AnimBoundsCache {
    version: u64,
    write_seq: u64,
    base_bounds: Aabb,
    /// 每个骨骼影响到的顶点在绑定姿势下的局部包围盒
    joint_bounds: Vec<Aabb>,
    /// 每个变形目标在全部顶点上的 `(min_delta, max_delta)`
    morph_extents: Vec<(Vec3, Vec3)>,
}

impl AnimBoundsCache {
    fn build(version: u64, write_seq: u64, data: &MeshData) -> Self {
        let mut joint_bounds: Vec<Aabb> = Vec::new();
        if let Some(skin_verts) = &data.skin_weights {
            let max_joint = skin_verts
                .iter()
                .flat_map(|sv| sv.joints.iter().copied())
                .max()
                .map_or(0usize, |j| j as usize + 1);
            joint_bounds.resize(max_joint, Aabb::EMPTY);
            for (v, sv) in data.vertices.iter().zip(skin_verts.iter()) {
                let p = Vec3::from(v.position);
                for k in 0..4 {
                    if sv.weights[k] > 1e-5 {
                        let ji = sv.joints[k] as usize;
                        if ji < joint_bounds.len() {
                            joint_bounds[ji].include(p);
                        }
                    }
                }
            }
        }
        let mut morph_extents = Vec::with_capacity(data.morph_targets.len());
        for target in &data.morph_targets {
            let mut dmin = Vec3::ZERO;
            let mut dmax = Vec3::ZERO;
            for &dp in &target.position_deltas {
                let v = Vec3::from(dp);
                dmin = dmin.min(v);
                dmax = dmax.max(v);
            }
            morph_extents.push((dmin, dmax));
        }
        Self { version, write_seq, base_bounds: data.bounds, joint_bounds, morph_extents }
    }

    /// 由当前变形权重与骨骼调色板在 CPU 快速求保守局部包围盒（零 GPU 回读）
    fn conservative_local_aabb(&self, morph_weights: Option<&[f32]>, skin_palette: &[Mat4]) -> Aabb {
        let mut extra_min = Vec3::ZERO;
        let mut extra_max = Vec3::ZERO;
        if let Some(weights) = morph_weights {
            for (&w, &(dmin, dmax)) in weights.iter().zip(self.morph_extents.iter()) {
                if w > 1e-5 {
                    extra_min += dmin * w;
                    extra_max += dmax * w;
                } else if w < -1e-5 {
                    extra_min += dmax * w;
                    extra_max += dmin * w;
                }
            }
        }

        let mut out = if !skin_palette.is_empty() {
            let mut combined = Aabb::EMPTY;
            let last_j = skin_palette.len() - 1;
            if !self.joint_bounds.is_empty() {
                for (ji, jb) in self.joint_bounds.iter().enumerate() {
                    if jb.is_empty() {
                        continue;
                    }
                    let expanded = Aabb::new(jb.min + extra_min, jb.max + extra_max);
                    let m = skin_palette[ji.min(last_j)];
                    combined = combined.union(expanded.transform(m));
                }
            }
            if combined.is_empty() {
                let expanded = Aabb::new(self.base_bounds.min + extra_min, self.base_bounds.max + extra_max);
                for &m in skin_palette {
                    combined = combined.union(expanded.transform(m));
                }
            }
            combined
        } else {
            Aabb::new(self.base_bounds.min + extra_min, self.base_bounds.max + extra_max)
        };

        if out.is_empty() {
            out = Aabb::new(Vec3::splat(-1.0), Vec3::splat(1.0));
        }
        pad_aabb(out, 1e-3)
    }
}

/// 后台构建任务
struct BvhBuildJob {
    meshes: Vec<(MeshId, u64, u64, Arc<MeshData>)>,
    wake_handle: Option<GpuSurfaceHandle>,
}

struct CompletedMeshBlas {
    id: MeshId,
    blas: CachedMeshBlas,
}

struct WorkerShared {
    pending_job: Option<BvhBuildJob>,
    in_progress: HashMap<MeshId, (u64, u64)>,
    completed: Vec<CompletedMeshBlas>,
    busy: bool,
    shutdown: bool,
}

struct BvhWorker {
    shared: Arc<(Mutex<WorkerShared>, Condvar, Condvar)>,
    thread: Option<JoinHandle<()>>,
}

impl BvhWorker {
    fn new() -> Self {
        let shared = Arc::new((
            Mutex::new(WorkerShared {
                pending_job: None,
                in_progress: HashMap::new(),
                completed: Vec::new(),
                busy: false,
                shutdown: false,
            }),
            Condvar::new(), // job_cv: 通知后台线程有新任务或关闭
            Condvar::new(), // done_cv: 通知等待中的离屏调用任务已完成
        ));
        let worker_shared = Arc::clone(&shared);
        let thread = thread::Builder::new()
            .name("aureole3d.pt_bvh".to_owned())
            .spawn(move || {
                let (lock, job_cv, done_cv) = &*worker_shared;
                loop {
                    let job = {
                        let mut guard = lock.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                        while guard.pending_job.is_none() && !guard.shutdown {
                            guard = job_cv.wait(guard).unwrap_or_else(std::sync::PoisonError::into_inner);
                        }
                        if guard.shutdown {
                            break;
                        }
                        guard.busy = true;
                        guard.pending_job.take()
                    };
                    if let Some(job) = job {
                        let mut built = Vec::with_capacity(job.meshes.len());
                        for (id, version, write_seq, data) in job.meshes {
                            let blas = build_mesh_blas(version, write_seq, &data);
                            built.push(CompletedMeshBlas { id, blas });
                        }
                        let wake = job.wake_handle;
                        {
                            let mut guard = lock.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                            for item in built {
                                if guard.in_progress.get(&item.id) == Some(&(item.blas.version, item.blas.write_seq)) {
                                    guard.in_progress.remove(&item.id);
                                }
                                guard.completed.push(item);
                            }
                            if guard.pending_job.is_none() {
                                guard.busy = false;
                            }
                            done_cv.notify_all();
                        }
                        if let Some(handle) = wake {
                            handle.request_redraw();
                        }
                    }
                }
            })
            .ok();
        Self { shared, thread }
    }

    fn drain_completed(&self, cache: &mut HashMap<MeshId, CachedMeshBlas>, blas_build_count: &mut u64) {
        let (lock, _, _) = &*self.shared;
        let mut guard = lock.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        for item in guard.completed.drain(..) {
            cache.insert(item.id, item.blas);
            *blas_build_count += 1;
        }
    }

    fn submit(&self, meshes: Vec<(MeshId, u64, u64, Arc<MeshData>)>, wake_handle: Option<GpuSurfaceHandle>) {
        if self.thread.is_none() {
            // 极端情况下无法拉起线程时就地同步构建兜底
            let (lock, _, _) = &*self.shared;
            let mut built = Vec::with_capacity(meshes.len());
            for (id, version, write_seq, data) in meshes {
                built.push(CompletedMeshBlas { id, blas: build_mesh_blas(version, write_seq, &data) });
            }
            let mut guard = lock.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.completed.extend(built);
            return;
        }
        let (lock, job_cv, _) = &*self.shared;
        let mut guard = lock.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut to_build = Vec::new();
        for (id, version, write_seq, data) in meshes {
            if guard.in_progress.get(&id) == Some(&(version, write_seq)) {
                continue;
            }
            guard.in_progress.insert(id, (version, write_seq));
            to_build.push((id, version, write_seq, data));
        }
        if to_build.is_empty() {
            return;
        }
        if let Some(existing) = guard.pending_job.as_mut() {
            for item in to_build {
                if let Some(slot) = existing.meshes.iter_mut().find(|m| m.0 == item.0) {
                    *slot = item;
                } else {
                    existing.meshes.push(item);
                }
            }
            if wake_handle.is_some() {
                existing.wake_handle = wake_handle;
            }
        } else {
            guard.pending_job = Some(BvhBuildJob { meshes: to_build, wake_handle });
        }
        job_cv.notify_one();
    }

    fn wait_idle(&self) {
        let (lock, _, done_cv) = &*self.shared;
        let mut guard = lock.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        while guard.busy || guard.pending_job.is_some() {
            guard = done_cv.wait(guard).unwrap_or_else(std::sync::PoisonError::into_inner);
        }
    }
}

impl Drop for BvhWorker {
    fn drop(&mut self) {
        let (lock, job_cv, _) = &*self.shared;
        {
            let mut guard = lock.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.shutdown = true;
            guard.pending_job = None;
            job_cv.notify_all();
        }
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

/// 软件 BVH 同步状态
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SwBvhStatus {
    /// 后台线程仍在构建静态网格 BLAS，本帧不阻塞，暂用光栅画面显示
    Building,
    /// 底层与顶层包围盒树已就绪并同步到 GPU；`rebind` 为真时需重建 `@group(1)` 绑定组，`instances_rebuilt` 为真时需刷新发光表
    Ready { rebind: bool, instances_rebuilt: bool },
}

/// 软件求交路径的 BLAS 缓存、后台线程与 GPU 扁平树缓冲管理器
pub(crate) struct SoftwareBvhState {
    worker: BvhWorker,
    blas_cache: HashMap<MeshId, CachedMeshBlas>,
    anim_bounds_cache: HashMap<MeshId, AnimBoundsCache>,
    /// 静态 BLAS 打包后的 CPU 副本（供动态尾部扩充缓冲时整段重新上传）
    static_node_bytes: Vec<u8>,
    static_prim_bytes: Vec<u8>,
    static_node_count: u32,
    static_prim_count: u32,
    static_mesh_roots: HashMap<MeshId, u32>,
    packed_static_sig: Vec<(MeshId, u64, u64)>,

    pub(crate) bvh_nodes_buf: wgpu::Buffer,
    nodes_capacity: u64,
    pub(crate) bvh_prims_buf: wgpu::Buffer,
    prims_capacity: u64,
    pub(crate) instance_buf: wgpu::Buffer,
    instance_capacity: u64,
    /// TLAS 根节点在 `bvh_nodes_buf` 中的下标（空场景为 `u32::MAX`）
    pub(crate) tlas_root: u32,
    pub(crate) emissive_instances: Vec<EmissiveInstanceRef>,
    pub(crate) has_volume_materials: bool,
    pub(crate) has_sss_materials: bool,
    pub(crate) has_moving_instances: bool,
    last_scene_rev: u64,
    last_pool_gen: u64,
    last_shutter_active: bool,
    last_motion_gen: u64,
    blas_build_count: u64,
    tlas_build_count: u64,
}

impl SoftwareBvhState {
    pub(crate) fn new(device: &wgpu::Device, queue: &wgpu::Queue) -> Self {
        let bvh_nodes_buf = create_buffer_init(
            device,
            queue,
            "scene3d.pt_sw_bvh_nodes",
            &[0u8; BVH_NODE_STRIDE as usize],
            wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
        );
        let bvh_prims_buf = create_buffer_init(
            device,
            queue,
            "scene3d.pt_sw_bvh_prims",
            &[0u8; 16],
            wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
        );
        let instance_buf = create_buffer_init(
            device,
            queue,
            "scene3d.pt_sw_instances",
            &[0u8; INSTANCE_RECORD_STRIDE as usize],
            wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
        );
        Self {
            worker: BvhWorker::new(),
            blas_cache: HashMap::new(),
            anim_bounds_cache: HashMap::new(),
            static_node_bytes: Vec::new(),
            static_prim_bytes: Vec::new(),
            static_node_count: 0,
            static_prim_count: 0,
            static_mesh_roots: HashMap::new(),
            packed_static_sig: Vec::new(),
            bvh_nodes_buf,
            nodes_capacity: BVH_NODE_STRIDE,
            bvh_prims_buf,
            prims_capacity: 16,
            instance_buf,
            instance_capacity: INSTANCE_RECORD_STRIDE,
            tlas_root: u32::MAX,
            emissive_instances: Vec::new(),
            has_volume_materials: false,
            has_sss_materials: false,
            has_moving_instances: false,
            last_scene_rev: u64::MAX,
            last_pool_gen: u64::MAX,
            last_shutter_active: false,
            last_motion_gen: u64::MAX,
            blas_build_count: 0,
            tlas_build_count: 0,
        }
    }

    /// 同步静态 BLAS（后台线程构建）与实例 TLAS，并将最新树缓冲上传到 GPU。
    ///
    /// - `wait_for_build = false`（交互视口）：若存在未建完的静态 BLAS，立即返回 [`SwBvhStatus::Building`]，绝不阻塞渲染线程；
    /// - `wait_for_build = true`（离屏出图）：等待后台线程完成本次静态 BLAS 构建后再继续编码。
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn sync(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        pool: &GeometryPool,
        frame: &FrameData,
        gpu_materials: &HashMap<MaterialId, GpuMaterial>,
        mat_indices: &HashMap<MaterialId, u32>,
        wait_for_build: bool,
        wake_handle: Option<GpuSurfaceHandle>,
        shutter_active: bool,
        motion_gen: u64,
        prev_transforms: &HashMap<(NodeId, u32), Mat4>,
    ) -> SwBvhStatus {
        // 1. 先收割后台线程已建好的 BLAS
        self.worker.drain_completed(&mut self.blas_cache, &mut self.blas_build_count);
        // 清理已从场景中删除的网格缓存
        self.blas_cache.retain(|id, _| frame.mesh_data.contains_key(id));
        self.anim_bounds_cache.retain(|id, _| frame.mesh_data.contains_key(id));

        // 2. 收集本帧所有静态实例引用的网格，检查是否需要后台建 BLAS
        let mut static_meshes: BTreeSet<MeshId> = BTreeSet::new();
        for node in &frame.nodes {
            let Some(mesh_id) = node.mesh.or_else(|| node.lods.first().map(|l| l.mesh)) else { continue };
            if pool.anim_slices.contains_key(&node.id) {
                continue;
            }
            if pool.slices.contains_key(&mesh_id) {
                static_meshes.insert(mesh_id);
            }
        }
        for batch in &frame.instance_batches {
            if pool.slices.contains_key(&batch.mesh) {
                static_meshes.insert(batch.mesh);
            }
        }

        let mut missing: Vec<(MeshId, u64, u64, Arc<MeshData>)> = Vec::new();
        for &mesh_id in &static_meshes {
            let Some(&(version, write_seq, ref data)) = frame.mesh_data.get(&mesh_id) else { continue };
            let stale = self.blas_cache.get(&mesh_id).is_none_or(|b| b.version != version || b.write_seq != write_seq);
            if stale {
                missing.push((mesh_id, version, write_seq, Arc::clone(data)));
            }
        }

        if !missing.is_empty() {
            self.worker.submit(missing, wake_handle);
            if wait_for_build {
                self.worker.wait_idle();
                self.worker.drain_completed(&mut self.blas_cache, &mut self.blas_build_count);
            } else {
                return SwBvhStatus::Building;
            }
        }

        // 3. 检查静态 BLAS 扁平段是否需要重新打包（仅在静态网格集合或其版本变化时打包一次）
        let mut current_static_sig: Vec<(MeshId, u64, u64)> = Vec::with_capacity(static_meshes.len());
        for &mesh_id in &static_meshes {
            if let Some(b) = self.blas_cache.get(&mesh_id) {
                current_static_sig.push((mesh_id, b.version, b.write_seq));
            }
        }
        let static_changed = current_static_sig != self.packed_static_sig;
        if static_changed {
            self.repack_static_blases(&static_meshes);
            self.packed_static_sig = current_static_sig;
        }

        // 4. 若场景版本、几何池、静态 BLAS 与运动模糊状态均无变化，则完全跳过 TLAS 重建
        if !static_changed
            && self.last_scene_rev == frame.revision
            && self.last_pool_gen == pool.generation
            && self.last_shutter_active == shutter_active
            && (!shutter_active || self.last_motion_gen == motion_gen)
        {
            return SwBvhStatus::Ready { rebind: false, instances_rebuilt: false };
        }

        // 5. 收集全部可见实例：静态网格引用缓存 BLAS，动画网格生成 1 节点退化保守包围盒叶子并线性求交
        let mut anim_nodes: Vec<GpuBvhNode> = Vec::new();
        let mut inst_world_aabbs: Vec<(Aabb, Vec3)> = Vec::new();
        let mut record_bytes: Vec<u8> = Vec::new();
        self.emissive_instances.clear();
        self.has_volume_materials = false;
        self.has_sss_materials = false;
        self.has_moving_instances = false;

        for node in &frame.nodes {
            let Some(mesh_id) = node.mesh.or_else(|| node.lods.first().map(|l| l.mesh)) else { continue };
            let mat_idx = mat_indices.get(&node.mat).copied().unwrap_or(0);
            let mask: u32 = if node.cast_shadows { 0xFF } else { 0x01 };

            let (vertex_offset, index_offset, tri_count, blas_root, local_aabb) =
                if let Some(anim) = pool.anim_slices.get(&node.id) {
                    // 动画网格退化处理：顶点已在 GPU 计算着色器中完成蒙皮/变形，每帧重建 SAH 树开销过高，
                    // 软件路径改为单个保守包围盒叶子（flags = BVH_LEAF_LINEAR），着色器内线性遍历三角形。
                    let local_aabb = self.compute_node_anim_aabb(node, mesh_id, frame, gpu_materials);
                    let tri_count = anim.index_count / 3;
                    let root = self.static_node_count + anim_nodes.len() as u32;
                    anim_nodes.push(GpuBvhNode {
                        aabb_min: local_aabb.min.to_array(),
                        left: 0,
                        aabb_max: local_aabb.max.to_array(),
                        right: 0,
                        first_prim: 0,
                        prim_count: tri_count,
                        flags: BVH_LEAF_LINEAR,
                        _pad: 0,
                    });
                    (anim.dst_vertex_offset, anim.index_offset, tri_count, root, local_aabb)
                } else {
                    let (Some(slice), Some(&root), Some(cached)) =
                        (pool.slices.get(&mesh_id), self.static_mesh_roots.get(&mesh_id), self.blas_cache.get(&mesh_id))
                    else {
                        continue;
                    };
                    (slice.vertex_offset, slice.index_offset, slice.index_count / 3, root, cached.local_aabb)
                };

            if tri_count == 0 {
                continue;
            }
            if let Some(gm) = gpu_materials.get(&node.mat) {
                if gm.cached.volume.is_some_and(|v| v.density > 1e-6) {
                    self.has_volume_materials = true;
                }
                if gm.cached.subsurface.is_some_and(|s| s.radius > 1e-5) {
                    self.has_sss_materials = true;
                }
            }

            let instance_count = if node.instances.is_empty() { 1 } else { node.instances.len() };
            for sub in 0..instance_count {
                let (world, inst_color, tile) = if node.instances.is_empty() {
                    (node.world, [1.0; 4], 0)
                } else {
                    let inst = &node.instances[sub];
                    (node.world * inst.transform.to_mat4(), inst.color, inst.tile)
                };
                if world.inverse().is_none() {
                    continue;
                }
                let prev_world = if shutter_active {
                    prev_transforms.get(&(node.id, sub as u32)).copied().unwrap_or(world)
                } else {
                    world
                };
                let has_motion = shutter_active && mat4_differs(prev_world, world);
                self.has_moving_instances |= has_motion;

                let inst_idx = inst_world_aabbs.len() as u32;
                let world_aabb = swept_world_aabb(local_aabb, prev_world, world, has_motion);
                inst_world_aabbs.push((world_aabb, world_aabb.center()));
                push_instance_record(
                    &mut record_bytes,
                    vertex_offset,
                    index_offset,
                    mat_idx,
                    mask,
                    blas_root,
                    tri_count,
                    node.clippable,
                    tile,
                    world,
                    prev_world,
                    has_motion,
                    inst_color,
                );
                self.emissive_instances.push(EmissiveInstanceRef {
                    inst_idx,
                    mesh_id,
                    mat_id: node.mat,
                    mat_idx,
                    tri_count,
                    world,
                });
            }
        }
        // 展开独立实例批次进软件顶层 BVH
        for batch in &frame.instance_batches {
            let mesh_id = batch.mesh;
            let (Some(slice), Some(&blas_root), Some(cached)) =
                (pool.slices.get(&mesh_id), self.static_mesh_roots.get(&mesh_id), self.blas_cache.get(&mesh_id))
            else {
                continue;
            };
            let tri_count = slice.index_count / 3;
            if tri_count == 0 {
                continue;
            }
            let mat_idx = mat_indices.get(&batch.mat).copied().unwrap_or(0);
            let mask: u32 = if batch.cast_shadows { 0xFF } else { 0x01 };
            if let Some(gm) = gpu_materials.get(&batch.mat) {
                if gm.cached.volume.is_some_and(|v| v.density > 1e-6) {
                    self.has_volume_materials = true;
                }
                if gm.cached.subsurface.is_some_and(|s| s.radius > 1e-5) {
                    self.has_sss_materials = true;
                }
            }
            let synth_node = NodeId(batch.id.0 | INSTANCE_BATCH_ID_BIT);
            for (sub, tf) in batch.transforms.iter().enumerate() {
                let world = tf.to_mat4();
                if world.inverse().is_none() {
                    continue;
                }
                let prev_world = if shutter_active {
                    prev_transforms.get(&(synth_node, sub as u32)).copied().unwrap_or(world)
                } else {
                    world
                };
                let has_motion = shutter_active && mat4_differs(prev_world, world);
                self.has_moving_instances |= has_motion;

                let inst_idx = inst_world_aabbs.len() as u32;
                let world_aabb = swept_world_aabb(cached.local_aabb, prev_world, world, has_motion);
                inst_world_aabbs.push((world_aabb, world_aabb.center()));
                push_instance_record(
                    &mut record_bytes,
                    slice.vertex_offset,
                    slice.index_offset,
                    mat_idx,
                    mask,
                    blas_root,
                    tri_count,
                    batch.clippable,
                    0,
                    world,
                    prev_world,
                    has_motion,
                    [1.0; 4],
                );
                self.emissive_instances.push(EmissiveInstanceRef {
                    inst_idx,
                    mesh_id,
                    mat_id: batch.mat,
                    mat_idx,
                    tri_count,
                    world,
                });
            }
        }

        // 6. 对实例的世界包围盒构建顶层 SAH BVH（TLAS）
        let tlas_node_base = self.static_node_count + anim_nodes.len() as u32;
        let (tlas_nodes, tlas_prims, tlas_root) = if inst_world_aabbs.is_empty() {
            (Vec::new(), Vec::new(), u32::MAX)
        } else {
            let (mut nodes, prims) = build_sah_bvh(&inst_world_aabbs, MAX_TLAS_LEAF_PRIMS);
            for n in &mut nodes {
                if n.prim_count == 0 {
                    n.left += tlas_node_base;
                    n.right += tlas_node_base;
                } else {
                    n.first_prim += self.static_prim_count;
                }
            }
            (nodes, prims, tlas_node_base)
        };
        self.tlas_root = tlas_root;
        self.tlas_build_count += 1;

        // 7. 打包动态尾部并上传（若只改了变换且缓冲容量足够，静态 BLAS 段在显存中零拷贝复用）
        let mut dynamic_node_bytes = Vec::with_capacity((anim_nodes.len() + tlas_nodes.len()) * BVH_NODE_STRIDE as usize);
        for n in anim_nodes.iter().chain(tlas_nodes.iter()) {
            n.write_bytes(&mut dynamic_node_bytes);
        }
        let mut dynamic_prim_bytes = Vec::with_capacity(tlas_prims.len() * 4);
        for &p in &tlas_prims {
            dynamic_prim_bytes.extend_from_slice(&p.to_ne_bytes());
        }

        let mut rebind = false;
        let total_node_bytes = (self.static_node_bytes.len() + dynamic_node_bytes.len()).max(BVH_NODE_STRIDE as usize) as u64;
        if total_node_bytes > self.nodes_capacity {
            let next_cap = total_node_bytes.next_power_of_two().max(BVH_NODE_STRIDE * 64);
            self.bvh_nodes_buf = device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("scene3d.pt_sw_bvh_nodes"),
                size: next_cap,
                usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            self.nodes_capacity = next_cap;
            rebind = true;
            if !self.static_node_bytes.is_empty() {
                queue.write_buffer(&self.bvh_nodes_buf, 0, &self.static_node_bytes);
            }
            if !dynamic_node_bytes.is_empty() {
                queue.write_buffer(&self.bvh_nodes_buf, self.static_node_bytes.len() as u64, &dynamic_node_bytes);
            }
        } else {
            if static_changed && !self.static_node_bytes.is_empty() {
                queue.write_buffer(&self.bvh_nodes_buf, 0, &self.static_node_bytes);
            }
            if !dynamic_node_bytes.is_empty() {
                queue.write_buffer(&self.bvh_nodes_buf, self.static_node_bytes.len() as u64, &dynamic_node_bytes);
            }
        }

        let total_prim_bytes = (self.static_prim_bytes.len() + dynamic_prim_bytes.len()).max(16) as u64;
        if total_prim_bytes > self.prims_capacity {
            let next_cap = total_prim_bytes.next_power_of_two().max(256);
            self.bvh_prims_buf = device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("scene3d.pt_sw_bvh_prims"),
                size: next_cap,
                usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            self.prims_capacity = next_cap;
            rebind = true;
            if !self.static_prim_bytes.is_empty() {
                queue.write_buffer(&self.bvh_prims_buf, 0, &self.static_prim_bytes);
            }
            if !dynamic_prim_bytes.is_empty() {
                queue.write_buffer(&self.bvh_prims_buf, self.static_prim_bytes.len() as u64, &dynamic_prim_bytes);
            }
        } else {
            if static_changed && !self.static_prim_bytes.is_empty() {
                queue.write_buffer(&self.bvh_prims_buf, 0, &self.static_prim_bytes);
            }
            if !dynamic_prim_bytes.is_empty() {
                queue.write_buffer(&self.bvh_prims_buf, self.static_prim_bytes.len() as u64, &dynamic_prim_bytes);
            }
        }

        if record_bytes.is_empty() {
            record_bytes.resize(INSTANCE_RECORD_STRIDE as usize, 0);
        }
        let needed_inst = record_bytes.len() as u64;
        if needed_inst > self.instance_capacity {
            let next_cap = needed_inst.next_power_of_two().max(INSTANCE_RECORD_STRIDE * 16);
            self.instance_buf = device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("scene3d.pt_sw_instances"),
                size: next_cap,
                usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            self.instance_capacity = next_cap;
            rebind = true;
        }
        queue.write_buffer(&self.instance_buf, 0, &record_bytes);

        self.last_scene_rev = frame.revision;
        self.last_pool_gen = pool.generation;
        self.last_shutter_active = shutter_active;
        self.last_motion_gen = motion_gen;
        SwBvhStatus::Ready { rebind, instances_rebuilt: true }
    }

    fn repack_static_blases(&mut self, static_meshes: &BTreeSet<MeshId>) {
        self.static_node_bytes.clear();
        self.static_prim_bytes.clear();
        self.static_mesh_roots.clear();
        let mut node_offset = 0u32;
        let mut prim_offset = 0u32;

        for &mesh_id in static_meshes {
            let Some(blas) = self.blas_cache.get(&mesh_id) else { continue };
            if blas.nodes.is_empty() {
                continue;
            }
            self.static_mesh_roots.insert(mesh_id, node_offset);
            for n in &blas.nodes {
                let mut shifted = *n;
                if shifted.prim_count == 0 {
                    shifted.left += node_offset;
                    shifted.right += node_offset;
                } else if shifted.flags == BVH_LEAF_INDEXED {
                    shifted.first_prim += prim_offset;
                }
                shifted.write_bytes(&mut self.static_node_bytes);
            }
            for &p in &blas.prims {
                self.static_prim_bytes.extend_from_slice(&p.to_ne_bytes());
            }
            node_offset += blas.nodes.len() as u32;
            prim_offset += blas.prims.len() as u32;
        }
        self.static_node_count = node_offset;
        self.static_prim_count = prim_offset;
    }

    fn compute_node_anim_aabb(
        &mut self,
        node: &FrameNode,
        mesh_id: MeshId,
        frame: &FrameData,
        gpu_materials: &HashMap<MaterialId, GpuMaterial>,
    ) -> Aabb {
        let Some(&(version, write_seq, ref data)) = frame.mesh_data.get(&mesh_id) else {
            return Aabb::new(Vec3::splat(-1.0), Vec3::splat(1.0));
        };
        let stale = self.anim_bounds_cache.get(&mesh_id).is_none_or(|c| c.version != version || c.write_seq != write_seq);
        if stale {
            self.anim_bounds_cache.insert(mesh_id, AnimBoundsCache::build(version, write_seq, data));
        }
        let cache = &self.anim_bounds_cache[&mesh_id];
        let morph_w = node.morph.as_ref().map(|(w, _)| w.as_slice());
        let mut aabb = cache.conservative_local_aabb(morph_w, &node.skin_palette);
        // 自定义 vertex(input, v) 可能沿任意方向位移顶点：软件 BVH 退化叶子的局部包围盒适度外扩以避免漏交
        let has_custom_vertex = gpu_materials
            .get(&node.mat)
            .and_then(|m| m.cached.shader)
            .and_then(|sid| frame.shaders.get(&sid))
            .is_some_and(|(_, _, hv)| *hv);
        if has_custom_vertex {
            let pad = ((aabb.max - aabb.min).length() * 2.0).max(10.0);
            aabb = pad_aabb(aabb, pad);
        }
        aabb
    }
}

/// 为单个网格构建底层 SAH 包围盒树（叶子 `<= 4` 个三角形）
pub(crate) fn build_mesh_blas(version: u64, write_seq: u64, data: &MeshData) -> CachedMeshBlas {
    let tri_count = data.indices.len() / 3;
    let max_v = data.vertices.len().saturating_sub(1);
    let mut prim_bounds = Vec::with_capacity(tri_count);
    let mut local_aabb = Aabb::EMPTY;

    for t in 0..tri_count {
        let i0 = (data.indices[t * 3] as usize).min(max_v);
        let i1 = (data.indices[t * 3 + 1] as usize).min(max_v);
        let i2 = (data.indices[t * 3 + 2] as usize).min(max_v);
        let p0 = Vec3::from(data.vertices[i0].position);
        let p1 = Vec3::from(data.vertices[i1].position);
        let p2 = Vec3::from(data.vertices[i2].position);
        let tri_box = Aabb::new(p0.min(p1).min(p2), p0.max(p1).max(p2));
        let centroid = (p0 + p1 + p2) * (1.0 / 3.0);
        local_aabb = local_aabb.union(tri_box);
        prim_bounds.push((tri_box, centroid));
    }

    if prim_bounds.is_empty() {
        let empty = Aabb::new(Vec3::ZERO, Vec3::ZERO);
        return CachedMeshBlas { version, write_seq, local_aabb: empty, nodes: Vec::new(), prims: Vec::new() };
    }

    let (nodes, prims) = build_sah_bvh(&prim_bounds, MAX_BLAS_LEAF_PRIMS);
    CachedMeshBlas { version, write_seq, local_aabb: pad_aabb(local_aabb, 1e-5), nodes, prims }
}

/// 12 桶表面积启发式（SAH）包围盒树构建器，通用支持 BLAS（三角形）与 TLAS（实例）。
/// 保证所有叶子节点包含的图元数 `<= max_leaf_prims`，且树深度不超过 GPU 栈容量。
pub(crate) fn build_sah_bvh(prims: &[(Aabb, Vec3)], max_leaf_prims: usize) -> (Vec<GpuBvhNode>, Vec<u32>) {
    let n = prims.len();
    if n == 0 {
        return (Vec::new(), Vec::new());
    }
    let mut indices: Vec<u32> = (0..n as u32).collect();
    let mut nodes: Vec<GpuBvhNode> = Vec::with_capacity(n * 2);
    build_recursive(prims, &mut indices, &mut nodes, 0, n, max_leaf_prims.max(1), 0);
    (nodes, indices)
}

fn build_recursive(
    prims: &[(Aabb, Vec3)],
    indices: &mut [u32],
    nodes: &mut Vec<GpuBvhNode>,
    start: usize,
    end: usize,
    max_leaf_prims: usize,
    depth: usize,
) -> u32 {
    let node_idx = nodes.len() as u32;
    nodes.push(GpuBvhNode {
        aabb_min: [0.0; 3],
        left: 0,
        aabb_max: [0.0; 3],
        right: 0,
        first_prim: 0,
        prim_count: 0,
        flags: BVH_LEAF_INDEXED,
        _pad: 0,
    });

    let mut bounds = Aabb::EMPTY;
    let mut c_bounds = Aabb::EMPTY;
    for &pi in &indices[start..end] {
        let (aabb, centroid) = prims[pi as usize];
        bounds = bounds.union(aabb);
        c_bounds.include(centroid);
    }
    let padded = pad_aabb(bounds, 1e-5);
    let count = end - start;

    if count <= max_leaf_prims {
        nodes[node_idx as usize] = GpuBvhNode {
            aabb_min: padded.min.to_array(),
            left: 0,
            aabb_max: padded.max.to_array(),
            right: 0,
            first_prim: start as u32,
            prim_count: count as u32,
            flags: BVH_LEAF_INDEXED,
            _pad: 0,
        };
        return node_idx;
    }

    let c_extent = c_bounds.max - c_bounds.min;
    let mid = if depth >= MAX_BVH_DEPTH {
        // 极端退化几何触及深度上限时按最长轴中位数切分，确保深度绝对不超 GPU 64 槽栈
        let axis = longest_axis(c_extent);
        let slice = &mut indices[start..end];
        let half = count / 2;
        slice.select_nth_unstable_by(half, |&a, &b| {
            axis_val(prims[a as usize].1, axis).total_cmp(&axis_val(prims[b as usize].1, axis))
        });
        start + half
    } else {
        // 12 桶 SAH 评估三轴所有切分面
        let mut best_cost = f32::INFINITY;
        let mut best_axis = 0usize;
        let mut best_split_bin = 0usize;

        for axis in 0..3 {
            let ext = axis_val(c_extent, axis);
            if ext <= 1e-6 {
                continue;
            }
            let cmin = axis_val(c_bounds.min, axis);
            let inv_ext = (SAH_BINS as f32) / ext;
            let mut bin_bounds = [Aabb::EMPTY; SAH_BINS];
            let mut bin_counts = [0u32; SAH_BINS];

            for &pi in &indices[start..end] {
                let (aabb, centroid) = prims[pi as usize];
                let b = (((axis_val(centroid, axis) - cmin) * inv_ext) as usize).min(SAH_BINS - 1);
                bin_counts[b] += 1;
                bin_bounds[b] = bin_bounds[b].union(aabb);
            }

            let mut left_area = [0.0_f32; SAH_BINS - 1];
            let mut left_count = [0u32; SAH_BINS - 1];
            let mut cur_box = Aabb::EMPTY;
            let mut cur_cnt = 0u32;
            for i in 0..(SAH_BINS - 1) {
                cur_cnt += bin_counts[i];
                cur_box = cur_box.union(bin_bounds[i]);
                left_count[i] = cur_cnt;
                left_area[i] = if cur_cnt > 0 { half_surface_area(cur_box) } else { 0.0 };
            }

            let mut right_box = Aabb::EMPTY;
            let mut right_cnt = 0u32;
            for i in (0..(SAH_BINS - 1)).rev() {
                right_cnt += bin_counts[i + 1];
                right_box = right_box.union(bin_bounds[i + 1]);
                if left_count[i] > 0 && right_cnt > 0 {
                    let right_area = half_surface_area(right_box);
                    let cost = left_area[i] * (left_count[i] as f32) + right_area * (right_cnt as f32);
                    if cost < best_cost {
                        best_cost = cost;
                        best_axis = axis;
                        best_split_bin = i;
                    }
                }
            }
        }

        let mut split_idx = start;
        if best_cost.is_finite() {
            let cmin = axis_val(c_bounds.min, best_axis);
            let inv_ext = (SAH_BINS as f32) / axis_val(c_extent, best_axis).max(1e-6);
            let mut i = start;
            let mut j = end;
            while i < j {
                let b = (((axis_val(prims[indices[i] as usize].1, best_axis) - cmin) * inv_ext) as usize).min(SAH_BINS - 1);
                if b <= best_split_bin {
                    i += 1;
                } else {
                    j -= 1;
                    indices.swap(i, j);
                }
            }
            split_idx = i;
        }
        // 所有质心重合或数值平局导致一侧为空时，回退均分，保证每个叶子都满足 <= max_leaf_prims
        if split_idx == start || split_idx == end {
            start + count / 2
        } else {
            split_idx
        }
    };

    let left = build_recursive(prims, indices, nodes, start, mid, max_leaf_prims, depth + 1);
    let right = build_recursive(prims, indices, nodes, mid, end, max_leaf_prims, depth + 1);

    nodes[node_idx as usize] = GpuBvhNode {
        aabb_min: padded.min.to_array(),
        left,
        aabb_max: padded.max.to_array(),
        right,
        first_prim: 0,
        prim_count: 0,
        flags: BVH_LEAF_INDEXED,
        _pad: 0,
    };
    node_idx
}

#[inline]
fn axis_val(v: Vec3, axis: usize) -> f32 {
    match axis {
        0 => v.x,
        1 => v.y,
        _ => v.z,
    }
}

#[inline]
fn longest_axis(v: Vec3) -> usize {
    if v.x >= v.y && v.x >= v.z {
        0
    } else if v.y >= v.z {
        1
    } else {
        2
    }
}

#[inline]
fn half_surface_area(aabb: Aabb) -> f32 {
    let e = (aabb.max - aabb.min).max(Vec3::ZERO);
    e.x * e.y + e.y * e.z + e.z * e.x
}

#[inline]
pub(crate) fn pad_aabb(aabb: Aabb, eps: f32) -> Aabb {
    let pad = Vec3::splat(eps);
    Aabb::new(aabb.min - pad, aabb.max + pad)
}
