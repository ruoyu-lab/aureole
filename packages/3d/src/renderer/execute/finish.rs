//! 编码之后：按像素拾取、要不要接着出帧、这一帧的统计。

use super::*;

/// 编码完一帧以后，收尾要用的东西
pub(super) struct EncodedFrame {
    pub(super) plan: FramePlan,
    pub(super) draws: FrameDraws,
    pub(super) path_trace: path_trace::PathTraceReport,
    pub(super) hybrid_needs_more: bool,
    pub(super) animation: AnimationReport,
    pub(super) gpu_cull_active: bool,
    pub(super) prepare_ms: f32,
    pub(super) resources_ms: f32,
    pub(super) batches_ms: f32,
}

/// 骨骼动画这一帧在 GPU 上算了多少
#[derive(Clone, Copy, Default)]
pub(super) struct AnimationReport {
    pub(super) active: bool,
    pub(super) evaluated_joints: u64,
    pub(super) upload_bytes: u64,
}

/// GPU 剔除那部分画了多少
#[derive(Default)]
struct CulledCounts {
    draws: u32,
    instances: u32,
    triangles: u32,
    frustum_culled: u32,
    occlusion_culled: u32,
}

impl Renderer3D {
    /// 按像素拾取：这一帧排上 ID 通道和回读，结果到了的交出去（不等 GPU）。`false`：拾取的管线没建好，这一帧不再收尾
    pub(super) fn submit_picks(&mut self, cx: &mut GpuFrameContext<'_>, prepared: &PreparedFrame, plan: &FramePlan, draws: &FrameDraws) -> bool {
        let Self { gpu, frame, pick_queue, readbacks, .. } = self;
        let Some(gpu) = gpu.as_mut() else { return false };
        let &PreparedFrame { seconds, .. } = prepared;
        let &FramePlan { unjittered_view_proj, .. } = plan;
        if let Some(pick_queue) = pick_queue {
            let queries = pick_queue.drain_pending();
            if !queries.is_empty() {
                let batch_slices: [&[DrawBatch]; 3] = [&draws.batches.opaque, &draws.batches.transmission, &draws.batches.blend];
                let Some(pick_pass) = gpu.pick_pass.as_mut() else { return false };
                let (done, pending) = pick_pass.submit_queries(
                    cx,
                    unjittered_view_proj,
                    seconds,
                    &frame.clip_planes,
                    &gpu.mat_bgl,
                    &gpu.instance_buf,
                    &gpu.skin_buf,
                    &gpu.meshes,
                    &gpu.materials,
                    &gpu.pbr,
                    gpu.zero_custom.as_ref(),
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
        true
    }

    /// 更新连续出帧的状态：相机滑行、动画/粒子、未完成拾取、尺寸未稳定、路径追踪或 TAA/混合光追静止收敛期间保持连续，都停下后释放
    pub(super) fn update_continuous(&mut self, cx: &GpuFrameContext<'_>, prepared: &PreparedFrame, done: &EncodedFrame) {
        let Self { gpu, warmup, scene, pick_queue, readbacks, damping_handle, motion_history, camera: camera_ctrl, .. } = self;
        let Some(gpu) = gpu.as_mut() else { return };
        let &PreparedFrame { any_driver_active, cam_rev, .. } = prepared;
        let &FramePlan { render_size, taa_active, .. } = &done.plan;
        if let Some(handle) = damping_handle {
            let taa_needs_more = taa_active && motion_history.needs_more_frames();
            let need_continuous = camera_ctrl.is_settling()
                || any_driver_active
                || !readbacks.is_empty()
                || pick_queue.as_ref().is_some_and(GpuPickQueue::has_pending)
                || render_size != cx.size
                || done.path_trace.needs_more
                || taa_needs_more
                || done.hybrid_needs_more
                || !warmup.is_empty() || gpu.pbr.compiling()
                || done.animation.active
                || gpu.geometry.stats.pending_pages>0
                || scene.has_pending_streaming();
            if need_continuous {
                handle.set_continuous(true);
            } else if camera_ctrl.revision() == cam_rev {
                // 只在没有新输入写进相机时放掉，不吞掉正在进行的拖动
                handle.set_continuous(false);
            }
        }
    }

    /// 这一帧的统计
    pub(super) fn record_stats(&mut self, cx: &GpuFrameContext<'_>, prepared: &PreparedFrame, done: &EncodedFrame, cpu_timer: &mut cpu_timer::Timer) {
        let EncodedFrame { plan, draws, path_trace, animation, gpu_cull_active, .. } = done;
        let gpu_cull_active = *gpu_cull_active;
        let batches = &draws.batches;
        let &FramePlan { pt_active, taa_active, transparency_layers, rt_fallback, use_rt_shadows, use_rt_ao, use_rt_refl, .. } = plan;
        let clustered = &draws.inputs.clustered;
        let Self { gpu, preparation, frame_id, frame, stats, gpu_culler, last_extra_instances, last_extra_triangles, pass_timer, .. } = self;
        let Some(gpu) = gpu.as_mut() else { return };
        let &PreparedFrame { tier, .. } = prepared;
        if cx.dt > 1e-4 && cx.dt < 0.25 {
            gpu.smoothed_dt = if gpu.smoothed_dt <= 1e-5 { cx.dt } else { gpu.smoothed_dt * 0.88 + cx.dt * 0.12 };
        }
        let Some(stats) = stats else { return };
        let frame_ms = if gpu.smoothed_dt > 1e-5 { gpu.smoothed_dt * 1000.0 } else { 0.0 };
        let fps = if gpu.smoothed_dt > 1e-5 { (1.0 / gpu.smoothed_dt).min(999.0) } else { 0.0 };
        let (mut draw_calls, mut triangles, mut submitted) = (0u32, 0u32, 0u64);
        for b in batches.opaque.iter().chain(&batches.transmission).chain(&batches.blend) {
            draw_calls += 1;
            submitted += u64::from(b.instance_count);
            if let Some(gm) = gpu.meshes.get(&b.mesh) {
                triangles = triangles.saturating_add((gm.index_count / 3).saturating_mul(b.instance_count));
            }
        }
        let mut instances = submitted.saturating_sub(gpu.geometry.extra_instances).min(u64::from(u32::MAX)) as u32;
        *last_extra_instances = instances;
        triangles = triangles.saturating_sub(gpu.hierarchy.source_triangles.min(u64::from(u32::MAX)) as u32)
            .saturating_add(gpu.geometry.stats.scheduled_triangles);
        *last_extra_triangles = triangles;
        let culled = gpu_culler.as_ref().filter(|_| gpu_cull_active).map(culled_counts).unwrap_or_default();
        draw_calls += culled.draws;
        instances = instances.saturating_add(culled.instances);
        triangles = triangles.saturating_add(culled.triangles);
        stats.update(RenderStats3D {
            geometry: gpu.geometry.stats,
            #[cfg(feature = "raytracing")]
            ray_geometry: gpu.rt_accel.as_ref().filter(|_| prepared.pt_options.is_some() || plan.rt_hw_active).map_or_else(Default::default, |rt| rt.pool.stats),
            evaluated_joints: animation.evaluated_joints,
            animation_upload_bytes: animation.upload_bytes,
            rejected_animations:batches.rejected_animations,
            quality_tier: tier,
            pipelines_pending: false,
            pipeline_preparations: preparation.completed,
            transparency_layers: if batches.blend.is_empty() { 0 } else { transparency_layers },
            refraction_layers: if pt_active { 0 } else { gpu.glass.as_ref().map_or(batches.transmission_ends.len(), |d| d.layers) },
            per_pixel_refraction: gpu.glass.is_some(),
            fps,
            frame_ms,
            cpu: CpuTimings3D {
                prepare: done.prepare_ms,
                resources: done.resources_ms,
                batches: done.batches_ms,
                encode: cpu_timer.split(),
            },
            draw_calls,
            triangles,
            instances,
            visible_nodes: draw_calls.saturating_sub(gpu.geometry.extra_draws),
            culled_nodes: batches.culled.saturating_add(culled.frustum_culled).saturating_add(culled.occlusion_culled),
            active_lights: if pt_active { (frame.point_lights.len() + frame.spot_lights.len()) as u32 } else { clustered.active_lights },
            local_shadow_casters: if use_rt_shadows { 0 } else { clustered.local_shadow_casters },
            resolution: cx.size,
            render_resolution: path_trace.render_size,
            path_trace_samples: path_trace.samples,
            path_trace_target: path_trace.target,
            path_trace_hardware: path_trace.hardware,
            path_trace_software: path_trace.software,
            path_trace_converged_ratio: path_trace.converged_ratio,
            path_trace_avg_samples: path_trace.avg_samples,
            ray_traced_shadows: use_rt_shadows,
            ray_traced_ao: use_rt_ao,
            ray_traced_reflections: use_rt_refl,
            ray_traced_fallback: rt_fallback,
            gpu_culling: gpu_cull_active,
            gpu_drawn_instances: culled.instances,
            gpu_drawn_triangles: culled.triangles,
            gpu_frustum_culled: culled.frustum_culled,
            gpu_skipped_pages: gpu_culler.as_ref().filter(|_| gpu_cull_active).map_or(0, |c| c.last_stats.skipped_pages),
            resident_instances: if pt_active { 0 } else { batches.resident_slots() },
            resident_upload_bytes: if pt_active { 0 } else {
                gpu.resident.bytes + gpu.ext_frame.as_ref().filter(|_| taa_active).map_or(0, |ext| ext.resident.bytes)
            },
            gpu_dense_pages: gpu_culler.as_ref().filter(|_| gpu_cull_active).map_or(0, |c| c.last_stats.dense_pages),
            gpu_occlusion_culled: culled.occlusion_culled,
            frame_id: *frame_id,
            pass_frame_id: pass_timer.as_ref().and_then(|t| t.last_frame()),
            gpu_span_ms: pass_timer.as_ref().and_then(|t| t.span_ms()),
            pass_timings: pass_timer.as_ref().map_or_else(Vec::new, gpu_timer::PassGpuTimer::last_timings),
        });
    }
}

/// 统计还没读回来时用提交的数量估计
fn culled_counts(culler: &gpu_cull::GpuCuller) -> CulledCounts {
    let s = culler.last_stats;
    let (instances, triangles) =
        if culler.has_readback { (s.drawn_instances, s.drawn_triangles) } else { (culler.instance_count(), culler.total_src_triangles) };
    CulledCounts {
        draws: culler.main_groups.len() as u32,
        instances,
        triangles,
        frustum_culled: s.frustum_culled,
        occlusion_culled: s.occlusion_culled,
    }
}
