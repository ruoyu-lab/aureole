//! 光栅和光追共用 Vertex3D 的二进制布局。单网格直接引用，多网格按稳定切片增量同步。
//! 变形输出独占尾段，任何计算通道都不能改写光栅的绑定姿势。

use std::collections::{BTreeMap, BTreeSet, HashMap};

use aureole::gpu::wgpu;

use crate::renderer::GpuMaterial;
use crate::renderer::GpuMesh;
use crate::renderer::create_buffer_init;
use crate::renderer::frame::{FrameData, FrameNode};
use crate::scene::{MaterialId, MeshId, NodeId};

/// 几何池中单个顶点的字节步长（4 个 `vec4<f32>` = 64 字节，位置位于偏移 0，直接供 BLAS `Float32x3` 读取）
pub(crate) const POOL_VERTEX_STRIDE: u64 = 64;

/// 判断一个节点在本帧是否需要走动画变形（蒙皮、非零变形目标权重或自定义 `vertex(input, v)` 着色器）
pub(crate) fn node_anim_mesh(node: &FrameNode, frame: &FrameData, gpu_materials: &HashMap<MaterialId, GpuMaterial>) -> Option<MeshId> {
    let mesh_id = node.mesh.or_else(|| node.lods.first().map(|l| l.mesh))?;
    let (_, _, data) = frame.mesh_data.get(&mesh_id)?;
    let has_morph = node.morph.is_some() && node.mesh == Some(mesh_id) && !data.morph_targets.is_empty();
    let has_skin = !node.skin_palette.is_empty() && data.skin_weights.is_some();
    let has_custom_vertex = gpu_materials
        .get(&node.mat)
        .and_then(|m| m.cached.shader)
        .and_then(|sid| frame.shaders.get(&sid))
        .is_some_and(|(_, _, hv)| *hv);
    (has_morph || has_skin || has_custom_vertex).then_some(mesh_id)
}

/// 几何池中每个静态网格记录的切片信息
#[derive(Clone, Copy, Debug)]
pub(crate) struct MeshSlice {
    indices_valid: bool,
    /// 顶点池中的起始顶点号
    pub(crate) vertex_offset: u32,
    /// 顶点数
    pub(crate) vertex_count: u32,
    /// 索引池中的起始索引号
    pub(crate) index_offset: u32,
    /// 索引数（3 的倍数）
    pub(crate) index_count: u32,
    /// 网格版本号
    pub(crate) version: u64,
    /// 局部顶点写入序号
    pub(crate) write_seq: u64,
}

/// 几何池中每个动画节点专用的变形顶点切片（共享基础网格的索引段）
#[derive(Clone, Copy, Debug)]
pub(crate) struct AnimatedSlice {
    pub(crate) mesh_id: MeshId,
    /// 基础绑定姿势顶点在顶点池中的起始顶点号
    pub(crate) base_vertex_offset: u32,
    /// 本节点专用的变形后顶点在顶点池中的起始顶点号
    pub(crate) dst_vertex_offset: u32,
    /// 顶点数
    pub(crate) vertex_count: u32,
    /// 复用的索引池起始索引号
    pub(crate) index_offset: u32,
    /// 索引数（3 的倍数）
    pub(crate) index_count: u32,
    pub(crate) version: u64,
    pub(crate) write_seq: u64,
}

/// 光追几何同步统计。传输量只计算当前一次同步。
#[derive(Default, Debug, Clone, Copy, PartialEq, Eq)]
pub struct RayGeometryStats {
    /// 直接绑定光栅缓冲的字节数。
    pub aliased_bytes: u64,
    /// 将光栅缓冲合入连续几何池的设备内拷贝字节数。
    pub copied_bytes: u64,
    /// 没有同版本光栅资源时从 CPU 提交的几何字节数。
    pub uploaded_bytes: u64,
    /// 当前绑定的几何池代号。仅更换缓冲时变化。
    pub generation: u64,
}

/// 路径追踪共用的顶点池与索引池
pub(crate) struct GeometryPool {
    hardware_rt: bool,
    aliased: bool,
    pub(crate) stats: RayGeometryStats,
    pub(crate) vertex_buf: wgpu::Buffer,
    pub(crate) index_buf: wgpu::Buffer,
    pub(crate) slices: HashMap<MeshId, MeshSlice>,
    pub(crate) anim_slices: HashMap<NodeId, AnimatedSlice>,
    /// 每次整池重建单调递增，供加速结构、变形通道与绑定组判断是否需要重建
    pub(crate) generation: u64,
}

impl GeometryPool {
    /// 创建一个空的初始占位几何池（保证空场景也有合法的最小绑定缓冲）
    pub(crate) fn new(device: &wgpu::Device, queue: &wgpu::Queue, hardware_rt: bool) -> Self {
        let usage = pool_buffer_usage(hardware_rt);
        let vertex_buf = create_buffer_init(device, queue, "scene3d.pt_vertex_pool", &[0u8; POOL_VERTEX_STRIDE as usize], usage);
        let index_buf = create_buffer_init(device, queue, "scene3d.pt_index_pool", &[0u8; 12], usage);
        Self {
            hardware_rt,
            aliased: false,
            stats: RayGeometryStats::default(),
            vertex_buf,
            index_buf,
            slices: HashMap::new(),
            anim_slices: HashMap::new(),
            generation: 0,
        }
    }

    /// 按当前可见节点引用的网格与动画节点同步几何池。
    /// 返回本次是否重建了几何池。
    pub(crate) fn sync(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        raster: &HashMap<MeshId, GpuMesh>,
        frame: &FrameData,
        gpu_materials: &HashMap<MaterialId, GpuMaterial>,
    ) -> bool {
        let cpu_meshes = &frame.mesh_data;

        // 收集所有被用到的静态基础网格与需要独立变形段的动画节点
        let mut used_meshes: BTreeSet<MeshId> = BTreeSet::new();
        let mut anim_nodes: BTreeMap<NodeId, MeshId> = BTreeMap::new();
        for node in &frame.nodes {
            let Some(mesh_id) = node.mesh.or_else(|| node.lods.first().map(|l| l.mesh)) else {
                continue;
            };
            let Some((_, _, data)) = cpu_meshes.get(&mesh_id) else { continue };
            let tri_indices = (data.indices.len() / 3) * 3;
            if data.vertices.is_empty() || tri_indices == 0 {
                continue;
            }
            used_meshes.insert(mesh_id);
            if let Some(anim_mesh) = node_anim_mesh(node, frame, gpu_materials) {
                anim_nodes.insert(node.id, anim_mesh);
            }
        }
        for batch in &frame.instance_batches {
            let Some((_, _, data)) = cpu_meshes.get(&batch.mesh) else {
                continue;
            };
            let tri_indices = (data.indices.len() / 3) * 3;
            if data.vertices.is_empty() || tri_indices == 0 {
                continue;
            }
            used_meshes.insert(batch.mesh);
        }

        self.stats = RayGeometryStats {
            generation: self.generation,
            ..Default::default()
        };
        let source = |id: MeshId| {
            let (ver, seq, data) = &cpu_meshes[&id];
            let mesh = raster.get(&id)?;
            if mesh.version != *ver
                || mesh.write_seq != *seq
                || mesh.vertex_count as usize != data.vertices.len()
                || mesh.index_count as usize != data.indices.len()
                || frame.virtual_meshes.get(&id).is_some_and(crate::VirtualMesh::in_memory)
            {
                return None;
            }
            // 拒绝将无效索引传给 BLAS。局部修改仅写顶点，相同版本不必重复检查索引。
            if self.slices.get(&id).is_none_or(|old| old.version != *ver || !old.indices_valid)
                && data.indices.iter().any(|&i| i >= mesh.vertex_count)
            {
                return None;
            }
            Some(mesh)
        };
        let alias = if used_meshes.len() == 1 && anim_nodes.is_empty() {
            source(*used_meshes.first().unwrap()).filter(|m| m.page_offset.is_none())
        } else {
            None
        };
        let rebuild = if let Some(mesh) = alias {
            !self.aliased || self.vertex_buf != mesh.vertex_buf || self.index_buf != mesh.index_buf
        } else {
            self.aliased
                || self.slices.len() != used_meshes.len()
                || self.anim_slices.len() != anim_nodes.len()
                || used_meshes.iter().any(|id| {
                    let data = &cpu_meshes[id].2;
                    self.slices.get(id).is_none_or(|s| {
                        s.vertex_count as usize != data.vertices.len() || s.index_count as usize != data.indices.len() / 3 * 3
                    })
                })
                || anim_nodes
                    .iter()
                    .any(|(node, id)| self.anim_slices.get(node).is_none_or(|s| s.mesh_id != *id))
        };
        if !rebuild
            && used_meshes.iter().all(|id| {
                let (version, seq, _) = cpu_meshes[id];
                let old = self.slices[id];
                old.version == version && old.write_seq == seq
            })
        {
            if let Some(mesh) = alias {
                self.stats.aliased_bytes = mesh.vertex_buf.size() + mesh.index_buf.size();
            }
            return false;
        }
        if let Some(mesh) = alias {
            self.stats.aliased_bytes = mesh.vertex_buf.size() + mesh.index_buf.size();
            self.vertex_buf = mesh.vertex_buf.clone();
            self.index_buf = mesh.index_buf.clone();
        } else if rebuild {
            let vertices = used_meshes
                .iter()
                .chain(anim_nodes.values())
                .map(|id| cpu_meshes[id].2.vertices.len() as u64)
                .sum::<u64>();
            let indices = used_meshes
                .iter()
                .map(|id| cpu_meshes[id].2.indices.len() as u64 / 3 * 3)
                .sum::<u64>();
            let allocate = |label, size| {
                device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some(label),
                    size,
                    usage: pool_buffer_usage(self.hardware_rt),
                    mapped_at_creation: false,
                })
            };
            self.vertex_buf = allocate("scene3d.shared_vertices", vertices.max(1) * POOL_VERTEX_STRIDE);
            self.index_buf = allocate("scene3d.shared_indices", indices.max(3) * 4);
        }
        if rebuild {
            self.generation = self.generation.wrapping_add(1).max(1);
            self.stats.generation = self.generation;
        }
        self.aliased = alias.is_some();
        let mut next_vertex = 0;
        let mut next_index = 0;
        let mut slices = HashMap::with_capacity(used_meshes.len());
        for id in used_meshes {
            let (version, write_seq, data) = &cpu_meshes[&id];
            let old = self.slices.get(&id).filter(|_| !rebuild);
            let same_topology = old.is_some_and(|s| s.version == *version);
            let vertex_count = data.vertices.len() as u32;
            let index_count = data.indices.len() as u32 / 3 * 3;
            let mut indices_valid = old.is_some_and(|s| s.indices_valid);
            if self.aliased {
                indices_valid = true;
            } else if !same_topology || old.is_none_or(|s| s.write_seq != *write_seq) {
                let vo = u64::from(next_vertex) * POOL_VERTEX_STRIDE;
                let io = u64::from(next_index) * 4;
                if let Some(mesh) = source(id) {
                    let full = 0..u64::from(vertex_count) * POOL_VERTEX_STRIDE;
                    let ranges = mesh
                        .vertex_patch
                        .as_ref()
                        .filter(|patch| same_topology && old.is_some_and(|s| s.write_seq >= patch.previous))
                        .map_or(std::slice::from_ref(&full), |patch| &patch.ranges);
                    for range in ranges {
                        let bytes = range.end - range.start;
                        encoder.copy_buffer_to_buffer(
                            &mesh.vertex_buf,
                            mesh.page_offset.unwrap_or(0) + range.start,
                            &self.vertex_buf,
                            vo + range.start,
                            bytes,
                        );
                        self.stats.copied_bytes += bytes;
                    }
                    if !same_topology {
                        let bytes = u64::from(index_count) * 4;
                        let start = mesh
                            .page_offset
                            .map_or(0, |offset| offset + u64::from(mesh.vertex_count) * POOL_VERTEX_STRIDE);
                        encoder.copy_buffer_to_buffer(&mesh.index_buf, start, &self.index_buf, io, bytes);
                        self.stats.copied_bytes += bytes;
                    }
                    indices_valid = true;
                } else {
                    // 离屏精确出图允许早于光栅上传完成。此时直接读取当前帧的不可变快照。
                    let vb = data.vertex_bytes();
                    queue.write_buffer(&self.vertex_buf, vo, &vb);
                    self.stats.uploaded_bytes += vb.len() as u64;
                    if !same_topology {
                        let mut ib = Vec::with_capacity(index_count as usize * 4);
                        indices_valid = true;
                        for &idx in &data.indices[..index_count as usize] {
                            indices_valid &= idx < vertex_count;
                            ib.extend_from_slice(&idx.min(vertex_count - 1).to_ne_bytes());
                        }
                        queue.write_buffer(&self.index_buf, io, &ib);
                        self.stats.uploaded_bytes += ib.len() as u64;
                    }
                }
            }
            slices.insert(
                id,
                MeshSlice {
                    vertex_offset: next_vertex,
                    vertex_count,
                    index_offset: next_index,
                    index_count,
                    version: *version,
                    write_seq: *write_seq,
                    indices_valid,
                },
            );
            next_vertex += vertex_count;
            next_index += index_count;
        }
        self.slices = slices;
        self.anim_slices.clear();
        for (node, mesh_id) in anim_nodes {
            let base = self.slices[&mesh_id];
            self.anim_slices.insert(
                node,
                AnimatedSlice {
                    mesh_id,
                    base_vertex_offset: base.vertex_offset,
                    dst_vertex_offset: next_vertex,
                    vertex_count: base.vertex_count,
                    index_offset: base.index_offset,
                    index_count: base.index_count,
                    version: base.version,
                    write_seq: base.write_seq,
                },
            );
            next_vertex += base.vertex_count;
        }
        rebuild
    }
}

fn pool_buffer_usage(hardware_rt: bool) -> wgpu::BufferUsages {
    let base = wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST;
    if hardware_rt { base | wgpu::BufferUsages::BLAS_INPUT } else { base }
}
