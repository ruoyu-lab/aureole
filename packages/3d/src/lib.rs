//! `aureole-3d` —— Aureole 官方三维渲染与交互包（无第三方依赖）。
//!
//! 直接构建在核心 [`aureole::gpu::gpu_surface`] 之上，将三维渲染作为常规 UI 元素嵌入桌面应用：
//!
//! - **PBR 渲染管线**：Reversed-Z 无限远深度缓冲、4× MSAA（按硬件自动回退 1×）、线性 `Rgba16Float` HDR、
//!   Cook-Torrance PBR + Clearcoat 清漆层 + 物理玻璃透射折射（IOR / 厚度 / 体积吸收）、基础色 / 金属度-粗糙度 / 切线空间法线 /
//!   环境光遮蔽贴图槽、5 级物理金字塔 HDR Bloom、半分辨率边缘保持 SSAO 与 AgX / ACES 色调映射；
//! - **资产与骨骼变形动画**：纯 Rust glTF 2.0 / GLB 同步与异步加载器（[`gltf::GltfAsset`] / [`gltf::load_gltf_async`]）、
//!   GPU 骨骼蒙皮（主通道、CSM 软阴影与线框同步变形）、Morph Targets 变形目标热更新、
//!   以及支持 `Step / Linear / CubicSpline` 与交叉淡入淡出（Crossfade）的 [`AnimationPlayer`]；
//! - **内置棚拍与大气环境**：程序化矩形柔光箱 Studio IBL、物理晴空与三段大气渐变天空、纯 Rust Radiance `.hdr` 解码器、
//!   3 级纹理像素对齐 CSM 软阴影、无限抗锯齿参考网格与接触阴影地板（Shadow Catcher）；
//! - **拾取、操控器与粒子**：懒缓存 [`MeshBvh`] 加速射线拾取、按需 GPU 整数 ID 缓冲像素/框选拾取（[`GpuPickQueue`]）、
//!   3D 变换操控器（[`GizmoState`] 平移/旋转/缩放）、3D 世界坐标锚定 2D UI 浮标、轨道/自由飞行（WASD + 指针锁定）双模相机、
//!   GPU 实例化三维粒子系统（[`ParticleSystem3D`]）、多视口共享场景与渲染统计（[`RenderStatsHandle`]）；
//! - **统一三层定制**：
//!   1. 第 1 层：[`parts::VIEWPORT`] / [`parts::HUD_PILL`] 全局外观换肤；
//!   2. 第 2 层：[`Viewport3D`] 视口的响应式 `.sync(...)`、`.overlay(...)`、`.anchor(...)`、`.gizmo(...)`、`.on_pick(...)`、`.on_box_select(...)` 等局部定制；
//!   3. 第 3 层：[`Scene3D`]、[`OrbitCamera`]、[`GizmoState`]、[`ParticleSystem3D`]、[`AnimationPlayer`]、[`Renderer3D`] 完全无头独立，支持多视口共享资源与自定义渲染/交互。

// 手柄、元素工具的状态里存着 `Scene3D`，编译器证明它们能跨线程（`Sync`）时要一路查到 wgpu 着色器反射类型，
// 默认 128 层不够，而且会随增量编译的检查顺序时好时坏
#![recursion_limit = "256"]

pub(crate) fn lock<T: ?Sized>(mutex: &std::sync::Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

// 核心：场景、相机、材质、灯光、渲染、拾取、视口和扩展口，总是编译
pub mod camera;
pub mod extend;
mod frame_clock;
pub mod geometry;
mod exr;
mod half;
pub mod ktx2;
pub mod light;
pub mod lines;
pub mod math;
pub mod offscreen;
pub mod parts;
pub mod pbr;
pub mod picking;
pub mod renderer;
pub mod scene;
pub mod shader;
#[cfg(feature = "simulation")]
pub mod simulation;
pub mod streaming;
pub mod view;
pub mod virtual_mesh;

#[cfg(any(feature = "gltf", feature = "formats"))]
#[path = "formats/png.rs"]
pub(crate) mod png;

// 可选模块：都建在上面的扩展口上，默认全开，用不到的可以在 `Cargo.toml` 里关掉
#[cfg(feature = "animation")]
pub mod animation;
#[cfg(feature = "collision")]
pub mod collision;
#[cfg(feature = "formats")]
pub mod formats;
#[cfg(feature = "editing")]
pub mod editing;
#[cfg(feature = "gizmo")]
pub mod gizmo;
#[cfg(feature = "gltf")]
pub mod gltf;
#[cfg(feature = "editing")]
pub mod history;
#[cfg(feature = "particles")]
pub mod particles;
#[cfg(feature = "raytracing")]
pub mod raytrace;

/// 三维渲染推荐的 GPU 能力要求预设（传入 `App::gpu_requirements(aureole_3d::recommended_gpu_requirements())`）。
///
/// 全部以**可选特性**方式请求（适配器支持才开启，不支持自动退回，不会阻止启动）：
/// - 压缩纹理直传：`TEXTURE_COMPRESSION_BC`、`TEXTURE_COMPRESSION_ASTC`、`TEXTURE_COMPRESSION_ETC2`（KTX2 免 CPU 解码直传显存）；
/// - 大场景 GPU 驱动剔除与间接绘制：`INDIRECT_FIRST_INSTANCE`、`MULTI_DRAW_INDIRECT_COUNT`；
/// - GPU 各通道耗时统计与高精度深度模板：`TIMESTAMP_QUERY`、`DEPTH32FLOAT_STENCIL8`；
/// - 若启用了 `raytracing` 特性，同时包含硬件光线查询与贴图绑定数组并开启 `allow_experimental`。
pub fn recommended_gpu_requirements() -> aureole::GpuRequirements {
    use aureole::gpu::wgpu;
    let req = aureole::GpuRequirements::new().optional_features(
        wgpu::Features::TIMESTAMP_QUERY
            | wgpu::Features::DEPTH32FLOAT_STENCIL8
            | wgpu::Features::TEXTURE_COMPRESSION_BC
            | wgpu::Features::TEXTURE_COMPRESSION_ASTC
            | wgpu::Features::TEXTURE_COMPRESSION_ETC2
            | wgpu::Features::INDIRECT_FIRST_INSTANCE
            | wgpu::Features::MULTI_DRAW_INDIRECT_COUNT,
    );
    // 开了路径追踪：再加上硬件光线查询和贴图绑定数组（取并集，不会盖掉上面那组）
    #[cfg(feature = "raytracing")]
    let req = req
        .optional_features(
            wgpu::Features::EXPERIMENTAL_RAY_QUERY
                | wgpu::Features::TEXTURE_BINDING_ARRAY
                | wgpu::Features::SAMPLED_TEXTURE_AND_STORAGE_BUFFER_ARRAY_NON_UNIFORM_INDEXING
                | wgpu::Features::PARTIALLY_BOUND_BINDING_ARRAY,
        )
        .allow_experimental(true);
    req
}

/// 根上和 [`prelude`] 里导出的东西（只写一遍）
mod exports {
    pub use crate::recommended_gpu_requirements;
    pub use aureole::gpu::{UiTexture, UiTextureTarget};

    pub use crate::camera::{Camera3D, CameraMode, EyeConstraint, EyeCorrection, OrbitCamera, Projection3D, ViewPreset};
    pub use crate::frame_clock::{FrameClock, FrameTime};
    pub use crate::extend::{CustomPassContext, CustomPassHook, CustomPassStage, FrameDriver, PassTimerHelper, render_pass};
    pub use crate::geometry::{MeshData, MorphTarget, SkinVertex, Vertex3D};
    pub use crate::virtual_mesh::{GeometryBudget, GeometryPage, GeometryStats, Meshlet, MeshletOptions, MeshletPage, ResidentMesh, VirtualMesh};
    pub use crate::ktx2::{AstcBlockSize, CompressedFormat};
    pub use crate::light::{
        BloomOptions, ColorGradingOptions, DirectionalLight, DofOptions, Environment3D, EnvironmentBackdrop, FogOptions, GroundGrid, HdrImage,
        PointLight, RayTracedEffects, SpotLight, SsaoOptions, SsrOptions, ToneMapping,
    };
    pub use crate::lines::{DepthMode, LineSet, LineStyle, PointSet, PointStyle};
    pub use crate::math::{Aabb, BoundingSphere, DVec3, Frustum, Mat4, Quat, Ray, Transform3D, Vec2, Vec3, Vec4};
    pub use crate::offscreen::OffscreenRenderer3D;
    pub use crate::pbr::{AlphaMode, Material3D, ShadingMode, SubsurfaceOptions, TextureData, VolumeOptions};
    pub use crate::picking::{GpuPickQuery, GpuPickQueue, MeshBvh, PickItem};
    pub use crate::renderer::{
        Antialiasing, CpuTimings3D, GpuUsage3D, InstanceUploadStats, MaterialWarmup, QualityPolicy, QualityTier, RefractionMode,
        RenderStats3D, RenderStatsHandle, Renderer3D, TransparencyMode,
    };
    pub use crate::scene::{
        ClipBox, ClipPlane, InstanceBatch3D, InstanceData, InstancesId, LineHit, LinesId, LodLevel, MAX_CLIP_PLANES, MaterialId, MeshId, Node3D,
        NodeId, OccludedOutline, PickHit, PointHit, PointsId, QueryInstanceBatch, QueryMesh, QueryNode, Scene3D, ScenePoint, SceneQuery, SelectionStyle,
        InstanceError, InstanceTransforms, SceneVersions, ShaderId, Skin3D, SkinId, TextureId, ViewClipping, ViewOptions3D,
    };
    pub use crate::shader::ShaderError;
    #[cfg(feature = "simulation")]
    pub use crate::simulation::{
        FixedStep, ParallelSolver, PoseBatch, Simulation3D, SimulationOptions, SimulationFrame, SimulationInput, SimulationPoses,
        SimulationSystem, SimulationThread,
    };
    pub use crate::streaming::{DEFAULT_UPLOAD_BUDGET_BYTES, MemoryStats3D};
    pub use crate::view::{AnchorOcclusion, Hover, ToolContext, TrackpadScroll, Viewport3D, ViewportTool, ViewportWake, hud_pill, viewport_3d};

    #[cfg(feature = "animation")]
    pub use crate::animation::{AnimationClip, AnimationOutput, AnimationPlayer, AnimationTrack, GpuActor, GpuAnimation, GpuJoint, GpuPlayback, Interpolation};
    #[cfg(feature = "collision")]
    pub use crate::collision::{CharacterController3D, CollisionHit, SceneCollision, SlideResult};
    #[cfg(feature = "formats")]
    pub use crate::formats::{
        FormatError, ModelFormat, MtlLibrary, MtlSurface, ObjAsset, ObjExport, ObjObject, ObjSubmesh, PlyFormat, StlFormat, StlImportOptions,
    };
    #[cfg(feature = "editing")]
    pub use crate::editing::{
        BevelResult, BoxSelectFilter, BridgeResult, DeleteMode, DeleteResult, DissolveResult, EdgeId, EditCageStyle, EditError, EditMesh,
        EditMeshBvh, ElementHit, ElementHitKind, ElementMode, ElementSelectTool, ElementSelection, ExtrudeResult, FaceId, HalfEdgeId, InsetResult,
        LoopCutResult, MeasureMode, MeasureOptions, MeasureTool, MeasureUnit, Measurement, MergeResult, NormalMode, SnapHit, SnapKind, SnapOptions,
        SnapSource, SnapSubject, SnapTargets, Snapper, SubdivideMode, SubdivideResult, Subdivision, VertId, build_snap_marker,
    };
    #[cfg(feature = "editing")]
    pub use crate::history::HistoryOptions;
    #[cfg(feature = "gizmo")]
    pub use crate::gizmo::{GizmoAxis, GizmoMode, GizmoState};
    #[cfg(feature = "gltf")]
    pub use crate::gltf::{GltfAsset, GltfError, GltfExport, GltfExportOptions, GltfInstance, GltfSplitFiles, load_gltf_async};
    #[cfg(feature = "particles")]
    pub use crate::particles::{EmitterId, EmitterShape, ParticleOptions, ParticleSystem3D};
    #[cfg(feature = "raytracing")]
    pub use crate::raytrace::{AtrousDenoiser, DenoiseContext, Denoiser, PathTraceOptions, RenderMode};
}

pub use exports::*;

/// 常用类型一次导入：`use aureole_3d::prelude::*;`
pub mod prelude {
    pub use crate::exports::*;
}
