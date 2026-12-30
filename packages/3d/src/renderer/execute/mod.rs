//! 单帧渲染主执行流程：同步资源、路径追踪或光栅分批、GPU 剔除、混合光追、通道编码、拾取回读与统计回写。
//!
//! 主流程在这里，每一步的内容在各自的文件里，按执行的先后：
//! `frame_prep`（推进动画和相机）→ `path_trace` → `plan`（矩阵和通道开关）→ `draws`（剔除、分批、上传）
//! → `lighting_passes`（混合光追、扩展帧数据）→ `scene_passes`（画）→ `finish`（拾取、连续出帧、统计）。

mod draws;
mod finish;
mod frame_prep;
mod lighting_passes;
mod path_trace;
mod plan;
mod scene_passes;

use std::sync::Arc;

use super::*;
use crate::math::Vec3;
use crate::renderer::gpu_timer::FramePassRecorder;
use crate::streaming::uploads::FrameUploads;
use draws::FrameDraws;
use finish::{AnimationReport, EncodedFrame};
use frame_prep::PreparedFrame;
use lighting_passes::ssao_options;
#[cfg(not(feature = "raytracing"))]
use path_trace::PathTraceReport;
use plan::{BaseViews, FramePlan, TargetPlan};

impl GpuSurfaceRenderer for Renderer3D {
    fn render(&mut self, cx: &mut GpuFrameContext<'_>) {
        let mut cpu_timer = cpu_timer::Timer::new(self.stats.is_some());
        let staging = self.preparation.staging;
        // 渲染线程上推进动画改场景时不再叫这个视口自己（自己连续出帧），同一个场景的别的视口照常叫
        let scene_handle = self.scene.clone();
        let _rendering = scene_handle.rendering_scope(self.watch);

        let Some(mut prepared) = self.prepare_frame(cx, staging) else { return };
        if self.gpu.is_none() {
            return;
        }
        self.frame_id = self.frame_id.wrapping_add(1);
        // 录制器一直借着计时器，各步又要 `&mut self`，所以先拿出来，编码完放回去
        let (mut pass_timer, interval) = self.take_pass_timer(cx, prepared.adaptive);
        let mut timer = match pass_timer.as_mut() {
            Some(t) => t.begin_frame(
                cx.device,
                cx.encoder,
                self.frame_id,
                self.frame_id.wrapping_sub(1).is_multiple_of(u64::from(interval)),
            ),
            None => FramePassRecorder::disabled(),
        };
        let encoded = self.encode_frame(cx, &mut prepared, &mut cpu_timer, &mut timer);
        timer.finish();
        self.pass_timer = pass_timer;

        let Some(encoded) = encoded else { return };
        if !self.submit_picks(cx, &prepared, &encoded.plan, &encoded.draws) {
            return;
        }
        self.update_continuous(cx, &prepared, &encoded);
        self.record_stats(cx, &prepared, &encoded, &mut cpu_timer);
    }
}

impl Renderer3D {
    /// 编码这一帧。`None`：只是预热，或者渲染目标没建好，后面的收尾都不做
    fn encode_frame(
        &mut self,
        cx: &mut GpuFrameContext<'_>,
        prepared: &mut PreparedFrame,
        cpu_timer: &mut cpu_timer::Timer,
        timer: &mut FramePassRecorder<'_>,
    ) -> Option<EncodedFrame> {
        self.rebuild_for_sample_count(cx, prepared);
        let prepare_ms = cpu_timer.split();
        let (uploads, ui_textures_changed) = self.sync_frame_resources(cx, prepared)?;
        let prepared = &*prepared;
        let resources_ms = cpu_timer.split();
        let targets = self.prepare_targets(cx, prepared)?;

        // 相机矩阵（未抖动）与路径追踪计算前置调度（软件 BVH 后台构建未完成时无缝回落当帧光栅，不卡渲染线程）
        let views = BaseViews::new(&prepared.camera, cx.size);
        #[cfg(feature = "raytracing")]
        let path_trace = self.trace_paths(cx, prepared, &views, targets.render_size, ui_textures_changed, timer);
        #[cfg(not(feature = "raytracing"))]
        let path_trace = PathTraceReport::raster(targets.render_size, prepared.pt_target);

        let plan = self.plan_frame(cx, prepared, &targets, &views, path_trace.active)?;
        let gpu_cull_active = self.sync_gpu_culler(cx, &plan);
        let draws = self.build_draws(cx, prepared, &plan, gpu_cull_active, targets.rebind_frame, &uploads)?;
        if self.preparation.staging {
            self.finish_staging(cx, prepared, &plan, &draws, &uploads, timer);
            return None;
        }

        let batches_ms = cpu_timer.split();
        let (motion_rebind, animation) = self.evaluate_animation(cx, prepared, &plan, &draws)?;
        if plan.pt_active {
            // 光追直接消费原始网格。保留已上传的层次，切回光栅时沿用。
            self.gpu.as_mut()?.hierarchy.suspend(&self.frame, self.geometry_budget, &self.scene);
        } else {
            self.encode_hierarchy(cx, prepared, &plan, &draws, &uploads, timer, false);
        }
        let hybrid = self.trace_hybrid(cx, prepared, &plan, &draws, ui_textures_changed, timer);
        self.upload_ext_frame(cx, &plan, hybrid, motion_rebind);
        self.upload_tonemap(cx, prepared, &plan, draws.rebind_tonemap);

        if !self.encode_scene(cx, prepared, &plan, &draws, gpu_cull_active, timer) {
            return None;
        }
        self.gpu.as_ref()?.targets.as_ref()?;
        self.encode_finish(cx, prepared, &plan, &draws, animation.evaluated_joints, timer);
        Some(EncodedFrame {
            plan,
            draws,
            path_trace,
            hybrid_needs_more: hybrid.needs_more,
            animation,
            gpu_cull_active,
            prepare_ms,
            resources_ms,
            batches_ms,
        })
    }

    /// 拿出各通道的计时器和几帧采样一次；第一次要用时才探测设备支不支持
    fn take_pass_timer(&mut self, cx: &GpuFrameContext<'_>, adaptive: bool) -> (Option<gpu_timer::PassGpuTimer>, u32) {
        let Self { stats, pass_timer, pass_timer_probed, .. } = self;
        let interval = if adaptive {
            1
        } else {
            stats.as_ref().map_or(0, |s| s.timing_interval.unwrap_or(1))
        };
        if interval == 0 && *pass_timer_probed {
            *pass_timer = None;
            *pass_timer_probed = false;
        }
        if interval != 0 && !*pass_timer_probed {
            *pass_timer = gpu_timer::PassGpuTimer::try_new(cx.device, cx.queue);
            *pass_timer_probed = true;
        }
        (pass_timer.take(), interval)
    }

    /// 运行中切换抗锯齿导致采样数改变时，重建依赖采样数的目标与管线
    fn rebuild_for_sample_count(&mut self, cx: &GpuFrameContext<'_>, prepared: &PreparedFrame) {
        let Self { gpu, gpu_culler, .. } = self;
        let Some(gpu) = gpu.as_mut() else { return };
        let &PreparedFrame { aa, target_format, .. } = prepared;
        let desired_samples = resolve_sample_count(cx.adapter, gpu.depth_format, aa);
        if gpu.sample_count != desired_samples {
            if let Some(c) = gpu_culler.as_mut() {
                c.invalidate_hiz();
            }
            gpu.sample_count = desired_samples;
            gpu.pbr.set_sample_count(desired_samples);
            gpu.aux = AuxPipelines::new(cx.device, &gpu.frame_bgl, desired_samples, gpu.depth_format);
            gpu.wire = None;
            gpu.clip_cap = None;
            gpu.shapes = None;
            gpu.post = None;
            #[cfg(feature = "reflections")]
            {
                gpu.ssr = None;
            }
            gpu.wboit = None;
            gpu.tonemap = TonemapPass::new(cx.device, target_format, desired_samples);
            gpu.outline = None;
            gpu.targets = None;
            gpu.tonemap_bg = None;
            #[cfg(feature = "raytracing")]
            if let Some(pt) = gpu.raytrace.as_mut() {
                pt.ensure_blit_sample_count(cx.device, desired_samples, gpu.depth_format);
            }
        }
    }

    /// 推进流式预算与后台重载（按本帧相机视锥与距离做 LRU 降级和按需恢复），再捕获场景与同步资源。
    /// 返回这一帧的上传额度，和界面纹理换过没有
    fn sync_frame_resources(&mut self, cx: &mut GpuFrameContext<'_>, prepared: &mut PreparedFrame) -> Option<(Arc<FrameUploads>, bool)> {
        let initial_changes = prepared.initial_changes.take();
        let staging = self.preparation.staging;
        let watch = self.watch;
        let Self { gpu, frame, scene, .. } = self;
        let gpu = gpu.as_mut()?;
        let &PreparedFrame { camera, want_cpu_meshes, ref pre_frustum, .. } = &*prepared;
        gpu.geometry.retire(&mut gpu.meshes);
        // 首帧已经为环境初始化捕获一次，所有资源只共用一次上传额度。
        let changes = initial_changes.unwrap_or_else(|| {
            if !staging {
                scene.tick_streaming(&camera, pre_frustum, cx.gpu_id, watch.map(|token| (token, cx.time)));
            }
            frame.capture(
                scene,
                |id| gpu.meshes.get(&id).is_none_or(|m| m.wire_index_buf.is_none()),
                want_cpu_meshes,
            )
        });
        #[cfg(feature = "raytracing")]
        if !prepared.want_pt && prepared.hw_ray_query_ok && frame.environment.ray_traced.has_enabled_effects() {
            frame.ensure_cpu_meshes(scene);
        }
        let uploads = {
            let mut stream = crate::lock(&scene.shared.streaming);
            let budget = stream.upload_budget;
            let stamp = watch.map(|_| (cx.gpu_id, cx.time));
            let jobs = stream.upload_job_budget;
            stream.uploads.begin(stamp, budget, jobs)
        };
        resources::sync_resources(gpu, cx, scene, changes, &uploads);
        let ui_textures_changed = !staging && resources::sync_ui_textures(gpu, cx, &frame.ui_textures);
        Some((uploads, ui_textures_changed))
    }

    /// 按这一帧的分辨率备好渲染目标和环境贴图
    fn prepare_targets(&mut self, cx: &GpuFrameContext<'_>, prepared: &PreparedFrame) -> Option<TargetPlan> {
        let Self { gpu, frame, resize_settle, gpu_culler, .. } = self;
        let gpu = gpu.as_mut()?;
        let &PreparedFrame { seconds, want_pt, aa, target_format, .. } = prepared;
        gpu.tonemap.ensure_target_format(cx.device, target_format);
        // 渲染分辨率：平时就是目标的尺寸；连续改尺寸时（拖停靠布局的分隔条、拖窗口边）沿用现有的渲染目标，
        // 投影按新的宽高比算、色调映射时拉到新尺寸（画面不变形，只是这几帧略糊），停下来以后按准确尺寸重建、补画一帧
        let current = gpu.targets.as_ref().map(|t| t.size);
        let render_size = gpu.resize.render_size(cx.size, current, seconds, *resize_settle);
        let want_motion_target = !want_pt && aa == Antialiasing::Taa;
        let targets_rebuilt = ensure_frame_targets(gpu, cx.device, render_size, want_pt, want_motion_target);
        if targets_rebuilt && let Some(c) = gpu_culler.as_mut() {
            c.invalidate_hiz();
        }
        let mut rebind_frame = targets_rebuilt;
        if gpu.env_version != frame.env_version {
            gpu.ibl.rebuild_environment(cx.device, cx.queue, &frame.environment);
            gpu.env_version = frame.env_version;
            rebind_frame = true;
        }
        Some(TargetPlan { render_size, rebuilt: targets_rebuilt, rebind_frame })
    }

    /// 几何层次的调度：选这一帧画哪一级
    fn encode_hierarchy(
        &mut self,
        cx: &mut GpuFrameContext<'_>,
        prepared: &PreparedFrame,
        plan: &FramePlan,
        draws: &FrameDraws,
        uploads: &FrameUploads,
        timer: &mut FramePassRecorder<'_>,
        staging: bool,
    ) {
        let capture = !staging && self.stats.is_some();
        let Self { gpu: Some(gpu), frame, scene, geometry_budget, .. } = self else { return };
        hierarchy::encode(
            gpu,
            frame,
            &draws.batches,
            scene,
            cx,
            &prepared.camera,
            &plan.frustum,
            plan.render_size[1],
            *geometry_budget,
            uploads,
            draws.hierarchy_support.as_ref(),
            timer,
            capture,
            staging,
        );
    }

    /// 预热：把这一帧要用的管线都建好，不画
    fn finish_staging(
        &mut self,
        cx: &mut GpuFrameContext<'_>,
        prepared: &PreparedFrame,
        plan: &FramePlan,
        draws: &FrameDraws,
        uploads: &FrameUploads,
        timer: &mut FramePassRecorder<'_>,
    ) {
        self.encode_hierarchy(cx, prepared, plan, draws, uploads, timer, true);
        let Self { gpu: Some(gpu), gpu_culler, .. } = self else { return };
        #[cfg(feature = "animation")]
        if !draws.batches.animations.is_empty() {
            gpu.animator.prepare(cx.device);
        }
        prepare::finish(gpu, cx, &draws.batches, gpu_culler.as_mut(), plan.want_outline, plan.rt_hw_active);
    }

    /// 传上一帧的变换（开了 TAA 时），在 GPU 上算骨骼姿态。返回扩展帧的绑定组要不要重建
    fn evaluate_animation(
        &mut self,
        cx: &mut GpuFrameContext<'_>,
        prepared: &PreparedFrame,
        plan: &FramePlan,
        draws: &FrameDraws,
    ) -> Option<(bool, AnimationReport)> {
        let gpu = self.gpu.as_mut()?;
        let batches = &draws.batches;
        let motion_rebind = plan.taa_active && gpu.ext_frame.as_mut().is_some_and(|ext| ext.upload_prev_buffers(cx, batches));
        #[cfg(feature = "animation")]
        let report = {
            let history = gpu.ext_frame.as_ref().filter(|_| plan.taa_active).map(|ext| &ext.prev_skin_buf);
            gpu.animator.evaluate(cx, &batches.animations, &gpu.skin_buf, history, prepared.seconds);
            AnimationReport { active: gpu.animator.continuous, evaluated_joints: gpu.animator.evaluated, upload_bytes: gpu.animator.uploaded }
        };
        #[cfg(not(feature = "animation"))]
        let report = {
            let _ = prepared;
            AnimationReport::default()
        };
        Some((motion_rebind, report))
    }
}
