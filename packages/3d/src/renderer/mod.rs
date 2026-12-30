//! 核心 PBR 三维渲染管线（[`Renderer3D`]）：实现 [`aureole::gpu::GpuSurfaceRenderer`]，
//! 集 Reversed-Z 无限远深度、4× MSAA、线性 `Rgba16Float` HDR、Cook-Torrance PBR + Clearcoat + 物理透射玻璃折射、
//! GPU 骨骼蒙皮（含阴影与线框同步变形）、Morph Targets 变形热更新、预滤波 Studio/HDR IBL、3 级 CSM 软阴影、
//! 3D Clustered Forward 256 盏多光源引擎与局部光软阴影图集、视锥紧密剔除、多级距离 LOD、解析距离/高度大气雾、
//! GPU 实例化、局部顶点热更新、专业建模着色模式、无限抗锯齿参考网格/Shadow Catcher、
//! 5 级物理金字塔 HDR Bloom、半分辨率边缘保持 SSAO、AgX/ACES 色调映射与自定义扩展通道于一体。

mod batches;
mod cpu_timer;
pub use cpu_timer::CpuTimings3D;
mod clip;
mod demand;
mod execute;
pub(crate) mod frame;
mod gpu_cull;
mod instance_upload;
pub use instance_upload::InstanceUploadStats;
pub(crate) mod gpu_timer;
pub(crate) mod grid;
#[cfg(feature = "raytracing")]
mod hybrid_rt;
pub(crate) mod ibl;
mod lighting;
mod morph;
use morph::NodeMorphCache;
mod oit;
mod outline;
mod pick;
mod passes;
mod post;
mod prepare;
mod worker;
mod quality;
pub(crate) mod refraction;
pub use refraction::RefractionMode;
pub use quality::{QualityPolicy, QualityTier};
mod resources;
mod resident;
mod setup;
mod shaders;
mod shapes;
mod shadow;
#[cfg(feature = "reflections")]
mod ssr;
mod taa;
mod virtual_geometry;
mod hierarchy;
#[cfg(feature="animation")]
mod animation;

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use aureole::gpu::{GpuFrameContext, GpuSurfaceHandle, GpuSurfaceRenderer, wgpu};

use crate::camera::{Camera3D, OrbitCamera, Projection3D};
use crate::geometry::{SkinVertex, Vertex3D};
use crate::renderer::frame::FrameData;
use crate::light::{GroundGrid, ToneMapping};
use crate::math::{DVec3, Frustum, Mat4};
use crate::pbr::{Material3D, ShadingMode};
use crate::picking::GpuPickQueue;
use crate::renderer::grid::{AuxPipelines, HDR_FORMAT, TonemapPass, WirePipelines};
use crate::renderer::ibl::IblResources;
use crate::renderer::lighting::{LocalShadowResources, build_clustered_lights};
use crate::renderer::pick::GpuPickPass;
use crate::renderer::post::{PostPipelines, PostTargets};
use crate::renderer::shadow::{ShadowResources, compute_cascades};
#[cfg(feature = "reflections")]
use crate::renderer::ssr::SsrResources;
use crate::extend::{CustomPassHook, CustomPassStage, FrameDriver};
use crate::scene::{LinesId, MaterialId, MeshId, NodeId, PointsId, Scene3D, TextureId};

pub(crate) use batches::{DrawBatch, tile_bits};
pub(crate) use shaders::{custom_deform_shader_source, custom_pbr_shader_source};
#[cfg(feature = "raytracing")]
pub(crate) use shaders::{RAY_TEXEL_WGSL, TILE_UV_WGSL};
pub use demand::MaterialWarmup;
pub use resources::GpuUsage3D;
pub(crate) use resources::{GpuMesh, GpuTexture, RELEASE_GRACE, SharedGpu};
pub(crate) use setup::*;

/// 光栅视口的抗锯齿方式
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Antialiasing {
    /// 多重采样抗锯齿（参数为采样数，通常为 `4`，按显卡支持自动回退；线框与细线清晰，默认）
    Msaa(u32),
    /// 时间抗锯齿（投影抖动、运动矢量重投影与邻域颜色夹取；相机静止时收敛到超采样效果）
    Taa,
    /// 关闭抗锯齿（单采样直出）
    None,
}

impl Default for Antialiasing {
    fn default() -> Self {
        Self::Msaa(4)
    }
}

impl aureole::IntoProp<Antialiasing> for Antialiasing {
    fn into_prop(self) -> aureole::Prop<Antialiasing> {
        aureole::Prop::Static(self)
    }
}

/// 半透明物体的混合模式
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum TransparencyMode {
    /// 按批次由远及近排序后混合（默认）
    #[default]
    Sorted,
    /// 次序无关的加权混合，适合互相穿插或大量重叠的半透明物体（不透明物体与透射玻璃不受影响）
    WeightedBlended,
    /// 逐像素按深度合成。每像素记录 1 到 8 个片元，超出容量的像素使用全部片元的加权混合。
    /// 分条复用存储，不支持片元存储写入的设备使用加权混合。
    PerPixel {
        /// 每个像素最多精确排序的片元数量，限制在 1 到 8 之间。
        layers: u8,
    },
}

impl aureole::IntoProp<TransparencyMode> for TransparencyMode {
    fn into_prop(self) -> aureole::Prop<TransparencyMode> {
        aureole::Prop::Static(self)
    }
}

/// 单帧实时渲染性能与几何规模遥测快照
#[derive(Clone, Debug, Default, PartialEq)]
#[non_exhaustive]
pub struct RenderStats3D {
    /// 虚拟几何页的上传、驻留和提交。
    pub geometry: crate::GeometryStats,
    /// 光追与光栅共享的几何资源及本帧传输量。
    #[cfg(feature = "raytracing")]
    pub ray_geometry: crate::raytrace::RayGeometryStats,
    /// 本帧 GPU 实际计算的骨骼矩阵数，静止且复用的姿态不计。
    pub evaluated_joints:u64,
    /// 角色状态、轨道和时钟上传的字节数，不含模型变换。
    pub animation_upload_bytes:u64,
    /// 本帧因设备容量限制无法求值的动画批次数。
    pub rejected_animations:u32,
    /// 当前视口实际采用的光栅画质上限。
    pub quality_tier: QualityTier,
    /// 本视口正在等待后台管线，其他统计仍属于最近一次完成的帧。
    pub pipelines_pending: bool,
    /// 本视口已经接收的完整后台管线次数。
    pub pipeline_preparations: u64,
    /// 本帧实际执行的屏幕空间玻璃折射层数
    pub refraction_layers: usize,
    /// 本帧是否实际使用了逐采样点折射。
    pub per_pixel_refraction: bool,
    /// 本帧透明片元的逐像素容量。零表示本帧没有走逐像素路径。
    pub transparency_layers: u8,
    /// 平滑估算帧率（FPS）
    pub fps: f32,
    /// 最近一帧间隔耗时（毫秒）
    pub frame_ms: f32,
    /// 当前帧渲染器 CPU 分段耗时，单位为毫秒。
    pub cpu: CpuTimings3D,
    /// 当帧主几何通道提交的 Draw Call 次数
    pub draw_calls: u32,
    /// 当帧主通道渲染的总三角形面数（含全部 GPU 实例）
    pub triangles: u32,
    /// 当帧可见并提交给 GPU 的实例总数
    pub instances: u32,
    /// 当帧通过视锥体剔除的可见批次数量
    pub visible_nodes: u32,
    /// 当帧被视锥体剔除跳过的节点数量
    pub culled_nodes: u32,
    /// 当帧参与 Clustered Forward 着色的有效动态局部光源数量（点光源 + 聚光灯）
    pub active_lights: u32,
    /// 当帧启用局部软阴影图集的聚光灯 / 全向点光源盏数
    pub local_shadow_casters: u32,
    /// 当帧物理像素分辨率 `[width, height]`
    pub resolution: [u32; 2],
    /// 三维内部按多大画（物理像素）：平时和 `resolution` 一样；连续改视口尺寸（拖停靠布局的分隔条）
    /// 或路径追踪相机移动降分辨率预览期间可能小于 `resolution`，停下来以后按全分辨率补画
    pub render_resolution: [u32; 2],
    /// 路径追踪已累积的每像素样本数（光栅模式或软件 BVH 后台构建期间为 `0`）
    pub path_trace_samples: u32,
    /// 路径追踪目标每像素样本数（光栅模式时为 `0`）
    pub path_trace_target: u32,
    /// 当前帧路径追踪是否运行在硬件光线查询上
    pub path_trace_hardware: bool,
    /// 当前帧路径追踪是否运行在软件包围盒树求交上
    pub path_trace_software: bool,
    /// 路径追踪已收敛的像素块比例（`0.0..=1.0`；开启自适应采样时按 8×8 块收敛情况更新，全部收敛或达目标样本时为 `1.0`，光栅模式为 `0.0`）
    pub path_trace_converged_ratio: f32,
    /// 路径追踪全图每像素平均实际样本数（关闭自适应采样时等于 `path_trace_samples`；开启后已收敛块停止采样，平均样本数可低于 `path_trace_samples`）
    pub path_trace_avg_samples: f32,
    /// 当前帧混合光追软阴影是否实际运行在硬件光线查询上
    pub ray_traced_shadows: bool,
    /// 当前帧混合光追环境光遮蔽是否实际运行在硬件光线查询上
    pub ray_traced_ao: bool,
    /// 当前帧混合光追反射是否实际运行在硬件光线查询上
    pub ray_traced_reflections: bool,
    /// 当前帧请求了混合光追但设备不支持硬件光线查询、已自动回退到常规光栅实现
    pub ray_traced_fallback: bool,
    /// 当前帧是否启用了 GPU 驱动剔除与间接绘制（试验性）
    pub gpu_culling: bool,
    /// GPU 剔除后主通道实际绘制的实例数（包含两遍遮挡剔除通过的全部实例）
    pub gpu_drawn_instances: u32,
    /// GPU 剔除后主通道实际绘制的三角形数
    pub gpu_drawn_triangles: u32,
    /// GPU 视锥剔除掉的实例数
    pub gpu_frustum_culled: u32,
    /// GPU 在细粒度调度前剔除的 128 槽实例页数。其槽位已计入视锥剔除数。
    pub gpu_skipped_pages: u32,
    /// 主通道整页预留输出区间的可见页数（包含最后不足 128 个槽位的页）。
    pub gpu_dense_pages: u32,
    /// 显式绘制中保持原始槽序、跨帧复用 GPU 缓冲的实例数。
    pub resident_instances: u64,
    /// 上述实例本帧写入的字节数，含 GPU 散写的槽号和使用 TAA 时的运动历史。
    pub resident_upload_bytes: u64,
    /// GPU 层级深度遮挡剔除掉的实例数
    pub gpu_occlusion_culled: u32,
    /// 本渲染器的提交序号。与 CPU 分段使用相同的帧号。
    pub frame_id: u64,
    /// 最近一次 GPU 读回所属帧。可能比当前帧早，也可能连续多帧不变。
    pub pass_frame_id: Option<u64>,
    /// 首个有效时间戳到最后一个有效时间戳的跨度，包含通道之间的间隔。各通道可能重叠。
    pub gpu_span_ms: Option<f32>,
    /// 各渲染/计算通道的 GPU 耗时，未请求计时或设备不支持时为空。
    pub pass_timings: Vec<(String, f32)>,
}

/// 跨线程实时渲染遥测句柄（`Clone + Send + Sync`）：
/// 绑定到 [`Renderer3D::with_stats`] 或 [`crate::Viewport3D::stats`] 后，可随时在 UI HUD 中展示实时 FPS、Draw Call 与三角面统计。
#[derive(Clone, Default)]
pub struct RenderStatsHandle {
    timing_interval: Option<u32>,
    inner: Arc<Mutex<RenderStats3D>>,
}

impl std::fmt::Debug for RenderStatsHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.snapshot().fmt(f)
    }
}

impl RenderStatsHandle {
    /// 创建新的遥测句柄
    pub fn new() -> Self {
        Self::default()
    }

    /// 选择 GPU 通道计时的间隔。默认每帧，0 关闭通道计时，CPU 统计与几何计数不变。
    /// 自动画质需要 GPU 反馈，启用时保持逐帧测量。
    pub fn gpu_timing_interval(mut self, frames: u32) -> Self {
        self.timing_interval = Some(frames);
        self
    }

    /// 读取最近一帧的遥测快照
    pub fn snapshot(&self) -> RenderStats3D {
        crate::lock(&self.inner).clone()
    }

    pub(crate) fn update(&self, stats: RenderStats3D) {
        *crate::lock(&self.inner) = stats;
    }
}

const FRAME_UNIFORM_SIZE: u64 = 624 + shadow::CLIP_UNIFORM_SIZE;
/// 连续改尺寸时渲染目标最多这么久（秒）重建一次，见 [`ResizeLag`]
const RESIZE_SETTLE: f32 = 0.15;
/// 路径追踪相机停止移动多久（秒）后退出降分辨率预览并按全分辨率重累积
#[cfg(feature = "raytracing")]
const PT_PREVIEW_SETTLE: f32 = 0.15;
const MAT_UNIFORM_SIZE: u64 = 192;
const INSTANCE_STRIDE: u64 = 96;

pub(crate) fn vertex_layout() -> wgpu::VertexBufferLayout<'static> {
    const ATTRS: &[wgpu::VertexAttribute] = &[
        wgpu::VertexAttribute { format: wgpu::VertexFormat::Float32x3, offset: 0, shader_location: 0 },
        wgpu::VertexAttribute { format: wgpu::VertexFormat::Float32x3, offset: 12, shader_location: 1 },
        wgpu::VertexAttribute { format: wgpu::VertexFormat::Float32x4, offset: 24, shader_location: 2 },
        wgpu::VertexAttribute { format: wgpu::VertexFormat::Float32x2, offset: 40, shader_location: 3 },
        wgpu::VertexAttribute { format: wgpu::VertexFormat::Float32x4, offset: 48, shader_location: 4 },
    ];
    wgpu::VertexBufferLayout {
        array_stride: Vertex3D::STRIDE,
        step_mode: wgpu::VertexStepMode::Vertex,
        attributes: ATTRS,
    }
}

pub(crate) fn instance_layout() -> wgpu::VertexBufferLayout<'static> {
    const ATTRS: &[wgpu::VertexAttribute] = &[
        wgpu::VertexAttribute { format: wgpu::VertexFormat::Float32x4, offset: 0, shader_location: 5 },
        wgpu::VertexAttribute { format: wgpu::VertexFormat::Float32x4, offset: 16, shader_location: 6 },
        wgpu::VertexAttribute { format: wgpu::VertexFormat::Float32x4, offset: 32, shader_location: 7 },
        wgpu::VertexAttribute { format: wgpu::VertexFormat::Float32x4, offset: 48, shader_location: 8 },
        wgpu::VertexAttribute { format: wgpu::VertexFormat::Float32x4, offset: 64, shader_location: 9 },
        wgpu::VertexAttribute { format: wgpu::VertexFormat::Uint32x4, offset: 80, shader_location: 10 },
    ];
    wgpu::VertexBufferLayout {
        array_stride: INSTANCE_STRIDE,
        step_mode: wgpu::VertexStepMode::Instance,
        attributes: ATTRS,
    }
}

/// 自定义顶点数据（第 13 号属性，只有自定义着色器的管线用）
pub(crate) fn custom_layout() -> wgpu::VertexBufferLayout<'static> {
    const ATTRS: &[wgpu::VertexAttribute] = &[wgpu::VertexAttribute { format: wgpu::VertexFormat::Float32x4, offset: 0, shader_location: 13 }];
    wgpu::VertexBufferLayout { array_stride: crate::geometry::CUSTOM_STRIDE, step_mode: wgpu::VertexStepMode::Vertex, attributes: ATTRS }
}

pub(crate) fn skin_layout() -> wgpu::VertexBufferLayout<'static> {
    const ATTRS: &[wgpu::VertexAttribute] = &[
        wgpu::VertexAttribute { format: wgpu::VertexFormat::Uint16x4, offset: 0, shader_location: 11 },
        wgpu::VertexAttribute { format: wgpu::VertexFormat::Float32x4, offset: 8, shader_location: 12 },
    ];
    wgpu::VertexBufferLayout {
        array_stride: SkinVertex::STRIDE,
        step_mode: wgpu::VertexStepMode::Vertex,
        attributes: ATTRS,
    }
}

pub(crate) fn prev_pos_layout() -> wgpu::VertexBufferLayout<'static> {
    const ATTRS: &[wgpu::VertexAttribute] = &[wgpu::VertexAttribute { format: wgpu::VertexFormat::Float32x3, offset: 0, shader_location: 14 }];
    wgpu::VertexBufferLayout {
        array_stride: Vertex3D::STRIDE,
        step_mode: wgpu::VertexStepMode::Vertex,
        attributes: ATTRS,
    }
}

pub(crate) struct GpuMaterial {
    pub(crate) cached: Material3D,
    pub(crate) tex_versions: [u64; 7],
    pub(crate) uniform_buf: wgpu::Buffer,
    pub(crate) bind_group: wgpu::BindGroup,
}

pub(crate) struct FrameTargets {
    pub(crate) size: [u32; 2],
    /// `hdr_resolved` 是否带 `STORAGE_BINDING` 用途（路径追踪按需开启，切回光栅时保留）
    pub(crate) hdr_storage: bool,
    _hdr_msaa: Option<wgpu::Texture>,
    pub(crate) hdr_msaa_view: Option<wgpu::TextureView>,
    pub(crate) hdr_resolved: wgpu::Texture,
    pub(crate) hdr_resolved_view: wgpu::TextureView,
    /// 屏幕空间运动矢量目标（`Rg16Float`）：仅在开启 `Antialiasing::Taa` 时按需创建
    pub(crate) _motion_tex: Option<wgpu::Texture>,
    pub(crate) motion_view: Option<wgpu::TextureView>,
    /// 透射玻璃折射时采样的不透明背景副本：这一帧有透射物体时才建
    pub(crate) scene_color_copy: Option<(wgpu::Texture, wgpu::TextureView)>,
    _depth_tex: wgpu::Texture,
    /// 深度模板全视图（`TextureAspect::All`，供渲染通道深度/模板附件绑定）
    pub(crate) depth_view: wgpu::TextureView,
    /// 仅深度视图（`TextureAspect::DepthOnly`，供 SSAO / SSR / 色调映射 DOF / 轮廓着色器采样）
    pub(crate) depth_sample_view: wgpu::TextureView,
    /// 泛光、环境光遮蔽的目标：开了其中一个才建
    pub(crate) post: Option<PostTargets>,
}

pub(crate) struct GpuState {
    geometry: virtual_geometry::Geometry,
    hierarchy: hierarchy::Scheduler,
    #[cfg(feature="animation")]
    animator: animation::Animator,
    pub(crate) gpu_id: u64,
    pub(crate) sample_count: u32,
    pub(crate) depth_format: wgpu::TextureFormat,
    pub(crate) frame_bgl: wgpu::BindGroupLayout,
    pub(crate) mat_bgl: wgpu::BindGroupLayout,
    pub(crate) frame_uniform_buf: wgpu::Buffer,
    pub(crate) local_lights_buf: wgpu::Buffer,
    pub(crate) local_lights_capacity: u64,
    pub(crate) cluster_buf: wgpu::Buffer,
    pub(crate) cluster_capacity: u64,
    pub(crate) local_shadow_vp_buf: wgpu::Buffer,
    pub(crate) local_shadow: LocalShadowResources,
    pub(crate) frame_bind_group: wgpu::BindGroup,
    /// 材质管线：各个变体第一次画到时才建
    pub(crate) pbr: demand::PbrPipelines,
    pub(crate) aux: AuxPipelines,
    /// 线框叠加：切到线框模式时才建
    pub(crate) wire: Option<WirePipelines>,
    /// 剖切面模板封盖：第一次出现带盖的剖切平面时才建
    pub(crate) clip_cap: Option<clip::ClipCapPipelines>,
    pub(crate) shadow: ShadowResources,
    pub(crate) ibl: IblResources,
    /// 泛光、环境光遮蔽：开了其中一个才建
    pub(crate) post: Option<PostPipelines>,
    /// 屏幕空间反射：开了才建
    #[cfg(feature = "reflections")]
    pub(crate) ssr: Option<SsrResources>,
    pub(crate) tonemap: TonemapPass,
    /// 按像素拾取：第一次有查询时才建
    pub(crate) pick_pass: Option<GpuPickPass>,
    /// 选中与悬停轮廓：第一次有选中或悬停节点时才建
    pub(crate) outline: Option<outline::OutlinePass>,
    /// 没开的效果在色调映射里绑这张 1×1 黑图
    _fallback_black: wgpu::Texture,
    pub(crate) fallback_black_view: wgpu::TextureView,
    pub(crate) smoothed_dt: f32,
    pub(crate) env_version: u64,
    pub(crate) mat_sampler: wgpu::Sampler,
    pub(crate) mat_sampler_pixelated: wgpu::Sampler,
    _default_white_srgb: wgpu::Texture,
    pub(crate) default_white_srgb_view: wgpu::TextureView,
    _default_white_lin: wgpu::Texture,
    pub(crate) default_white_lin_view: wgpu::TextureView,
    _default_normal: wgpu::Texture,
    pub(crate) default_normal_view: wgpu::TextureView,
    pub(crate) meshes: HashMap<MeshId, GpuMesh>,
    /// 本视口 `gpu.meshes` 的单调同步代数（流式/分片网格完成上传或被预算驱逐时自增，通知 GPU 剔除器重建分组）
    pub(crate) mesh_sync_gen: u64,
    pub(crate) uploading_meshes: bool,
    pub(crate) shared_generation: u64,
    pub(crate) node_morphs: HashMap<NodeId, NodeMorphCache>,
    pub(crate) textures: HashMap<TextureId, GpuTexture>,
    pub(crate) lines: HashMap<LinesId, resources::GpuShape>,
    pub(crate) points: HashMap<PointsId, resources::GpuShape>,
    /// 画线和点：第一次有线或点要画时才建
    pub(crate) shapes: Option<shapes::ShapePipelines>,
    pub(crate) materials: HashMap<MaterialId, GpuMaterial>,
    pub(crate) instance_buf: wgpu::Buffer,
    pub(crate) instance_capacity: u64,
    resident: resident::Stream<INSTANCE_STRIDE>,
    pub(crate) skin_buf: wgpu::Buffer,
    pub(crate) skin_capacity: u64,
    /// 自定义着色器画没有自定义顶点数据的网格时绑的全零数据（按要画的最大网格长）
    pub(crate) zero_custom: Option<wgpu::Buffer>,
    pub(crate) targets: Option<FrameTargets>,
    /// 色调映射的输入绑定（目标或效果变了时重建）
    pub(crate) tonemap_bg: Option<wgpu::BindGroup>,
    /// 连续改尺寸时渲染目标晚一点重建
    pub(crate) resize: ResizeLag,
    pub(crate) mipmaps: resources::MipGenerator,
    /// `@group(2)` 扩展帧资源（运动矢量上一帧缓冲与混合光追屏幕纹理）：仅在开启 TAA 或混合光追时按需创建
    pub(crate) ext_frame: Option<taa::ExtFrameResources>,
    /// 时间抗锯齿通道与历史目标：仅在开启 `Antialiasing::Taa` 时按需创建
    pub(crate) taa: Option<taa::TaaPass>,
    /// 按需创建的次序无关透明目标与合成管线。
    pub(crate) wboit: Option<oit::WboitResources>,
    pub(crate) glass: Option<refraction::Depths>,
    /// 路径追踪与混合光追共享的几何池、动画变形与硬件加速结构（按需创建，场景不动不重建）
    #[cfg(feature = "raytracing")]
    pub(crate) rt_accel: Option<crate::raytrace::SharedRtAccel>,
    /// 混合光追通道（G-Buffer 预通道 + 光追软阴影/AO/反射 + 时空降噪）：仅在启用混合光追且设备支持光线查询时按需创建
    #[cfg(feature = "raytracing")]
    pub(crate) hybrid_rt: Option<hybrid_rt::HybridRayTracer>,
    /// 试验性路径追踪器（第一次切入路径追踪时按需建，切回光栅时保留）
    #[cfg(feature = "raytracing")]
    pub(crate) raytrace: Option<crate::raytrace::PathTracer>,
    /// 上一帧是否走了路径追踪（切回光栅再切回来时重置累积）
    #[cfg(feature = "raytracing")]
    pub(crate) was_path_traced: bool,
}

type CameraFrameHook = Box<dyn FnMut(Camera3D, [f32; 2], f32) + Send>;

/// GPU 驱动剔除启用策略（内部使用）
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum GpuCullingPolicy {
    /// 自动：存在独立实例批次或静态实例数达到阈值（64）时自动启用，极小场景免去额外 Hi-Z 通道开销
    #[default]
    Auto,
    /// 强制开启（硬件支持间接绘制时始终走 GPU 剔除）
    Enabled,
    /// 强制关闭（始终走 CPU 剔除路径）
    Disabled,
}

/// 自动启用 GPU 驱动剔除的静态实例数门槛
const AUTO_GPU_CULL_THRESHOLD: usize = 64;

/// 面向 [`aureole::gpu::gpu_surface`] 的核心 3D PBR 渲染器（第 3 层无头渲染内核）：
/// 可由 [`crate::viewport_3d`] 自动装配，也可直接传给 `aureole::gpu::gpu_surface(Renderer3D::new(scene, camera))` 完全自定交互。
pub struct Renderer3D {
    scene: Scene3D,
    camera: OrbitCamera,
    warmup: std::collections::VecDeque<MaterialWarmup>,
    preparation: prepare::Preparation,
    #[cfg(feature = "simulation")]
    pub(crate) simulation: Option<crate::Simulation3D>,
    drivers: Vec<Box<dyn FrameDriver>>,
    /// 只属于这个视口的自定义通道（变换手柄等）
    passes: Vec<Box<dyn CustomPassHook>>,
    pick_queue: Option<GpuPickQueue>,
    stats: Option<RenderStatsHandle>,
    gpu: Option<GpuState>,
    damping_handle: Option<GpuSurfaceHandle>,
    on_camera_frame: Option<CameraFrameHook>,
    last_cam_rev: u64,
    last_scene_rev: u64,
    last_logical_size: [f32; 2],
    /// 跨帧留着的场景数据（场景没改时整份复用）
    frame: FrameData,
    /// 在场景上登记的“改了叫我重画”的号
    watch: Option<u64>,
    /// 还在等 GPU 的拾取回读
    readbacks: Vec<pick::Readback>,
    /// 动画、粒子每步最多推进多久（视口 0.1 秒，卡了一下以后不一下跳很远；离屏出图不限）
    max_step: f32,
    /// 连续改尺寸时渲染目标最多多久重建一次（视口 [`RESIZE_SETTLE`]；离屏出图 0：每张都按准确尺寸画）
    resize_settle: f32,
    /// 当前光栅视口的抗锯齿设置（支持运行中通过共享槽从主线程切换）
    antialiasing: Arc<Mutex<Antialiasing>>,
    geometry_budget: crate::GeometryBudget,
    quality: quality::QualityState,
    /// 上一帧实际执行的抗锯齿模式（用于检测运行中切换并清空 TAA 历史）
    last_aa: Antialiasing,
    /// 当前半透明混合模式（支持运行中切换）
    refraction_layers: u8,
    refraction_mode: RefractionMode,
    transparency_mode: Arc<Mutex<TransparencyMode>>,
    /// 跨帧运动矢量与 TAA 历史状态（仅在开启 TAA 时分配内容，关闭时为空）
    motion_history: taa::MotionHistory,
    /// GPU 驱动剔除启用策略（默认 `Auto`：大场景或独立实例批次自动开启，极小场景免去额外通道开销）
    gpu_culling_policy: GpuCullingPolicy,
    /// 是否在 GPU 剔除中启用两遍层级深度（Hi-Z）遮挡剔除（默认开启）
    occlusion_culling_enabled: bool,
    /// 仅测试用：强制退回逐个 `draw_indexed_indirect` 提交（校验多重间接绘制退路）
    force_single_indirect: bool,
    /// 持久化 GPU 驱动剔除器（设备支持间接执行时按需初始化）
    gpu_culler: Option<gpu_cull::GpuCuller>,
    /// 是否已探测过当前设备的 GPU 剔除能力
    gpu_culler_probed: bool,
    /// 上一帧拷贝了 GPU 剔除统计但尚未发起 `map_async` 的读回槽
    pending_cull_rb_slot: Option<usize>,
    /// 上一帧 CPU 侧补充批次（透明/蒙皮等）的实例与三角面数，用于与 GPU 剔除统计合算
    last_extra_instances: u32,
    last_extra_triangles: u32,
    /// 各通道 GPU 时间戳计时器（仅设备启用 `TIMESTAMP_QUERY` 时初始化，未启用时为 `None` 零开销）
    pass_timer: Option<gpu_timer::PassGpuTimer>,
    pass_timer_probed: bool,
    frame_id: u64,
    /// 当前视口的渲染方式（支持在运行中通过共享槽从主线程切换）
    #[cfg(feature = "raytracing")]
    render_mode: Arc<Mutex<crate::raytrace::RenderMode>>,
    /// 是否由离屏渲染器驱动（决定自动样本批次策略）
    #[cfg(feature = "raytracing")]
    offscreen_mode: bool,
    /// 当前设备不支持硬件光线查询、改走软件求交时是否已经记过一次日志
    #[cfg(feature = "raytracing")]
    warned_no_ray_query: bool,
    /// 最近一帧路径追踪是否已经达到目标样本数（或未处于路径追踪状态）
    #[cfg(feature = "raytracing")]
    pt_converged: bool,
    /// 最近一帧路径追踪的目标样本上限（供离屏自适应回读同步更新收敛状态）
    #[cfg(feature = "raytracing")]
    pt_last_target: u32,
    /// 仅测试用：强制绕过硬件光线查询，走软件 BVH 求交
    #[cfg(feature = "raytracing")]
    force_software_tracing: bool,
    /// 路径追踪上一次观察到的相机版本号（用于判定相机是否正在移动）
    #[cfg(feature = "raytracing")]
    last_pt_cam_rev: Option<u64>,
    /// 路径追踪最近一次观察到相机版本号变化的宿主时间戳（秒）
    #[cfg(feature = "raytracing")]
    last_pt_cam_change_time: Option<f32>,
    /// 离屏路径追踪同一时间戳下的后续样本累积轮次（跳过 drivers 与相机步进，防止推进器每轮改场景重置累积）
    #[cfg(feature = "raytracing")]
    offscreen_accumulating: bool,
    /// 路径追踪运动模糊的上一帧实例变换与相机姿态缓存（未开快门时零开销）
    #[cfg(feature = "raytracing")]
    pt_motion: crate::raytrace::MotionState,
    /// 仅测试用：路径追踪方差缩减对照开关
    #[cfg(feature = "raytracing")]
    pt_debug_flags: crate::raytrace::PathTraceDebugFlags,
}

impl Renderer3D {
    /// 绑定一个 [`Scene3D`] 与 [`OrbitCamera`] 创建三维渲染器
    pub fn new(scene: Scene3D, camera: OrbitCamera) -> Self {
        Self {
            scene,
            camera,
            #[cfg(feature = "simulation")]
            simulation: None,
            warmup: Default::default(),
            preparation: Default::default(),
            drivers: Vec::new(),
            passes: Vec::new(),
            pick_queue: None,
            stats: None,
            gpu: None,
            damping_handle: None,
            on_camera_frame: None,
            last_cam_rev: 0,
            last_scene_rev: 0,
            last_logical_size: [0.0, 0.0],
            frame: FrameData::default(),
            watch: None,
            readbacks: Vec::new(),
            max_step: 0.1,
            resize_settle: RESIZE_SETTLE,
            antialiasing: Arc::new(Mutex::new(Antialiasing::default())),
            geometry_budget: crate::GeometryBudget::default(),
            quality: quality::QualityState::default(),
            last_aa: Antialiasing::default(),
            refraction_layers: refraction::DEFAULT_LAYERS,
            refraction_mode: RefractionMode::default(),
            transparency_mode: Arc::new(Mutex::new(TransparencyMode::default())),
            motion_history: taa::MotionHistory::default(),
            gpu_culling_policy: GpuCullingPolicy::Auto,
            occlusion_culling_enabled: true,
            force_single_indirect: false,
            gpu_culler: None,
            gpu_culler_probed: false,
            pending_cull_rb_slot: None,
            last_extra_instances: 0,
            last_extra_triangles: 0,
            pass_timer: None,
            pass_timer_probed: false,
            frame_id: 0,
            #[cfg(feature = "raytracing")]
            render_mode: Arc::new(Mutex::new(crate::raytrace::RenderMode::Raster)),
            #[cfg(feature = "raytracing")]
            offscreen_mode: false,
            #[cfg(feature = "raytracing")]
            warned_no_ray_query: false,
            #[cfg(feature = "raytracing")]
            pt_converged: true,
            #[cfg(feature = "raytracing")]
            pt_last_target: 0,
            #[cfg(feature = "raytracing")]
            force_software_tracing: false,
            #[cfg(feature = "raytracing")]
            last_pt_cam_rev: None,
            #[cfg(feature = "raytracing")]
            last_pt_cam_change_time: None,
            #[cfg(feature = "raytracing")]
            offscreen_accumulating: false,
            #[cfg(feature = "raytracing")]
            pt_motion: crate::raytrace::MotionState::default(),
            #[cfg(feature = "raytracing")]
            pt_debug_flags: crate::raytrace::PathTraceDebugFlags::default(),
        }
    }

    /// 在后台预热主光栅通道材质，每个视口最多一项在途。传编号或 [`MaterialWarmup`]。
    /// 采样数、着色器或输出模式改变后可重新请求。
    pub fn prewarm_materials(mut self, requests: impl IntoIterator<Item = impl Into<MaterialWarmup>>) -> Self {
        self.queue_materials(requests);
        self
    }

    /// 运行中追加预热请求。
    pub fn queue_materials(&mut self, requests: impl IntoIterator<Item = impl Into<MaterialWarmup>>) {
        self.warmup.extend(requests.into_iter().map(Into::into));
    }

    /// 尚未完成的预热数量，含后台任务与未去重的请求。绘制下一帧时收取结果。
    pub fn pending_warmup(&self) -> usize {
        self.warmup.len() + usize::from(self.gpu.as_ref().is_some_and(|g| g.pbr.compiling()))
    }

    /// 当前渲染器实际缓存的主光栅材质管线变体数。
    pub fn pbr_pipeline_count(&self) -> usize {
        self.gpu.as_ref().map_or(0, |gpu| gpu.pbr.count())
    }

    /// 加一个每帧在渲染线程上推进的东西（动画、粒子、自己写的自转……，见 [`FrameDriver`]）。
    /// 闭包 `|scene, camera, dt, elapsed| -> bool` 也行：返回 `true` 期间视口连续出帧
    pub fn with_driver(self, driver: impl FrameDriver) -> Self {
        self.with_boxed_driver(Box::new(driver))
    }

    pub(crate) fn with_boxed_driver(mut self, driver: Box<dyn FrameDriver>) -> Self {
        self.drivers.push(driver);
        self
    }

    /// 加一个只属于这个视口的自定义通道（变换手柄这类叠加层；画在场景登记的通道之后）
    pub fn with_pass(self, pass: impl CustomPassHook) -> Self {
        self.with_boxed_pass(Box::new(pass))
    }

    pub(crate) fn with_boxed_pass(mut self, pass: Box<dyn CustomPassHook>) -> Self {
        self.passes.push(pass);
        self
    }

    /// 绑定一个按需 GPU 整数 ID 缓冲拾取队列（平时零开销，有查询时当帧回读精确命中结果）
    pub fn with_pick_queue(mut self, queue: GpuPickQueue) -> Self {
        self.pick_queue = Some(queue);
        self
    }

    /// 绑定实时性能遥测句柄（每帧回写 FPS、帧耗时、Draw Call 与三角形数量）
    pub fn with_stats(mut self, stats: RenderStatsHandle) -> Self {
        self.stats = Some(stats);
        self
    }

    /// 限制此视口的可选效果，不修改共享场景。
    pub fn with_quality(mut self, policy: QualityPolicy) -> Self {
        self.set_quality(policy);
        self
    }

    /// 切换档位或重新开始估算本视口的 GPU 预算。
    pub fn set_quality(&mut self, policy: QualityPolicy) {
        self.quality = quality::QualityState::new(policy);
        self.motion_history.clear();
    }

    /// 当前使用的光栅质量档位。自动模式在首次渲染时选档。
    pub fn quality_tier(&self) -> QualityTier {
        self.quality.tier
    }

    /// 设置光栅视口的抗锯齿方式（多重采样、时间抗锯齿或关闭）
    pub fn with_antialiasing(self, aa: Antialiasing) -> Self {
        *crate::lock(&self.antialiasing) = aa;
        self
    }

    /// 运行时切换光栅视口的抗锯齿方式（切换时按需重建渲染目标与管线）
    pub fn set_antialiasing(&mut self, aa: Antialiasing) {
        *crate::lock(&self.antialiasing) = aa;
    }

    /// 读取当前抗锯齿设置
    pub fn antialiasing(&self) -> Antialiasing {
        *crate::lock(&self.antialiasing)
    }

    /// 设置半透明物体的混合模式（按批排序或次序无关加权混合）
    pub fn with_transparency_mode(self, mode: TransparencyMode) -> Self {
        *crate::lock(&self.transparency_mode) = mode;
        self
    }

    /// 运行时切换半透明物体的混合模式
    pub fn set_transparency_mode(&mut self, mode: TransparencyMode) {
        *crate::lock(&self.transparency_mode) = mode;
    }

    /// 读取当前半透明物体的混合模式
    pub fn transparency_mode(&self) -> TransparencyMode {
        *crate::lock(&self.transparency_mode)
    }

    /// 选择光栅玻璃的分层方式。复杂相交面可使用 [`RefractionMode::PerPixel`]。
    pub fn with_refraction_mode(mut self, mode: RefractionMode) -> Self {
        self.set_refraction_mode(mode);
        self
    }

    /// 运行时切换光栅折射方式。
    pub fn set_refraction_mode(&mut self, mode: RefractionMode) {
        self.refraction_mode = mode;
    }

    /// 玻璃折射层数上限（1 到 8，默认 4）。每层需要一次全屏颜色拷贝。
    /// 中档最多两层，经济档一层，路径追踪由反弹次数控制。
    pub fn with_refraction_layers(mut self, layers: u8) -> Self {
        self.set_refraction_layers(layers);
        self
    }

    /// 运行时修改本视口的光栅折射层数上限。
    pub fn set_refraction_layers(&mut self, layers: u8) {
        self.refraction_layers = layers;
    }

    /// 开关试验性 GPU 驱动剔除（默认按场景规模自动启用；传 `true` 强制开启、`false` 强制退回 CPU 剔除）
    pub fn with_gpu_culling(mut self, enabled: bool) -> Self {
        self.gpu_culling_policy = if enabled { GpuCullingPolicy::Enabled } else { GpuCullingPolicy::Disabled };
        self
    }

    /// 运行时开关试验性 GPU 驱动剔除
    pub fn set_gpu_culling(&mut self, enabled: bool) {
        self.gpu_culling_policy = if enabled { GpuCullingPolicy::Enabled } else { GpuCullingPolicy::Disabled };
        if let Some(c) = self.gpu_culler.as_mut() {
            c.invalidate_hiz();
        }
    }

    /// 读取当前是否允许启用 GPU 驱动剔除
    pub fn is_gpu_culling_enabled(&self) -> bool {
        self.gpu_culling_policy != GpuCullingPolicy::Disabled
    }

    /// 开关两遍层级深度（Hi-Z）遮挡剔除（仅在开启 GPU 驱动剔除时生效，默认开启）
    pub fn with_occlusion_culling(mut self, enabled: bool) -> Self {
        self.occlusion_culling_enabled = enabled;
        self
    }

    /// 运行时开关两遍层级深度遮挡剔除
    pub fn set_occlusion_culling(&mut self, enabled: bool) {
        self.occlusion_culling_enabled = enabled;
        if let Some(c) = self.gpu_culler.as_mut() {
            c.invalidate_hiz();
        }
    }

    /// 读取当前是否开启两遍遮挡剔除
    pub fn is_occlusion_culling_enabled(&self) -> bool {
        self.occlusion_culling_enabled
    }

    /// 仅测试用：强制退回逐个 `draw_indexed_indirect` 提交（用于校验多重间接绘制退路）
    #[doc(hidden)]
    pub fn set_force_single_indirect(&mut self, single: bool) {
        self.force_single_indirect = single;
    }

    /// 读取本视口最近一次 GPU 剔除实例表上传的统计。
    pub fn instance_upload_stats(&self) -> InstanceUploadStats {
        self.gpu_culler.as_ref().map_or_else(Default::default, |c| c.uploads)
    }

    /// 离屏提交后同步读回本帧 GPU 剔除统计并立即更新到遥测句柄
    pub(crate) fn finish_gpu_cull_stats(&mut self, device: &wgpu::Device) -> Result<(), String> {
        if let (Some(gpu), Some(stats)) = (&self.gpu, &self.stats)
            && gpu.geometry.stats.scheduled_instances != 0
        {
            let mut snap = stats.snapshot();
            let old = snap.geometry.scheduled_triangles;
            gpu.hierarchy.read_stats(&mut snap.geometry)?;
            self.last_extra_triangles = self.last_extra_triangles.saturating_sub(old).saturating_add(snap.geometry.scheduled_triangles);
            snap.triangles = snap.triangles.saturating_sub(old).saturating_add(snap.geometry.scheduled_triangles);
            stats.update(snap);
        }
        let Some(culler) = self.gpu_culler.as_mut() else { return Ok(()) };
        let slot = self.pending_cull_rb_slot.take();
        let cs = culler.poll_stats(device, slot, true);
        if let Some(stats) = &self.stats {
            let mut snap = stats.snapshot();
            if snap.gpu_culling {
                snap.gpu_drawn_instances = cs.drawn_instances;
                snap.gpu_drawn_triangles = cs.drawn_triangles;
                snap.gpu_frustum_culled = cs.frustum_culled;
                snap.gpu_skipped_pages = cs.skipped_pages;
                snap.gpu_dense_pages = cs.dense_pages;
                snap.gpu_occlusion_culled = cs.occlusion_culled;
                snap.instances = self.last_extra_instances.saturating_add(cs.drawn_instances);
                snap.triangles = self.last_extra_triangles.saturating_add(cs.drawn_triangles);
                snap.culled_nodes = snap.culled_nodes.saturating_add(cs.frustum_culled).saturating_add(cs.occlusion_culled);
                stats.update(snap);
            }
        }
        Ok(())
    }

    pub(crate) fn with_shared_antialiasing(mut self, aa: Arc<Mutex<Antialiasing>>) -> Self {
        self.antialiasing = aa;
        self
    }

    pub(crate) fn with_shared_transparency_mode(mut self, mode: Arc<Mutex<TransparencyMode>>) -> Self {
        self.transparency_mode = mode;
        self
    }

    /// 设置初始渲染方式
    #[cfg(feature = "raytracing")]
    pub fn with_render_mode(self, mode: crate::raytrace::RenderMode) -> Self {
        *crate::lock(&self.render_mode) = mode;
        self
    }

    /// 运行时切换渲染方式（光栅化与试验性路径追踪之间可随时切换）
    #[cfg(feature = "raytracing")]
    pub fn set_render_mode(&mut self, mode: crate::raytrace::RenderMode) {
        *crate::lock(&self.render_mode) = mode;
    }

    /// 读取当前渲染方式
    #[cfg(feature = "raytracing")]
    pub fn render_mode(&self) -> crate::raytrace::RenderMode {
        crate::lock(&self.render_mode).clone()
    }

    /// 仅测试用：强制路径追踪走软件 BVH 求交路径，用于硬件/软件一致性对照与无光追退路回归测试
    #[cfg(feature = "raytracing")]
    #[doc(hidden)]
    pub fn force_software_tracing(mut self, enabled: bool) -> Self {
        self.force_software_tracing = enabled;
        self
    }

    /// 仅测试用：运行时切换是否强制路径追踪走软件 BVH 求交路径
    #[cfg(feature = "raytracing")]
    #[doc(hidden)]
    pub fn set_force_software_tracing(&mut self, enabled: bool) {
        self.force_software_tracing = enabled;
    }

    /// 记录当前场景节点与相机姿态作为下一帧路径追踪运动模糊的“上一帧”基准（不执行 GPU 渲染）。
    #[cfg(feature = "raytracing")]
    pub fn record_motion_frame(&mut self, time: f32) {
        let mut tmp = FrameData::default();
        let _ = tmp.capture(&self.scene, |_| false, false);
        let cam_rev = self.camera.revision();
        let camera = self.camera.snapshot();
        self.pt_motion.record_baseline(&tmp, camera, tmp.revision, cam_rev, time);
    }

    /// 仅测试用：关闭大量局部光源的 Light BVH 重要性采样，退回均匀随机选光源（供均方误差对照测试）
    #[cfg(feature = "raytracing")]
    #[doc(hidden)]
    pub fn set_force_uniform_light_sampling(&mut self, enabled: bool) {
        self.pt_debug_flags.force_uniform_lights = enabled;
    }

    /// 仅测试用：关闭发光网格三角形的直接采样与 MIS，只靠 BSDF 弹射随机打中发光体（供均方误差对照测试）
    #[cfg(feature = "raytracing")]
    #[doc(hidden)]
    pub fn set_disable_emissive_sampling(&mut self, enabled: bool) {
        self.pt_debug_flags.disable_emissive_nee = enabled;
    }

    /// 仅测试用：强制路径追踪贴图采样固定在多级纹理第 0 级，关闭光锥细节层级（供远距方差对照测试）
    #[cfg(feature = "raytracing")]
    #[doc(hidden)]
    pub fn set_force_texture_mip0(&mut self, enabled: bool) {
        self.pt_debug_flags.force_mip0 = enabled;
    }

    /// 仅测试用：关闭体积介质与全局雾中点/聚光的等角采样，退回纯自由程采样（供均方误差对照测试）
    #[cfg(feature = "raytracing")]
    #[doc(hidden)]
    pub fn set_disable_volume_equiangular(&mut self, enabled: bool) {
        self.pt_debug_flags.disable_equiangular = enabled;
    }

    /// 离屏出图每轮提交后同步读回自适应采样 8×8 块统计，并立即更新收敛标志与统计快照
    #[cfg(feature = "raytracing")]
    pub(crate) fn poll_path_trace_adaptive(&mut self, device: &wgpu::Device) {
        let Some(gpu) = self.gpu.as_mut() else { return };
        let Some(pt) = gpu.raytrace.as_mut() else { return };
        let (ratio, avg, all_tiles) = pt.poll_adaptive_readback(device, true);
        if pt.is_adaptive_enabled() {
            let acc = pt.accumulated_samples();
            self.pt_converged = all_tiles || acc >= self.pt_last_target.max(1);
            if let Some(stats) = &self.stats {
                let mut snap = stats.snapshot();
                snap.path_trace_converged_ratio = ratio;
                snap.path_trace_avg_samples = if avg > 0.0 { avg } else { acc as f32 };
                stats.update(snap);
            }
        }
    }

    #[cfg(feature = "raytracing")]
    pub(crate) fn with_shared_render_mode(mut self, mode: Arc<Mutex<crate::raytrace::RenderMode>>) -> Self {
        self.render_mode = mode;
        self
    }

    #[cfg(feature = "raytracing")]
    pub(crate) fn with_offscreen_mode(mut self, enabled: bool) -> Self {
        self.offscreen_mode = enabled;
        self
    }

    #[cfg(feature = "raytracing")]
    pub(crate) fn path_trace_converged(&self) -> bool {
        self.pt_converged
    }

    #[cfg(feature = "raytracing")]
    pub(crate) fn set_offscreen_accumulating(&mut self, accumulating: bool) {
        self.offscreen_accumulating = accumulating;
    }

    pub(crate) fn with_max_step(mut self, max_step: f32) -> Self {
        self.max_step = max_step;
        self
    }

    pub(crate) fn with_resize_settle(mut self, seconds: f32) -> Self {
        self.resize_settle = seconds;
        self
    }

    pub(crate) fn with_damping_handle(mut self, handle: GpuSurfaceHandle, token: u64) -> Self {
        self.watch = Some(token);
        self.damping_handle = Some(handle);
        self
    }

    pub(crate) fn with_camera_frame_hook(mut self, hook: impl FnMut(Camera3D, [f32; 2], f32) + Send + 'static) -> Self {
        self.on_camera_frame = Some(Box::new(hook));
        self
    }

    /// 获取关联的场景句柄
    pub fn scene(&self) -> &Scene3D {
        &self.scene
    }

    /// 获取关联的相机控制器
    pub fn camera(&self) -> &OrbitCamera {
        &self.camera
    }
}

impl Drop for Renderer3D {
    fn drop(&mut self) {
        if let Some(gpu) = &self.gpu {
            self.scene.leave_gpu(gpu.gpu_id);
        }
    }
}
