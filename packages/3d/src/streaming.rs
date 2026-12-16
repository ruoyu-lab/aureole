//! 试验性流式加载、可重载数据源与显存/上传预算管理。
//!
//! - **数据源追踪**：从磁盘文件（图片、KTX2、glTF/GLB、OBJ/STL/PLY）导入的网格与贴图记录原始路径与偏移；
//!   代码直接构建的资源没有外部数据源，保留 CPU 副本且不降级；
//! - **显存预算（`Scene3D::set_memory_budget`）**：统计网格与贴图的 GPU 显存加 CPU 侧缓存总量，超限时按
//!   “最近多久没被看见（LRU）”与距离优先降级（网格释放高细节并退回低级 LOD、贴图逐级丢掉最高级多级纹理），
//!   再看见时自动在后台线程按需重新加载恢复高细节；
//! - **每帧上传预算（`Scene3D::set_upload_budget`）**：限制每帧通过队列写入 GPU 的字节数（默认 8 MB/帧），
//!   大网格和大贴图自动分片跨帧上传，防止单帧卡顿。

pub(crate) mod uploads;
use std::collections::{HashMap, HashSet, VecDeque};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use crate::geometry::MeshData;
use crate::pbr::TextureData;
use crate::scene::{MeshId, TextureId};

/// 默认每帧 GPU 上传上限（8 MB/帧）
pub const DEFAULT_UPLOAD_BUDGET_BYTES: u64 = 8 * 1024 * 1024;

/// 贴图降级时保留的最小边长（像素）：不降到 0，保证远处和恢复期间始终有低级缩略纹理可采样
pub(crate) const MIN_DEGRADED_TEX_SIDE: u32 = 16;

/// 场景网格与贴图的显存、CPU 缓存与流式加载遥测快照（[`crate::Scene3D::memory_stats`]）
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MemoryStats3D {
    /// 显存中已驻留的网格与贴图占用字节数
    pub gpu_bytes: u64,
    /// CPU 侧网格与贴图缓存占用字节数
    pub cpu_bytes: u64,
    /// 显存与 CPU 侧缓存总量（`gpu_bytes + cpu_bytes`，受 `set_memory_budget` 管控）
    pub total_bytes: u64,
    /// 当前设置的显存与缓存预算上限（`None` 表示不限）
    pub budget_bytes: Option<u64>,
    /// 最近一帧实际上传到 GPU 的字节数（受 `set_upload_budget` 管控）
    pub last_frame_uploaded_bytes: u64,
    /// 最近一帧新建的网格和贴图任务数，跨帧续传不重复计数。
    pub last_frame_upload_jobs: u32,
    /// 累计执行的资源可见性查询次数，仅统计可重载资源。
    pub visibility_scans: u64,
    /// 累计复用的同场景可见性查询次数。
    pub visibility_reuses: u64,
    /// 上一帧编辑叠加层的几何上传量（字节），独立于资源流式预算
    #[cfg(feature = "editing")]
    pub last_frame_overlay_bytes: u64,
    /// 上一帧编辑叠加层的局部缓冲写入次数（不含整批重建）
    #[cfg(feature = "editing")]
    pub last_frame_overlay_writes: u32,
    /// 当前在上传队列中等待后续帧分批上传的字节数
    pub pending_upload_bytes: u64,
    /// 等待、正在解码及已完成待提交的资源个数
    pub pending_loads: usize,
    /// 本场景正在工作的解码线程数
    pub load_workers: usize,
    /// 加载失败、等待显式重试的资源数
    pub failed_loads: usize,
    /// 当前处于降级状态（已释放高细节、退回低级 LOD）的网格个数
    pub degraded_meshes: usize,
    /// 当前处于降级状态（已丢掉至少一级高分辨率多级纹理）的贴图个数
    pub degraded_textures: usize,
}

/// 可重新读取的贴图数据源（用于显存预算降级后的按需后台恢复）
#[derive(Clone, Debug)]
pub(crate) enum TextureFileSource {
    /// 磁盘上的完整图片或 `.ktx2` 文件
    File { path: PathBuf, srgb: bool },
    /// 磁盘文件内的精确字节切片（例如 `.glb` 内嵌的贴图 bufferView）
    FileSlice { path: PathBuf, offset: u64, len: usize, srgb: bool },
}

impl TextureFileSource {
    /// 在后台线程中重新读取并解码原始完整分辨率贴图
    pub(crate) fn reload(&self) -> Result<TextureData, String> {
        match self {
            Self::File { path, srgb } => {
                let bytes = std::fs::read(path).map_err(|e| format!("重新读取贴图 `{}` 失败：{e}", path.display()))?;
                let mut tex = TextureData::from_encoded(&bytes, *srgb)?;
                tex.source = Some(Arc::new(self.clone()));
                Ok(tex)
            }
            Self::FileSlice { path, offset, len, srgb } => {
                let mut file = File::open(path).map_err(|e| format!("打开 `{}` 失败：{e}", path.display()))?;
                file.seek(SeekFrom::Start(*offset))
                    .map_err(|e| format!("定位 `{}` 偏移 {offset} 失败：{e}", path.display()))?;
                let mut buf = vec![0u8; *len];
                file.read_exact(&mut buf)
                    .map_err(|e| format!("读取 `{}` 切片（{len} 字节）失败：{e}", path.display()))?;
                let mut tex = TextureData::from_encoded(&buf, *srgb)?;
                tex.source = Some(Arc::new(self.clone()));
                Ok(tex)
            }
        }
    }
}

/// 可重新读取的网格数据源（用于显存预算降级或按距离流式加载）
#[derive(Clone)]
pub(crate) enum MeshFileSource {
    /// 通过自定义可重入加载函数读取（例如文件切片或流式块）
    Loader(Arc<dyn Fn() -> Result<MeshData, String> + Send + Sync>),
}

impl std::fmt::Debug for MeshFileSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("MeshFileSource::Loader(..)")
    }
}

impl MeshFileSource {
    pub(crate) fn from_loader(f: impl Fn() -> Result<MeshData, String> + Send + Sync + 'static) -> Self {
        Self::Loader(Arc::new(f))
    }

    #[cfg(any(feature = "formats", feature = "gltf"))]
    pub(crate) fn from_file_format(path: PathBuf, sub_index: usize) -> Self {
        Self::Loader(Arc::new(move || reload_mesh_from_file(&path, sub_index)))
    }

    pub(crate) fn reload(&self) -> Result<MeshData, String> {
        match self {
            Self::Loader(f) => f(),
        }
    }
}

#[cfg(any(feature = "formats", feature = "gltf"))]
fn reload_mesh_from_file(path: &std::path::Path, sub_index: usize) -> Result<MeshData, String> {
    #[cfg(feature = "formats")]
    {
        let ext = path.extension().and_then(|s| s.to_str()).unwrap_or("").to_ascii_lowercase();
        match ext.as_str() {
            "stl" => return crate::formats::load_stl_file(path, &crate::formats::StlImportOptions::default()),
            "ply" => return crate::formats::load_ply_file(path),
            "obj" => {
                let asset = crate::formats::ObjAsset::from_file(path)?;
                let mut idx = 0usize;
                for obj in asset.objects {
                    for sub in obj.submeshes {
                        if idx == sub_index {
                            return Ok(sub.mesh);
                        }
                        idx += 1;
                    }
                }
                return Err(format!("OBJ 文件 `{}` 中未找到子网格 #{sub_index}", path.display()));
            }
            _ => {}
        }
    }
    #[cfg(feature = "gltf")]
    {
        let asset = crate::gltf::GltfAsset::from_file(path).map_err(|e| e.to_string())?;
        let mut idx = 0usize;
        for gm in asset.meshes {
            for prim in gm.primitives {
                if idx == sub_index {
                    return Ok(prim.mesh);
                }
                idx += 1;
            }
        }
        Err(format!("glTF 文件 `{}` 中未找到图元 #{sub_index}", path.display()))
    }
    #[cfg(not(feature = "gltf"))]
    {
        let _ = (path, sub_index);
        Err("未启用模型文件格式特性，无法从文件重载网格".to_owned())
    }
}

/// 估算 `MeshData` 在 CPU 侧的顶点/索引缓冲占用字节数
pub(crate) fn mesh_cpu_bytes(data: &MeshData) -> u64 {
    let v = (data.vertices.len() as u64) * crate::geometry::Vertex3D::STRIDE;
    let i = (data.indices.len() as u64) * 4;
    let s = data.skin_weights.as_ref().map_or(0, |sw| (sw.len() as u64) * crate::geometry::SkinVertex::STRIDE);
    let c = (data.custom.len() as u64) * crate::geometry::CUSTOM_STRIDE;
    v + i + s + c
}

/// 将一张 `TextureData` 向下丢弃 `drop_levels` 级多级纹理，返回降级后的低分辨率副本（立即释放高分辨率像素内存）
pub(crate) fn downsample_texture_levels(data: &TextureData, drop_levels: u32) -> TextureData {
    if drop_levels == 0 {
        return data.clone();
    }
    // 若为 KTX2 压缩纹理且携带多级数据，直接裁掉最前面几级
    if let Some(comp) = &data.compressed {
        let max_drop = comp.mips.len().saturating_sub(1) as u32;
        let actual = drop_levels.min(max_drop) as usize;
        if actual == 0 {
            return data.clone();
        }
        let nw = (data.width >> actual).max(1);
        let nh = (data.height >> actual).max(1);
        let mut out = data.clone();
        out.width = nw;
        out.height = nh;
        if let Some(c) = out.compressed.as_mut() {
            c.mips = c.mips[actual..].to_vec();
        }
        return out;
    }

    let mut w = data.width.max(1);
    let mut h = data.height.max(1);
    let expected = (w as usize) * (h as usize) * 4;
    let mut cur: Vec<u8> = if data.rgba.len() == expected {
        data.rgba.to_vec()
    } else {
        let mut v = data.rgba.to_vec();
        v.resize(expected, 255);
        v
    };
    for _ in 0..drop_levels {
        if w <= MIN_DEGRADED_TEX_SIDE && h <= MIN_DEGRADED_TEX_SIDE {
            break;
        }
        let nw = (w / 2).max(1);
        let nh = (h / 2).max(1);
        let mut next = vec![0u8; (nw as usize) * (nh as usize) * 4];
        for y in 0..nh as usize {
            for x in 0..nw as usize {
                for c in 0..4 {
                    let mut sum = 0u32;
                    for (dx, dy) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
                        let sx = (x * 2 + dx).min(w as usize - 1);
                        let sy = (y * 2 + dy).min(h as usize - 1);
                        sum += u32::from(cur[(sy * w as usize + sx) * 4 + c]);
                    }
                    next[(y * nw as usize + x) * 4 + c] = (sum / 4) as u8;
                }
            }
        }
        w = nw;
        h = nh;
        cur = next;
    }
    TextureData {
        width: w,
        height: h,
        rgba: Arc::from(cur),
        srgb: data.srgb,
        compressed: None,
        source: data.source.clone(),
    }
}

/// 估算降级 `mip_drop` 级后贴图的大致总占用（CPU + GPU 含完整 mip 链）
pub(crate) fn estimate_texture_total_bytes(full_w: u32, full_h: u32, mip_drop: u32, is_compressed_bytes: Option<u64>) -> u64 {
    if let Some(comp) = is_compressed_bytes {
        let shift = (mip_drop * 2).min(20);
        let scaled = (comp >> shift).max(16);
        return scaled * 2;
    }
    let w = (full_w >> mip_drop).max(1) as u64;
    let h = (full_h >> mip_drop).max(1) as u64;
    let cpu = w * h * 4;
    let gpu = (cpu * 4) / 3;
    cpu + gpu
}

/// 后台异步重载完成的资源交付项
pub(crate) enum CompletedStreamLoad {
    Texture { id: TextureId, version: u64, data: TextureData },
    Mesh { id: MeshId, version: u64, data: MeshData },
}

/// 挂在 `SceneShared` 上的跨线程流式加载状态与预算控制器
pub(crate) struct StreamingState {
    /// 网格和贴图的显存 + CPU 缓存总量上限（`None` 不限）
    pub(crate) memory_budget: Option<u64>,
    /// 每帧 GPU 上传上限（字节；`0` 不限）
    pub(crate) upload_budget: u64,
    pub(crate) upload_job_budget: u32,
    pub(crate) uploads: uploads::UploadSchedule,
    /// 单调递增帧号（供 LRU 判定“最近多久没被看见”）
    pub(crate) frame_counter: u64,
    pub(crate) frame_stamp: Option<(u64, std::time::Duration)>,
    pub(crate) visibility: crate::scene::visibility::Visibility,
    /// 每个网格最后被相机看见的帧号与最近距离
    pub(crate) mesh_last_seen: HashMap<MeshId, (u64, f32)>,
    /// 每张贴图最后被相机看见的帧号与最近距离
    pub(crate) tex_last_seen: HashMap<TextureId, (u64, f32)>,
    queue: VecDeque<LoadJob>,
    inflight: HashSet<Resource>,
    failed: HashMap<Resource, u64>,
    workers: usize,
    refill: bool,
    completed: Vec<CompletedStreamLoad>,
    /// 最新一次汇总的显存与流式统计
    pub(crate) stats: MemoryStats3D,
}

impl Default for StreamingState {
    fn default() -> Self {
        Self {
            memory_budget: None,
            upload_budget: DEFAULT_UPLOAD_BUDGET_BYTES,
            upload_job_budget: 512,
            uploads: Default::default(),
            frame_counter: 0,
            frame_stamp: None,
            visibility: Default::default(),
            mesh_last_seen: HashMap::new(),
            tex_last_seen: HashMap::new(),
            queue: VecDeque::new(),
            inflight: HashSet::new(),
            failed: HashMap::new(),
            workers: 0,
            refill: false,
            completed: Vec::new(),
            stats: MemoryStats3D::default(),
        }
    }
}

// 同时限制线程与已解码、尚未交给渲染帧的资源数。无任务时不保留线程。
const MAX_WORKERS: usize = 4;
const MAX_PENDING: usize = 16;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Resource {
    Mesh(MeshId),
    Texture(TextureId),
}

pub(crate) enum LoadJob {
    Texture(TextureId, u64, TextureFileSource),
    Mesh(MeshId, u64, MeshFileSource),
}

impl LoadJob {
    fn key(&self) -> (Resource, u64) {
        match *self {
            Self::Mesh(id, version, _) => (Resource::Mesh(id), version),
            Self::Texture(id, version, _) => (Resource::Texture(id), version),
        }
    }

    fn run(self) -> Result<CompletedStreamLoad, String> {
        match self {
            Self::Mesh(id, version, src) => Ok(CompletedStreamLoad::Mesh { id, version, data: src.reload()? }),
            Self::Texture(id, version, src) => Ok(CompletedStreamLoad::Texture { id, version, data: src.reload()? }),
        }
    }
}

impl StreamingState {
    pub(crate) fn collect(&mut self) -> Vec<CompletedStreamLoad> {
        self.refill = false;
        let done = std::mem::take(&mut self.completed);
        for result in &done {
            self.inflight.remove(&match *result {
                CompletedStreamLoad::Mesh { id, .. } => Resource::Mesh(id),
                CompletedStreamLoad::Texture { id, .. } => Resource::Texture(id),
            });
        }
        done
    }

    pub(crate) fn has_work(&self) -> bool {
        self.refill || self.pending() > 0
    }

    pub(crate) fn available(&self) -> usize {
        MAX_PENDING - self.pending()
    }

    pub(crate) fn mesh_failed(&self, id: MeshId, version: u64) -> bool {
        self.failed.get(&Resource::Mesh(id)) == Some(&version)
    }

    pub(crate) fn texture_failed(&self, id: TextureId, version: u64) -> bool {
        self.failed.get(&Resource::Texture(id)) == Some(&version)
    }

    pub(crate) fn mesh_pending(&self, id: MeshId) -> bool {
        self.inflight.contains(&Resource::Mesh(id))
    }

    pub(crate) fn texture_pending(&self, id: TextureId) -> bool {
        self.inflight.contains(&Resource::Texture(id))
    }

    fn pending(&self) -> usize {
        self.inflight.len()
    }

    pub(crate) fn update_stats(&mut self) {
        self.stats.pending_loads = self.pending();
        self.stats.failed_loads = self.failed.len();
        self.stats.load_workers = self.workers;
    }

    pub(crate) fn retry_failed(&mut self) -> usize {
        let count = self.failed.len();
        self.failed.clear();
        count
    }

    pub(crate) fn submit(state: &Arc<Mutex<Self>>, jobs: Vec<LoadJob>) {
        if jobs.is_empty() {
            return;
        }
        let spawn = {
            let mut st = crate::lock(state);
            for job in jobs {
                if st.pending() >= MAX_PENDING {
                    break;
                }
                let (key, version) = job.key();
                if st.failed.get(&key) != Some(&version) && st.inflight.insert(key) {
                    st.failed.remove(&key);
                    st.queue.push_back(job);
                }
            }
            let n = (MAX_WORKERS - st.workers).min(st.queue.len());
            st.workers += n;
            n
        };
        for _ in 0..spawn {
            let weak = Arc::downgrade(state);
            let worker = move || {
                while let Some(shared) = weak.upgrade() {
                    let job = {
                        let mut st = crate::lock(&shared);
                        let Some(job) = st.queue.pop_front() else {
                            st.workers -= 1;
                            return;
                        };
                        job
                    };
                    let (key, version) = job.key();
                    // 加载回调可由应用提供，在锁外解码。单个回调异常不阻塞后续资源。
                    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| job.run()))
                        .unwrap_or_else(|_| Err("加载回调异常退出".into()));
                    let mut st = crate::lock(&shared);
                    match result {
                        Ok(data) => st.completed.push(data),
                        Err(error) => {
                            st.inflight.remove(&key);
                            st.failed.insert(key, version);
                            st.refill = true;
                            drop(st);
                            tracing::warn!("后台加载 {key:?} 失败：{error}");
                        }
                    }
                }
            };
            if let Err(error) = std::thread::Builder::new().name("aureole-3d-stream".into()).spawn(worker) {
                let mut st = crate::lock(state);
                st.workers -= 1;
                if st.workers == 0 {
                    while let Some(job) = st.queue.pop_front() {
                        let (key, version) = job.key();
                        st.inflight.remove(&key);
                        st.failed.insert(key, version);
                    }
                }
                drop(st);
                tracing::warn!("无法启动后台加载线程：{error}");
            }
        }
    }
}
