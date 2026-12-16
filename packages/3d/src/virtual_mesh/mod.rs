//! 固定拓扑网格的分簇、分层和按页读取。离线构建与实时渲染无设备依赖。
//! 子页共享的边始终锁定，父页可与任一层相邻。页号在同一份资产中稳定。

mod archive;
mod deformation;
mod resident;
pub(crate) use resident::Hierarchy;
pub use resident::ResidentMesh;
mod build;
mod simplify;

use crate::{Aabb, Camera3D, Mat4, MeshData, Projection3D};
use std::sync::Arc;

/// 一组共用局部顶点的小三角形。三角形用单字节下标引用本簇顶点。
#[derive(Clone, Debug)]
pub struct Meshlet {
    /// 页内顶点编号。
    pub vertices: Vec<u32>,
    /// 本簇局部三角形，保持绕序。
    pub triangles: Vec<[u8; 3]>,
    /// 模型局部包围盒。
    pub bounds: Aabb,
    /// 页内首个索引，单位为 u32。
    pub first_index: u32,
}

/// 离线分簇参数。
#[derive(Clone, Copy, Debug)]
pub struct MeshletOptions {
    /// 每簇顶点上限，3 至 256。
    pub vertices: usize,
    /// 每簇三角形上限，1 至 256。
    pub triangles: usize,
    /// 最细页目标三角形上限，父页因保留边界可超过此值。
    pub page_triangles: usize,
}

impl Default for MeshletOptions {
    fn default() -> Self {
        Self {
            vertices: 64,
            triangles: 124,
            page_triangles: 1024,
        }
    }
}

/// 常驻目录中的单个层次节点。下标 0 为根。
#[derive(Clone, Copy, Debug)]
pub struct GeometryPage {
    /// 完整子树的局部包围盒。
    pub bounds: Aabb,
    /// 简化积累的模型空间表面误差估计。
    pub error: f32,
    /// 两个子页必须一起替换本页。
    pub children: Option<[u32; 2]>,
    /// 页内三角形数。
    pub triangles: u32,
    /// 页内顶点数。
    pub vertices: u32,
    /// 页内簇数。
    pub meshlets: u32,
}

impl GeometryPage {
    /// 顶点和索引实际占用字节。
    pub fn bytes(&self) -> u64 {
        64 * u64::from(self.vertices) + 12 * u64::from(self.triangles)
    }

    // 除顶点和索引外还保留簇内局部索引和顶点映射，按三角形最坏情况预留。
    pub(crate) fn decoded_bytes(&self) -> u64 {
        self.bytes()
            + 4 * u64::from(self.vertices)
            + 15 * u64::from(self.triangles)
            + size_of::<Meshlet>() as u64 * u64::from(self.meshlets)
    }

    /// 屏幕像素误差估计。透视使用包围盒最近深度，正交与眼点距离无关。
    pub fn pixel_error(&self, world: Mat4, camera: &Camera3D, height: u32) -> f32 {
        let scale = world.max_scale();
        let half = height as f32 * 0.5;
        let pixels = match camera.projection {
            Projection3D::Orthographic { half_height, .. } => half / half_height.max(1e-8),
            Projection3D::Perspective { fov_y, near } => {
                let bounds = self.bounds.transform(world);
                let view = (camera.target - camera.position).normalize_or_zero();
                let depth = (bounds.center() - camera.position).dot(view)
                    - bounds
                        .half_extents()
                        .dot(crate::Vec3::new(view.x.abs(), view.y.abs(), view.z.abs()));
                half / ((0.5 * fov_y).tan() * depth.max(near).max(1e-8))
            }
        };
        self.error * scale * pixels
    }
}

/// 一次读取的不可变几何页。网格的索引区间和簇顺序一致。
#[derive(Clone, Debug)]
pub struct MeshletPage {
    /// 可直接绘制的网格。
    pub mesh: Arc<MeshData>,
    /// 页内顶点对应的原始编号，跨层稳定，保留接缝两侧的不同顶点。
    pub source_vertices: Arc<[u32]>,
    /// 局部索引与剔除信息。
    pub meshlets: Arc<[Meshlet]>,
}

type ReadPage = dyn Fn(u32) -> Result<Arc<MeshletPage>, String> + Send + Sync;

#[derive(Clone)]
enum PageSource {
    Memory(Vec<Arc<MeshletPage>>),
    Disk { root: Arc<MeshletPage>, read: Arc<ReadPage> },
}

#[derive(Clone)]
struct Asset {
    directory: Vec<GeometryPage>,
    source: PageSource,
    deformation: Option<deformation::Refit>,
    original: Option<Arc<MeshData>>,
    extra_cpu_bytes: u64,
}

/// 固定根页与可重读的细节页。克隆仅增加引用。
#[derive(Clone)]
pub struct VirtualMesh(Arc<Asset>);

impl std::fmt::Debug for VirtualMesh {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VirtualMesh")
            .field("pages", &self.pages().len())
            .field("root", &self.pages()[0])
            .finish()
    }
}

impl VirtualMesh {
    /// 从固定拓扑三角网格构建。保留精确 CPU 原件供建模与空间查询使用。
    pub fn build(mesh: MeshData, options: MeshletOptions) -> Result<Self, String> {
        build::build(mesh, options, false)
    }
    /// 读取全部轻量目录，不触发页面 I/O。
    pub fn pages(&self) -> &[GeometryPage] {
        &self.0.directory
    }

    /// 同步读取单页，适用于离线处理。视口自动在工作线程读取。
    pub fn read_page(&self, index: u32) -> Result<Arc<MeshletPage>, String> {
        if index as usize >= self.pages().len() {
            return Err("几何页超出目录".into());
        }
        match &self.0.source {
            PageSource::Memory(pages) => Ok(pages[index as usize].clone()),
            PageSource::Disk { root, .. } if index == 0 => Ok(root.clone()),
            PageSource::Disk { read, .. } => read(index),
        }
    }

    // 场景已计入 query_mesh 的顶点和索引，这里只计目录与额外常驻的页。
    pub(crate) fn extra_cpu_bytes(&self) -> u64 {
        self.0.extra_cpu_bytes
            + std::mem::size_of_val(self.pages()) as u64
            + self.0.deformation.as_ref().map_or(0, deformation::Refit::bytes)
    }

    pub(crate) fn same_page(&self, other: &Self, page: u32) -> bool {
        if Arc::ptr_eq(&self.0, &other.0) {
            return true;
        }
        let (PageSource::Memory(a), PageSource::Memory(b)) = (&self.0.source, &other.0.source) else {
            return false;
        };
        a.get(page as usize)
            .zip(b.get(page as usize))
            .is_some_and(|(x, y)| Arc::ptr_eq(x, y))
    }
    pub(crate) fn root(&self) -> &Arc<MeshData> {
        match &self.0.source {
            PageSource::Memory(pages) => &pages[0].mesh,
            PageSource::Disk { root, .. } => &root.mesh,
        }
    }
    pub(crate) fn query_mesh(&self) -> Arc<MeshData> {
        self.0.original.as_ref().unwrap_or(self.root()).clone()
    }
    pub(crate) fn in_memory(&self) -> bool {
        self.0.original.is_some()
    }
}

/// 各视口独立的细节预算。根页由场景的普通资源管理器持有。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GeometryBudget {
    /// 最大投影误差，设为零请求原始三角形。
    pub pixel_error: f32,
    /// 细节页与常驻层次工作缓冲的总字节上限，包含上传中的页。
    /// 设为零时分页网格只显示根页，常驻网格直接绘制完整索引。
    pub resident_bytes: u64,
    /// 每帧细节上传上限，零表示只服从场景剩余上传预算。非零时最少 4 字节。
    pub upload_bytes: u64,
}

impl Default for GeometryBudget {
    fn default() -> Self {
        Self {
            pixel_error: 2.0,
            resident_bytes: 256 << 20,
            upload_bytes: 4 << 20,
        }
    }
}

/// 视口内虚拟几何的工作量，不含共享根页的资源开销。
#[derive(Default, Clone, Copy, Debug, PartialEq, Eq)]
pub struct GeometryStats {
    /// 预留的细节页顶点与索引字节，含待读取与正在上传的页。
    pub resident_bytes: u64,
    /// 细节页显存池实际持有的块数，包含可供重用的空间。
    pub pool_blocks: u32,
    /// 本帧新分配的显存块数。
    pub pool_allocations: u32,
    /// 从已有显存块空闲区取得的页数。
    pub pool_reuses: u32,
    /// 池中没有绑定逻辑页的字节，已计入 resident_bytes。
    pub pool_free_bytes: u64,
    /// 预算缩小时在设备内搬迁的已上传字节数。
    pub pool_copy_bytes: u64,
    /// 设备上目录、请求队列、读回槽和视图参数的字节数。已计入 resident_bytes。
    pub feedback_bytes: u64,
    /// 本帧发起的 GPU 页需求查询。相同视图复用上次结果。
    pub feedback_dispatches: u32,
    /// 最近一次完成的有效细化请求数，包含可复用的已驻留页。
    pub feedback_requests: u32,
    /// 本帧提交异步读回的分页位图字节数。
    pub feedback_readback_bytes: u64,
    /// 读取反馈失败而由 CPU 规划的绘制数。
    pub feedback_failures: u32,
    /// 本帧推迟调度的新页组数，已有页与其祖先仍可绘制。
    pub deferred_pairs: u32,
    /// 静态视图直接复用上一次完成的分页计划。
    pub reused_plan: bool,
    /// 本帧上传的细节页及分页目录字节。
    pub uploaded_bytes: u64,
    /// 本帧选择的页数，含根页。
    pub selected_pages: u32,
    /// 本帧提交的网格簇数。
    pub meshlets: u32,
    /// GPU 上判断可见性的簇数。
    pub gpu_meshlets: u32,
    /// 仍在等待载入或上传的页数。
    pub pending_pages: u32,
    /// 容量不足导致无法细分的页组数。
    pub budget_limited: u32,
    /// 读取失败的页数。
    pub failed_pages: u32,
    /// 本帧逐出的细节页数。
    pub evictions: u32,
    /// 本帧由 GPU 选择层次并生成间接参数的实例数。
    pub scheduled_instances: u32,
    /// 在视深余量内直接沿用已有 GPU 可见索引及间接命令的实例数。
    pub reused_instances: u32,
    /// 共用可见索引池的实例数。
    pub pooled_instances: u32,
    /// 当帧索引池相对于逐实例预留完整索引节省的字节。
    pub pooled_index_savings: u64,
    /// 组内池空间不足，GPU 改用共享原始索引的实例数。
    pub pool_fallback_instances: u32,
    /// 常驻层次因设备、预算或自定义变形限制使用原始几何的实例数。
    pub full_detail_instances: u32,
    /// 本帧常驻层次结构与工作缓冲所占字节，独立于分页细节。
    pub hierarchy_bytes: u64,
    /// 本视口使用的只读层次大小，包含在 hierarchy_bytes 内。场景显存统计会跨视口去重。
    pub topology_bytes: u64,
    /// 本帧上传的层次数据字节。
    pub hierarchy_upload_bytes: u64,
    /// 本帧变形目标混合后实际写入的顶点字节，包括运动历史缓冲轮换时补齐的区间。
    pub morph_upload_bytes: u64,
    /// 最近一次完成的几何调度中重新计算形变范围的簇数。
    pub refit_clusters: u64,
    /// 局部写入、表情变化及关节移动触发重拟合的叶页数，首次初始化和整网格重算除外。
    pub incremental_pages: u32,
    /// 最近一次 GPU 遍历实际访问的常驻层次节点数，含被剪枝的根节点。
    pub visited_nodes: u32,
    /// GPU 选择的常驻页、可见簇和三角形。交互视口异步返回最近一次完成值。
    pub scheduled_pages: u32,
    /// GPU 逐簇筛选后进入索引流的簇数。
    pub scheduled_clusters: u32,
    /// GPU 紧凑索引流的实际三角形数。
    pub scheduled_triangles: u32,
}
