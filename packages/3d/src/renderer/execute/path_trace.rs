//! 路径追踪这一步：决定预览分辨率、编码采样，记下收敛情况。

#[cfg(feature = "raytracing")]
use super::*;

/// 路径追踪这一帧的结果；没走路径追踪时除了分辨率都是初值
pub(super) struct PathTraceReport {
    /// 画面由路径追踪给出（`false`：光栅，包括软件包围盒树还没建好的时候）
    pub(super) active: bool,
    pub(super) render_size: [u32; 2],
    pub(super) samples: u32,
    pub(super) target: u32,
    pub(super) hardware: bool,
    pub(super) software: bool,
    pub(super) needs_more: bool,
    pub(super) converged_ratio: f32,
    pub(super) avg_samples: f32,
}

impl PathTraceReport {
    pub(super) fn raster(render_size: [u32; 2], target: u32) -> Self {
        Self {
            active: false,
            render_size,
            samples: 0,
            target,
            hardware: false,
            software: false,
            needs_more: false,
            converged_ratio: 0.0,
            avg_samples: 0.0,
        }
    }
}

#[cfg(feature = "raytracing")]
impl Renderer3D {
    /// 相机版本在最近 0.15 秒内变化过（且非离屏成图）时走降分辨率预览
    pub(super) fn path_trace_preview(&mut self, options: &crate::raytrace::PathTraceOptions, cam_rev: u64, seconds: f32) -> bool {
        let Self { offscreen_mode, last_pt_cam_rev, last_pt_cam_change_time, .. } = self;
        if !*offscreen_mode && options.preview_scale < 0.999 {
            match *last_pt_cam_rev {
                None => {
                    *last_pt_cam_rev = Some(cam_rev);
                    false
                }
                Some(prev) if prev != cam_rev => {
                    *last_pt_cam_rev = Some(cam_rev);
                    *last_pt_cam_change_time = Some(seconds);
                    true
                }
                Some(_) => last_pt_cam_change_time.is_some_and(|t| seconds >= t && seconds - t < PT_PREVIEW_SETTLE),
            }
        } else {
            *last_pt_cam_rev = Some(cam_rev);
            *last_pt_cam_change_time = None;
            false
        }
    }
    /// 请求了路径追踪时编码这一帧的采样
    pub(super) fn trace_paths(
        &mut self,
        cx: &mut GpuFrameContext<'_>,
        prepared: &PreparedFrame,
        views: &BaseViews,
        render_size: [u32; 2],
        ui_textures_changed: bool,
        timer: &mut FramePassRecorder<'_>,
    ) -> PathTraceReport {
        let staging = self.preparation.staging;
        let mut report = PathTraceReport::raster(render_size, prepared.pt_target);
        let &PreparedFrame { seconds, cam_rev, camera, want_hw, ref pt_options, .. } = prepared;
        let &BaseViews { aspect, unjittered_view_proj, unjittered_inv_view_proj, .. } = views;
        let Some(options) = pt_options.as_ref() else {
            if let Some(gpu) = self.gpu.as_mut() {
                gpu.was_path_traced = false;
            }
            self.pt_converged = true;
            self.last_pt_cam_rev = None;
            self.last_pt_cam_change_time = None;
            return report;
        };
        self.pt_motion.advance(&self.frame, camera, self.frame.revision, cam_rev, seconds, options.shutter > 1e-6);
        let is_preview = self.path_trace_preview(options, cam_rev, seconds);
        let Self { gpu, frame, damping_handle, offscreen_mode, pt_converged, pt_last_target, pt_motion, pt_debug_flags, .. } = self;
        let Some(gpu) = gpu.as_mut() else { return report };
        let pt_size = if is_preview {
            let s = options.preview_scale.clamp(0.25, 1.0);
            [
                ((render_size[0] as f32 * s).round() as u32).max(1),
                ((render_size[1] as f32 * s).round() as u32).max(1),
            ]
        } else {
            render_size
        };

        let outcome = {
            let GpuState {
                rt_accel,
                raytrace,
                meshes,
                materials,
                textures,
                default_white_lin_view,
                ibl,
                was_path_traced,
                smoothed_dt,
                sample_count,
                depth_format,
                ..
            } = gpu;
            if rt_accel.as_ref().is_some_and(|rt| rt.is_hardware() != want_hw) {
                *rt_accel = None;
                *raytrace = None;
                *was_path_traced = false;
            }
            if raytrace.as_ref().is_some_and(|pt| pt.is_hardware() != want_hw) {
                *raytrace = None;
                *was_path_traced = false;
            }
            let force_reset = !*was_path_traced;
            let rt = rt_accel.get_or_insert_with(|| crate::raytrace::SharedRtAccel::new(cx.device, cx.queue, want_hw));
            let pt = raytrace.get_or_insert_with(|| crate::raytrace::PathTracer::new(cx.device, cx.queue, *sample_count, *depth_format, rt));
            pt.encode_frame(
                cx.device,
                cx.queue,
                cx.encoder,
                rt,
                &crate::raytrace::PathTraceFrameInput {
                    prepare_only: staging,
                    frame,
                    time: seconds,
                    camera,
                    cam_rev,
                    view_proj: unjittered_view_proj,
                    inv_view_proj: unjittered_inv_view_proj,
                    aspect,
                    size: pt_size,
                    is_preview,
                    options,
                    motion: pt_motion,
                    debug_flags: *pt_debug_flags,
                    gpu_meshes: meshes,
                    gpu_materials: materials,
                    gpu_textures: textures,
                    default_white_view: default_white_lin_view,
                    ibl,
                    ui_textures_changed,
                    force_reset,
                    offscreen_mode: *offscreen_mode,
                    last_frame_dt: *smoothed_dt,
                    wake_handle: damping_handle.clone(),
                },
                timer,
            )
        };
        match outcome {
            crate::raytrace::PathTraceOutcome::Prepared => {
                report.active = true;
                report.render_size = pt_size;
            }
            crate::raytrace::PathTraceOutcome::BuildingBvh => {
                // 软件 BVH 后台线程仍在构建：本帧显示光栅画面，保持连续出帧等待建完切换
                gpu.was_path_traced = false;
                *pt_converged = false;
                report.needs_more = true;
            }
            crate::raytrace::PathTraceOutcome::Rendered {
                accumulated,
                target,
                hardware,
                converged_ratio,
                avg_samples,
                all_converged,
            } => {
                gpu.was_path_traced = true;
                *pt_last_target = target;
                report = PathTraceReport {
                    active: true,
                    render_size: pt_size,
                    samples: accumulated,
                    target,
                    hardware,
                    software: !hardware,
                    needs_more: is_preview || !all_converged,
                    converged_ratio,
                    avg_samples,
                };
                *pt_converged = !report.needs_more;
            }
        }
        report
    }
}
