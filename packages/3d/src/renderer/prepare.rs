//! 用真实设备和实际场景走一次准备阶段。后台渲染器独占管线和帧资源，
//! 不推进宿主时钟、不运行应用通道。交接时只移交设备状态，控制器留在原线程。

use std::sync::{Arc, mpsc};

use aureole::gpu::{Gpu, OffscreenSurface, SurfaceFormat, offscreen_gpu};
use super::{Antialiasing, GpuCullingPolicy, GpuFrameContext, QualityPolicy, RefractionMode, Renderer3D, TransparencyMode, worker};

#[derive(Clone, Copy, PartialEq, Eq)]
struct Config {
    device: u64,
    format: SurfaceFormat,
    aa: Antialiasing,
    transparency: TransparencyMode,
    refraction: RefractionMode,
    layers: u8,
    quality: QualityPolicy,
    culling: GpuCullingPolicy,
    picking: bool,
    #[cfg(feature = "raytracing")]
    tracing: Option<(bool, bool, bool)>,
}

struct Pending {
    config: Config,
    requested: usize,
    result: mpsc::Receiver<Result<Box<Renderer3D>, String>>,
    _lifetime: Arc<()>,
}

#[derive(Default)]
pub(super) struct Preparation {
    pub enabled: bool,
    pub staging: bool,
    pub picking: bool,
    pub completed: u64,
    installed: Option<Config>,
    revision: u64,
    pending: Option<Pending>,
}

impl Renderer3D {
    /// 视口启动和主要渲染配置切换时，在后台准备当前场景的内置管线。
    /// 期间保留表面已有内容，首帧准备期间表面透明。离屏出图用 [`Self::prepare_async`] 主动预热。
    pub fn with_async_pipelines(mut self, enabled: bool) -> Self {
        self.preparation.enabled = enabled;
        self
    }

    /// 在指定设备上启动或收取完整管线预热。每次调用立即返回，`Ok(true)` 表示资源已经移交。
    /// 主动预热时由调用方轮询到完成，取消只需丢弃渲染器。场景仍可修改。
    pub fn prepare_async(&mut self, gpu: &Arc<Gpu>, size: [u32; 2], format: SurfaceFormat) -> Result<bool, String> {
        if gpu.is_lost() { return Err("预热设备已丢失".into()); }
        self.poll_preparation(gpu.id(), Some(gpu), size.map(|v| v.max(1)), format, 1.0)
    }

    fn config(&self, device: u64, format: SurfaceFormat) -> Config {
        Config {
            device, format, aa: self.antialiasing(), transparency: self.transparency_mode(),
            refraction: self.refraction_mode, layers: self.refraction_layers, quality: self.quality.policy,
            culling: self.gpu_culling_policy, picking: self.pick_queue.is_some(),
            #[cfg(feature = "raytracing")]
            tracing: match self.render_mode() {
                crate::RenderMode::Raster => None,
                crate::RenderMode::PathTraced(o) => Some((self.force_software_tracing, o.denoise, o.shutter > 1e-6)),
            },
        }
    }

    pub(super) fn wait_for_pipelines(&mut self, cx: &GpuFrameContext<'_>) -> bool {
        if self.preparation.staging { return false; }
        let format = if cx.format == SurfaceFormat::Hdr16.wgpu_format() { SurfaceFormat::Hdr16 } else { SurfaceFormat::Srgb8 };
        if !self.preparation.enabled {
            // 显式预热尚未收取就直接出图时，以本次绘制为准，避免旧帧随后覆盖新状态。
            self.preparation.pending = None;
            if let Some(installed) = self.preparation.installed && installed != self.config(cx.gpu_id, format) {
                self.preparation.installed = None;
            }
            return false;
        }
        match self.poll_preparation(cx.gpu_id, None, cx.size, format, cx.scale_factor) {
            Ok(true) => false,
            Ok(false) => {
                if let Some(stats) = &self.stats { crate::lock(&stats.inner).pipelines_pending = true; }
                if let Some(handle) = &self.damping_handle { handle.set_continuous(true); }
                true
            }
            Err(message) => {
                tracing::warn!("后台准备失败，改由绘制线程构建管线，{message}");
                self.preparation.enabled = false;
                false
            }
        }
    }

    fn poll_preparation(
        &mut self, device: u64, gpu: Option<&Arc<Gpu>>, size: [u32; 2], format: SurfaceFormat, scale: f32,
    ) -> Result<bool, String> {
        let config = self.config(device, format);
        let state = &mut self.preparation;
        if state.installed == Some(config) && self.gpu.as_ref().is_some_and(|g| g.gpu_id == device)
            && (gpu.is_none() || (state.revision == self.scene.revision() && self.warmup.is_empty()))
        {
            state.pending = None;
            return Ok(true);
        }
        if let Some(pending) = &state.pending && pending.config == config {
            let requested = pending.requested;
            let result = pending.result.try_recv();
            if matches!(result, Err(mpsc::TryRecvError::Empty)) { return Ok(false); }
            state.pending = None;
            let mut ready = result.map_err(|_| "管线工作线程异常结束")??;
            // GPU 共享表的视口引用随 gpu 字段转移，取消的任务由 Renderer3D::drop 正常注销。
            std::mem::swap(&mut self.gpu, &mut ready.gpu);
            std::mem::swap(&mut self.frame, &mut ready.frame);
            std::mem::swap(&mut self.gpu_culler, &mut ready.gpu_culler);
            self.gpu_culler_probed = ready.gpu_culler_probed;
            self.pending_cull_rb_slot = None;
            self.pass_timer = None;
            self.pass_timer_probed = false;
            self.last_aa = ready.last_aa;
            self.motion_history.clear();
            self.quality = std::mem::take(&mut ready.quality);
            #[cfg(feature = "raytracing")]
            if let Some(gpu) = &mut self.gpu {
                gpu.was_path_traced = false;
            }
            self.warmup.drain(..requested);
            state.revision = self.frame.revision;
            state.installed = Some(config);
            state.completed += 1;
            return Ok(true);
        }
        state.pending = None;
        let mut stage = Box::new(Renderer3D::new(self.scene.clone(), self.camera.clone())
            .with_geometry_budget(self.geometry_budget)
            .with_quality(config.quality)
            .with_antialiasing(config.aa)
            .with_transparency_mode(config.transparency)
            .with_refraction_mode(config.refraction)
            .with_refraction_layers(config.layers));
        stage.gpu_culling_policy = config.culling;
        stage.occlusion_culling_enabled = self.occlusion_culling_enabled;
        stage.warmup.clone_from(&self.warmup);
        let requested = stage.warmup.len();
        stage.preparation.staging = true;
        stage.preparation.picking = config.picking;
        #[cfg(feature = "raytracing")]
        if let Some((software, denoise, motion)) = config.tracing {
            let opts = crate::PathTraceOptions::new().target_samples(1).samples_per_frame(1)
                .denoise(denoise).shutter(if motion { 1.0 / 60.0 } else { 0.0 });
            stage.set_render_mode(crate::RenderMode::PathTraced(opts));
            stage.force_software_tracing = software;
            stage.offscreen_mode = true;
        }
        let (tx, result) = mpsc::channel();
        let lifetime = Arc::new(());
        let weak = Arc::downgrade(&lifetime);
        let gpu = gpu.cloned();
        let submitted = worker::submit(move || {
            if weak.upgrade().is_none() { return; }
            let prepared = (|| {
                let gpu = match gpu { Some(g) => g, None => offscreen_gpu().map_err(|e| e.to_string())? };
                if gpu.id() != device || gpu.is_lost() { return Err("视口设备与后台设备不一致".to_owned()); }
                let mut surface = OffscreenSurface::new(*stage);
                surface.render_frame_in(&gpu, size, scale, 0.0, format)?;
                Ok(Box::new(surface.into_renderer()))
            })();
            let _ = tx.send(prepared);
        });
        match submitted {
            worker::Submission::Queued => state.pending = Some(Pending { config, requested, result, _lifetime: lifetime }),
            worker::Submission::Full => {}
            worker::Submission::Unavailable => return Err("平台无法启动管线工作线程".into()),
        }
        Ok(false)
    }
}

/// 覆盖通常在编码或交互时才创建的管线，不提交拾取、不执行用户通道。
pub(super) fn finish(
    gpu: &mut super::GpuState, cx: &GpuFrameContext<'_>, batches: &super::batches::FrameBatches,
    culler: Option<&mut super::gpu_cull::GpuCuller>, outline: bool, hybrid: bool,
) {
    if let Some(culler) = culler {
        culler.prepare_scatter(cx.device);
    }
    if !batches.resident.is_empty() {
        gpu.resident.prepare(cx.device);
        if let Some(ext) = &mut gpu.ext_frame { ext.resident.prepare(cx.device); }
    }
    if outline {
        gpu.outline = Some(super::outline::OutlinePass::new(cx.device, cx.format, gpu.sample_count));
    }
    if let Some(pick) = &mut gpu.pick_pass {
        for b in batches.opaque.iter().chain(&batches.transmission).chain(&batches.blend) {
            if let Some((id, version, source)) = gpu.pbr.vertex_shader_source(b.shader) {
                let skinned = b.skinned && gpu.meshes.get(&b.mesh).is_some_and(|m| m.skin_buf.is_some());
                pick.ensure_custom_pipeline(cx.device, &gpu.mat_bgl, id, version, source, skinned, b.double_sided);
            }
        }
    }
    #[cfg(feature = "raytracing")]
    if hybrid {
        let rt = gpu.rt_accel.get_or_insert_with(|| crate::raytrace::SharedRtAccel::new(cx.device, cx.queue, true));
        gpu.hybrid_rt = Some(super::hybrid_rt::HybridRayTracer::new(cx.device, &gpu.frame_bgl, &gpu.mat_bgl, rt));
    }
    #[cfg(not(feature = "raytracing"))]
    let _ = hybrid;
}
