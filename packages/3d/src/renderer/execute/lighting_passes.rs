//! 主通道之前的混合光追，和 `@group(2)` 扩展帧数据、色调映射参数的上传。

use super::*;

/// 混合光追这一帧的结果；没开时是初值
#[derive(Clone, Copy)]
pub(super) struct HybridReport {
    local_shadow_indices: [i32; 4],
    rebind_ext: bool,
    pub(super) needs_more: bool,
}

impl HybridReport {
    const OFF: Self = Self { local_shadow_indices: [-1; 4], rebind_ext: false, needs_more: false };
}

/// 环境光遮蔽的参数：没单独开时用混合光追退回来的那一份
pub(super) fn ssao_options(env: &crate::light::Environment3D) -> crate::light::SsaoOptions {
    if env.ssao.enabled && env.ssao.intensity > 1e-4 {
        env.ssao
    } else {
        crate::light::SsaoOptions {
            enabled: true,
            radius: env.ray_traced.ao_radius.clamp(0.1, 4.0),
            intensity: env.ray_traced.ao_intensity.clamp(0.0, 2.5),
            ..crate::light::SsaoOptions::default()
        }
    }
}

impl Renderer3D {
    /// 混合光追的前置通道（没开时只清历史，零开销）
    #[cfg(feature = "raytracing")]
    pub(super) fn trace_hybrid(
        &mut self,
        cx: &mut GpuFrameContext<'_>,
        prepared: &PreparedFrame,
        plan: &FramePlan,
        draws: &FrameDraws,
        ui_textures_changed: bool,
        timer: &mut FramePassRecorder<'_>,
    ) -> HybridReport {
        let Self { gpu, frame, .. } = self;
        let Some(gpu) = gpu.as_mut() else { return HybridReport::OFF };
        let &PreparedFrame { seconds, cam_rev, camera, .. } = prepared;
        let &FramePlan { render_size, view_proj, inv_view_proj, unjittered_view_proj, .. } = plan;
        let env = &frame.environment;
        if !plan.rt_hw_active {
            if let Some(hybrid) = gpu.hybrid_rt.as_mut() {
                hybrid.reset_history();
            }
            return HybridReport::OFF;
        }
        let GpuState {
            rt_accel,
            hybrid_rt,
            frame_bgl,
            mat_bgl,
            frame_bind_group,
            instance_buf,
            local_lights_buf,
            meshes,
            materials,
            textures,
            node_morphs,
            default_white_lin_view,
            ibl,
            ..
        } = gpu;
        if rt_accel.as_ref().is_some_and(|r| !r.is_hardware()) {
            *rt_accel = None;
            *hybrid_rt = None;
        }
        let rt = rt_accel.get_or_insert_with(|| crate::raytrace::SharedRtAccel::new(cx.device, cx.queue, true));
        let hybrid = hybrid_rt.get_or_insert_with(|| hybrid_rt::HybridRayTracer::new(cx.device, frame_bgl, mat_bgl, rt));
        let res = hybrid.encode(
            cx.device,
            cx.queue,
            cx.encoder,
            rt,
            &hybrid_rt::HybridFrameInput {
                frame,
                time: seconds,
                camera,
                cam_rev,
                view_proj,
                inv_view_proj,
                unjittered_view_proj,
                size: render_size,
                frame_bg: frame_bind_group,
                instance_buf,
                local_lights_buf,
                active_local_lights: draws.inputs.clustered.active_lights,
                meshes,
                materials,
                textures,
                node_morphs,
                opaque_batches: &draws.batches.opaque,
                default_white_view: default_white_lin_view,
                ibl,
                ui_textures_changed,
                env,
                dir_light: frame.directional_light,
                point_lights: &frame.point_lights,
                spot_lights: &frame.spot_lights,
            },
            timer,
        );
        HybridReport {
            local_shadow_indices: res.local_shadow_indices,
            rebind_ext: res.rebind_ext,
            needs_more: hybrid.needs_more_frames(),
        }
    }

    #[cfg(not(feature = "raytracing"))]
    pub(super) fn trace_hybrid(
        &mut self,
        _cx: &mut GpuFrameContext<'_>,
        _prepared: &PreparedFrame,
        _plan: &FramePlan,
        _draws: &FrameDraws,
        _ui_textures_changed: bool,
        _timer: &mut FramePassRecorder<'_>,
    ) -> HybridReport {
        HybridReport::OFF
    }

    /// 传运动矢量和混合光追用的扩展帧数据（两样都没开时跳过）
    pub(super) fn upload_ext_frame(&mut self, cx: &GpuFrameContext<'_>, plan: &FramePlan, hybrid: HybridReport, motion_rebind: bool) {
        let Self { gpu, frame, .. } = self;
        let Some(gpu) = gpu.as_mut() else { return };
        let &FramePlan { targets_rebuilt, unjittered_view_proj, prev_view_proj, prev_camera_pos, prev_time, taa_active, rt_hw_active, use_rt_shadows, use_rt_ao, use_rt_refl, .. } = plan;
        let env = &frame.environment;
        if (taa_active || rt_hw_active)
            && let Some(ext) = gpu.ext_frame.as_mut()
        {
            let ext_rebind = hybrid.rebind_ext || targets_rebuilt || motion_rebind;
            let rt_bits = u32::from(use_rt_shadows)
                | (u32::from(use_rt_ao) << 1)
                | (u32::from(use_rt_refl) << 2)
                | (u32::from(taa_active) << 3);
            let ext_bytes = taa::pack_ext_frame_uniform(
                unjittered_view_proj,
                prev_view_proj,
                prev_camera_pos,
                prev_time,
                [rt_bits, 0, 0, 0],
                [
                    env.ray_traced.ao_intensity.clamp(0.0, 4.0),
                    env.ray_traced.reflection_intensity.clamp(0.0, 2.0),
                    env.ray_traced.reflection_max_roughness.clamp(0.04, 0.95),
                    0.0,
                ],
                hybrid.local_shadow_indices,
            );
            cx.queue.write_buffer(&ext.uniform_buf, 0, &ext_bytes);
            if ext_rebind || rt_hw_active {
                #[cfg(feature = "raytracing")]
                let (sh_v, ao_v, rf_v) = match gpu.hybrid_rt.as_ref().filter(|_| rt_hw_active) {
                    Some(h) => (
                        h.shadow_view().unwrap_or(&gpu.default_white_lin_view),
                        h.ao_view().unwrap_or(&gpu.default_white_lin_view),
                        h.refl_view().unwrap_or(&gpu.fallback_black_view),
                    ),
                    None => (&gpu.default_white_lin_view, &gpu.default_white_lin_view, &gpu.fallback_black_view),
                };
                #[cfg(not(feature = "raytracing"))]
                let (sh_v, ao_v, rf_v) = (&gpu.default_white_lin_view, &gpu.default_white_lin_view, &gpu.fallback_black_view);
                ext.rebuild_bind_group(cx.device, sh_v, ao_v, rf_v);
            }
        }
    }

    /// 传色调映射的参数；它的输入换过就重新绑
    pub(super) fn upload_tonemap(&mut self, cx: &GpuFrameContext<'_>, prepared: &PreparedFrame, plan: &FramePlan, rebind_tonemap: bool) {
        let Self { gpu, frame, .. } = self;
        let Some(gpu) = gpu.as_mut() else { return };
        let &PreparedFrame { camera, target_format, .. } = prepared;
        let &FramePlan { render_size, allow_ssao, allow_bloom, allow_ssr, allow_dof, .. } = plan;
        let env = &frame.environment;
        // 色调映射的输入（泛光、环境光遮蔽、屏幕空间反射的结果）变了就重新绑
        #[cfg(feature = "reflections")]
        let ssr_rebuilt = match (gpu.ssr.as_mut(), gpu.targets.as_ref()) {
            (Some(ssr), Some(targets)) => {
                ssr.ensure_targets(cx.device, targets.size, &targets.hdr_resolved_view, &targets.depth_sample_view, allow_ssr, plan.targets_rebuilt)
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
        // 线性 HDR 表面在合成时统一映射到显示器。提前压缩会丢失高光并触发二次映射。
        let mapping = if target_format == HDR_FORMAT { ToneMapping::None } else { env.tone_mapping };
        let tm_mode = match mapping {
            ToneMapping::AgX => 0u32,
            ToneMapping::Aces => 1u32,
            ToneMapping::None => 2u32,
        };
        let (cam_near, ortho_range) = match camera.projection {
            Projection3D::Perspective { near, .. } => (near, None),
            Projection3D::Orthographic { near, far, .. } => (near.abs().max(0.05), Some((near, far))),
        };
        let ssao_opts = ssao_options(env);
        let ssr_intensity = if allow_ssr {
            if env.ssr.enabled && env.ssr.intensity > 1e-4 {
                env.ssr.intensity
            } else {
                env.ray_traced.reflection_intensity.clamp(0.0, 2.0)
            }
        } else {
            0.0
        };
        gpu.tonemap.write_params(
            cx.queue,
            env.exposure.max(0.01),
            tm_mode,
            if allow_bloom { env.bloom.intensity } else { 0.0 },
            if allow_ssao { ssao_opts.intensity } else { 0.0 },
            ssr_intensity,
            if allow_dof { env.dof } else { crate::light::DofOptions::default() },
            env.color_grading,
            cam_near,
            ortho_range,
            render_size,
        );
    }
}
