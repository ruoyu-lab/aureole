//! 不开视口出图：把场景从相机看过去的样子画成图片——缩略图、导出高分辨率图、转台和序列帧、命令行或服务端批量出图。
//!
//! 和视口用的是同一个渲染器（[`Renderer3D`]），画出来一样；视口上的界面浮标、标注是界面元素，不在图里。

use std::sync::Arc;

use aureole::RgbaImage;
use aureole::gpu::{Gpu, OffscreenSurface, offscreen_gpu};

use crate::camera::OrbitCamera;
use crate::renderer::Renderer3D;
use crate::scene::Scene3D;

/// 不开视口出图。GPU 资源跨张留着，连续出很多张（转台、序列帧、一批缩略图）不重建；
/// 会等 GPU 画完再返回，大图放到别的线程上画，不卡界面。
///
/// ```no_run
/// # use aureole_3d::prelude::*;
/// # fn demo(scene: Scene3D) -> Result<(), String> {
/// let camera = OrbitCamera::new().with_orbit(Vec3::ZERO, 0.6, 0.35, 8.0);
/// let mut offscreen = OffscreenRenderer3D::new(scene, camera.clone());
/// // 转一圈，36 张
/// for i in 0..36 {
///     camera.set_orbit(Vec3::ZERO, i as f32 * 10f32.to_radians(), 0.35, 8.0);
///     let frame = offscreen.render([1920, 1080], i as f32 / 30.0)?;
///     // frame.pixels 是 RGBA8（sRGB、直通 alpha），存成文件、放进 image() 都行
/// #   let _ = frame;
/// }
/// # Ok(())
/// # }
/// ```
pub struct OffscreenRenderer3D {
    surface: OffscreenSurface<Renderer3D>,
    gpu: Option<Arc<Gpu>>,
    scale_factor: f32,
}

impl std::fmt::Debug for OffscreenRenderer3D {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OffscreenRenderer3D").field("surface", &self.surface).field("scale_factor", &self.scale_factor).finish()
    }
}

impl OffscreenRenderer3D {
    /// 画这个场景、从这个相机看（视野按图的宽高比）
    pub fn new(scene: Scene3D, camera: OrbitCamera) -> Self {
        Self::from_renderer(Renderer3D::new(scene, camera))
    }

    /// 用配好的渲染器（加了动画、粒子、自己的通道……）
    pub fn from_renderer(renderer: Renderer3D) -> Self {
        // 离屏出图按给的时间走：序列帧一步再长也照走，不像视口那样限制每步最长 0.1 秒；每张都按准确尺寸画
        Self { surface: OffscreenSurface::new(renderer.with_max_step(f32::INFINITY).with_resize_settle(0.0)), gpu: None, scale_factor: 1.0 }
    }

    /// 用指定的 GPU 设备。默认是 [`offscreen_gpu`]：开着窗口时和视口用同一块，已经传上去的网格、贴图直接复用。
    /// 这块设备丢了时改用 [`offscreen_gpu`]
    pub fn on_gpu(mut self, gpu: Arc<Gpu>) -> Self {
        self.gpu = Some(gpu);
        self
    }

    /// 按逻辑像素算的东西（线宽、点径）放大几倍：出高分辨率图时跟着尺寸一起放大，看起来和屏幕上一样粗（默认 1）
    pub fn scale_factor(mut self, scale: f32) -> Self {
        self.scale_factor = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };
        self
    }

    /// 里面的渲染器（场景、相机）
    pub fn renderer(&self) -> &Renderer3D {
        self.surface.renderer()
    }

    /// 画一张：`size` 是像素，`time` 是秒（动画、粒子按两次之间的差推进，第一张的差是 0；序列帧按固定间隔给）。
    /// 返回 RGBA8、sRGB、直通 alpha 的图（背景是透明的地方 alpha 是 0）。找不到 GPU、尺寸超过 GPU 的上限、读回失败时返回原因
    pub fn render(&mut self, size: [u32; 2], time: f32) -> Result<RgbaImage, String> {
        let gpu = match self.gpu.as_ref().filter(|gpu| !gpu.is_lost()) {
            Some(gpu) => Arc::clone(gpu),
            None => {
                let gpu = offscreen_gpu().map_err(|e| e.to_string())?;
                self.gpu = Some(Arc::clone(&gpu));
                gpu
            }
        };
        let [width, height] = size.map(|v| v.max(1));
        let pixels = self.surface.render(&gpu, [width, height], self.scale_factor, time)?;
        Ok(RgbaImage::new(width, height, pixels))
    }
}
