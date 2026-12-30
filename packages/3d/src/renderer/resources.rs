//! GPU 上的网格、贴图、材质：按这一帧的场景变化同步上去。
//!
//! - 网格、贴图放在场景上，同一块 GPU 上的几个视口共用一份（四视图编辑器不会传四遍、占四份显存）；
//!   材质的绑定组跟着各自渲染器的布局走，每个渲染器一份（很小）。
//! - 最后一个视口走了以后再留 [`RELEASE_GRACE`]：面板弹出成独立窗口、停回主窗口时旧视口先走、新视口后到，
//!   中间不整份放掉再重传；没人再来就在后台放掉。
//! - 贴图的多级纹理在 GPU 上生成（以前在渲染线程上用 CPU 一级级缩，大图第一帧会卡）；
//!   边长超过设备上限的贴图先缩到上限以内再传，不会因为传不上去整张贴图失效。

use std::borrow::Cow;
use std::collections::{BTreeSet, HashMap, VecDeque};
use std::sync::{Arc, Weak, atomic::{AtomicU64, Ordering}};
use std::time::{Duration, Instant};

use aureole::gpu::{GpuFrameContext, wgpu};

use crate::geometry::{CUSTOM_STRIDE, MeshData, Vertex3D};
use crate::math::Aabb;
use crate::pbr::TextureData;
use crate::renderer::frame::{FrameChanges, LiveIds, MaterialChange, MeshChange, ShapeChange, TextureChange};
use crate::renderer::{GpuMaterial, GpuState, build_mat_bind_group, create_buffer_init, create_mat_buffer, pack_mat_uniform};
use crate::lines::{LineSet, PointSet};
use crate::scene::{LinesId, MeshId, PointsId, Scene3D, TextureId};
use crate::streaming::uploads::{FrameUploads, Grant};

#[derive(Clone)]
pub(crate) struct VertexPatch {
    pub previous: u64,
    pub ranges: Arc<[std::ops::Range<u64>]>,
}

#[derive(Clone)]
pub(crate) struct GpuMesh {
    /// 分页共用的缓冲中先放顶点，紧接局部索引。普通网格独立绑定。
    pub(crate) page_offset: Option<u64>,
    pub(crate) vertex_buf: wgpu::Buffer,
    pub(crate) index_buf: wgpu::Buffer,
    pub(crate) index_count: u32,
    pub(crate) skin_buf: Option<wgpu::Buffer>,
    /// 自定义顶点数据（网格带着时才有；自定义着色器画没有的网格时绑一块全零的）
    pub(crate) custom_buf: Option<wgpu::Buffer>,
    pub(crate) vertex_count: u32,
    pub(crate) wire_index_buf: Option<(wgpu::Buffer, u32)>,
    pub(crate) version: u64,
    pub(crate) write_seq: u64,
    /// 最近一轮顶点上传的起始序号与不相交字节区间，供重拟合和光追共用。
    pub(crate) vertex_patch: Option<VertexPatch>,
    /// 局部包围盒（剔除用）：画的时候不用再碰网格数据
    pub(crate) bounds: Aabb,
}

impl GpuMesh {
    pub fn vertices<'a>(&self, buffer: &'a wgpu::Buffer) -> wgpu::BufferSlice<'a> {
        match self.page_offset {
            Some(start) => buffer.slice(start..start + u64::from(self.vertex_count) * Vertex3D::STRIDE),
            None => buffer.slice(..),
        }
    }
    pub fn indices(&self) -> wgpu::BufferSlice<'_> {
        match self.page_offset {
            Some(start) => {
                let offset = start + u64::from(self.vertex_count) * Vertex3D::STRIDE;
                self.index_buf.slice(offset..offset + u64::from(self.index_count) * 4)
            }
            None => self.index_buf.slice(..),
        }
    }
}

/// GPU 上的一组线段或点：每段（每点）一个实例
#[derive(Clone)]
pub(crate) struct GpuShape {
    pub(crate) buf: wgpu::Buffer,
    pub(crate) count: u32,
    pub(crate) version: u64,
    /// 局部包围盒（剔除用）
    pub(crate) bounds: Aabb,
}

#[derive(Clone)]
pub(crate) struct GpuTexture {
    pub(crate) _texture: wgpu::Texture,
    pub(crate) view: wgpu::TextureView,
    pub(crate) version: u64,
    /// GPU 侧大约占用的显存字节数（含全部多级纹理；压缩格式按块字节计，浮点按 8 字节/像素计）
    pub(crate) gpu_bytes: u64,
}

/// 最后一个视口走了以后共用资源再留多久
pub(crate) const RELEASE_GRACE: Duration = Duration::from_secs(1);

/// 场景在各块 GPU 上的共用资源（按渲染器拿到的 GPU 编号分开；设备丢了重建时编号会变）
#[derive(Default)]
pub(crate) struct SharedGpu {
    sets: HashMap<u64, GpuSet>,
    details: Vec<Weak<DetailUsage>>,
}

/// 细节页由视口独立持有，场景只跟踪预留量，关闭视口自动释放。
#[derive(Default)]
pub(super) struct DetailUsage {
    pub gpu: AtomicU64,
    pub cpu: AtomicU64,
}

impl DetailUsage {
    pub fn total(&self) -> u64 {
        self.gpu.load(Ordering::Relaxed) + self.cpu.load(Ordering::Relaxed)
    }
}

pub(super) mod mesh_upload;
pub(super) mod topology;
use mesh_upload::PendingMeshUpload;

/// 分帧流式上传中的单个贴图任务（支持大贴图按行跨帧分片写入，严格不超每帧 `upload_budget`）
struct PendingTextureUpload {
    id: TextureId,
    version: u64,
    data: TextureData,
    /// 普通 RGBA8 贴图按行分片状态（`None` 表示尚未创建目标纹理，或走整张上传）
    staged: Option<StagedRgbaTexture>,
}

struct StagedRgbaTexture {
    tex: wgpu::Texture,
    format: wgpu::TextureFormat,
    width: u32,
    height: u32,
    mip_level_count: u32,
    pixels: Arc<[u8]>,
    rows_written: u32,
}

impl PendingTextureUpload {
    fn remaining_bytes(&self) -> u64 {
        if let Some(st) = &self.staged {
            let rem_rows = st.height.saturating_sub(st.rows_written);
            u64::from(rem_rows) * u64::from(st.width) * 4
        } else if let Some(c) = &self.data.compressed {
            c.byte_len().max(16)
        } else {
            u64::from(self.data.width.max(1)) * u64::from(self.data.height.max(1)) * 4
        }
    }
}

#[derive(Default)]
struct GpuSet {
    topology: topology::Pool,
    /// 最后一次完整资源快照。慢视口不能用更早的快照覆盖或回收已经更新的共享资源。
    revision: u64,
    /// 已发布资源或显存驱逐变化后通知其余视口同步本地句柄。
    generation: u64,
    /// 用着这一份的渲染器个数：都没了、又过了 [`RELEASE_GRACE`] 就放掉，场景还在也不占显存
    users: usize,
    /// 从什么时候起没人用
    idle_since: Option<Instant>,
    meshes: HashMap<MeshId, GpuMesh>,
    textures: HashMap<TextureId, GpuTexture>,
    lines: HashMap<LinesId, GpuShape>,
    points: HashMap<PointsId, GpuShape>,
    /// 受每帧 `upload_budget` 限流的待上传网格/贴图队列
    pending_meshes: VecDeque<PendingMeshUpload>,
    pending_textures: VecDeque<PendingTextureUpload>,
}

/// 一个场景在 GPU 上占的资源（所有 GPU 合计；几个视口共用的只算一份）
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct GpuUsage3D {
    /// 正在画这个场景的视口个数
    pub viewports: usize,
    /// 各设备共用的只读几何层次字节数，已经计入 bytes。
    pub topology_bytes: u64,
    /// 合并小网格的物理缓冲数量。每块在 bytes 内只计一次。
    pub mesh_blocks: usize,
    /// 传上去的网格个数
    pub meshes: usize,
    /// 传上去的贴图个数（界面贴图不算，它们由界面那边管）
    pub textures: usize,
    /// 网格缓冲和贴图（含各级多级纹理）大约占的字节数
    pub bytes: u64,
}

impl SharedGpu {
    pub(super) fn track_details(&mut self) -> Arc<DetailUsage> {
        self.details.retain(|entry| entry.strong_count() != 0);
        let usage = Arc::new(DetailUsage::default());
        self.details.push(Arc::downgrade(&usage));
        usage
    }

    pub(crate) fn detail_cpu_bytes(&self) -> u64 {
        self.details.iter().filter_map(Weak::upgrade).map(|d| d.cpu.load(Ordering::Relaxed)).sum()
    }

    pub(crate) fn usage(&mut self) -> GpuUsage3D {
        self.collect();
        let mut usage = GpuUsage3D {
            bytes: self.details.iter().filter_map(Weak::upgrade).map(|d| d.gpu.load(Ordering::Relaxed)).sum(),
            ..Default::default()
        };
        for set in self.sets.values() {
            usage.viewports += set.users;
            let topology = set.topology.bytes();
            usage.bytes += topology;
            usage.topology_bytes += topology;
            usage.meshes += set.meshes.len();
            usage.textures += set.textures.len();
            #[expect(clippy::mutable_key_type, reason = "wgpu::Buffer 的 Hash 和 Eq 只取设备对象标识，写入不改变标识")]
            let mut blocks = std::collections::HashSet::new();
            for m in set.meshes.values() {
                if m.page_offset.is_none() {
                    usage.bytes += m.vertex_buf.size() + m.index_buf.size();
                } else if blocks.insert(&m.vertex_buf) {
                    usage.mesh_blocks += 1;
                    usage.bytes += m.vertex_buf.size();
                }
                usage.bytes += m.skin_buf.as_ref().map_or(0, wgpu::Buffer::size);
                usage.bytes += m.custom_buf.as_ref().map_or(0, wgpu::Buffer::size);
                usage.bytes += m.wire_index_buf.as_ref().map_or(0, |(b, _)| b.size());
            }
            for shape in set.lines.values().chain(set.points.values()) {
                usage.bytes += shape.buf.size();
            }
            for t in set.textures.values() {
                usage.bytes += t.gpu_bytes;
            }
        }
        usage
    }

    pub(crate) fn join(&mut self, gpu_id: u64) {
        self.collect();
        let set = self.sets.entry(gpu_id).or_default();
        set.users += 1;
        set.idle_since = None;
    }

    /// 一个渲染器走了。返回这一份是不是从此没人用了（过一会儿要放掉）
    pub(crate) fn leave(&mut self, gpu_id: u64) -> bool {
        let Some(set) = self.sets.get_mut(&gpu_id) else { return false };
        set.users = set.users.saturating_sub(1);
        if set.users > 0 {
            return false;
        }
        set.idle_since = Some(Instant::now());
        true
    }

    /// 放掉没人用了、又过了 [`RELEASE_GRACE`] 的
    pub(crate) fn collect(&mut self) {
        self.sets.retain(|_, set| set.users > 0 || set.idle_since.is_none_or(|t| t.elapsed() < RELEASE_GRACE));
    }

    /// 马上放掉所有没人用的
    pub(crate) fn release_idle(&mut self) {
        self.sets.retain(|_, set| set.users > 0);
    }

    /// 显存预算驱逐：立即释放指定贴图在 `gpu_id` 上的显存对象并返回释放字节数
    pub(crate) fn evict_texture(&mut self, gpu_id: u64, id: TextureId) -> u64 {
        let Some(set) = self.sets.get_mut(&gpu_id) else { return 0 };
        set.generation += 1;
        set.pending_textures.retain(|p| p.id != id);
        set.textures.remove(&id).map_or(0, |t| t.gpu_bytes)
    }

    /// 显存预算驱逐：立即释放指定网格在 `gpu_id` 上的显存缓冲并返回释放字节数
    pub(crate) fn evict_mesh(&mut self, gpu_id: u64, id: MeshId) -> u64 {
        let Some(set) = self.sets.get_mut(&gpu_id) else { return 0 };
        set.generation += 1;
        set.pending_meshes.retain(|p| p.id != id);
        set.meshes.remove(&id).map_or(0, |m| {
            m.vertex_buf.size()
                + m.index_buf.size()
                + m.skin_buf.as_ref().map_or(0, wgpu::Buffer::size)
                + m.custom_buf.as_ref().map_or(0, wgpu::Buffer::size)
                + m.wire_index_buf.as_ref().map_or(0, |(b, _)| b.size())
        })
    }
}

/// 按这一帧的变化同步网格、贴图、材质（不锁场景；只在碰共用资源时锁一下共用表；
/// 受 `Scene3D::upload_budget` 每帧上传字节数上限控制，超限时自动排队跨帧分片上传）
pub(crate) fn sync_resources(
    gpu: &mut GpuState,
    cx: &mut GpuFrameContext<'_>,
    scene: &Scene3D,
    changes: FrameChanges,
    uploads: &FrameUploads,
) {
    #[cfg(feature = "editing")]
    let (cage_bytes, overlay_writes) = write_cage_changes(gpu, cx.queue, changes.cage_writes);
    let FrameChanges { resource_revision, meshes, textures, materials, shaders, lines, points, live, wire_sources, .. } = changes;
    let changed_shader_ids: Vec<crate::scene::ShaderId> = shaders.iter().map(|s| s.id).collect();
    let live_shaders = live.as_ref().map(|l| &l.shaders);
    gpu.pbr.sync_shaders(shaders, live_shaders);
    gpu.shadow.retain_custom_shaders(live_shaders, &changed_shader_ids);
    if let Some(pick) = gpu.pick_pass.as_mut() {
        pick.retain_custom_shaders(live_shaders, &changed_shader_ids);
    }

    let grant = uploads.claim(u64::MAX);
    let mut shared = crate::lock(&scene.shared.gpu);
    let set = shared.sets.entry(gpu.gpu_id).or_default();
    let stale = resource_revision != 0 && resource_revision < set.revision;
    let sync_handles = resource_revision != 0 || gpu.shared_generation != set.generation;
    if resource_revision > set.revision || (!stale && !wire_sources.is_empty()) {
        set.generation += 1;
        set.revision = set.revision.max(resource_revision);
    }
    let max_side = cx.device.limits().max_texture_dimension_2d.max(1);
    let mut sync = ResourceSync {
        gpu: &mut *gpu,
        cx: &mut *cx,
        set,
        uploads,
        grant,
        stale,
        max_side,
        uploaded_bytes: 0,
        meshes_changed: false,
        textures_changed: false,
        #[cfg(feature = "editing")]
        overlay_bytes: cage_bytes,
    };
    if sync_handles {
        sync.drop_evicted();
    }
    sync.sync_meshes(meshes);
    sync.drain_meshes();
    if !stale {
        sync.attach_wires(wire_sources);
    }
    sync.sync_textures(textures);
    sync.drain_textures();
    if sync_handles {
        sync.adopt_shared();
    }
    sync.sync_lines(lines);
    sync.sync_points(points);
    if let Some(live) = &live {
        sync.retain_live(live);
    }

    #[cfg(feature = "editing")]
    let overlay_bytes = sync.overlay_bytes;
    let SyncResult { grant, uploaded_bytes, pending_bytes, textures_changed } = sync.finish();
    drop(shared);

    // 写回本帧上传字节数与待上传队列剩余字节数
    {
        let mut st = crate::lock(&scene.shared.streaming);
        grant.finish(uploaded_bytes);
        #[cfg(feature = "editing")]
        {
            st.stats.last_frame_overlay_bytes = overlay_bytes;
            st.stats.last_frame_overlay_writes = overlay_writes;
        }
        st.stats.pending_upload_bytes = pending_bytes;
    }

    sync_materials(gpu, cx, materials);
    if textures_changed {
        refresh_mat_bindings(gpu, cx.device);
    }
}

/// 编辑笼子的点和边只改几个字节，直接写进已有的缓冲。返回写了多少字节、几次
#[cfg(feature = "editing")]
fn write_cage_changes(gpu: &mut GpuState, queue: &wgpu::Queue, writes: Vec<crate::editing::cage::CageWrite>) -> (u64, u32) {
    let (mut overlay_bytes, mut overlay_writes) = (0u64, 0u32);
    for change in writes {
        use crate::editing::cage::CageWrite;
        use crate::lines::{POINT_STRIDE, SEGMENT_STRIDE};
        use super::frame::{CAGE_EDGES_ID, CAGE_VERTS_ID};
        match change {
            CageWrite::Mask { edge, slot, visible } => {
                // 只写第一个颜色的 alpha，避免选中边与基础层重复混色。
                let (shape, stride, alpha) = if edge {
                    (gpu.lines.get(&CAGE_EDGES_ID), SEGMENT_STRIDE, 36)
                } else {
                    (gpu.points.get(&CAGE_VERTS_ID), POINT_STRIDE, 24)
                };
                if let Some(shape) = shape {
                    overlay_bytes += 4;
                    overlay_writes += 1;
                    let value: f32 = if visible { 1.0 } else { 0.0 };
                    queue.write_buffer(&shape.buf, u64::from(slot) * stride + alpha, &value.to_ne_bytes());
                }
            }
            CageWrite::Edge { slot, start, end } => {
                if let Some(shape) = gpu.lines.get_mut(&CAGE_EDGES_ID) {
                    overlay_bytes += 24;
                    overlay_writes += 1;
                    shape.bounds.include(start);
                    shape.bounds.include(end);
                    let bytes = [start.x, start.y, start.z, end.x, end.y, end.z].map(f32::to_ne_bytes);
                    queue.write_buffer(&shape.buf, u64::from(slot) * SEGMENT_STRIDE, bytes.as_flattened());
                }
            }
            CageWrite::Point { slot, position, spacing } => {
                if let Some(shape) = gpu.points.get_mut(&CAGE_VERTS_ID) {
                    overlay_bytes += 16;
                    overlay_writes += 1;
                    shape.bounds.include(position);
                    let bytes = [position.x, position.y, position.z, spacing].map(f32::to_ne_bytes);
                    queue.write_buffer(&shape.buf, u64::from(slot) * POINT_STRIDE, bytes.as_flattened());
                }
            }
        }
    }
    (overlay_bytes, overlay_writes)
}

/// 材质：参数变了改统一缓冲，换了贴图或贴图重传了才重建绑定组
fn sync_materials(gpu: &mut GpuState, cx: &GpuFrameContext<'_>, materials: Vec<MaterialChange>) {
    for change in materials {
        let mat = change.mat;
        let tex_versions = texture_versions(gpu, &mat);
        let rebuild = gpu.materials.get(&change.id).is_none_or(|gm| {
            // 平滑还是硬边是采样器的事，也在绑定组里
            !same_textures(&gm.cached, &mat) || gm.cached.pixelated != mat.pixelated || gm.tex_versions != tex_versions
        });
        if rebuild {
            let uniform_buf = create_mat_buffer(cx.device, cx.queue, &mat);
            let bind_group = build_mat_bind_group(cx.device, gpu, &uniform_buf, &mat);
            gpu.materials.insert(change.id, GpuMaterial { cached: mat, tex_versions, uniform_buf, bind_group });
        } else if let Some(gm) = gpu.materials.get_mut(&change.id) {
            cx.queue.write_buffer(&gm.uniform_buf, 0, &pack_mat_uniform(&mat));
            gm.cached = mat;
        }
    }
}

/// 一次资源同步的进度：共用表（同一块显卡的视口共用）和这个视口自己的句柄一起改
struct ResourceSync<'a, 'c, 'u> {
    gpu: &'a mut GpuState,
    cx: &'a mut GpuFrameContext<'c>,
    set: &'a mut GpuSet,
    uploads: &'u FrameUploads,
    grant: Grant<'u>,
    /// 别的视口已经同步到更新的版本，这一份不再写进共用表
    stale: bool,
    max_side: u32,
    uploaded_bytes: u64,
    meshes_changed: bool,
    textures_changed: bool,
    #[cfg(feature = "editing")]
    overlay_bytes: u64,
}

/// 同步完之后外面还要用的
struct SyncResult<'u> {
    grant: Grant<'u>,
    uploaded_bytes: u64,
    /// 还在排队的字节数
    pending_bytes: u64,
    textures_changed: bool,
}

impl<'u> ResourceSync<'_, '_, 'u> {
    /// 这一帧还能传多少字节
    fn remaining(&self) -> u64 {
        self.grant.bytes.saturating_sub(self.uploaded_bytes)
    }

    /// 记下版本，好让别的视口和下一帧知道换过
    fn finish(self) -> SyncResult<'u> {
        let Self { gpu, set, grant, uploaded_bytes, meshes_changed, textures_changed, .. } = self;
        if meshes_changed {
            gpu.mesh_sync_gen = gpu.mesh_sync_gen.wrapping_add(1);
        }
        if uploaded_bytes != 0 {
            set.generation += 1;
        }
        let pending_bytes: u64 = set.pending_meshes.iter().map(PendingMeshUpload::remaining_bytes).sum::<u64>()
            + set.pending_textures.iter().map(PendingTextureUpload::remaining_bytes).sum::<u64>();
        gpu.uploading_meshes = !set.pending_meshes.is_empty();
        gpu.shared_generation = set.generation;
        SyncResult { grant, uploaded_bytes, pending_bytes, textures_changed }
    }

    /// 去掉已被预算驱逐的缓存项（本地的表与共用表保持一致）
    fn drop_evicted(&mut self) {
        let before_mesh = self.gpu.meshes.len();
        self.gpu.meshes.retain(|id, _| {
            #[cfg(feature = "editing")]
            if id.0 >= crate::renderer::frame::INTERNAL_RESOURCE_BASE {
                return true;
            }
            self.set.meshes.contains_key(id)
        });
        self.meshes_changed |= self.gpu.meshes.len() != before_mesh;
        let before_tex = self.gpu.textures.len();
        self.gpu.textures.retain(|id, _| self.set.textures.contains_key(id));
        self.textures_changed |= self.gpu.textures.len() != before_tex;
    }

    fn sync_meshes(&mut self, meshes: Vec<MeshChange>) {
        // 只在收到了新快照时建立排队索引。大批量首次载入不再为每个网格扫描整个队列。
        let queued_meshes: HashMap<_, _> = if meshes.is_empty() {
            HashMap::new()
        } else {
            self.set.pending_meshes.iter().map(|p| (p.id, (p.version, p.write_seq))).collect()
        };
        let group_small = meshes.len() >= 16;
        for change in meshes {
            #[cfg(feature = "editing")]
            if change.id.0 >= crate::renderer::frame::INTERNAL_RESOURCE_BASE {
                self.overlay_bytes += crate::streaming::mesh_cpu_bytes(&change.data);
                self.gpu.meshes
                    .insert(change.id, upload_mesh(self.cx.device, self.cx.queue, &change.data, change.version, change.write_seq));
                continue;
            }
            if self.stale {
                continue;
            }
            // 流式占位/已降级空网格：不占显存，从 GPU 表中移除
            if change.data.indices.is_empty() && change.data.vertices.is_empty() {
                self.set.meshes.remove(&change.id);
                self.set.pending_meshes.retain(|p| p.id != change.id);
                if self.gpu.meshes.remove(&change.id).is_some() {
                    self.meshes_changed = true;
                }
                continue;
            }
            let fresh = self.set.meshes.get(&change.id).is_none_or(|m| m.version != change.version);
            if fresh {
                if let Some(&version) = queued_meshes.get(&change.id) {
                    if version == (change.version, change.write_seq) {
                        continue;
                    }
                    self.set.pending_meshes.retain(|p| p.id != change.id);
                }
                let job_bytes = mesh_upload::upload_size(&change.data);
                if !group_small && self.set.pending_meshes.is_empty() && self.remaining() >= job_bytes && self.uploads.try_start()
                {
                    self.set.meshes.insert(
                        change.id,
                        upload_mesh(self.cx.device, self.cx.queue, &change.data, change.version, change.write_seq),
                    );
                    self.uploaded_bytes = self.uploaded_bytes.saturating_add(job_bytes);
                } else {
                    self.set.pending_meshes.push_back(PendingMeshUpload::new(change));
                    continue;
                }
            } else if let Some(gm) = self.set.meshes.get_mut(&change.id)
                && gm.write_seq < change.write_seq
            {
                self.uploaded_bytes = self.uploaded_bytes.saturating_add(patch_mesh(self.cx.queue, gm, &change));
            }
            if let Some(gm) = self.set.meshes.get(&change.id) {
                self.gpu.meshes.insert(change.id, gm.clone());
                self.meshes_changed = true;
            }
        }
    }

    /// 推进排队中的网格分片上传（严格遵守每帧 `upload_budget`）
    fn drain_meshes(&mut self) {
        let mut scratch = Vec::new();
        while !self.set.pending_meshes.is_empty() {
            let avail = self.remaining();
            let packed = mesh_upload::pack_small(self.cx, &mut self.set.pending_meshes, &mut scratch, avail, self.uploads, |id, mesh| {
                self.gpu.meshes.insert(id, mesh.clone());
                self.set.meshes.insert(id, mesh);
            });
            if packed > 0 {
                self.uploaded_bytes += packed;
                self.meshes_changed = true;
                continue;
            }
            let mut job = self.set.pending_meshes.pop_front().unwrap();
            if avail < 4 || (!job.started() && !self.uploads.try_start()) {
                self.set.pending_meshes.push_front(job);
                break;
            }
            let wrote = job.step(self.cx.device, self.cx.queue, avail, &mut scratch);
            self.uploaded_bytes = self.uploaded_bytes.saturating_add(wrote);
            if job.remaining_bytes() == 0 {
                let id = job.id;
                let wire = job.wire_source.as_ref().and_then(|data| build_wireframe_index_buffer(self.cx.device, self.cx.queue, &data.indices));
                let mut gm = job.finish();
                gm.wire_index_buf = wire;
                self.gpu.meshes.insert(id, gm.clone());
                self.set.meshes.insert(id, gm);
                self.meshes_changed = true;
            } else {
                self.set.pending_meshes.push_front(job);
                break;
            }
        }
    }

    /// 给已有的网格补线框的下标
    fn attach_wires(&mut self, wire_sources: Vec<(MeshId, Arc<MeshData>)>) {
        for (id, data) in wire_sources.into_iter() {
            if let Some(job) = self.set.pending_meshes.iter_mut().find(|p| p.id == id) {
                job.wire_source = Some(data);
                continue;
            }
            if let Some(gm) = self.set.meshes.get_mut(&id) {
                if gm.wire_index_buf.is_none() {
                    gm.wire_index_buf = build_wireframe_index_buffer(self.cx.device, self.cx.queue, &data.indices);
                }
                self.gpu.meshes.insert(id, gm.clone());
            }
        }
    }

    /// 贴图上传了新的或被移除了：之后重建用着它们的材质的绑定组（删掉的退回默认白图）
    fn sync_textures(&mut self, textures: Vec<TextureChange>) {
        let max_side = self.max_side;
        let queued_textures: HashMap<_, _> = if textures.is_empty() {
            HashMap::new()
        } else {
            self.set.pending_textures.iter().map(|p| (p.id, p.version)).collect()
        };
        for change in textures {
            if self.stale || queued_textures.get(&change.id) == Some(&change.version) {
                continue;
            }
            if self.set.textures.get(&change.id).is_none_or(|t| t.version != change.version) {
                if queued_textures.contains_key(&change.id) {
                    self.set.pending_textures.retain(|p| p.id != change.id);
                }
                let est_bytes = estimate_upload_texture_bytes(&change.data, max_side);
                if self.set.pending_textures.is_empty() && self.remaining() >= est_bytes && self.uploads.try_start() {
                    self.set.textures.insert(change.id, upload_texture(self.cx, &mut self.gpu.mipmaps, &change.data, change.version, max_side));
                    self.uploaded_bytes = self.uploaded_bytes.saturating_add(est_bytes);
                    self.textures_changed = true;
                } else {
                    self.set.pending_textures.push_back(PendingTextureUpload {
                        id: change.id,
                        version: change.version,
                        data: change.data,
                        staged: None,
                    });
                }
            }
            if let Some(tex) = self.set.textures.get(&change.id) {
                self.gpu.textures.insert(change.id, tex.clone());
            }
        }
    }

    /// 推进排队中的贴图上传（支持普通 RGBA8 大贴图按行跨帧分片写入，严格不超每帧 `upload_budget`）
    fn drain_textures(&mut self) {
        let max_side = self.max_side;
        while let Some(mut job) = self.set.pending_textures.pop_front() {
            let avail = self.remaining();
            if avail == 0 {
                self.set.pending_textures.push_front(job);
                break;
            }
            if job.data.compressed.is_some() {
                let need = estimate_upload_texture_bytes(&job.data, max_side);
                if (need <= avail || (self.grant.first && self.uploaded_bytes == 0)) && self.uploads.try_start() {
                    let uploaded = upload_texture(self.cx, &mut self.gpu.mipmaps, &job.data, job.version, max_side);
                    self.uploaded_bytes = self.uploaded_bytes.saturating_add(need);
                    self.gpu.textures.insert(job.id, uploaded.clone());
                    self.set.textures.insert(job.id, uploaded);
                    self.textures_changed = true;
                } else {
                    self.set.pending_textures.push_front(job);
                    break;
                }
                continue;
            }
            if job.staged.is_none() {
                if !self.uploads.try_start() {
                    self.set.pending_textures.push_front(job);
                    break;
                }
                job.staged = Some(stage_texture(self.cx.device, &job.data, max_side));
            }
            let Some(st) = job.staged.as_mut() else { continue };
            let row_bytes = u64::from(st.width) * 4;
            let max_rows = (avail / row_bytes.max(1)) as u32;
            if max_rows == 0 {
                // 若本帧已有上传则留给下一帧；若整帧预算连 1 行都不够则至少推进 1 行防止死锁
                if !self.grant.first || self.uploaded_bytes > 0 {
                    self.set.pending_textures.push_front(job);
                    break;
                }
            }
            let rows_to_write = max_rows.max(1).min(st.height.saturating_sub(st.rows_written));
            let byte_len = write_rows(self.cx.queue, st, rows_to_write);
            st.rows_written += rows_to_write;
            self.uploaded_bytes = self.uploaded_bytes.saturating_add(byte_len as u64);

            if st.rows_written >= st.height {
                let staged = job.staged.take().unwrap();
                let gt = finish_staged(self.cx, &mut self.gpu.mipmaps, staged, job.version);
                self.gpu.textures.insert(job.id, gt.clone());
                self.set.textures.insert(job.id, gt);
                self.textures_changed = true;
            } else {
                self.set.pending_textures.push_front(job);
                break;
            }
        }
    }

    /// 补齐其他视口已经上传完成的共用网格/贴图
    fn adopt_shared(&mut self) {
        for (&id, gm) in &self.set.meshes {
            if self.gpu.meshes.get(&id).is_none_or(|cur| cur.version != gm.version || cur.write_seq != gm.write_seq
                || cur.wire_index_buf.is_some() != gm.wire_index_buf.is_some()) {
                self.gpu.meshes.insert(id, gm.clone());
                self.meshes_changed = true;
            }
        }
        for (&id, gt) in &self.set.textures {
            if self.gpu.textures.get(&id).is_none_or(|cur| cur.version != gt.version) {
                self.gpu.textures.insert(id, gt.clone());
                self.textures_changed = true;
            }
        }
    }

    fn sync_lines(&mut self, lines: Vec<ShapeChange<LinesId, LineSet>>) {
        for change in lines {
            #[cfg(feature = "editing")]
            if change.id.0 >= crate::renderer::frame::INTERNAL_RESOURCE_BASE {
                let bytes = change.data.segment_bytes();
                self.overlay_bytes += bytes.len() as u64;
                let shape = upload_shape(self.cx.device, self.cx.queue, "scene3d.lines", &bytes, change.data.segments.len(), change.version, change.data.bounds());
                self.gpu.lines.insert(change.id, shape);
                continue;
            }
            if !self.stale && self.set.lines.get(&change.id).is_none_or(|l| l.version != change.version) {
                let bytes = change.data.segment_bytes();
                let shape = upload_shape(self.cx.device, self.cx.queue, "scene3d.lines", &bytes, change.data.segments.len(), change.version, change.data.bounds());
                self.set.lines.insert(change.id, shape);
            }
            if let Some(shape) = self.set.lines.get(&change.id) {
                self.gpu.lines.insert(change.id, shape.clone());
            }
        }
    }

    fn sync_points(&mut self, points: Vec<ShapeChange<PointsId, PointSet>>) {
        for change in points {
            #[cfg(feature = "editing")]
            if change.id.0 >= crate::renderer::frame::INTERNAL_RESOURCE_BASE {
                let bytes = change.data.point_bytes();
                self.overlay_bytes += bytes.len() as u64;
                let shape = upload_shape(self.cx.device, self.cx.queue, "scene3d.points", &bytes, change.data.positions.len(), change.version, change.data.bounds());
                self.gpu.points.insert(change.id, shape);
                continue;
            }
            if !self.stale && self.set.points.get(&change.id).is_none_or(|p| p.version != change.version) {
                let bytes = change.data.point_bytes();
                let shape = upload_shape(self.cx.device, self.cx.queue, "scene3d.points", &bytes, change.data.positions.len(), change.version, change.data.bounds());
                self.set.points.insert(change.id, shape);
            }
            if let Some(shape) = self.set.points.get(&change.id) {
                self.gpu.points.insert(change.id, shape.clone());
            }
        }
    }

    /// 场景里已经删掉的资源不再留着
    fn retain_live(&mut self, live: &LiveIds) {
        if !self.stale {
            self.set.lines.retain(|id, _| live.lines.contains(id));
            self.set.points.retain(|id, _| live.points.contains(id));
            self.set.meshes.retain(|id, _| live.meshes.contains(id));
            self.set.textures.retain(|id, _| live.textures.contains(id));
            self.set.pending_meshes.retain(|p| live.meshes.contains(&p.id));
            self.set.pending_textures.retain(|p| live.textures.contains(&p.id));
        }
        self.gpu.lines.retain(|id, _| live.lines.contains(id));
        self.gpu.points.retain(|id, _| live.points.contains(id));
        let before_m = self.gpu.meshes.len();
        self.gpu.meshes.retain(|id, _| live.meshes.contains(id));
        self.meshes_changed |= self.gpu.meshes.len() != before_m;
        let before = self.gpu.textures.len();
        self.gpu.textures.retain(|id, _| live.textures.contains(id));
        self.textures_changed |= self.gpu.textures.len() != before;
        self.gpu.node_morphs.retain(|_, c| live.meshes.contains(&c.mesh_id));
        self.gpu.materials.retain(|id, _| live.materials.contains(id));
    }
}

/// 把网格的局部改动写进共用缓冲，返回写了多少字节
fn patch_mesh(queue: &wgpu::Queue, gm: &mut GpuMesh, change: &MeshChange) -> u64 {
    let mut uploaded_bytes = 0u64;
    // 别的视口可能已经写过一部分：只写比共用缓冲新的。中间缺了（超过保留条数）就整体重写
    let oldest = change.writes.first().map_or(u64::MAX, |w| w.seq);
    gm.vertex_patch = None;
    if gm.write_seq + 1 >= oldest {
        let mut ranges = Vec::new();
        for w in change.writes.iter().filter(|w| w.seq > gm.write_seq) {
            match (w.custom, &gm.custom_buf) {
                (false, _) => {
                    let offset = u64::from(w.first_vertex) * Vertex3D::STRIDE;
                    ranges.push(offset..offset + w.bytes.len() as u64);
                    queue
                        .write_buffer(&gm.vertex_buf, gm.page_offset.unwrap_or(0) + offset, &w.bytes);
                }
                (true, Some(buf)) => queue.write_buffer(buf, u64::from(w.first_vertex) * CUSTOM_STRIDE, &w.bytes),
                (true, None) => {}
            }
            uploaded_bytes = uploaded_bytes.saturating_add(w.bytes.len() as u64);
        }
        ranges.sort_unstable_by_key(|r| r.start);
        ranges.dedup_by(|next, prev| {
            if next.start > prev.end { return false; }
            prev.end = prev.end.max(next.end);
            true
        });
        gm.vertex_patch = Some(VertexPatch { previous: gm.write_seq, ranges: ranges.into() });
    } else {
        let vb = change.data.vertex_bytes();
        queue.write_buffer(&gm.vertex_buf, gm.page_offset.unwrap_or(0), &vb);
        uploaded_bytes = uploaded_bytes.saturating_add(vb.len() as u64);
        if let (Some(buf), Some(bytes)) = (&gm.custom_buf, change.data.custom_bytes()) {
            queue.write_buffer(buf, 0, &bytes);
            uploaded_bytes = uploaded_bytes.saturating_add(bytes.len() as u64);
        }
    }
    gm.write_seq = change.write_seq;
    gm.bounds = change.data.bounds;
    uploaded_bytes
}

/// 建好要分几帧写的贴图
fn stage_texture(device: &wgpu::Device, data: &TextureData, max_side: u32) -> StagedRgbaTexture {
    let (w, h, pixels) = fit_texture(data, max_side);
    let mip_level_count = w.max(h).ilog2() + 1;
    let format = if data.srgb { wgpu::TextureFormat::Rgba8UnormSrgb } else { wgpu::TextureFormat::Rgba8Unorm };
    let tex = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("scene3d.texture_stream"),
        size: wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
        mip_level_count,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::RENDER_ATTACHMENT,
        view_formats: &[],
    });
    let pixels_arc: Arc<[u8]> = match pixels {
        Cow::Borrowed(_) => Arc::clone(&data.rgba),
        Cow::Owned(v) => Arc::from(v),
    };
    StagedRgbaTexture { tex, format, width: w, height: h, mip_level_count, pixels: pixels_arc, rows_written: 0 }
}

/// 接着写几行，返回写了多少字节
fn write_rows(queue: &wgpu::Queue, st: &StagedRgbaTexture, rows_to_write: u32) -> usize {
    let start_byte = (st.rows_written as usize) * (st.width as usize) * 4;
    let byte_len = (rows_to_write as usize) * (st.width as usize) * 4;
    queue.write_texture(
        wgpu::TexelCopyTextureInfo {
            texture: &st.tex,
            mip_level: 0,
            origin: wgpu::Origin3d { x: 0, y: st.rows_written, z: 0 },
            aspect: wgpu::TextureAspect::All,
        },
        &st.pixels[start_byte..start_byte + byte_len],
        wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(st.width * 4), rows_per_image: Some(rows_to_write) },
        wgpu::Extent3d { width: st.width, height: rows_to_write, depth_or_array_layers: 1 },
    );
    byte_len
}

/// 整张写完：生成 mip，换成能用的贴图
fn finish_staged(cx: &mut GpuFrameContext<'_>, mipmaps: &mut MipGenerator, st: StagedRgbaTexture, version: u64) -> GpuTexture {
    if st.mip_level_count > 1 {
        let mut encoder = cx.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("scene3d.mipmaps") });
        mipmaps.generate(cx.device, &mut encoder, &st.tex, st.format, st.mip_level_count);
        cx.submit(encoder.finish());
    }
    let gpu_bytes = (0..st.mip_level_count)
        .map(|l| u64::from((st.width >> l).max(1)) * u64::from((st.height >> l).max(1)) * 4)
        .sum();
    let view = st.tex.create_view(&wgpu::TextureViewDescriptor::default());
    GpuTexture { _texture: st.tex, view, version, gpu_bytes }
}

/// 界面贴图每帧问一次有没有新内容；贴图换了的材质重建绑定组。返回本帧是否有界面贴图更新
pub(crate) fn sync_ui_textures(gpu: &mut GpuState, cx: &mut GpuFrameContext<'_>, ui: &[(TextureId, aureole::gpu::UiTextureTarget)]) -> bool {
    let mut changed = false;
    for (id, target) in ui {
        if let Some((tex, rev)) = cx.render_ui_texture(target)
            && gpu.textures.get(id).is_none_or(|t| t.version != rev)
        {
            let view = tex.create_view(&wgpu::TextureViewDescriptor::default());
            let sz = tex.size();
            let gpu_bytes = u64::from(sz.width) * u64::from(sz.height) * 4;
            gpu.textures.insert(*id, GpuTexture { _texture: tex, view, version: rev, gpu_bytes });
            changed = true;
        }
    }
    if changed {
        refresh_mat_bindings(gpu, cx.device);
    }
    changed
}

/// 贴图重传过（版本变了）的材质重建绑定组
pub(crate) fn refresh_mat_bindings(gpu: &mut GpuState, device: &wgpu::Device) {
    let stale: Vec<_> = gpu
        .materials
        .iter()
        .filter(|(_, gm)| texture_versions(gpu, &gm.cached) != gm.tex_versions)
        .map(|(&id, _)| id)
        .collect();
    for id in stale {
        let Some(mat) = gpu.materials.get(&id).map(|gm| gm.cached.clone()) else { continue };
        let tex_versions = texture_versions(gpu, &mat);
        let bind_group = build_mat_bind_group(device, gpu, &gpu.materials[&id].uniform_buf, &mat);
        if let Some(gm) = gpu.materials.get_mut(&id) {
            gm.bind_group = bind_group;
            gm.tex_versions = tex_versions;
        }
    }
}

/// 材质绑的各张贴图（标准的五张，再加给自定义着色器的两张）
fn texture_slots(mat: &crate::pbr::Material3D) -> [Option<TextureId>; 7] {
    [
        mat.base_color_texture,
        mat.metallic_roughness_texture,
        mat.normal_texture,
        mat.occlusion_texture,
        mat.emissive_texture,
        mat.shader_textures[0],
        mat.shader_textures[1],
    ]
}

fn texture_versions(gpu: &GpuState, mat: &crate::pbr::Material3D) -> [u64; 7] {
    texture_slots(mat).map(|id| id.and_then(|id| gpu.textures.get(&id)).map_or(0, |t| t.version))
}

fn same_textures(a: &crate::pbr::Material3D, b: &crate::pbr::Material3D) -> bool {
    texture_slots(a) == texture_slots(b)
}

fn upload_shape(device: &wgpu::Device, queue: &wgpu::Queue, label: &str, bytes: &[u8], count: usize, version: u64, bounds: Aabb) -> GpuShape {
    // 空的也建一个小缓冲：画的时候按个数为零跳过
    let buf = create_buffer_init(device, queue, label, if bytes.is_empty() { &[0u8; 64] } else { bytes }, wgpu::BufferUsages::VERTEX);
    GpuShape { buf, count: count as u32, version, bounds }
}

/// 主网格一次上传后可直接绑定计算和光追，多个网格合并成池时只做设备内拷贝。
fn geometry_usage(device: &wgpu::Device, kind: wgpu::BufferUsages) -> wgpu::BufferUsages {
    let mut flags = kind | wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::COPY_SRC | wgpu::BufferUsages::STORAGE;
    if device.features().contains(wgpu::Features::EXPERIMENTAL_RAY_QUERY) {
        flags |= wgpu::BufferUsages::BLAS_INPUT;
    }
    flags
}

pub(crate) fn upload_mesh(device: &wgpu::Device, queue: &wgpu::Queue, data: &MeshData, version: u64, write_seq: u64) -> GpuMesh {
    let vbytes = data.vertex_bytes();
    let ibytes = data.index_bytes();
    let vertex_buf = create_buffer_init(
        device,
        queue,
        "scene3d.mesh_vb",
        if vbytes.is_empty() { &[0u8; 64] } else { &vbytes },
        geometry_usage(device, wgpu::BufferUsages::VERTEX),
    );
    let index_buf = create_buffer_init(
        device,
        queue,
        "scene3d.mesh_ib",
        if ibytes.is_empty() { &[0u8; 4] } else { &ibytes },
        geometry_usage(device, wgpu::BufferUsages::INDEX),
    );
    let skin_buf = data.skin_vertex_bytes().map(|sbytes| {
        create_buffer_init(
            device,
            queue,
            "scene3d.mesh_skin_vb",
            if sbytes.is_empty() { &[0u8; 24] } else { &sbytes },
            wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::STORAGE,
        )
    });
    let custom_buf = data.custom_bytes().filter(|b| !b.is_empty()).map(|bytes| {
        create_buffer_init(device, queue, "scene3d.mesh_custom_vb", &bytes, wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST)
    });
    GpuMesh {
        vertex_buf,
        index_buf,
        index_count: data.indices.len() as u32,
        skin_buf,
        custom_buf,
        vertex_count: data.vertices.len() as u32,
        wire_index_buf: None,
        page_offset: None, vertex_patch: None,
        version,
        write_seq,
        bounds: data.bounds,
    }
}

pub(super) fn build_wireframe_index_buffer(device: &wgpu::Device, queue: &wgpu::Queue, indices: &[u32]) -> Option<(wgpu::Buffer, u32)> {
    if indices.len() < 3 {
        return None;
    }
    let mut edges: BTreeSet<(u32, u32)> = BTreeSet::new();
    for tri in indices.as_chunks::<3>().0 {
        for (a, b) in [(tri[0], tri[1]), (tri[1], tri[2]), (tri[2], tri[0])] {
            edges.insert(if a < b { (a, b) } else { (b, a) });
        }
    }
    let mut bytes = Vec::with_capacity(edges.len() * 8);
    for (a, b) in &edges {
        bytes.extend_from_slice(&a.to_ne_bytes());
        bytes.extend_from_slice(&b.to_ne_bytes());
    }
    let buf = create_buffer_init(device, queue, "scene3d.mesh_wire_ib", &bytes, wgpu::BufferUsages::INDEX | wgpu::BufferUsages::COPY_DST);
    Some((buf, (edges.len() * 2) as u32))
}

/// 传一张贴图：
/// - 普通 RGBA8 贴图只传第 0 级，其余各级在 GPU 上一级级缩出来；边长超过设备上限时先在 CPU 上缩到上限以内；
/// - KTX2 预压缩纹理在设备开启对应压缩特性时直接上传压缩块与各级多级纹理；
///   设备未开启特性时 BC1–5/BC7 在 CPU 解码成 RGBA8、BC6H 解码成半精度浮点 `Rgba16Float` 后上传，ASTC/ETC2 记警告退回白图。
pub(crate) fn upload_texture(
    cx: &GpuFrameContext<'_>,
    mipmaps: &mut MipGenerator,
    data: &TextureData,
    version: u64,
    max_side: u32,
) -> GpuTexture {
    let (device, queue) = (cx.device, cx.queue);
    if let Some(comp) = &data.compressed {
        return upload_compressed_texture(cx, mipmaps, data, comp, version, max_side.max(1));
    }
    let (w, h, pixels) = fit_texture(data, max_side.max(1));
    let mip_level_count = w.max(h).ilog2() + 1;
    let format = if data.srgb { wgpu::TextureFormat::Rgba8UnormSrgb } else { wgpu::TextureFormat::Rgba8Unorm };
    let tex = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("scene3d.texture"),
        size: wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
        mip_level_count,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::RENDER_ATTACHMENT,
        view_formats: &[],
    });
    queue.write_texture(
        wgpu::TexelCopyTextureInfo { texture: &tex, mip_level: 0, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
        &pixels,
        wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(w * 4), rows_per_image: Some(h) },
        wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
    );
    if mip_level_count > 1 {
        // 单独提交：几个视口共用这张贴图，不能等某个视口这一帧的命令才生成
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("scene3d.mipmaps") });
        mipmaps.generate(device, &mut encoder, &tex, format, mip_level_count);
        cx.submit(encoder.finish());
    }
    let gpu_bytes = (0..mip_level_count)
        .map(|l| u64::from((w >> l).max(1)) * u64::from((h >> l).max(1)) * 4)
        .sum();
    let view = tex.create_view(&wgpu::TextureViewDescriptor::default());
    GpuTexture { _texture: tex, view, version, gpu_bytes }
}

fn upload_compressed_texture(
    cx: &GpuFrameContext<'_>,
    mipmaps: &mut MipGenerator,
    data: &TextureData,
    comp: &crate::ktx2::CompressedTexturePayload,
    version: u64,
    max_side: u32,
) -> GpuTexture {
    let (device, queue) = (cx.device, cx.queue);
    let fmt = comp.format;
    let (bw, bh) = fmt.block_dimensions();
    let bsize = fmt.block_byte_size();

    // 若第 0 级超出设备最大纹理边长，则从符合上限的最高一级开始上传
    let mut start_level = 0usize;
    while start_level + 1 < comp.mips.len() {
        let lw = (data.width >> start_level).max(1);
        let lh = (data.height >> start_level).max(1);
        if lw <= max_side && lh <= max_side {
            break;
        }
        start_level += 1;
    }
    let base_w = (data.width >> start_level).max(1);
    let base_h = (data.height >> start_level).max(1);
    let levels = &comp.mips[start_level..];

    // 1. 设备开启对应压缩格式特性：直接上传预压缩块数据（无需解码、零多余显存）
    if device.features().contains(fmt.required_wgpu_feature()) && base_w <= max_side && base_h <= max_side {
        let tex_w = base_w.div_ceil(bw) * bw;
        let tex_h = base_h.div_ceil(bh) * bh;
        let mip_count = levels.len().max(1) as u32;
        let tex = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("scene3d.compressed_texture"),
            size: wgpu::Extent3d { width: tex_w, height: tex_h, depth_or_array_layers: 1 },
            mip_level_count: mip_count,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: fmt.to_wgpu_format(),
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        let mut gpu_bytes = 0u64;
        for (i, mip_bytes) in levels.iter().enumerate() {
            let mw = (base_w >> i).max(1);
            let mh = (base_h >> i).max(1);
            let bx = mw.div_ceil(bw);
            let by = mh.div_ceil(bh);
            let copy_w = bx * bw;
            let copy_h = by * bh;
            queue.write_texture(
                wgpu::TexelCopyTextureInfo { texture: &tex, mip_level: i as u32, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
                mip_bytes,
                wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(bx * bsize), rows_per_image: Some(by) },
                wgpu::Extent3d { width: copy_w, height: copy_h, depth_or_array_layers: 1 },
            );
            gpu_bytes += mip_bytes.len() as u64;
        }
        let view = tex.create_view(&wgpu::TextureViewDescriptor::default());
        return GpuTexture { _texture: tex, view, version, gpu_bytes };
    }

    // 2. 设备不支持压缩特性：BC6H 解码成半精度浮点 Rgba16Float 上传
    if fmt.is_bc6h() {
        let mip_count = levels.len().max(1) as u32;
        let tex = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("scene3d.bc6h_decoded_texture"),
            size: wgpu::Extent3d { width: base_w.min(max_side), height: base_h.min(max_side), depth_or_array_layers: 1 },
            mip_level_count: mip_count,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba16Float,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        let mut gpu_bytes = 0u64;
        for (i, mip_bytes) in levels.iter().enumerate() {
            let mw = (base_w >> i).max(1).min(max_side);
            let mh = (base_h >> i).max(1).min(max_side);
            if let Ok(f16_bytes) = crate::ktx2::decode_bc6h_level_rgba16f_bytes(fmt, mw, mh, mip_bytes) {
                queue.write_texture(
                    wgpu::TexelCopyTextureInfo { texture: &tex, mip_level: i as u32, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
                    &f16_bytes,
                    wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(mw * 8), rows_per_image: Some(mh) },
                    wgpu::Extent3d { width: mw, height: mh, depth_or_array_layers: 1 },
                );
                gpu_bytes += f16_bytes.len() as u64;
            }
        }
        let view = tex.create_view(&wgpu::TextureViewDescriptor::default());
        return GpuTexture { _texture: tex, view, version, gpu_bytes };
    }

    // 3. BC1–BC5 / BC7：CPU 解码为 RGBA8 上传（若 KTX2 仅含 1 级则自动用 GPU 补齐多级纹理）
    if fmt.has_cpu_decoder() {
        let format = if fmt.is_srgb() { wgpu::TextureFormat::Rgba8UnormSrgb } else { wgpu::TextureFormat::Rgba8Unorm };
        let gen_mips = levels.len() <= 1 && base_w <= max_side && base_h <= max_side;
        if gen_mips {
            if let Ok(rgba) = crate::ktx2::decode_bc_level_rgba8(fmt, base_w, base_h, &levels[0]) {
                let decoded = TextureData::new(base_w, base_h, rgba, fmt.is_srgb());
                return upload_texture(cx, mipmaps, &decoded, version, max_side);
            }
        } else {
            let mip_count = levels.len().max(1) as u32;
            let tex = device.create_texture(&wgpu::TextureDescriptor {
                label: Some("scene3d.bc_decoded_texture"),
                size: wgpu::Extent3d { width: base_w.min(max_side), height: base_h.min(max_side), depth_or_array_layers: 1 },
                mip_level_count: mip_count,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format,
                usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                view_formats: &[],
            });
            let mut gpu_bytes = 0u64;
            for (i, mip_bytes) in levels.iter().enumerate() {
                let mw = (base_w >> i).max(1).min(max_side);
                let mh = (base_h >> i).max(1).min(max_side);
                if let Ok(rgba) = crate::ktx2::decode_bc_level_rgba8(fmt, mw, mh, mip_bytes) {
                    queue.write_texture(
                        wgpu::TexelCopyTextureInfo {
                            texture: &tex,
                            mip_level: i as u32,
                            origin: wgpu::Origin3d::ZERO,
                            aspect: wgpu::TextureAspect::All,
                        },
                        &rgba,
                        wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(mw * 4), rows_per_image: Some(mh) },
                        wgpu::Extent3d { width: mw, height: mh, depth_or_array_layers: 1 },
                    );
                    gpu_bytes += rgba.len() as u64;
                }
            }
            let view = tex.create_view(&wgpu::TextureViewDescriptor::default());
            return GpuTexture { _texture: tex, view, version, gpu_bytes };
        }
    }

    // 4. ASTC / ETC2 且设备未开启对应特性：提示需在应用侧通过 gpu_requirements 请求，并退回 1×1 白图
    tracing::warn!(
        "当前 GPU 设备未开启压缩纹理特性 {:?}，无法直接上传 {:?} 格式贴图（请在应用创建 GPU 设备时请求对应压缩特性）；已退回 1×1 默认白图",
        fmt.required_wgpu_feature(),
        fmt
    );
    let fallback = TextureData::new(1, 1, vec![255, 255, 255, 255], fmt.is_srgb());
    upload_texture(cx, mipmaps, &fallback, version, max_side)
}

/// 估算一张贴图本次直接上传到 GPU 需要写入的字节数
fn estimate_upload_texture_bytes(data: &TextureData, max_side: u32) -> u64 {
    if let Some(comp) = &data.compressed {
        return comp.byte_len().max(16);
    }
    let (mut w, mut h) = (data.width.max(1), data.height.max(1));
    while w > max_side || h > max_side {
        w = (w / 2).max(1);
        h = (h / 2).max(1);
    }
    u64::from(w) * u64::from(h) * 4
}

/// 像素数对不上时补齐或截掉；边长超过上限时按 2 的倍数盒式缩小到上限以内
fn fit_texture(data: &TextureData, max_side: u32) -> (u32, u32, Cow<'_, [u8]>) {
    let (mut w, mut h) = (data.width.max(1), data.height.max(1));
    let expected = (w as usize) * (h as usize) * 4;
    let mut pixels: Cow<'_, [u8]> = if data.rgba.len() == expected {
        Cow::Borrowed(&data.rgba)
    } else {
        let mut v = data.rgba.to_vec();
        v.resize(expected, 255);
        Cow::Owned(v)
    };
    while w > max_side || h > max_side {
        let (nw, nh) = ((w / 2).max(1), (h / 2).max(1));
        let mut out = vec![0u8; (nw as usize) * (nh as usize) * 4];
        for y in 0..nh as usize {
            for x in 0..nw as usize {
                for c in 0..4 {
                    let mut sum = 0u32;
                    for (dx, dy) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
                        let sx = (x * 2 + dx).min(w as usize - 1);
                        let sy = (y * 2 + dy).min(h as usize - 1);
                        sum += u32::from(pixels[(sy * w as usize + sx) * 4 + c]);
                    }
                    out[(y * nw as usize + x) * 4 + c] = (sum / 4) as u8;
                }
            }
        }
        (w, h, pixels) = (nw, nh, Cow::Owned(out));
    }
    (w, h, pixels)
}

const MIPMAP_WGSL: &str = r"
struct VsOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

@vertex
fn vs(@builtin(vertex_index) i: u32) -> VsOut {
    let uv = vec2<f32>(f32((i << 1u) & 2u), f32(i & 2u));
    var out: VsOut;
    out.pos = vec4<f32>(uv * vec2<f32>(2.0, -2.0) + vec2<f32>(-1.0, 1.0), 0.0, 1.0);
    out.uv = uv;
    return out;
}

@group(0) @binding(0) var src: texture_2d<f32>;
@group(0) @binding(1) var samp: sampler;

@fragment
fn fs(in: VsOut) -> @location(0) vec4<f32> {
    return textureSample(src, samp, in.uv);
}
";

/// 在 GPU 上生成多级纹理：每一级用线性过滤采上一级（目标像素中心正好落在上一级 2×2 的中间，就是盒式平均）。
/// sRGB 贴图采样时自动换到线性空间、写回时换回去，平均在线性空间里做，缩小后不会发暗
pub(crate) struct MipGenerator {
    shader: Option<wgpu::ShaderModule>,
    layout: Option<(wgpu::BindGroupLayout, wgpu::PipelineLayout)>,
    sampler: Option<wgpu::Sampler>,
    pipelines: HashMap<wgpu::TextureFormat, wgpu::RenderPipeline>,
}

impl MipGenerator {
    pub(crate) fn new() -> Self {
        Self { shader: None, layout: None, sampler: None, pipelines: HashMap::new() }
    }

    fn generate(&mut self, device: &wgpu::Device, encoder: &mut wgpu::CommandEncoder, tex: &wgpu::Texture, format: wgpu::TextureFormat, levels: u32) {
        let shader = self
            .shader
            .get_or_insert_with(|| device.create_shader_module(wgpu::ShaderModuleDescriptor { label: Some("scene3d.mipmap"), source: wgpu::ShaderSource::Wgsl(MIPMAP_WGSL.into()) }))
            .clone();
        let (bgl, pipeline_layout) = self
            .layout
            .get_or_insert_with(|| {
                let bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                    label: Some("scene3d.mipmap_bgl"),
                    entries: &[
                        wgpu::BindGroupLayoutEntry {
                            binding: 0,
                            visibility: wgpu::ShaderStages::FRAGMENT,
                            ty: wgpu::BindingType::Texture {
                                sample_type: wgpu::TextureSampleType::Float { filterable: true },
                                view_dimension: wgpu::TextureViewDimension::D2,
                                multisampled: false,
                            },
                            count: None,
                        },
                        wgpu::BindGroupLayoutEntry {
                            binding: 1,
                            visibility: wgpu::ShaderStages::FRAGMENT,
                            ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                            count: None,
                        },
                    ],
                });
                let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                    label: Some("scene3d.mipmap_layout"),
                    bind_group_layouts: &[Some(&bgl)],
                    immediate_size: 0,
                });
                (bgl, layout)
            })
            .clone();
        let sampler = self
            .sampler
            .get_or_insert_with(|| {
                device.create_sampler(&wgpu::SamplerDescriptor {
                    label: Some("scene3d.mipmap_sampler"),
                    mag_filter: wgpu::FilterMode::Linear,
                    min_filter: wgpu::FilterMode::Linear,
                    ..Default::default()
                })
            })
            .clone();
        let pipeline = self
            .pipelines
            .entry(format)
            .or_insert_with(|| {
                device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                    label: Some("scene3d.mipmap_pipeline"),
                    layout: Some(&pipeline_layout),
                    vertex: wgpu::VertexState { module: &shader, entry_point: Some("vs"), compilation_options: Default::default(), buffers: &[] },
                    fragment: Some(wgpu::FragmentState {
                        module: &shader,
                        entry_point: Some("fs"),
                        compilation_options: Default::default(),
                        targets: &[Some(wgpu::ColorTargetState { format, blend: None, write_mask: wgpu::ColorWrites::ALL })],
                    }),
                    primitive: wgpu::PrimitiveState::default(),
                    depth_stencil: None,
                    multisample: wgpu::MultisampleState::default(),
                    multiview_mask: None,
                    cache: None,
                })
            })
            .clone();
        let view_of = |level: u32| {
            tex.create_view(&wgpu::TextureViewDescriptor {
                label: Some("scene3d.mipmap_level"),
                base_mip_level: level,
                mip_level_count: Some(1),
                ..Default::default()
            })
        };
        for level in 1..levels {
            let src = view_of(level - 1);
            let dst = view_of(level);
            let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("scene3d.mipmap_bg"),
                layout: &bgl,
                entries: &[
                    wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&src) },
                    wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::Sampler(&sampler) },
                ],
            });
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("scene3d.mipmap_pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &dst,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT), store: wgpu::StoreOp::Store },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pass.set_pipeline(&pipeline);
            pass.set_bind_group(0, &bind_group, &[]);
            pass.draw(0..3, 0..1);
        }
    }
}
