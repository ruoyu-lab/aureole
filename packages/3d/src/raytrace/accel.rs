//! 硬件加速结构管理（静态网格每个 `MeshId` 一个 BLAS，动画节点每个 `NodeId` 一个可更新 BLAS，
//! 每个可见网格实例进 TLAS）。
//!
//! - BLAS 直接引用 [`GeometryPool`] 中的一段（静态段或动画节点专属变形输出段），不复制顶点缓冲；
//! - 动画节点 BLAS 建结构时开启 `ALLOW_UPDATE | PREFER_FAST_BUILD` 并设为 `PreferUpdate`，每帧变形计算完成后原地更新；
//! - 被 Mask / Blend 或透射材质使用的网格不设 `OPAQUE` 标记，使光线查询进入候选交点循环处理透明/裁切；
//! - 场景版本、可见性、变换、动画或材质透明标记变化时重建 TLAS，静态网格本身或几何池变化时重建对应静态 BLAS；
//! - 线、点、粒子、标注与变换手柄不进入加速结构，走叠加通道按深度绘制。

use std::collections::HashMap;

use aureole::gpu::wgpu;

use crate::math::{Aabb, Mat4, Quat, Transform3D, Vec3};
use crate::pbr::AlphaMode;
use crate::raytrace::bvh::{
    BVH_LEAF_INDEXED, BVH_LEAF_LINEAR, BVH_NODE_STRIDE, CachedMeshBlas, GpuBvhNode, build_mesh_blas, build_sah_bvh, pad_aabb,
};
use crate::raytrace::geometry_pool::{GeometryPool, POOL_VERTEX_STRIDE};
use crate::raytrace::light_accel::EmissiveInstanceRef;
use crate::renderer::frame::FrameData;
use crate::renderer::{GpuMaterial, create_buffer_init};
use crate::scene::{INSTANCE_BATCH_ID_BIT, MaterialId, MeshId, NodeId};

/// 单个 `InstanceRecord` 在 GPU 存储缓冲中的字节步长（18 个 `vec4` = 288 字节，硬件与软件共用；后 6 个 `vec4` 存运动模糊 TRS）
pub(crate) const INSTANCE_RECORD_STRIDE: u64 = 288;

struct MeshBlas {
    blas: wgpu::Blas,
    size_desc: wgpu::BlasTriangleGeometrySizeDescriptor,
    is_opaque: bool,
    pool_generation: u64,
    version: u64,
    write_seq: u64,
}

struct AnimBlas {
    blas: wgpu::Blas,
    size_desc: wgpu::BlasTriangleGeometrySizeDescriptor,
    mesh_id: MeshId,
    is_opaque: bool,
    pool_generation: u64,
    version: u64,
    write_seq: u64,
}

/// 硬件光线查询的静态/动画 BLAS 缓存、TLAS、实例记录与运动实例专用 BVH
pub(crate) struct AccelState {
    blases: HashMap<MeshId, MeshBlas>,
    anim_blases: HashMap<NodeId, AnimBlas>,
    pub(crate) tlas: wgpu::Tlas,
    tlas_capacity: u32,
    pub(crate) instance_buf: wgpu::Buffer,
    instance_capacity: u64,
    /// 快门开启且存在运动实例时，仅把运动实例放入该小型 BVH 并在着色器内按采样时刻插值求交（静态实例仍走硬件 TLAS）
    motion_blas_cache: HashMap<MeshId, CachedMeshBlas>,
    pub(crate) motion_bvh_nodes_buf: wgpu::Buffer,
    motion_nodes_capacity: u64,
    pub(crate) motion_bvh_prims_buf: wgpu::Buffer,
    motion_prims_capacity: u64,
    /// 运动实例顶层 BVH 根节点下标（无运动实例或关闭快门时为 `u32::MAX`）
    pub(crate) motion_tlas_root: u32,
    pub(crate) emissive_instances: Vec<EmissiveInstanceRef>,
    pub(crate) has_volume_materials: bool,
    pub(crate) has_sss_materials: bool,
    pub(crate) has_moving_instances: bool,
    last_scene_rev: u64,
    last_pool_gen: u64,
    last_shutter_active: bool,
    last_motion_gen: u64,
    /// TLAS 或实例缓冲句柄是否发生过重建（提示重建 `@group(1)` 绑定组）
    pub(crate) bind_generation: u64,
}

impl AccelState {
    /// 创建初始空加速结构状态（预留 1 个空实例槽位，避免空场景建 TLAS 出错）
    pub(crate) fn new(device: &wgpu::Device, queue: &wgpu::Queue) -> Self {
        let tlas = create_tlas(device, 1);
        let instance_buf = create_buffer_init(
            device,
            queue,
            "scene3d.pt_instances",
            &[0u8; INSTANCE_RECORD_STRIDE as usize],
            wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
        );
        let motion_bvh_nodes_buf = create_buffer_init(
            device,
            queue,
            "scene3d.pt_hw_motion_bvh_nodes",
            &[0u8; BVH_NODE_STRIDE as usize],
            wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
        );
        let motion_bvh_prims_buf = create_buffer_init(
            device,
            queue,
            "scene3d.pt_hw_motion_bvh_prims",
            &[0u8; 16],
            wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
        );
        Self {
            blases: HashMap::new(),
            anim_blases: HashMap::new(),
            tlas,
            tlas_capacity: 1,
            instance_buf,
            instance_capacity: INSTANCE_RECORD_STRIDE,
            motion_blas_cache: HashMap::new(),
            motion_bvh_nodes_buf,
            motion_nodes_capacity: BVH_NODE_STRIDE,
            motion_bvh_prims_buf,
            motion_prims_capacity: 16,
            motion_tlas_root: u32::MAX,
            emissive_instances: Vec::new(),
            has_volume_materials: false,
            has_sss_materials: false,
            has_moving_instances: false,
            last_scene_rev: u64::MAX,
            last_pool_gen: u64::MAX,
            last_shutter_active: false,
            last_motion_gen: u64::MAX,
            bind_generation: 0,
        }
    }

    /// 同步静态 BLAS、动画可更新 BLAS、实例记录、硬件 TLAS 与运动实例 BVH，并在有变化时往当前 `encoder` 编码构建/更新命令。
    /// 返回 `(rebind, instances_rebuilt)`。
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn sync_and_build(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        pool: &GeometryPool,
        frame: &FrameData,
        gpu_materials: &HashMap<MaterialId, GpuMaterial>,
        mat_indices: &HashMap<MaterialId, u32>,
        deform_ran: bool,
        shutter_active: bool,
        motion_gen: u64,
        prev_transforms: &HashMap<(NodeId, u32), Mat4>,
    ) -> (bool, bool) {
        // 1. 区分静态网格与动画节点各自的不透明标记（Mask/Blend/透射以及启用剖切时的可剖切几何均不设 OPAQUE，以便进入候选循环过滤）
        let has_clip = !frame.clip_planes.is_empty();
        let mut static_mesh_opaque: HashMap<MeshId, bool> = HashMap::new();
        let mut anim_node_opaque: HashMap<NodeId, bool> = HashMap::new();
        for node in &frame.nodes {
            let Some(mesh_id) = node.mesh.or_else(|| node.lods.first().map(|l| l.mesh)) else { continue };
            let is_opaque = !(has_clip && node.clippable)
                && gpu_materials.get(&node.mat).is_none_or(|gm| {
                    matches!(gm.cached.alpha_mode, AlphaMode::Opaque) && gm.cached.transmission <= 0.001
                });
            if pool.anim_slices.contains_key(&node.id) {
                anim_node_opaque.insert(node.id, is_opaque);
            } else if pool.slices.contains_key(&mesh_id) {
                static_mesh_opaque
                    .entry(mesh_id)
                    .and_modify(|v| *v &= is_opaque)
                    .or_insert(is_opaque);
            }
        }
        for batch in &frame.instance_batches {
            let mesh_id = batch.mesh;
            if !pool.slices.contains_key(&mesh_id) {
                continue;
            }
            let is_opaque = !(has_clip && batch.clippable)
                && gpu_materials.get(&batch.mat).is_none_or(|gm| {
                    matches!(gm.cached.alpha_mode, AlphaMode::Opaque) && gm.cached.transmission <= 0.001
                });
            static_mesh_opaque
                .entry(mesh_id)
                .and_modify(|v| *v &= is_opaque)
                .or_insert(is_opaque);
        }

        // 清理已不再使用的静态/动画 BLAS
        self.blases.retain(|id, _| static_mesh_opaque.contains_key(id));
        self.anim_blases.retain(|id, _| anim_node_opaque.contains_key(id));

        // 2. 找出需要新建/重建的静态 BLAS
        let mut dirty_static_blases: Vec<MeshId> = Vec::new();
        for (&mesh_id, &is_opaque) in &static_mesh_opaque {
            let Some(&slice) = pool.slices.get(&mesh_id) else { continue };
            let stale = self.blases.get(&mesh_id).is_none_or(|b| {
                b.is_opaque != is_opaque
                    || b.pool_generation != pool.generation
                    || b.version != slice.version
                    || b.write_seq != slice.write_seq
            });
            if stale {
                let flags = if is_opaque {
                    wgpu::AccelerationStructureGeometryFlags::OPAQUE
                } else {
                    wgpu::AccelerationStructureGeometryFlags::empty()
                };
                let size_desc = wgpu::BlasTriangleGeometrySizeDescriptor {
                    vertex_format: wgpu::VertexFormat::Float32x3,
                    vertex_count: slice.vertex_count,
                    index_format: Some(wgpu::IndexFormat::Uint32),
                    index_count: Some(slice.index_count),
                    flags,
                };
                let blas = device.create_blas(
                    &wgpu::CreateBlasDescriptor {
                        label: Some("scene3d.pt_blas"),
                        flags: wgpu::AccelerationStructureFlags::PREFER_FAST_TRACE,
                        update_mode: wgpu::AccelerationStructureUpdateMode::Build,
                    },
                    wgpu::BlasGeometrySizeDescriptors::Triangles { descriptors: vec![size_desc.clone()] },
                );
                self.blases.insert(
                    mesh_id,
                    MeshBlas {
                        blas,
                        size_desc,
                        is_opaque,
                        pool_generation: pool.generation,
                        version: slice.version,
                        write_seq: slice.write_seq,
                    },
                );
                dirty_static_blases.push(mesh_id);
            }
        }

        // 3. 找出需要新建或按帧更新的动画节点 BLAS（ALLOW_UPDATE + PreferUpdate）
        let mut dirty_anim_blases: Vec<NodeId> = Vec::new();
        for (&node_id, &is_opaque) in &anim_node_opaque {
            let Some(&anim) = pool.anim_slices.get(&node_id) else { continue };
            let recreate = self.anim_blases.get(&node_id).is_none_or(|b| {
                b.mesh_id != anim.mesh_id
                    || b.is_opaque != is_opaque
                    || b.pool_generation != pool.generation
                    || b.version != anim.version
                    || b.write_seq != anim.write_seq
            });
            if recreate {
                let flags = if is_opaque {
                    wgpu::AccelerationStructureGeometryFlags::OPAQUE
                } else {
                    wgpu::AccelerationStructureGeometryFlags::empty()
                };
                let size_desc = wgpu::BlasTriangleGeometrySizeDescriptor {
                    vertex_format: wgpu::VertexFormat::Float32x3,
                    vertex_count: anim.vertex_count,
                    index_format: Some(wgpu::IndexFormat::Uint32),
                    index_count: Some(anim.index_count),
                    flags,
                };
                let blas = device.create_blas(
                    &wgpu::CreateBlasDescriptor {
                        label: Some("scene3d.pt_anim_blas"),
                        flags: wgpu::AccelerationStructureFlags::PREFER_FAST_BUILD
                            | wgpu::AccelerationStructureFlags::ALLOW_UPDATE,
                        update_mode: wgpu::AccelerationStructureUpdateMode::PreferUpdate,
                    },
                    wgpu::BlasGeometrySizeDescriptors::Triangles { descriptors: vec![size_desc.clone()] },
                );
                self.anim_blases.insert(
                    node_id,
                    AnimBlas {
                        blas,
                        size_desc,
                        mesh_id: anim.mesh_id,
                        is_opaque,
                        pool_generation: pool.generation,
                        version: anim.version,
                        write_seq: anim.write_seq,
                    },
                );
                dirty_anim_blases.push(node_id);
            } else if deform_ran {
                dirty_anim_blases.push(node_id);
            }
        }

        let need_tlas_build = !dirty_static_blases.is_empty()
            || !dirty_anim_blases.is_empty()
            || self.last_scene_rev != frame.revision
            || self.last_pool_gen != pool.generation
            || self.last_shutter_active != shutter_active
            || (shutter_active && self.last_motion_gen != motion_gen);
        if !need_tlas_build {
            return (false, false);
        }

        // 4. 收集全部可见实例记录：静止实例进硬件 TLAS，运动实例进轻量运动 BVH（由着色器在连续快门时刻插值求交）
        let mut tlas_instances: Vec<wgpu::TlasInstance> = Vec::new();
        let mut record_bytes: Vec<u8> = Vec::new();
        self.emissive_instances.clear();
        self.has_volume_materials = false;
        self.has_sss_materials = false;
        let max_instances = device.limits().max_tlas_instance_count.min(0x00ff_ffff);

        // 运动实例打包缓冲（仅在快门开启且至少有 1 个运动实例时非空）
        let mut motion_nodes: Vec<GpuBvhNode> = Vec::new();
        let mut motion_prims: Vec<u32> = Vec::new();
        let mut motion_mesh_roots: HashMap<MeshId, (u32, Aabb)> = HashMap::new();
        let mut moving_tlas_aabbs: Vec<(Aabb, Vec3)> = Vec::new();
        let mut moving_inst_indices: Vec<u32> = Vec::new();
        if shutter_active {
            self.motion_blas_cache.retain(|id, _| frame.mesh_data.contains_key(id));
        }

        let mut total_inst_idx = 0u32;
        for node in &frame.nodes {
            let Some(mesh_id) = node.mesh.or_else(|| node.lods.first().map(|l| l.mesh)) else { continue };
            let (blas_ref, vertex_offset, index_offset, tri_count, is_anim) =
                if let (Some(&anim), Some(ab)) = (pool.anim_slices.get(&node.id), self.anim_blases.get(&node.id)) {
                    (&ab.blas, anim.dst_vertex_offset, anim.index_offset, anim.index_count / 3, true)
                } else if let (Some(&slice), Some(mb)) = (pool.slices.get(&mesh_id), self.blases.get(&mesh_id)) {
                    (&mb.blas, slice.vertex_offset, slice.index_offset, slice.index_count / 3, false)
                } else {
                    continue;
                };
            if tri_count == 0 {
                continue;
            }
            let mat_idx = mat_indices.get(&node.mat).copied().unwrap_or(0);
            if let Some(gm) = gpu_materials.get(&node.mat) {
                if gm.cached.volume.is_some_and(|v| v.density > 1e-6) {
                    self.has_volume_materials = true;
                }
                if gm.cached.subsurface.is_some_and(|s| s.radius > 1e-5) {
                    self.has_sss_materials = true;
                }
            }
            // mask 第 1 位（0x02）控制阴影光线是否命中，第 0 位（0x01）控制主/反弹光线
            let mask: u8 = if node.cast_shadows { 0xFF } else { 0x01 };

            let instance_count = if node.instances.is_empty() { 1 } else { node.instances.len() };
            for sub in 0..instance_count {
                if total_inst_idx >= max_instances {
                    break;
                }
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

                let inst_idx = total_inst_idx;
                total_inst_idx += 1;

                let mut blas_root = 0u32;
                if has_motion {
                    // 运动实例：不放入静态硬件 TLAS，改入运动专用 BVH 并在着色器按采样时刻连续插值
                    let local_aabb = if is_anim {
                        let base_bounds = frame
                            .mesh_data
                            .get(&mesh_id)
                            .map_or(Aabb::new(Vec3::splat(-1.0), Vec3::splat(1.0)), |(_, _, d)| d.bounds);
                        let local = pad_aabb(base_bounds, 0.5);
                        blas_root = motion_nodes.len() as u32;
                        motion_nodes.push(GpuBvhNode {
                            aabb_min: local.min.to_array(),
                            left: 0,
                            aabb_max: local.max.to_array(),
                            right: 0,
                            first_prim: 0,
                            prim_count: tri_count,
                            flags: BVH_LEAF_LINEAR,
                            _pad: 0,
                        });
                        local
                    } else if let Some(&(root, local)) = motion_mesh_roots.get(&mesh_id) {
                        blas_root = root;
                        local
                    } else if let Some(&(ver, seq, ref data)) = frame.mesh_data.get(&mesh_id) {
                        let stale = self
                            .motion_blas_cache
                            .get(&mesh_id)
                            .is_none_or(|b| b.version != ver || b.write_seq != seq);
                        if stale {
                            self.motion_blas_cache.insert(mesh_id, build_mesh_blas(ver, seq, data));
                        }
                        let cached = &self.motion_blas_cache[&mesh_id];
                        let node_base = motion_nodes.len() as u32;
                        let prim_base = motion_prims.len() as u32;
                        for n in &cached.nodes {
                            let mut shifted = *n;
                            if shifted.prim_count == 0 {
                                shifted.left += node_base;
                                shifted.right += node_base;
                            } else if shifted.flags == BVH_LEAF_INDEXED {
                                shifted.first_prim += prim_base;
                            }
                            motion_nodes.push(shifted);
                        }
                        motion_prims.extend_from_slice(&cached.prims);
                        motion_mesh_roots.insert(mesh_id, (node_base, cached.local_aabb));
                        blas_root = node_base;
                        cached.local_aabb
                    } else {
                        Aabb::new(Vec3::splat(-1.0), Vec3::splat(1.0))
                    };
                    let swept = swept_world_aabb(local_aabb, prev_world, world, true);
                    moving_tlas_aabbs.push((swept, swept.center()));
                    moving_inst_indices.push(inst_idx);
                } else {
                    tlas_instances.push(wgpu::TlasInstance::new(blas_ref, mat4_to_row_major_3x4(world), inst_idx, mask));
                }

                push_instance_record(
                    &mut record_bytes,
                    vertex_offset,
                    index_offset,
                    mat_idx,
                    u32::from(mask),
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
        // 展开独立实例批次进顶层加速结构（TLAS / 运动 BVH）
        for batch in &frame.instance_batches {
            let mesh_id = batch.mesh;
            let (Some(&slice), Some(mb)) = (pool.slices.get(&mesh_id), self.blases.get(&mesh_id)) else {
                continue;
            };
            let tri_count = slice.index_count / 3;
            if tri_count == 0 {
                continue;
            }
            let mat_idx = mat_indices.get(&batch.mat).copied().unwrap_or(0);
            if let Some(gm) = gpu_materials.get(&batch.mat) {
                if gm.cached.volume.is_some_and(|v| v.density > 1e-6) {
                    self.has_volume_materials = true;
                }
                if gm.cached.subsurface.is_some_and(|s| s.radius > 1e-5) {
                    self.has_sss_materials = true;
                }
            }
            let mask: u8 = if batch.cast_shadows { 0xFF } else { 0x01 };
            let synth_node = NodeId(batch.id.0 | INSTANCE_BATCH_ID_BIT);
            for (sub, tf) in batch.transforms.iter().enumerate() {
                if total_inst_idx >= max_instances {
                    break;
                }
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

                let inst_idx = total_inst_idx;
                total_inst_idx += 1;

                let mut blas_root = 0u32;
                if has_motion {
                    let local_aabb = if let Some(&(root, local)) = motion_mesh_roots.get(&mesh_id) {
                        blas_root = root;
                        local
                    } else if let Some(&(ver, seq, ref data)) = frame.mesh_data.get(&mesh_id) {
                        let stale = self
                            .motion_blas_cache
                            .get(&mesh_id)
                            .is_none_or(|b| b.version != ver || b.write_seq != seq);
                        if stale {
                            self.motion_blas_cache.insert(mesh_id, build_mesh_blas(ver, seq, data));
                        }
                        let cached = &self.motion_blas_cache[&mesh_id];
                        let node_base = motion_nodes.len() as u32;
                        let prim_base = motion_prims.len() as u32;
                        for n in &cached.nodes {
                            let mut shifted = *n;
                            if shifted.prim_count == 0 {
                                shifted.left += node_base;
                                shifted.right += node_base;
                            } else if shifted.flags == BVH_LEAF_INDEXED {
                                shifted.first_prim += prim_base;
                            }
                            motion_nodes.push(shifted);
                        }
                        motion_prims.extend_from_slice(&cached.prims);
                        motion_mesh_roots.insert(mesh_id, (node_base, cached.local_aabb));
                        blas_root = node_base;
                        cached.local_aabb
                    } else {
                        Aabb::new(Vec3::splat(-1.0), Vec3::splat(1.0))
                    };
                    let swept = swept_world_aabb(local_aabb, prev_world, world, true);
                    moving_tlas_aabbs.push((swept, swept.center()));
                    moving_inst_indices.push(inst_idx);
                } else {
                    tlas_instances.push(wgpu::TlasInstance::new(&mb.blas, mat4_to_row_major_3x4(world), inst_idx, mask));
                }

                push_instance_record(
                    &mut record_bytes,
                    slice.vertex_offset,
                    slice.index_offset,
                    mat_idx,
                    u32::from(mask),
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
        self.has_moving_instances = !moving_tlas_aabbs.is_empty();

        let mut rebind = false;
        let needed_tlas = (tlas_instances.len() as u32).max(1);
        if needed_tlas > self.tlas_capacity {
            let next_cap = needed_tlas.next_power_of_two().min(max_instances.max(1));
            self.tlas = create_tlas(device, next_cap);
            self.tlas_capacity = next_cap;
            rebind = true;
        }

        if let Some(slots) = self.tlas.get_mut_slice(0..self.tlas_capacity as usize) {
            for (i, slot) in slots.iter_mut().enumerate() {
                *slot = tlas_instances.get(i).cloned();
            }
        }

        // 若存在运动实例，构建并上传运动专用 TLAS + BLAS
        if moving_tlas_aabbs.is_empty() {
            self.motion_tlas_root = u32::MAX;
        } else {
            let tlas_node_base = motion_nodes.len() as u32;
            let tlas_prim_base = motion_prims.len() as u32;
            let (mut tlas_nodes, tlas_prims_local) = build_sah_bvh(&moving_tlas_aabbs, 1);
            for n in &mut tlas_nodes {
                if n.prim_count == 0 {
                    n.left += tlas_node_base;
                    n.right += tlas_node_base;
                } else {
                    n.first_prim += tlas_prim_base;
                }
            }
            motion_nodes.extend(tlas_nodes);
            for local_i in tlas_prims_local {
                motion_prims.push(moving_inst_indices[local_i as usize]);
            }
            self.motion_tlas_root = tlas_node_base;

            let mut node_bytes = Vec::with_capacity(motion_nodes.len() * BVH_NODE_STRIDE as usize);
            for n in &motion_nodes {
                n.write_bytes(&mut node_bytes);
            }
            let mut prim_bytes = Vec::with_capacity(motion_prims.len() * 4);
            for p in &motion_prims {
                prim_bytes.extend_from_slice(&p.to_ne_bytes());
            }
            if node_bytes.len() < BVH_NODE_STRIDE as usize {
                node_bytes.resize(BVH_NODE_STRIDE as usize, 0);
            }
            if prim_bytes.len() < 16 {
                prim_bytes.resize(16, 0);
            }
            if node_bytes.len() as u64 > self.motion_nodes_capacity {
                let next_cap = (node_bytes.len() as u64).next_power_of_two().max(BVH_NODE_STRIDE * 32);
                self.motion_bvh_nodes_buf = device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("scene3d.pt_hw_motion_bvh_nodes"),
                    size: next_cap,
                    usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                });
                self.motion_nodes_capacity = next_cap;
                rebind = true;
            }
            queue.write_buffer(&self.motion_bvh_nodes_buf, 0, &node_bytes);
            if prim_bytes.len() as u64 > self.motion_prims_capacity {
                let next_cap = (prim_bytes.len() as u64).next_power_of_two().max(128);
                self.motion_bvh_prims_buf = device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("scene3d.pt_hw_motion_bvh_prims"),
                    size: next_cap,
                    usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                });
                self.motion_prims_capacity = next_cap;
                rebind = true;
            }
            queue.write_buffer(&self.motion_bvh_prims_buf, 0, &prim_bytes);
        }

        if record_bytes.is_empty() {
            record_bytes.resize(INSTANCE_RECORD_STRIDE as usize, 0);
        }
        let needed_bytes = record_bytes.len() as u64;
        if needed_bytes > self.instance_capacity {
            let next_cap = needed_bytes.next_power_of_two().max(INSTANCE_RECORD_STRIDE * 16);
            self.instance_buf = device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("scene3d.pt_instances"),
                size: next_cap,
                usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            self.instance_capacity = next_cap;
            rebind = true;
        }
        queue.write_buffer(&self.instance_buf, 0, &record_bytes);

        // 5. 在当帧 CommandEncoder 里一次性构建/更新变动的静态 BLAS、动画 BLAS 与 TLAS
        let mut blas_entries: Vec<wgpu::BlasBuildEntry<'_>> =
            Vec::with_capacity(dirty_static_blases.len() + dirty_anim_blases.len());
        for id in &dirty_static_blases {
            if let (Some(slice), Some(mb)) = (pool.slices.get(id), self.blases.get(id)) {
                blas_entries.push(wgpu::BlasBuildEntry {
                    blas: &mb.blas,
                    geometry: wgpu::BlasGeometries::TriangleGeometries(vec![wgpu::BlasTriangleGeometry {
                        size: &mb.size_desc,
                        vertex_buffer: &pool.vertex_buf,
                        first_vertex: slice.vertex_offset,
                        vertex_stride: POOL_VERTEX_STRIDE,
                        index_buffer: Some(&pool.index_buf),
                        first_index: Some(slice.index_offset),
                        transform_buffer: None,
                        transform_buffer_offset: None,
                    }]),
                });
            }
        }
        for node_id in &dirty_anim_blases {
            if let (Some(anim), Some(ab)) = (pool.anim_slices.get(node_id), self.anim_blases.get(node_id)) {
                blas_entries.push(wgpu::BlasBuildEntry {
                    blas: &ab.blas,
                    geometry: wgpu::BlasGeometries::TriangleGeometries(vec![wgpu::BlasTriangleGeometry {
                        size: &ab.size_desc,
                        vertex_buffer: &pool.vertex_buf,
                        first_vertex: anim.dst_vertex_offset,
                        vertex_stride: POOL_VERTEX_STRIDE,
                        index_buffer: Some(&pool.index_buf),
                        first_index: Some(anim.index_offset),
                        transform_buffer: None,
                        transform_buffer_offset: None,
                    }]),
                });
            }
        }

        encoder.build_acceleration_structures(blas_entries.iter(), [&self.tlas]);

        self.last_scene_rev = frame.revision;
        self.last_pool_gen = pool.generation;
        self.last_shutter_active = shutter_active;
        self.last_motion_gen = motion_gen;
        if rebind {
            self.bind_generation = self.bind_generation.wrapping_add(1).max(1);
        }
        (rebind, true)
    }
}

fn create_tlas(device: &wgpu::Device, max_instances: u32) -> wgpu::Tlas {
    device.create_tlas(&wgpu::CreateTlasDescriptor {
        label: Some("scene3d.pt_tlas"),
        max_instances: max_instances.max(1),
        flags: wgpu::AccelerationStructureFlags::PREFER_FAST_TRACE,
        update_mode: wgpu::AccelerationStructureUpdateMode::Build,
    })
}

/// 将列主序 4×4 世界矩阵转为行主序 3×4 仿射矩阵
#[inline]
pub(crate) fn mat4_to_row_major_3x4(m: Mat4) -> [f32; 12] {
    [
        m.cols[0][0], m.cols[1][0], m.cols[2][0], m.cols[3][0],
        m.cols[0][1], m.cols[1][1], m.cols[2][1], m.cols[3][1],
        m.cols[0][2], m.cols[1][2], m.cols[2][2], m.cols[3][2],
    ]
}

/// 判断两个 4×4 矩阵是否存在肉眼可察觉的变换差异
#[inline]
pub(crate) fn mat4_differs(a: Mat4, b: Mat4) -> bool {
    for c in 0..4 {
        for r in 0..4 {
            if (a.cols[c][r] - b.cols[c][r]).abs() > 1e-5 {
                return true;
            }
        }
    }
    false
}

/// 从正交旋转基 `[c0, c1, c2]`（列向量，右手单位正交）提取单位四元数（Shepperd 方法，全角度稳定）
pub(crate) fn quat_from_basis(c0: Vec3, c1: Vec3, c2: Vec3) -> Quat {
    let m00 = c0.x;
    let m10 = c0.y;
    let m20 = c0.z;
    let m01 = c1.x;
    let m11 = c1.y;
    let m21 = c1.z;
    let m02 = c2.x;
    let m12 = c2.y;
    let m22 = c2.z;
    let trace = m00 + m11 + m22;
    let q = if trace > 0.0 {
        let s = (trace + 1.0).max(1e-12).sqrt() * 2.0;
        Quat::from_xyzw((m21 - m12) / s, (m02 - m20) / s, (m10 - m01) / s, 0.25 * s)
    } else if m00 > m11 && m00 > m22 {
        let s = (1.0 + m00 - m11 - m22).max(1e-12).sqrt() * 2.0;
        Quat::from_xyzw(0.25 * s, (m01 + m10) / s, (m02 + m20) / s, (m21 - m12) / s)
    } else if m11 > m22 {
        let s = (1.0 + m11 - m00 - m22).max(1e-12).sqrt() * 2.0;
        Quat::from_xyzw((m01 + m10) / s, 0.25 * s, (m12 + m21) / s, (m02 - m20) / s)
    } else {
        let s = (1.0 + m22 - m00 - m11).max(1e-12).sqrt() * 2.0;
        Quat::from_xyzw((m02 + m20) / s, (m12 + m21) / s, 0.25 * s, (m10 - m01) / s)
    };
    q.normalize()
}

/// 将 4×4 仿射矩阵分解为 `(平移, 单位旋转四元数, 缩放)`（负行列式镜像把符号归到 `scale.x`）
pub(crate) fn decompose_mat4_trs(m: Mat4) -> (Vec3, Quat, Vec3) {
    let t = Vec3::new(m.cols[3][0], m.cols[3][1], m.cols[3][2]);
    let c0 = Vec3::new(m.cols[0][0], m.cols[0][1], m.cols[0][2]);
    let c1 = Vec3::new(m.cols[1][0], m.cols[1][1], m.cols[1][2]);
    let c2 = Vec3::new(m.cols[2][0], m.cols[2][1], m.cols[2][2]);

    let mut sx = c0.length();
    let sy = c1.length();
    let sz = c2.length();
    if c0.cross(c1).dot(c2) < 0.0 {
        sx = -sx;
    }
    let r0 = if sx.abs() > 1e-7 { c0 / sx } else { Vec3::X };
    let r1 = if sy.abs() > 1e-7 { c1 / sy } else { Vec3::Y };
    let r2 = if sz.abs() > 1e-7 { c2 / sz } else { Vec3::Z };
    let q = quat_from_basis(r0, r1, r2);
    (t, q, Vec3::new(sx, sy, sz))
}

/// 对齐两个四元数符号，确保球面插值始终沿最短圆弧进行
#[inline]
pub(crate) fn align_quat_hemisphere(reference: Quat, q: Quat) -> Quat {
    let d = reference.x * q.x + reference.y * q.y + reference.z * q.z + reference.w * q.w;
    if d < 0.0 {
        Quat::from_xyzw(-q.x, -q.y, -q.z, -q.w)
    } else {
        q
    }
}

/// 计算实例在快门区间 `[prev_world, curr_world]` 扫过的保守世界包围盒（采样 5 个时刻覆盖大角度旋转）
pub(crate) fn swept_world_aabb(local_aabb: Aabb, prev_world: Mat4, curr_world: Mat4, has_motion: bool) -> Aabb {
    if !has_motion {
        return pad_aabb(local_aabb.transform(curr_world), 1e-4);
    }
    let (t0, q0, s0) = decompose_mat4_trs(prev_world);
    let (t1, q1_raw, s1) = decompose_mat4_trs(curr_world);
    let q1 = align_quat_hemisphere(q0, q1_raw);
    let mut swept = Aabb::EMPTY;
    for step in 0..=4 {
        let u = step as f32 * 0.25;
        let tf = Transform3D {
            translation: t0.lerp(t1, u),
            rotation: q0.slerp(q1, u),
            scale: s0.lerp(s1, u),
        };
        swept = swept.union(local_aabb.transform(tf.to_mat4()));
    }
    pad_aabb(swept, 1e-3)
}

/// 打包 288 字节 `InstanceRecord`（硬件光线查询与软件 BVH 求交共用同一份结构）
#[allow(clippy::too_many_arguments)]
pub(crate) fn push_instance_record(
    out: &mut Vec<u8>,
    vertex_offset: u32,
    index_offset: u32,
    mat_index: u32,
    mask: u32,
    blas_root: u32,
    tri_count: u32,
    clippable: bool,
    tile: u16,
    world: Mat4,
    prev_world: Mat4,
    has_motion: bool,
    inst_color: [f32; 4],
) {
    let inv_world = world.inverse().unwrap_or(Mat4::IDENTITY);
    let o2w = mat4_to_row_major_3x4(world);
    let w2o = mat4_to_row_major_3x4(inv_world);
    let normal_m = world.normal_matrix_mat4();

    // meta: vertex_offset, index_offset, mat_idx, mask
    for u in [vertex_offset, index_offset, mat_index, mask] {
        out.extend_from_slice(&u.to_ne_bytes());
    }
    // bvh_info: blas_root, tri_count, clippable | 贴图块编号, motion_flag
    for u in [blas_root, tri_count, u32::from(clippable) | crate::renderer::tile_bits(tile), u32::from(has_motion)] {
        out.extend_from_slice(&u.to_ne_bytes());
    }
    // o2w_r0..r2
    for f in o2w {
        out.extend_from_slice(&f.to_ne_bytes());
    }
    // w2o_r0..r2
    for f in w2o {
        out.extend_from_slice(&f.to_ne_bytes());
    }
    // normal_c0..c2
    for c in 0..3 {
        let col = normal_m.cols[c];
        for f in [col[0], col[1], col[2], 0.0] {
            out.extend_from_slice(&f.to_ne_bytes());
        }
    }
    // inst_color
    for f in inst_color {
        out.extend_from_slice(&f.to_ne_bytes());
    }
    // 运动模糊上一帧 / 当前帧 TRS（静止实例直接填零跳过分解，开快门且运动时再分解）
    if has_motion {
        let (t0, q0, s0) = decompose_mat4_trs(prev_world);
        let (t1, q1_raw, s1) = decompose_mat4_trs(world);
        let q1 = align_quat_hemisphere(q0, q1_raw);
        for f in [
            t0.x, t0.y, t0.z, 1.0,
            q0.x, q0.y, q0.z, q0.w,
            s0.x, s0.y, s0.z, 0.0,
            t1.x, t1.y, t1.z, 0.0,
            q1.x, q1.y, q1.z, q1.w,
            s1.x, s1.y, s1.z, 0.0,
        ] {
            out.extend_from_slice(&f.to_ne_bytes());
        }
    } else {
        for _ in 0..24 {
            out.extend_from_slice(&0.0_f32.to_ne_bytes());
        }
    }
}
