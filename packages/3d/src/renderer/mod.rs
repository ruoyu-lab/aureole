//! 核心 PBR 三维渲染管线（[`Renderer3D`]）：实现 [`aureole::gpu::GpuSurfaceRenderer`]，
//! 集 Reversed-Z 无限远深度、4× MSAA、线性 `Rgba16Float` HDR、Cook-Torrance PBR + Clearcoat + 物理透射玻璃折射、
//! GPU 骨骼蒙皮（含阴影与线框同步变形）、Morph Targets 变形热更新、预滤波 Studio/HDR IBL、3 级 CSM 软阴影、
//! 3D Clustered Forward 256 盏多光源引擎与局部光软阴影图集、视锥紧密剔除、多级距离 LOD、解析距离/高度大气雾、
//! GPU 实例化、局部顶点热更新、专业建模着色模式、无限抗锯齿参考网格/Shadow Catcher、
//! 5 级物理金字塔 HDR Bloom、半分辨率边缘保持 SSAO、AgX/ACES 色调映射与自定义扩展通道于一体。

mod batches;
mod demand;
pub(crate) mod frame;
mod grid;
mod ibl;
mod lighting;
mod pick;
mod passes;
mod post;
mod resources;
mod shaders;
mod shapes;
mod shadow;
#[cfg(feature = "reflections")]
mod ssr;

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use aureole::gpu::{GpuFrameContext, GpuSurfaceHandle, GpuSurfaceRenderer, wgpu};

use crate::camera::{Camera3D, OrbitCamera, Projection3D};
use crate::geometry::{SkinVertex, Vertex3D};
use crate::renderer::frame::FrameData;
use crate::light::{DirectionalLight, Environment3D, EnvironmentBackdrop, GroundGrid, ToneMapping};
use crate::math::{DVec3, Frustum, Mat4, Vec3};
use crate::pbr::{AlphaMode, Material3D, ShadingMode, color_to_linear_rgba};
use crate::picking::GpuPickQueue;
use crate::renderer::grid::{AuxPipelines, HDR_FORMAT, TonemapPass, WirePipelines};
use crate::renderer::ibl::IblResources;
use crate::renderer::lighting::{
    ClusteredLightFrame, LOCAL_LIGHT_STRIDE, LOCAL_SHADOW_VP_UNIFORM_SIZE,
    LocalShadowResources, TOTAL_CLUSTERS, build_clustered_lights,
};
use crate::renderer::pick::GpuPickPass;
use crate::renderer::post::{PostPipelines, PostTargets};
use crate::renderer::shaders::pbr_shader_source;
use crate::renderer::shadow::{SHADOW_MAP_SIZE, ShadowResources, compute_cascades};
#[cfg(feature = "reflections")]
use crate::renderer::ssr::SsrResources;
use crate::extend::{CustomPassHook, CustomPassStage, FrameDriver};
use crate::scene::{LinesId, MaterialId, MeshId, NodeId, PointsId, Scene3D, TextureId};

pub(crate) use batches::DrawBatch;
pub(crate) use shaders::custom_pbr_shader_source;
pub use resources::GpuUsage3D;
pub(crate) use resources::{GpuMesh, GpuTexture, RELEASE_GRACE, SharedGpu};

/// 单帧实时渲染性能与几何规模遥测快照
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct RenderStats3D {
    /// 平滑估算帧率（FPS）
    pub fps: f32,
    /// 最近一帧间隔耗时（毫秒）
    pub frame_ms: f32,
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
    /// 三维内部按多大画（物理像素）：平时和 `resolution` 一样；连续改视口尺寸时（拖停靠布局的分隔条）暂时沿用之前的，
    /// 画的时候拉伸，停下来以后按准确尺寸补画
    pub render_resolution: [u32; 2],
}

/// 跨线程实时渲染遥测句柄（`Clone + Send + Sync`）：
/// 绑定到 [`Renderer3D::with_stats`] 或 [`crate::Viewport3D::stats`] 后，可随时在 UI HUD 中展示实时 FPS、Draw Call 与三角面统计。
#[derive(Clone, Default)]
pub struct RenderStatsHandle {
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

    /// 读取最近一帧的遥测快照
    pub fn snapshot(&self) -> RenderStats3D {
        *crate::lock(&self.inner)
    }

    pub(crate) fn update(&self, stats: RenderStats3D) {
        *crate::lock(&self.inner) = stats;
    }
}

const FRAME_UNIFORM_SIZE: u64 = 624;
/// 连续改尺寸时渲染目标最多这么久（秒）重建一次，见 [`ResizeLag`]
const RESIZE_SETTLE: f32 = 0.15;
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

pub(crate) struct NodeMorphCache {
    pub(crate) mesh_id: MeshId,
    pub(crate) mesh_version: u64,
    pub(crate) weights: Vec<f32>,
    pub(crate) vertex_buf: wgpu::Buffer,
}

pub(crate) struct GpuMaterial {
    pub(crate) cached: Material3D,
    pub(crate) tex_versions: [u64; 7],
    pub(crate) uniform_buf: wgpu::Buffer,
    pub(crate) bind_group: wgpu::BindGroup,
}

pub(crate) struct FrameTargets {
    pub(crate) size: [u32; 2],
    _hdr_msaa: Option<wgpu::Texture>,
    pub(crate) hdr_msaa_view: Option<wgpu::TextureView>,
    pub(crate) hdr_resolved: wgpu::Texture,
    pub(crate) hdr_resolved_view: wgpu::TextureView,
    /// 透射玻璃折射时采样的不透明背景副本：这一帧有透射物体时才建
    pub(crate) scene_color_copy: Option<(wgpu::Texture, wgpu::TextureView)>,
    _depth_tex: wgpu::Texture,
    pub(crate) depth_view: wgpu::TextureView,
    /// 泛光、环境光遮蔽的目标：开了其中一个才建
    pub(crate) post: Option<PostTargets>,
}

pub(crate) struct GpuState {
    pub(crate) gpu_id: u64,
    pub(crate) sample_count: u32,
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
    /// 没开的效果在色调映射里绑这张 1×1 黑图
    _fallback_black: wgpu::Texture,
    pub(crate) fallback_black_view: wgpu::TextureView,
    pub(crate) smoothed_dt: f32,
    pub(crate) env_version: u64,
    pub(crate) mat_sampler: wgpu::Sampler,
    _default_white_srgb: wgpu::Texture,
    pub(crate) default_white_srgb_view: wgpu::TextureView,
    _default_white_lin: wgpu::Texture,
    pub(crate) default_white_lin_view: wgpu::TextureView,
    _default_normal: wgpu::Texture,
    pub(crate) default_normal_view: wgpu::TextureView,
    pub(crate) meshes: HashMap<MeshId, GpuMesh>,
    pub(crate) node_morphs: HashMap<NodeId, NodeMorphCache>,
    pub(crate) textures: HashMap<TextureId, GpuTexture>,
    pub(crate) lines: HashMap<LinesId, resources::GpuShape>,
    pub(crate) points: HashMap<PointsId, resources::GpuShape>,
    /// 画线和点：第一次有线或点要画时才建
    pub(crate) shapes: Option<shapes::ShapePipelines>,
    pub(crate) materials: HashMap<MaterialId, GpuMaterial>,
    pub(crate) instance_buf: wgpu::Buffer,
    pub(crate) instance_capacity: u64,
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
}

type CameraFrameHook = Box<dyn FnMut(Camera3D, [f32; 2], f32) + Send>;

/// 面向 [`aureole::gpu::gpu_surface`] 的核心 3D PBR 渲染器（第 3 层无头渲染内核）：
/// 可由 [`crate::viewport_3d`] 自动装配，也可直接传给 `aureole::gpu::gpu_surface(Renderer3D::new(scene, camera))` 完全自定交互。
pub struct Renderer3D {
    scene: Scene3D,
    camera: OrbitCamera,
    /// 每帧推进的东西（动画、粒子、应用自己的）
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
}

impl Renderer3D {
    /// 绑定一个 [`Scene3D`] 与 [`OrbitCamera`] 创建三维渲染器
    pub fn new(scene: Scene3D, camera: OrbitCamera) -> Self {
        Self {
            scene,
            camera,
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
        }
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

    pub(crate) fn with_max_step(mut self, max_step: f32) -> Self {
        self.max_step = max_step;
        self
    }

    pub(crate) fn with_resize_settle(mut self, seconds: f32) -> Self {
        self.resize_settle = seconds;
        self
    }

    pub(crate) fn with_damping_handle(mut self, handle: GpuSurfaceHandle) -> Self {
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

impl GpuSurfaceRenderer for Renderer3D {
    fn render(&mut self, cx: &mut GpuFrameContext<'_>) {
        // 渲染线程上推进动画改场景时不再叫这个视口自己（自己连续出帧），同一个场景的别的视口照常叫
        if self.watch.is_none()
            && let Some(handle) = &self.damping_handle
        {
            self.watch = Some(self.scene.watch(handle.clone()));
        }
        let scene_handle = self.scene.clone();
        let _rendering = scene_handle.rendering_scope(self.watch);

        // 1. 推进动画、粒子、相机；都停稳后放掉连续出帧
        let step_dt = cx.dt.clamp(0.0, self.max_step);
        let mut any_driver_active = false;
        for driver in &mut self.drivers {
            any_driver_active |= driver.advance(&self.scene, &self.camera, step_dt, cx.time);
        }
        let _ = self.camera.advance(step_dt);
        // 大坐标：开了自动挪原点、相机走远了时把场景原点挪过去；相机跟着场景原点（画面不跳）
        // （先认下当前的原点：新挂上的相机的坐标本来就相对它）
        let (origin, auto_origin) = self.scene.origin_settings();
        self.camera.follow_origin(origin);
        let target = self.camera.snapshot().target;
        if auto_origin.is_some_and(|limit| target.length() > limit) {
            let moved = origin + DVec3::from(target);
            self.scene.set_origin(moved);
            self.camera.follow_origin(moved);
        }
        let cam_rev = self.camera.revision();
        let has_pending_picks = self.pick_queue.as_ref().is_some_and(GpuPickQueue::has_pending) || !self.readbacks.is_empty();
        if let Some(handle) = &self.damping_handle {
            let need_continuous = self.camera.is_settling() || any_driver_active || has_pending_picks;
            if need_continuous {
                handle.set_continuous(true);
            } else if self.camera.revision() == cam_rev {
                // 只在没有新输入写进相机时放掉，不吞掉正在进行的拖动
                handle.set_continuous(false);
            }
        }
        let camera = self.camera.snapshot();
        let scale = if cx.scale_factor.is_finite() && cx.scale_factor > 0.0 { cx.scale_factor } else { 1.0 };
        let logical_size = [cx.size[0] as f32 / scale, cx.size[1] as f32 / scale];
        if let Some(hook) = self.on_camera_frame.as_mut() {
            // 场景改了也算（标注跟着的节点挪了、挡住标注的物体动了），相机没动也要重新摆标注
            let scene_rev = self.scene.revision();
            if cam_rev != self.last_cam_rev
                || scene_rev != self.last_scene_rev
                || any_driver_active
                || (logical_size[0] - self.last_logical_size[0]).abs() > 0.25
                || (logical_size[1] - self.last_logical_size[1]).abs() > 0.25
            {
                self.last_cam_rev = cam_rev;
                self.last_scene_rev = scene_rev;
                self.last_logical_size = logical_size;
                hook(camera, logical_size, cx.time);
            }
        }

        // 2. GPU 对象：第一次或设备换了时重建，场景重新整份取一次（资源要重新传到新设备上）
        let target_format = cx.format;
        if self.gpu.as_ref().is_none_or(|g| cx.device_changed || g.gpu_id != cx.gpu_id) {
            crate::lock(&self.scene.shared.gpu).join(cx.gpu_id);
            if let Some(old) = &self.gpu {
                self.scene.leave_gpu(old.gpu_id);
            }
            self.frame = FrameData::default();
            let changes = self.frame.capture(&self.scene, |_| true);
            let mut gpu = init_gpu_state(cx, target_format, &self.frame.environment, self.frame.env_version);
            resources::sync_resources(&mut gpu, cx, &self.scene, changes);
            self.gpu = Some(gpu);
        }
        let Self { gpu, frame, scene, passes, pick_queue, readbacks, stats, damping_handle, resize_settle, .. } = self;
        let Some(gpu) = gpu.as_mut() else { return };

        // 3. 取这一帧的场景（只锁一下；场景没改时什么都不抄），同步资源
        let changes = frame.capture(scene, |id| gpu.meshes.get(&id).is_none_or(|m| m.wire_index_buf.is_none()));
        resources::sync_resources(gpu, cx, scene, changes);
        resources::sync_ui_textures(gpu, cx, &frame.ui_textures);
        gpu.tonemap.ensure_target_format(cx.device, target_format);
        // 渲染分辨率：平时就是目标的尺寸；连续改尺寸时（拖停靠布局的分隔条、拖窗口边）沿用现有的渲染目标，
        // 投影按新的宽高比算、色调映射时拉到新尺寸（画面不变形，只是这几帧略糊），停下来以后按准确尺寸重建、补画一帧
        let current = gpu.targets.as_ref().map(|t| t.size);
        let render_size = gpu.resize.render_size(cx.size, current, cx.time, *resize_settle);
        if render_size != cx.size
            && let Some(handle) = damping_handle
        {
            handle.set_continuous(true);
        }
        let targets_rebuilt = ensure_frame_targets(gpu, cx.device, render_size);
        let mut need_rebind_frame_bg = targets_rebuilt;
        if gpu.env_version != frame.env_version {
            gpu.ibl.rebuild_environment(cx.device, cx.queue, &frame.environment);
            gpu.env_version = frame.env_version;
            need_rebind_frame_bg = true;
        }

        // 4. 剔除、分批（锁外面）
        let aspect = (cx.size[0].max(1) as f32) / (cx.size[1].max(1) as f32);
        let view = camera.view_matrix();
        let proj = camera.projection_matrix(aspect);
        let view_proj = proj * view;
        let inv_view_proj = view_proj.inverse().unwrap_or(Mat4::IDENTITY);
        let frustum = Frustum::from_view_proj_reverse_z(view_proj);
        let mut batches = batches::build_batches(gpu, cx.device, cx.queue, frame, &camera, &frustum);
        let env = &frame.environment;
        let (dir_light, grid, shading) = (frame.directional_light, frame.grid, frame.shading);

        // 后处理开关（建模用的着色方式不做）
        let lit = matches!(shading, ShadingMode::Pbr | ShadingMode::WireframeOverlay);
        let allow_ssao = lit && env.ssao.enabled;
        let allow_bloom = lit && env.bloom.enabled && env.bloom.intensity > 1e-4;
        let allow_ssr = cfg!(feature = "reflections") && lit && env.ssr.enabled && env.ssr.intensity > 1e-4;
        let allow_dof = lit && env.dof.enabled && env.dof.max_blur > 0.05;

        // 这一帧要用、还没建的管线和目标现在建
        let needs = demand::FrameNeeds {
            post: allow_ssao || allow_bloom,
            reflections: allow_ssr,
            wireframe: shading == ShadingMode::WireframeOverlay,
            picking: pick_queue.as_ref().is_some_and(GpuPickQueue::has_pending),
        };
        let rebind = demand::prepare(gpu, cx.device, cx.queue, &batches, &needs);
        for (id, version, message) in rebind.shader_errors {
            scene.record_shader_error(id, version, message);
        }
        let (shape_batches, shape_bytes) = shapes::build_shape_batches(gpu, frame, &frustum, cx.scale_factor.max(0.5));
        if !shape_batches.is_empty() {
            let pipelines = gpu.shapes.get_or_insert_with(|| shapes::ShapePipelines::new(cx.device, &gpu.frame_bgl, gpu.sample_count));
            pipelines.upload(cx.device, cx.queue, &shape_bytes);
        }
        need_rebind_frame_bg |= rebind.frame;
        let rebind_tonemap = targets_rebuilt || rebind.tonemap;

        // 5. 这一帧的缓冲：实例、蒙皮矩阵、分簇光源、局部光阴影矩阵
        need_rebind_frame_bg |= upload_frame_buffers(gpu, cx, &mut batches);
        let clustered = build_clustered_lights(camera, view, proj, &frame.point_lights, &frame.spot_lights);
        need_rebind_frame_bg |= upload_light_buffers(gpu, cx, &clustered);
        if need_rebind_frame_bg
            && let Some(targets) = gpu.targets.as_ref()
        {
            let scene_copy = targets.scene_color_copy.as_ref().map_or(&gpu.fallback_black_view, |(_, view)| view);
            gpu.frame_bind_group = build_frame_bind_group(
                cx.device,
                &gpu.frame_bgl,
                &gpu.frame_uniform_buf,
                &gpu.ibl,
                &gpu.shadow,
                &gpu.skin_buf,
                scene_copy,
                &gpu.local_lights_buf,
                &gpu.cluster_buf,
                gpu.local_shadow.array_view(),
                &gpu.local_shadow_vp_buf,
            );
        }

        // 方向光三级阴影矩阵和这一帧的统一参数
        let dir_shadows = dir_light.is_some_and(|l| l.cast_shadows && l.intensity > 1e-4);
        let cascades = match dir_light.filter(|_| dir_shadows) {
            Some(dl) => {
                let data = compute_cascades(camera, aspect, dl.direction, dl.shadow_distance);
                gpu.shadow.write_cascades(cx.queue, &data);
                data
            }
            None => shadow::CascadeData::default(),
        };
        let frame_bytes =
            pack_frame_uniform(&FrameInputs {
            camera,
            view,
            view_proj,
            inv_view_proj,
            time: cx.time,
            viewport_px: render_size,
            env,
            dir_light,
            clustered: &clustered,
            grid,
            shading,
            max_env_mip: gpu.ibl.max_mip,
            cascades: &cascades,
            origin: frame.origin,
        });
        cx.queue.write_buffer(&gpu.frame_uniform_buf, 0, &frame_bytes);

        // 色调映射的输入（泛光、环境光遮蔽、屏幕空间反射的结果）变了就重新绑
        #[cfg(feature = "reflections")]
        let ssr_rebuilt = match (gpu.ssr.as_mut(), gpu.targets.as_ref()) {
            (Some(ssr), Some(targets)) => {
                ssr.ensure_targets(cx.device, targets.size, &targets.hdr_resolved_view, &targets.depth_view, allow_ssr, targets_rebuilt)
            }
            _ => false,
        };
        #[cfg(not(feature = "reflections"))]
        let ssr_rebuilt = false;
        if (rebind_tonemap || ssr_rebuilt || gpu.tonemap_bg.is_none())
            && let Some(targets) = gpu.targets.as_ref()
        {
            gpu.tonemap_bg = Some(demand::tonemap_bind_group(gpu, cx.device, targets));
        }
        let tm_mode = match env.tone_mapping {
            ToneMapping::AgX => 0u32,
            ToneMapping::Aces => 1u32,
            ToneMapping::None => 2u32,
        };
        let (cam_near, ortho_range) = match camera.projection {
            Projection3D::Perspective { near, .. } => (near, None),
            Projection3D::Orthographic { near, far, .. } => (near.abs().max(0.05), Some((near, far))),
        };
        gpu.tonemap.write_params(
            cx.queue,
            env.exposure.max(0.01),
            tm_mode,
            if allow_bloom { env.bloom.intensity } else { 0.0 },
            if allow_ssao { env.ssao.intensity } else { 0.0 },
            if allow_ssr { env.ssr.intensity } else { 0.0 },
            if allow_dof { env.dof } else { crate::light::DofOptions::default() },
            env.color_grading,
            cam_near,
            ortho_range,
            render_size,
        );

        // 6. 通道：投影 → 主通道（+ 透射）→ 自定义 → 环境光遮蔽 / 屏幕空间反射 / 泛光 → 色调映射 → 变换手柄 → 自定义
        passes::encode_shadow_passes(gpu, cx, &batches, dir_shadows, &clustered);
        let Some(targets) = gpu.targets.as_ref() else { return };
        passes::encode_geometry_passes(gpu, targets, cx, &batches, &shape_batches, &passes::SceneLook::new(&env.backdrop, grid, shading, dir_shadows));
        let after_geometry = passes::PassTarget {
            stage: CustomPassStage::AfterGeometry,
            size: targets.size,
            color_view: &targets.hdr_resolved_view,
            color_format: HDR_FORMAT,
            depth_view: if gpu.sample_count == 1 { Some(&targets.depth_view) } else { None },
            camera,
            view_proj,
        };
        passes::run_custom_passes(scene, &frame.custom_passes, passes, cx, &after_geometry);
        if allow_ssao
            && let (Some(post), Some(post_targets)) = (gpu.post.as_ref(), targets.post.as_ref())
        {
            post.encode_ssao(cx.queue, cx.encoder, post_targets, view_proj, inv_view_proj, env.ssao);
        }
        #[cfg(feature = "reflections")]
        if allow_ssr && let Some(ssr) = gpu.ssr.as_ref() {
            ssr.encode(
                cx.queue,
                cx.encoder,
                &gpu.frame_bind_group,
                &gpu.instance_buf,
                &gpu.meshes,
                &gpu.materials,
                &gpu.node_morphs,
                &batches.opaque,
                camera.position,
                view_proj,
                inv_view_proj,
                env.ssr,
            );
        }
        if allow_bloom
            && let (Some(post), Some(post_targets)) = (gpu.post.as_ref(), targets.post.as_ref())
        {
            post.encode_bloom(cx.queue, cx.encoder, post_targets, env.bloom);
        }
        {
            let mut pass = cx.encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("scene3d.tonemap_pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: cx.target_view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT), store: wgpu::StoreOp::Store },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pass.set_pipeline(&gpu.tonemap.pipeline);
            if let Some(bg) = &gpu.tonemap_bg {
                pass.set_bind_group(0, bg, &[]);
            }
            pass.draw(0..3, 0..1);
        }
        let after_tonemap = passes::PassTarget {
            stage: CustomPassStage::AfterTonemap,
            size: cx.size,
            color_view: cx.target_view,
            color_format: target_format,
            depth_view: None,
            camera,
            view_proj,
        };
        passes::run_custom_passes(scene, &frame.custom_passes, passes, cx, &after_tonemap);

        // 7. 按像素拾取：这一帧排上 ID 通道和回读，结果到了的交出去（不等 GPU）
        if let Some(pick_queue) = pick_queue {
            let queries = pick_queue.drain_pending();
            if !queries.is_empty() {
                let batch_slices: [&[DrawBatch]; 3] = [&batches.opaque, &batches.transmission, &batches.blend];
                let Some(pick_pass) = gpu.pick_pass.as_mut() else { return };
                let (done, pending) = pick_pass.submit_queries(
                    cx.device,
                    cx.queue,
                    cx.size,
                    cx.scale_factor,
                    view_proj,
                    &gpu.instance_buf,
                    &gpu.skin_buf,
                    &gpu.meshes,
                    &gpu.node_morphs,
                    &batch_slices,
                    queries,
                );
                for (id, items, cb) in done {
                    pick_queue.finish(id, items, cb);
                }
                readbacks.extend(pending);
            }
            for (id, items, cb) in pick::poll_readbacks(cx.device, readbacks) {
                pick_queue.finish(id, items, cb);
            }
        }

        // 8. 这一帧的统计
        if let Some(stats) = stats {
            if cx.dt > 1e-4 && cx.dt < 0.25 {
                gpu.smoothed_dt = if gpu.smoothed_dt <= 1e-5 { cx.dt } else { gpu.smoothed_dt * 0.88 + cx.dt * 0.12 };
            }
            let frame_ms = if gpu.smoothed_dt > 1e-5 { gpu.smoothed_dt * 1000.0 } else { 0.0 };
            let fps = if gpu.smoothed_dt > 1e-5 { (1.0 / gpu.smoothed_dt).min(999.0) } else { 0.0 };
            let (mut draw_calls, mut triangles, mut instances) = (0u32, 0u32, 0u32);
            for b in batches.opaque.iter().chain(&batches.transmission).chain(&batches.blend) {
                draw_calls += 1;
                instances += b.instance_count;
                if let Some(gm) = gpu.meshes.get(&b.mesh) {
                    triangles = triangles.saturating_add((gm.index_count / 3).saturating_mul(b.instance_count));
                }
            }
            stats.update(RenderStats3D {
                fps,
                frame_ms,
                draw_calls,
                triangles,
                instances,
                visible_nodes: draw_calls,
                culled_nodes: batches.culled,
                active_lights: clustered.active_lights,
                local_shadow_casters: clustered.local_shadow_casters,
                resolution: cx.size,
                render_resolution: render_size,
            });
        }
    }
}

impl Drop for Renderer3D {
    fn drop(&mut self) {
        if let Some(token) = self.watch.take() {
            self.scene.unwatch(token);
        }
        if let Some(gpu) = &self.gpu {
            self.scene.leave_gpu(gpu.gpu_id);
        }
    }
}

/// 传这一帧的实例、蒙皮矩阵（缓冲不够大时翻倍重建）。返回帧绑定组要不要重建
fn upload_frame_buffers(gpu: &mut GpuState, cx: &GpuFrameContext<'_>, batches: &mut batches::FrameBatches) -> bool {
    let mut rebind = false;
    if !batches.instance_bytes.is_empty() {
        let needed = batches.instance_bytes.len() as u64;
        if needed > gpu.instance_capacity {
            let next_cap = needed.next_power_of_two().max(4096);
            gpu.instance_buf = cx.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("scene3d.instance_buf"),
                size: next_cap,
                usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            gpu.instance_capacity = next_cap;
        }
        cx.queue.write_buffer(&gpu.instance_buf, 0, &batches.instance_bytes);
    }
    if batches.skin_bytes.is_empty() {
        Mat4::IDENTITY.write_bytes(&mut batches.skin_bytes);
    }
    let skin_needed = batches.skin_bytes.len() as u64;
    if skin_needed > gpu.skin_capacity {
        let next_cap = skin_needed.next_power_of_two().max(4096);
        gpu.skin_buf = cx.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("scene3d.skin_matrices_buf"),
            size: next_cap,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        gpu.skin_capacity = next_cap;
        gpu.shadow.rebind_skin(cx.device, &gpu.skin_buf);
        gpu.local_shadow.rebind_skin(cx.device, &gpu.shadow.bgl, &gpu.skin_buf);
        rebind = true;
    }
    cx.queue.write_buffer(&gpu.skin_buf, 0, &batches.skin_bytes);
    rebind
}

/// 传分簇光源表和局部光阴影矩阵（缓冲不够大时重建）。返回帧绑定组要不要重建
fn upload_light_buffers(gpu: &mut GpuState, cx: &GpuFrameContext<'_>, clustered: &ClusteredLightFrame) -> bool {
    let mut rebind = false;
    let lights_needed = clustered.light_bytes.len() as u64;
    if lights_needed > gpu.local_lights_capacity {
        let next_cap = lights_needed.next_power_of_two().max(4096);
        gpu.local_lights_buf = cx.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("scene3d.local_lights_buf"),
            size: next_cap,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        gpu.local_lights_capacity = next_cap;
        rebind = true;
    }
    cx.queue.write_buffer(&gpu.local_lights_buf, 0, &clustered.light_bytes);
    let mut cluster_bytes = Vec::with_capacity(clustered.cluster_u32s.len() * 4);
    for &u in &clustered.cluster_u32s {
        cluster_bytes.extend_from_slice(&u.to_ne_bytes());
    }
    let cluster_needed = cluster_bytes.len() as u64;
    if cluster_needed > gpu.cluster_capacity {
        let next_cap = cluster_needed.next_power_of_two().max(65536);
        gpu.cluster_buf = cx.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("scene3d.cluster_data_buf"),
            size: next_cap,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        gpu.cluster_capacity = next_cap;
        rebind = true;
    }
    cx.queue.write_buffer(&gpu.cluster_buf, 0, &cluster_bytes);
    cx.queue.write_buffer(&gpu.local_shadow_vp_buf, 0, &clustered.shadow_vp_bytes);
    if gpu.local_shadow.ensure_atlas(cx.device, &gpu.shadow.bgl, &gpu.skin_buf, !clustered.shadow_slots.is_empty()) {
        rebind = true;
    }
    rebind
}

fn init_gpu_state(
    cx: &GpuFrameContext<'_>,
    target_format: wgpu::TextureFormat,
    env: &Environment3D,
    env_version: u64,
) -> GpuState {
    let device = cx.device;
    let queue = cx.queue;

    let hdr_msaa = cx.adapter.get_texture_format_features(HDR_FORMAT).flags.contains(wgpu::TextureFormatFeatureFlags::MULTISAMPLE_X4);
    let depth_msaa = cx
        .adapter
        .get_texture_format_features(wgpu::TextureFormat::Depth32Float)
        .flags
        .contains(wgpu::TextureFormatFeatureFlags::MULTISAMPLE_X4);
    let sample_count = if hdr_msaa && depth_msaa { 4 } else { 1 };

    let frame_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("scene3d.frame_bgl"),
        entries: &[
            wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: std::num::NonZeroU64::new(FRAME_UNIFORM_SIZE),
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 1,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Float { filterable: true },
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 2,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 3,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Float { filterable: true },
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 4,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 5,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Depth,
                    view_dimension: wgpu::TextureViewDimension::D2Array,
                    multisampled: false,
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 6,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Comparison),
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 7,
                visibility: wgpu::ShaderStages::VERTEX,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Storage { read_only: true },
                    has_dynamic_offset: false,
                    min_binding_size: std::num::NonZeroU64::new(64),
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 8,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Float { filterable: true },
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 9,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Storage { read_only: true },
                    has_dynamic_offset: false,
                    min_binding_size: std::num::NonZeroU64::new(LOCAL_LIGHT_STRIDE as u64),
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 10,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Storage { read_only: true },
                    has_dynamic_offset: false,
                    min_binding_size: std::num::NonZeroU64::new(4),
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 11,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Depth,
                    view_dimension: wgpu::TextureViewDimension::D2Array,
                    multisampled: false,
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 12,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: std::num::NonZeroU64::new(LOCAL_SHADOW_VP_UNIFORM_SIZE),
                },
                count: None,
            },
        ],
    });

    let tex_2d = |binding| wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::FRAGMENT,
        ty: wgpu::BindingType::Texture {
            sample_type: wgpu::TextureSampleType::Float { filterable: true },
            view_dimension: wgpu::TextureViewDimension::D2,
            multisampled: false,
        },
        count: None,
    };
    let mat_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("scene3d.mat_bgl"),
        entries: &[
            wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: std::num::NonZeroU64::new(MAT_UNIFORM_SIZE),
                },
                count: None,
            },
            tex_2d(1),
            tex_2d(2),
            tex_2d(3),
            wgpu::BindGroupLayoutEntry {
                binding: 4,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                count: None,
            },
            tex_2d(5),
            tex_2d(6),
            // 给自定义着色器自己采样的两张贴图和采样器
            tex_2d(7),
            tex_2d(8),
            wgpu::BindGroupLayoutEntry {
                binding: 9,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                count: None,
            },
        ],
    });

    let frame_uniform_buf = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("scene3d.frame_uniform"),
        size: FRAME_UNIFORM_SIZE,
        usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });

    let local_lights_capacity = 4096u64;
    let local_lights_buf = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("scene3d.local_lights_buf"),
        size: local_lights_capacity,
        usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });

    let cluster_capacity = ((TOTAL_CLUSTERS * 2 + 1) * 4).next_power_of_two().max(65536) as u64;
    let cluster_buf = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("scene3d.cluster_data_buf"),
        size: cluster_capacity,
        usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });

    let local_shadow_vp_buf = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("scene3d.local_shadow_vp_uniform"),
        size: LOCAL_SHADOW_VP_UNIFORM_SIZE,
        usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });

    let skin_capacity = 4096u64;
    let skin_buf = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("scene3d.skin_matrices_buf"),
        size: skin_capacity,
        usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let mut id_bytes = Vec::with_capacity(64);
    Mat4::IDENTITY.write_bytes(&mut id_bytes);
    queue.write_buffer(&skin_buf, 0, &id_bytes);

    let ibl = IblResources::new(device, queue, env);
    let shadow = ShadowResources::new(device, instance_layout(), skin_layout(), &skin_buf);
    let local_shadow = LocalShadowResources::new(device);
    let (fallback_black, fallback_black_view) = create_1x1_texture(device, queue, [0, 0, 0, 255], false, "scene3d.fallback_black");
    let frame_bind_group = build_frame_bind_group(
        device,
        &frame_bgl,
        &frame_uniform_buf,
        &ibl,
        &shadow,
        &skin_buf,
        &fallback_black_view,
        &local_lights_buf,
        &cluster_buf,
        local_shadow.array_view(),
        &local_shadow_vp_buf,
    );

    let pbr_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("scene3d.pbr_shader"),
        source: wgpu::ShaderSource::Wgsl(pbr_shader_source().into()),
    });
    let pbr_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some("scene3d.pbr_pipeline_layout"),
        bind_group_layouts: &[Some(&frame_bgl), Some(&mat_bgl)],
        immediate_size: 0,
    });

    let pbr = demand::PbrPipelines::new(pbr_layout, pbr_shader, sample_count);
    let aux = AuxPipelines::new(device, &frame_bgl, sample_count);
    let tonemap = TonemapPass::new(device, target_format, sample_count);

    let mat_sampler = device.create_sampler(&wgpu::SamplerDescriptor {
        label: Some("scene3d.mat_sampler"),
        address_mode_u: wgpu::AddressMode::Repeat,
        address_mode_v: wgpu::AddressMode::Repeat,
        mag_filter: wgpu::FilterMode::Linear,
        min_filter: wgpu::FilterMode::Linear,
        mipmap_filter: wgpu::MipmapFilterMode::Linear,
        anisotropy_clamp: 16,
        ..Default::default()
    });

    let (default_white_srgb, default_white_srgb_view) = create_1x1_texture(device, queue, [255, 255, 255, 255], true, "scene3d.white_srgb");
    let (default_white_lin, default_white_lin_view) = create_1x1_texture(device, queue, [255, 255, 255, 255], false, "scene3d.white_lin");
    let (default_normal, default_normal_view) = create_1x1_texture(device, queue, [128, 128, 255, 255], false, "scene3d.flat_normal");

    let instance_capacity = 4096u64;
    let instance_buf = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("scene3d.instance_buf"),
        size: instance_capacity,
        usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });

    GpuState {
        gpu_id: cx.gpu_id,
        sample_count,
        frame_bgl,
        mat_bgl,
        frame_uniform_buf,
        local_lights_buf,
        local_lights_capacity,
        cluster_buf,
        cluster_capacity,
        local_shadow_vp_buf,
        local_shadow,
        frame_bind_group,
        pbr,
        aux,
        wire: None,
        shadow,
        ibl,
        post: None,
        #[cfg(feature = "reflections")]
        ssr: None,
        tonemap,
        pick_pass: None,
        _fallback_black: fallback_black,
        fallback_black_view,
        smoothed_dt: 0.0,
        env_version,
        mat_sampler,
        _default_white_srgb: default_white_srgb,
        default_white_srgb_view,
        _default_white_lin: default_white_lin,
        default_white_lin_view,
        _default_normal: default_normal,
        default_normal_view,
        meshes: HashMap::new(),
        node_morphs: HashMap::new(),
        textures: HashMap::new(),
        lines: HashMap::new(),
        points: HashMap::new(),
        shapes: None,
        materials: HashMap::new(),
        instance_buf,
        instance_capacity,
        skin_buf,
        skin_capacity,
        zero_custom: None,
        targets: None,
        tonemap_bg: None,
        resize: ResizeLag::default(),
        mipmaps: resources::MipGenerator::new(),
    }
}

/// 材质管线的一个变体（`shader` 是标准或这个变体的自定义着色器模块）。
/// 顶点缓冲：0 顶点、1 实例、2 蒙皮（蒙皮时）、3 自定义顶点数据（自定义着色器时）
fn create_pbr_pipeline(device: &wgpu::Device, layout: &wgpu::PipelineLayout, shader: &wgpu::ShaderModule, sample_count: u32, key: demand::PbrKey) -> wgpu::RenderPipeline {
    let demand::PbrKey { shader: custom, skinned, blend, double_sided } = key;
    let custom = custom.is_some();
    let cull_mode = if double_sided { None } else { Some(wgpu::Face::Back) };
    let buffers = [Some(vertex_layout()), Some(instance_layout()), skinned.then(skin_layout), custom.then(custom_layout)];
    let used = if custom { 4 } else if skinned { 3 } else { 2 };
    let buffers = &buffers[..used];
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some(if blend { "scene3d.pbr_blend" } else { "scene3d.pbr_opaque" }),
        layout: Some(layout),
        vertex: wgpu::VertexState {
            module: shader,
            entry_point: Some(if skinned { "vs_skinned" } else { "vs_main" }),
            compilation_options: wgpu::PipelineCompilationOptions::default(),
            buffers,
        },
        primitive: wgpu::PrimitiveState {
            topology: wgpu::PrimitiveTopology::TriangleList,
            front_face: wgpu::FrontFace::Ccw,
            cull_mode,
            ..Default::default()
        },
        depth_stencil: Some(wgpu::DepthStencilState {
            format: wgpu::TextureFormat::Depth32Float,
            depth_write_enabled: Some(!blend),
            depth_compare: Some(wgpu::CompareFunction::GreaterEqual),
            stencil: wgpu::StencilState::default(),
            bias: wgpu::DepthBiasState::default(),
        }),
        multisample: wgpu::MultisampleState { count: sample_count, mask: !0, alpha_to_coverage_enabled: false },
        fragment: Some(wgpu::FragmentState {
            module: shader,
            entry_point: Some("fs_main"),
            compilation_options: wgpu::PipelineCompilationOptions::default(),
            targets: &[Some(wgpu::ColorTargetState {
                format: HDR_FORMAT,
                blend: Some(if blend { wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING } else { wgpu::BlendState::REPLACE }),
                write_mask: wgpu::ColorWrites::ALL,
            })],
        }),
        multiview_mask: None,
        cache: None,
    })
}

fn build_frame_bind_group(
    device: &wgpu::Device,
    bgl: &wgpu::BindGroupLayout,
    uniform_buf: &wgpu::Buffer,
    ibl: &IblResources,
    shadow: &ShadowResources,
    skin_buf: &wgpu::Buffer,
    scene_color_view: &wgpu::TextureView,
    local_lights_buf: &wgpu::Buffer,
    cluster_buf: &wgpu::Buffer,
    local_shadow_view: &wgpu::TextureView,
    local_shadow_vp_buf: &wgpu::Buffer,
) -> wgpu::BindGroup {
    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("scene3d.frame_bg"),
        layout: bgl,
        entries: &[
            wgpu::BindGroupEntry { binding: 0, resource: uniform_buf.as_entire_binding() },
            wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(&ibl.env_view) },
            wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::Sampler(&ibl.env_sampler) },
            wgpu::BindGroupEntry { binding: 3, resource: wgpu::BindingResource::TextureView(&ibl.brdf_view) },
            wgpu::BindGroupEntry { binding: 4, resource: wgpu::BindingResource::Sampler(&ibl.brdf_sampler) },
            wgpu::BindGroupEntry { binding: 5, resource: wgpu::BindingResource::TextureView(&shadow.array_view) },
            wgpu::BindGroupEntry { binding: 6, resource: wgpu::BindingResource::Sampler(&shadow.sampler) },
            wgpu::BindGroupEntry { binding: 7, resource: skin_buf.as_entire_binding() },
            wgpu::BindGroupEntry { binding: 8, resource: wgpu::BindingResource::TextureView(scene_color_view) },
            wgpu::BindGroupEntry { binding: 9, resource: local_lights_buf.as_entire_binding() },
            wgpu::BindGroupEntry { binding: 10, resource: cluster_buf.as_entire_binding() },
            wgpu::BindGroupEntry { binding: 11, resource: wgpu::BindingResource::TextureView(local_shadow_view) },
            wgpu::BindGroupEntry { binding: 12, resource: local_shadow_vp_buf.as_entire_binding() },
        ],
    })
}

/// 连续改尺寸时渲染目标晚一点重建：重建一套（4 倍抗锯齿的 HDR、深度、后处理目标）在大视口上要十几毫秒，
/// 拖停靠布局的分隔条时每帧都重建会卡。上次重建以后不到 `settle` 秒又变了尺寸时沿用现有的（画的时候拉伸），
/// 拖着时最多每 `settle` 秒重建一次，停下来以后再按准确尺寸重建
#[derive(Default)]
pub(crate) struct ResizeLag {
    last_rebuild: Option<f32>,
}

impl ResizeLag {
    /// 这一帧按多大画：`wanted` 是目标尺寸，`current` 是现有渲染目标的尺寸，`now` 是秒
    pub(crate) fn render_size(&mut self, wanted: [u32; 2], current: Option<[u32; 2]>, now: f32, settle: f32) -> [u32; 2] {
        let wanted = wanted.map(|v| v.max(1));
        match current {
            Some(current) if current == wanted => wanted,
            Some(current) if self.last_rebuild.is_some_and(|t| now >= t && now - t < settle) => current,
            _ => {
                self.last_rebuild = Some(now);
                wanted
            }
        }
    }
}

fn ensure_frame_targets(gpu: &mut GpuState, device: &wgpu::Device, size: [u32; 2]) -> bool {
    let size = [size[0].max(1), size[1].max(1)];
    if gpu.targets.as_ref().is_some_and(|t| t.size == size) {
        return false;
    }
    let extent = wgpu::Extent3d { width: size[0], height: size[1], depth_or_array_layers: 1 };

    let (hdr_msaa, hdr_msaa_view) = if gpu.sample_count > 1 {
        let tex = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("scene3d.hdr_msaa"),
            size: extent,
            mip_level_count: 1,
            sample_count: gpu.sample_count,
            dimension: wgpu::TextureDimension::D2,
            format: HDR_FORMAT,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
        });
        let view = tex.create_view(&wgpu::TextureViewDescriptor::default());
        (Some(tex), Some(view))
    } else {
        (None, None)
    };

    let hdr_resolved = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("scene3d.hdr_resolved"),
        size: extent,
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: HDR_FORMAT,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let hdr_resolved_view = hdr_resolved.create_view(&wgpu::TextureViewDescriptor::default());

    let depth_tex = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("scene3d.depth_reverse_z"),
        size: extent,
        mip_level_count: 1,
        sample_count: gpu.sample_count,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Depth32Float,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
        view_formats: &[],
    });
    let depth_view = depth_tex.create_view(&wgpu::TextureViewDescriptor::default());

    gpu.targets = Some(FrameTargets {
        size,
        _hdr_msaa: hdr_msaa,
        hdr_msaa_view,
        hdr_resolved,
        hdr_resolved_view,
        scene_color_copy: None,
        _depth_tex: depth_tex,
        depth_view,
        post: None,
    });
    true
}

fn create_1x1_texture(device: &wgpu::Device, queue: &wgpu::Queue, rgba: [u8; 4], srgb: bool, label: &str) -> (wgpu::Texture, wgpu::TextureView) {
    let format = if srgb { wgpu::TextureFormat::Rgba8UnormSrgb } else { wgpu::TextureFormat::Rgba8Unorm };
    let tex = device.create_texture(&wgpu::TextureDescriptor {
        label: Some(label),
        size: wgpu::Extent3d { width: 1, height: 1, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    queue.write_texture(
        tex.as_image_copy(),
        &rgba,
        wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(4), rows_per_image: Some(1) },
        wgpu::Extent3d { width: 1, height: 1, depth_or_array_layers: 1 },
    );
    let view = tex.create_view(&wgpu::TextureViewDescriptor::default());
    (tex, view)
}

pub(crate) fn create_mat_buffer(device: &wgpu::Device, queue: &wgpu::Queue, mat: &Material3D) -> wgpu::Buffer {
    let bytes = pack_mat_uniform(mat);
    create_buffer_init(device, queue, "scene3d.mat_ub", &bytes, wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST)
}

pub(crate) fn build_mat_bind_group(device: &wgpu::Device, gpu: &GpuState, uniform_buf: &wgpu::Buffer, mat: &Material3D) -> wgpu::BindGroup {
    let base_view = mat
        .base_color_texture
        .and_then(|id| gpu.textures.get(&id))
        .map_or(&gpu.default_white_srgb_view, |t| &t.view);
    let mr_view = mat
        .metallic_roughness_texture
        .and_then(|id| gpu.textures.get(&id))
        .map_or(&gpu.default_white_lin_view, |t| &t.view);
    let nrm_view = mat
        .normal_texture
        .and_then(|id| gpu.textures.get(&id))
        .map_or(&gpu.default_normal_view, |t| &t.view);
    let occ_view = mat
        .occlusion_texture
        .and_then(|id| gpu.textures.get(&id))
        .map_or(&gpu.default_white_lin_view, |t| &t.view);
    let em_view = mat
        .emissive_texture
        .and_then(|id| gpu.textures.get(&id))
        .map_or(&gpu.default_white_srgb_view, |t| &t.view);
    let shader_view = |slot: usize| mat.shader_textures[slot].and_then(|id| gpu.textures.get(&id)).map_or(&gpu.default_white_lin_view, |t| &t.view);

    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("scene3d.mat_bg"),
        layout: &gpu.mat_bgl,
        entries: &[
            wgpu::BindGroupEntry { binding: 0, resource: uniform_buf.as_entire_binding() },
            wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(base_view) },
            wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::TextureView(mr_view) },
            wgpu::BindGroupEntry { binding: 3, resource: wgpu::BindingResource::TextureView(nrm_view) },
            wgpu::BindGroupEntry { binding: 4, resource: wgpu::BindingResource::Sampler(&gpu.mat_sampler) },
            wgpu::BindGroupEntry { binding: 5, resource: wgpu::BindingResource::TextureView(occ_view) },
            wgpu::BindGroupEntry { binding: 6, resource: wgpu::BindingResource::TextureView(em_view) },
            wgpu::BindGroupEntry { binding: 7, resource: wgpu::BindingResource::TextureView(shader_view(0)) },
            wgpu::BindGroupEntry { binding: 8, resource: wgpu::BindingResource::TextureView(shader_view(1)) },
            wgpu::BindGroupEntry { binding: 9, resource: wgpu::BindingResource::Sampler(&gpu.mat_sampler) },
        ],
    })
}

pub(crate) fn pack_mat_uniform(mat: &Material3D) -> [u8; MAT_UNIFORM_SIZE as usize] {
    let mut out = Vec::with_capacity(MAT_UNIFORM_SIZE as usize);
    let alpha_cutoff = match mat.alpha_mode {
        AlphaMode::Mask(c) => c,
        _ => -1.0,
    };
    let (sin_r, cos_r) = mat.uv_rotation.sin_cos();
    let floats: [f32; 32] = [
        mat.base_color[0],
        mat.base_color[1],
        mat.base_color[2],
        mat.base_color[3],
        mat.emissive[0],
        mat.emissive[1],
        mat.emissive[2],
        alpha_cutoff,
        mat.metallic,
        mat.roughness,
        mat.reflectance,
        mat.clearcoat,
        mat.clearcoat_roughness,
        mat.normal_scale,
        if mat.unlit { 1.0 } else { 0.0 },
        if mat.normal_texture.is_some() { 1.0 } else { 0.0 },
        mat.transmission,
        mat.ior,
        mat.thickness,
        mat.occlusion_strength,
        mat.attenuation_color[0],
        mat.attenuation_color[1],
        mat.attenuation_color[2],
        0.0,
        mat.uv_scale[0],
        mat.uv_scale[1],
        mat.uv_offset[0],
        mat.uv_offset[1],
        cos_r,
        sin_r,
        if mat.emissive_texture.is_some() { 1.0 } else { 0.0 },
        0.0,
    ];
    // 后面接自定义着色器的四组参数
    for f in floats.into_iter().chain(mat.params.into_iter().flatten()) {
        out.extend_from_slice(&f.to_ne_bytes());
    }
    let mut arr = [0u8; MAT_UNIFORM_SIZE as usize];
    arr.copy_from_slice(&out);
    arr
}

/// 这一帧的统一参数要用到的东西
struct FrameInputs<'a> {
    camera: Camera3D,
    view: Mat4,
    view_proj: Mat4,
    inv_view_proj: Mat4,
    time: f32,
    viewport_px: [u32; 2],
    env: &'a Environment3D,
    dir_light: Option<DirectionalLight>,
    clustered: &'a ClusteredLightFrame,
    grid: GroundGrid,
    shading: ShadingMode,
    max_env_mip: f32,
    cascades: &'a shadow::CascadeData,
    /// 场景原点（网格对齐世界用）
    origin: DVec3,
}

fn pack_frame_uniform(input: &FrameInputs<'_>) -> Vec<u8> {
    let FrameInputs { camera, view, view_proj, inv_view_proj, time, viewport_px, env, dir_light, clustered, grid, shading, max_env_mip, cascades, origin } =
        *input;
    let mut out = Vec::with_capacity(FRAME_UNIFORM_SIZE as usize);
    let push_f4 = |buf: &mut Vec<u8>, v: [f32; 4]| {
        for f in v {
            buf.extend_from_slice(&f.to_ne_bytes());
        }
    };
    let push_u4 = |buf: &mut Vec<u8>, v: [u32; 4]| {
        for u in v {
            buf.extend_from_slice(&u.to_ne_bytes());
        }
    };

    view_proj.write_bytes(&mut out);
    inv_view_proj.write_bytes(&mut out);
    view.write_bytes(&mut out);
    push_f4(&mut out, [camera.position.x, camera.position.y, camera.position.z, time]);

    let (dl_to_light, dl_intensity, dl_color, dl_cast) = match dir_light {
        Some(l) => ((-l.direction).normalize_or_zero(), l.intensity, l.color, if l.cast_shadows { 1.0 } else { 0.0 }),
        None => (Vec3::Y, 0.0, [0.0, 0.0, 0.0], 0.0),
    };
    push_f4(&mut out, [dl_to_light.x, dl_to_light.y, dl_to_light.z, dl_intensity]);
    push_f4(&mut out, [dl_color[0], dl_color[1], dl_color[2], dl_cast]);

    push_f4(&mut out, [env.ibl_intensity, env.rotation, max_env_mip, env.exposure]);

    let (bg_lin, bg_mode) = if env.hdr.is_some()
        && matches!(env.backdrop, EnvironmentBackdrop::Studio | EnvironmentBackdrop::Sky | EnvironmentBackdrop::Gradient { .. })
    {
        ([0.0, 0.0, 0.0, 1.0], 4.0)
    } else {
        match env.backdrop {
            EnvironmentBackdrop::Studio => {
                let c = if env.dark_backdrop { env.dark_studio_color } else { env.light_studio_color };
                (color_to_linear_rgba(c), 0.0)
            }
            EnvironmentBackdrop::Sky | EnvironmentBackdrop::Gradient { .. } => ([0.0, 0.0, 0.0, 1.0], 1.0),
            EnvironmentBackdrop::Solid(c) => (color_to_linear_rgba(c), 2.0),
            EnvironmentBackdrop::Transparent => ([0.0, 0.0, 0.0, 0.0], 3.0),
        }
    };
    push_f4(&mut out, [bg_lin[0], bg_lin[1], bg_lin[2], bg_mode]);

    let tm_mode_f = match env.tone_mapping {
        ToneMapping::AgX => 0.0,
        ToneMapping::Aces => 1.0,
        ToneMapping::None => 2.0,
    };
    push_f4(&mut out, [if env.dark_backdrop { 1.0 } else { 0.0 }, tm_mode_f, grid.y, grid.cell_size]);
    push_f4(
        &mut out,
        [
            if grid.visible { 1.0 } else { 0.0 },
            grid.fade_distance,
            if grid.shadow_catcher { 1.0 } else { 0.0 },
            grid.shadow_opacity,
        ],
    );

    for m in &cascades.light_vp {
        m.write_bytes(&mut out);
    }
    push_f4(
        &mut out,
        [cascades.splits[0], cascades.splits[1], cascades.splits[2], 1.0 / SHADOW_MAP_SIZE as f32],
    );

    let shading_u32 = match shading {
        ShadingMode::Pbr => 0u32,
        ShadingMode::MatCap => 1u32,
        ShadingMode::WireframeOverlay => 2u32,
        ShadingMode::Normals => 3u32,
        ShadingMode::XRay => 4u32,
    };
    let is_ortho = u32::from(matches!(camera.projection, Projection3D::Orthographic { .. }));
    push_u4(
        &mut out,
        [clustered.active_lights, clustered.shadow_slots.len() as u32, shading_u32, is_ortho],
    );

    let fog = env.fog;
    let fog_density = if fog.enabled { fog.density.max(0.0) } else { 0.0 };
    push_f4(&mut out, [fog.color[0], fog.color[1], fog.color[2], fog_density]);
    push_f4(
        &mut out,
        [
            fog.start.max(0.0),
            fog.height_base,
            fog.height_falloff.max(0.0),
            fog.max_opacity.clamp(0.0, 1.0),
        ],
    );
    push_f4(
        &mut out,
        [
            fog.inscattering_color[0],
            fog.inscattering_color[1],
            fog.inscattering_color[2],
            if fog.enabled { fog.inscattering_intensity.max(0.0) } else { 0.0 },
        ],
    );

    push_f4(&mut out, [clustered.z_near, clustered.z_far, clustered.inv_depth_scale, 0.0]);
    let w = viewport_px[0].max(1) as f32;
    let h = viewport_px[1].max(1) as f32;
    push_f4(&mut out, [w, h, 1.0 / w, 1.0 / h]);
    // 原点除以大格的余数：双精度里算，余数很小，放进单精度不丢精度
    let major = f64::from(grid.cell_size.max(0.01)) * 10.0;
    push_f4(&mut out, [origin.x.rem_euclid(major) as f32, origin.z.rem_euclid(major) as f32, -origin.x as f32, -origin.z as f32]);

    debug_assert_eq!(out.len(), FRAME_UNIFORM_SIZE as usize);
    out
}

pub(crate) fn create_buffer_init(device: &wgpu::Device, queue: &wgpu::Queue, label: &str, bytes: &[u8], usage: wgpu::BufferUsages) -> wgpu::Buffer {
    let padded_len = (bytes.len() as u64).max(4).next_multiple_of(4);
    let buf = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some(label),
        size: padded_len,
        usage: usage | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    if bytes.len() as u64 == padded_len {
        queue.write_buffer(&buf, 0, bytes);
    } else {
        let mut padded = vec![0u8; padded_len as usize];
        padded[..bytes.len()].copy_from_slice(bytes);
        queue.write_buffer(&buf, 0, &padded);
    }
    buf
}
