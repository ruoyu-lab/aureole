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

pub(crate) fn lock<T>(mutex: &std::sync::Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

// 核心：场景、相机、材质、灯光、渲染、拾取、视口和扩展口，总是编译
pub mod camera;
pub mod extend;
pub mod geometry;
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
pub mod view;

// 可选模块：都建在上面的扩展口上，默认全开，用不到的可以在 `Cargo.toml` 里关掉
#[cfg(feature = "animation")]
pub mod animation;
#[cfg(feature = "collision")]
pub mod collision;
#[cfg(feature = "gizmo")]
pub mod gizmo;
#[cfg(feature = "gltf")]
pub mod gltf;
#[cfg(feature = "particles")]
pub mod particles;

/// 根上和 [`prelude`] 里导出的东西（只写一遍）
mod exports {
    pub use aureole::gpu::{UiTexture, UiTextureTarget};

    pub use crate::camera::{Camera3D, CameraMode, EyeConstraint, EyeCorrection, OrbitCamera, Projection3D, ViewPreset};
    pub use crate::extend::{CustomPassContext, CustomPassHook, CustomPassStage, FrameDriver};
    pub use crate::geometry::{MeshData, MorphTarget, SkinVertex, Vertex3D};
    pub use crate::light::{
        BloomOptions, ColorGradingOptions, DirectionalLight, DofOptions, Environment3D, EnvironmentBackdrop, FogOptions, GroundGrid, HdrImage,
        PointLight, SpotLight, SsaoOptions, SsrOptions, ToneMapping,
    };
    pub use crate::lines::{DepthMode, LineSet, LineStyle, PointSet, PointStyle};
    pub use crate::math::{Aabb, BoundingSphere, DVec3, Frustum, Mat4, Quat, Ray, Transform3D, Vec2, Vec3, Vec4};
    pub use crate::offscreen::OffscreenRenderer3D;
    pub use crate::pbr::{AlphaMode, Material3D, ShadingMode, TextureData, color_to_linear_rgba};
    pub use crate::picking::{GpuPickQuery, GpuPickQueue, MeshBvh, PickItem};
    pub use crate::renderer::{GpuUsage3D, RenderStats3D, RenderStatsHandle, Renderer3D};
    pub use crate::scene::{
        InstanceData, LineHit, LinesId, LodLevel, MaterialId, MeshId, Node3D, NodeId, PickHit, PointHit, PointsId, QueryMesh, QueryNode, Scene3D,
        SceneQuery, ShaderId, Skin3D, SkinId, TextureId,
    };
    pub use crate::shader::ShaderError;
    pub use crate::view::{AnchorOcclusion, Hover, ToolContext, Viewport3D, ViewportTool, hud_pill, viewport_3d};

    #[cfg(feature = "animation")]
    pub use crate::animation::{AnimationClip, AnimationOutput, AnimationPlayer, AnimationTrack, Interpolation};
    #[cfg(feature = "collision")]
    pub use crate::collision::{CharacterController3D, CollisionHit, SceneCollision, SlideResult};
    #[cfg(feature = "gizmo")]
    pub use crate::gizmo::{GizmoAxis, GizmoMode, GizmoState};
    #[cfg(feature = "gltf")]
    pub use crate::gltf::{GltfAsset, GltfError, GltfInstance, load_gltf_async};
    #[cfg(feature = "particles")]
    pub use crate::particles::{EmitterId, EmitterShape, ParticleOptions, ParticleSystem3D};
}

pub use exports::*;

/// 常用类型一次导入：`use aureole_3d::prelude::*;`
pub mod prelude {
    pub use crate::exports::*;
}
