//! 不开视口出图：把场景从相机看过去的样子画成图片——缩略图、导出高分辨率图、转台和序列帧、命令行或服务端批量出图。
//!
//! 和视口用的是同一个渲染器（[`Renderer3D`]），画出来一样；视口上的界面浮标、标注是界面元素，不在图里。

use std::sync::Arc;

use aureole::RgbaImage;
use aureole::gpu::{Gpu, OffscreenSurface, SurfaceFormat, offscreen_gpu};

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
        let renderer = renderer.with_async_pipelines(false).with_max_step(f32::INFINITY).with_resize_settle(0.0);
        #[cfg(feature = "raytracing")]
        let renderer = renderer.with_offscreen_mode(true);
        Self { surface: OffscreenSurface::new(renderer), gpu: None, scale_factor: 1.0 }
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

    /// 非阻塞准备指定尺寸与格式的场景管线。轮询到 `Ok(true)` 后再出图可复用准备结果。
    /// 首次自动获取设备可能同步创建设备。可用 [`Self::on_gpu`] 传入已有设备。
    pub fn prepare_async(&mut self, size: [u32; 2], format: SurfaceFormat) -> Result<bool, String> {
        let gpu = self.device()?;
        self.surface.renderer_mut().prepare_async(&gpu, size, format)
    }

    /// 里面的渲染器（场景、相机）
    pub fn renderer(&self) -> &Renderer3D {
        self.surface.renderer()
    }

    /// 里面的渲染器（可变引用，便于运行中调整渲染方式等设置）
    pub fn renderer_mut(&mut self) -> &mut Renderer3D {
        self.surface.renderer_mut()
    }

    /// 设置光栅视口的抗锯齿方式（多重采样、时间抗锯齿或关闭）
    pub fn antialiasing(mut self, antialiasing: crate::renderer::Antialiasing) -> Self {
        self.surface.renderer_mut().set_antialiasing(antialiasing);
        self
    }

    /// 运行时切换光栅视口的抗锯齿方式（切换时按需重建渲染目标）
    pub fn set_antialiasing(&mut self, antialiasing: crate::renderer::Antialiasing) {
        self.surface.renderer_mut().set_antialiasing(antialiasing);
    }

    /// 设置半透明物体的混合模式（按批排序或次序无关加权混合）
    pub fn transparency_mode(mut self, mode: crate::renderer::TransparencyMode) -> Self {
        self.surface.renderer_mut().set_transparency_mode(mode);
        self
    }

    /// 运行时切换半透明物体的混合模式
    pub fn set_transparency_mode(&mut self, mode: crate::renderer::TransparencyMode) {
        self.surface.renderer_mut().set_transparency_mode(mode);
    }

    /// 设置离屏渲染方式；
    /// 路径追踪模式下 [`Self::render`] 会循环累积直到达到 `target_samples` 或开启自适应采样后全部块收敛再读回
    #[cfg(feature = "raytracing")]
    pub fn render_mode(mut self, mode: crate::raytrace::RenderMode) -> Self {
        self.surface.renderer_mut().set_render_mode(mode);
        self
    }

    /// 运行时切换离屏渲染方式（光栅化或试验性路径追踪）
    #[cfg(feature = "raytracing")]
    pub fn set_render_mode(&mut self, mode: crate::raytrace::RenderMode) {
        self.surface.renderer_mut().set_render_mode(mode);
    }

    /// 记录当前场景节点与相机姿态作为下一帧路径追踪运动模糊的“上一帧”基准（不执行渲染或读回）。
    ///
    /// 典型用法：摆好起始姿态后调用 `record_motion_frame(t0)`，随后移动节点或相机并调用 [`Self::render`]（传 `t1`），
    /// 路径追踪会在 [`crate::PathTraceOptions::shutter`] 指定的快门区间内对两帧之间的变换与相机姿态做插值。
    #[cfg(feature = "raytracing")]
    pub fn record_motion_frame(&mut self, time: f32) {
        self.surface.renderer_mut().record_motion_frame(time);
    }

    /// 开关试验性 GPU 驱动剔除（默认开启）
    pub fn gpu_culling(mut self, enabled: bool) -> Self {
        self.surface.renderer_mut().set_gpu_culling(enabled);
        self
    }

    /// 开关两遍层级深度遮挡剔除（默认开启）
    pub fn occlusion_culling(mut self, enabled: bool) -> Self {
        self.surface.renderer_mut().set_occlusion_culling(enabled);
        self
    }

    /// 仅渲染一帧到离屏纹理而不把像素读回 CPU（适合测量纯 GPU 渲染帧率或预热深度金字塔）
    pub fn render_frame_only(&mut self, size: [u32; 2], time: f32) -> Result<(), String> {
        let gpu = self.device()?;
        let [width, height] = size.map(|v| v.max(1));
        self.surface.render_frame(&gpu, [width, height], self.scale_factor, time)?;
        self.surface.renderer_mut().finish_gpu_cull_stats(&gpu.device)?;
        Ok(())
    }

    /// 按 [`Self::render_frame_only`] 的同步语义画一帧，额外获得编码、队列提交和等待的墙钟分段。
    /// 不包含设备获取和提交完成后的统计汇总。GPU 通道耗时要按帧号单独查看。
    pub fn render_frame_profiled(&mut self, size: [u32; 2], time: f32) -> Result<aureole::gpu::OffscreenTimings, String> {
        let gpu = self.device()?;
        let timings = self
            .surface
            .render_frame_profiled(&gpu, size, self.scale_factor, time, SurfaceFormat::Srgb8)?;
        self.surface.renderer_mut().finish_gpu_cull_stats(&gpu.device)?;
        Ok(timings)
    }

    /// 画一张：`size` 是像素，`time` 是秒（动画、粒子按两次之间的差推进，第一张的差是 0；序列帧按固定间隔给）。
    /// 路径追踪模式下会循环编码提交直到达到目标样本数，最后读回一次像素。
    /// 返回 RGBA8、sRGB、直通 alpha 的图（背景是透明的地方 alpha 是 0）。找不到 GPU、尺寸超过 GPU 的上限、读回失败时返回原因
    pub fn render(&mut self, size: [u32; 2], time: f32) -> Result<RgbaImage, String> {
        let gpu = self.draw(size, time, SurfaceFormat::Srgb8)?;
        Ok(RgbaImage::new(size[0].max(1), size[1].max(1), self.surface.read_back(&gpu)?))
    }

    /// 线性扩展 sRGB、直通 alpha，保留超过 1 的高光。应用曝光和分级，跳过显示色调映射。
    /// 光栅与路径追踪共用此入口。可用 [`crate::HdrImage::write_exr`] 写入半浮点文件。
    pub fn render_hdr(&mut self, size: [u32; 2], time: f32) -> Result<crate::HdrImage, String> {
        let gpu = self.draw(size, time, SurfaceFormat::Hdr16)?;
        Ok(crate::HdrImage {
            width: size[0].max(1),
            height: size[1].max(1),
            rgba: self.surface.read_back_hdr(&gpu)?.into(),
        })
    }

    fn device(&mut self) -> Result<Arc<Gpu>, String> {
        let gpu = match self.gpu.as_ref().filter(|gpu| !gpu.is_lost()) {
            Some(gpu) => Arc::clone(gpu),
            None => {
                let gpu = offscreen_gpu().map_err(|e| e.to_string())?;
                self.gpu = Some(Arc::clone(&gpu));
                gpu
            }
        };
        Ok(gpu)
    }

    fn draw(&mut self, size: [u32; 2], time: f32, format: SurfaceFormat) -> Result<Arc<Gpu>, String> {
        let gpu = self.device()?;
        let [width, height] = size.map(|v| v.max(1));
        #[cfg(feature = "raytracing")]
        if let crate::raytrace::RenderMode::PathTraced(opts) = self.surface.renderer().render_mode() {
            let max_iters = opts.target_samples.max(1).saturating_add(16);
            let mut render_result = Ok(());
            for iter in 0..max_iters {
                self.surface.renderer_mut().set_offscreen_accumulating(iter > 0);
                if let Err(err) = self.surface.render_frame_in(&gpu, [width, height], self.scale_factor, time, format) {
                    render_result = Err(err);
                    break;
                }
                self.surface.renderer_mut().poll_path_trace_adaptive(&gpu.device);
                if self.surface.renderer().path_trace_converged() {
                    break;
                }
            }
            self.surface.renderer_mut().set_offscreen_accumulating(false);
            render_result?;
            return Ok(gpu);
        }
        self.surface.render_frame_in(&gpu, [width, height], self.scale_factor, time, format)?;
        self.surface.renderer_mut().finish_gpu_cull_stats(&gpu.device)?;
        Ok(gpu)
    }
}
