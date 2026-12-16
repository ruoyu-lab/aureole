//! 试验性路径追踪渲染模块。
//!
//! 启用 `raytracing` 特性（默认开启）时，可通过 [`RenderMode::PathTraced`] 逐视口或离屏切换为渐进式蒙特卡洛路径追踪；
//! 同一份 [`crate::Scene3D`]、[`crate::Material3D`]、灯光、动画与环境贴图在光栅和路径追踪之间直接复用：
//! - GPU 支持硬件光线查询（`EXPERIMENTAL_RAY_QUERY`）时优先走硬件加速结构；
//! - 设备不支持光线查询时自动在后台线程构建 SAH 包围盒树并无缝切换为软件求交（构建期间先显示光栅画面，不卡渲染线程）；
//! - 显示前默认通过 5 轮边缘感知 À-Trous 小波滤波 [`AtrousDenoiser`] 按像素剩余相对标准误差自适应降噪
//!   （只影响显示不改累积缓冲），并开放 [`Denoiser`] trait 供应用替换为外部降噪库；
//! - 支持按 8×8 像素块统计相对标准误差的自适应采样（[`PathTraceOptions::noise_threshold`]），已收敛块自动跳过采样；
//! - 相机移动期间按 [`PathTraceOptions::preview_scale`] 降分辨率出预览，停稳后按全分辨率渐进累积。

mod accel;
mod bvh;
mod deform;
mod denoise;
pub(crate) mod geometry_pool;
pub use geometry_pool::RayGeometryStats;
mod light_accel;
mod pass;
pub(crate) mod scene_data;
mod shader;
pub(crate) mod shared;

use std::sync::{Arc, Mutex};

pub use denoise::{AtrousDenoiser, DenoiseContext, Denoiser};
pub(crate) use accel::INSTANCE_RECORD_STRIDE;
pub(crate) use pass::{MotionState, PathTraceDebugFlags, PathTraceFrameInput, PathTraceOutcome, PathTracer};
pub(crate) use shared::SharedRtAccel;

/// 视口或离屏渲染器的渲染方式。
///
/// 同一场景可以一个视口用 [`RenderMode::Raster`] 实时编辑、另一个视口用 [`RenderMode::PathTraced`] 观察路径追踪效果。
#[derive(Clone, Debug, Default, PartialEq)]
pub enum RenderMode {
    /// 实时光栅化（默认）
    #[default]
    Raster,
    /// 试验性渐进路径追踪（硬件光线查询优先，不支持时自动切软件求交）
    PathTraced(PathTraceOptions),
}

impl RenderMode {
    /// 以默认参数启用试验性路径追踪（等价于 `RenderMode::PathTraced(PathTraceOptions::default())`）
    pub fn path_traced() -> Self {
        Self::PathTraced(PathTraceOptions::default())
    }
}

impl aureole::IntoProp<RenderMode> for RenderMode {
    fn into_prop(self) -> aureole::Prop<RenderMode> {
        aureole::Prop::Static(self)
    }
}

/// 试验性路径追踪的参数配置。
#[derive(Clone)]
pub struct PathTraceOptions {
    /// 每个像素累积的目标样本数（默认 `1024`，达到后停下不再出帧）
    pub target_samples: u32,
    /// 最大光线弹射次数（默认 `8`）
    pub max_bounces: u32,
    /// 每帧每像素打多少样本：`0` 表示按帧时间自动调整，否则按 `1..=16` 固定
    pub samples_per_frame: u32,
    /// 间接光单样本亮度上限（压制高亮萤火虫噪点，默认 `10.0`；`0.0` 表示不限制）
    pub clamp_indirect: f32,
    /// 相机移动时的预览渲染比例（默认 `0.5`，相机在最近 0.15 秒内动过时按该比例跑单帧降噪并放大显示，停稳后全分辨率重累积）
    pub preview_scale: f32,
    /// 显示前是否做边缘感知降噪（默认 `true`；设为 `false` 时直接显示原始累积均值）
    pub denoise: bool,
    /// 按剩余噪点决定降噪强度的相对标准误差阈值（默认 `0.015`）：
    /// 误差低于该值时混合系数接近 `0`（已收敛区域几乎不动），高于 `max(threshold * 4.0, 0.01)` 时全强度降噪，中间平滑过渡
    pub denoise_threshold: f32,
    /// 自适应采样噪声阈值（默认 `0.0` 关闭，按 `target_samples` 跑满）；
    /// 设为正值（如 `0.02`）后，每隔 16 个样本按 8×8 像素块统计相对标准误差，低于阈值的块停止采样，直到全部块收敛或到达 `target_samples` 上限
    pub noise_threshold: f32,
    /// 景深薄透镜物理半径覆盖（世界单位/米，默认 `None` 表示跟随 `Environment3D::dof` 并按弥散圆半径换算；
    /// 设为 `Some(0.0)` 显式关闭路径追踪景深，设为 `Some(r)` 直接以 `r` 为薄透镜半径）
    pub aperture: Option<f32>,
    /// 景深清晰对焦距离覆盖（世界单位/米，默认 `None` 表示跟随 `Environment3D::dof.focus_distance`）
    pub focus_distance: Option<f32>,
    /// 运动模糊快门时间（秒，默认 `0.0` 关闭；开启后每个样本在快门区间内随机采样时刻，对节点变换与相机姿态做插值）
    pub shutter: f32,
    /// 可选自定义降噪器（未设置时使用内置 5 轮边缘感知 [`AtrousDenoiser`]）
    pub(crate) custom_denoiser: Option<Arc<Mutex<dyn Denoiser>>>,
}

impl std::fmt::Debug for PathTraceOptions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PathTraceOptions")
            .field("target_samples", &self.target_samples)
            .field("max_bounces", &self.max_bounces)
            .field("samples_per_frame", &self.samples_per_frame)
            .field("clamp_indirect", &self.clamp_indirect)
            .field("preview_scale", &self.preview_scale)
            .field("denoise", &self.denoise)
            .field("denoise_threshold", &self.denoise_threshold)
            .field("noise_threshold", &self.noise_threshold)
            .field("aperture", &self.aperture)
            .field("focus_distance", &self.focus_distance)
            .field("shutter", &self.shutter)
            .field("custom_denoiser", &self.custom_denoiser.is_some())
            .finish()
    }
}

impl PartialEq for PathTraceOptions {
    fn eq(&self, other: &Self) -> bool {
        let same_denoiser = match (&self.custom_denoiser, &other.custom_denoiser) {
            (None, None) => true,
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            _ => false,
        };
        self.target_samples == other.target_samples
            && self.max_bounces == other.max_bounces
            && self.samples_per_frame == other.samples_per_frame
            && self.clamp_indirect == other.clamp_indirect
            && self.preview_scale == other.preview_scale
            && self.denoise == other.denoise
            && self.denoise_threshold == other.denoise_threshold
            && self.noise_threshold == other.noise_threshold
            && self.aperture == other.aperture
            && self.focus_distance == other.focus_distance
            && self.shutter == other.shutter
            && same_denoiser
    }
}

impl Default for PathTraceOptions {
    fn default() -> Self {
        Self {
            target_samples: 1024,
            max_bounces: 8,
            samples_per_frame: 0,
            clamp_indirect: 10.0,
            preview_scale: 0.5,
            denoise: true,
            denoise_threshold: 0.015,
            noise_threshold: 0.0,
            aperture: None,
            focus_distance: None,
            shutter: 0.0,
            custom_denoiser: None,
        }
    }
}

impl PathTraceOptions {
    /// 构造默认路径追踪配置（试验性）
    pub fn new() -> Self {
        Self::default()
    }

    /// 设置目标每像素累积样本数（至少为 `1`）
    pub fn target_samples(mut self, samples: u32) -> Self {
        self.target_samples = samples.max(1);
        self
    }

    /// 设置最大光线弹射次数（`1..=32`）
    pub fn max_bounces(mut self, bounces: u32) -> Self {
        self.max_bounces = bounces.clamp(1, 32);
        self
    }

    /// 设置每帧每像素样本数（`0` 为按帧时间自适应，非零夹在 `1..=16`）
    pub fn samples_per_frame(mut self, samples: u32) -> Self {
        self.samples_per_frame = if samples == 0 { 0 } else { samples.clamp(1, 16) };
        self
    }

    /// 设置间接光单样本亮度上限（`0.0` 表示不限制）
    pub fn clamp_indirect(mut self, limit: f32) -> Self {
        self.clamp_indirect = limit.max(0.0);
        self
    }

    /// 设置相机移动时的预览渲染比例（`0.25..=1.0`，设为 `1.0` 关闭移动降分辨率预览）
    pub fn preview_scale(mut self, scale: f32) -> Self {
        self.preview_scale = scale.clamp(0.25, 1.0);
        self
    }

    /// 开关显示前的边缘感知降噪（不影响累积缓冲）
    pub fn denoise(mut self, enabled: bool) -> Self {
        self.denoise = enabled;
        self
    }

    /// 设置按剩余噪点控制降噪强度的相对标准误差阈值（默认 `0.015`，低于该值几乎不降噪）
    pub fn denoise_threshold(mut self, threshold: f32) -> Self {
        self.denoise_threshold = if threshold.is_finite() { threshold.max(0.0) } else { 0.015 };
        self
    }

    /// 设置自适应采样的相对标准误差阈值（默认 `0.0` 关闭；设为正数如 `0.02` 时已收敛的 8×8 块停止采样）
    pub fn noise_threshold(mut self, threshold: f32) -> Self {
        self.noise_threshold = if threshold.is_finite() { threshold.max(0.0) } else { 0.0 };
        self
    }

    /// 覆盖薄透镜景深的物理透镜半径（世界单位/米；设为 `0.0` 可在场景开启光栅景深时单独关闭路径追踪景深）
    pub fn aperture(mut self, radius: f32) -> Self {
        self.aperture = Some(radius.max(0.0));
        self
    }

    /// 覆盖薄透镜景深的清晰对焦距离（世界单位/米，最小夹到 `0.05`）
    pub fn focus_distance(mut self, distance: f32) -> Self {
        self.focus_distance = Some(distance.max(0.05));
        self
    }

    /// 设置运动模糊快门时间（秒；`0.0` 关闭）
    pub fn shutter(mut self, seconds: f32) -> Self {
        self.shutter = seconds.max(0.0);
        self
    }

    /// 替换为自定义降噪器实现（例如接入外部降噪库）。
    ///
    /// 降噪仅在 [`Self::denoise`] 为 `true` 时生效，结果只写往显示输出纹理，不改写渐进累积缓冲。
    pub fn denoiser(mut self, denoiser: impl Denoiser) -> Self {
        self.custom_denoiser = Some(Arc::new(Mutex::new(denoiser)));
        self
    }
}
