//! 画场景的各个通道：阴影、不透明、半透明、时间抗锯齿、后处理、色调映射、轮廓，以及夹在中间的自定义通道。

use super::*;

#[cfg(feature = "raytracing")]
fn gbuffer_normal(gpu: &GpuState, rt_hw_active: bool) -> Option<&wgpu::TextureView> {
    gpu.hybrid_rt.as_ref().filter(|_| rt_hw_active).and_then(|h| h.normal_view())
}
#[cfg(not(feature = "raytracing"))]
fn gbuffer_normal(_gpu: &GpuState, _rt_hw_active: bool) -> Option<&wgpu::TextureView> {
    None
}

/// 自定义通道画到 HDR 目标上时的参数
fn hdr_target<'a>(
    stage: CustomPassStage,
    gpu: &'a GpuState,
    targets: &'a FrameTargets,
    plan: &FramePlan,
    camera: Camera3D,
    motion_view: Option<&'a wgpu::TextureView>,
) -> passes::PassTarget<'a> {
    passes::PassTarget {
        stage,
        size: targets.size,
        color_view: &targets.hdr_resolved_view,
        color_format: HDR_FORMAT,
        hdr_view: &targets.hdr_resolved_view,
        depth_view: if gpu.sample_count == 1 { Some(&targets.depth_view) } else { None },
        depth_sample_view: &targets.depth_sample_view,
        normal_view: gbuffer_normal(gpu, plan.rt_hw_active),
        motion_view,
        camera,
        view_proj: plan.view_proj,
    }
}

/// 屏幕空间反射；没单独开时用混合光追退回来的参数
#[cfg(feature = "reflections")]
fn encode_reflections(
    cx: &mut GpuFrameContext<'_>,
    gpu: &GpuState,
    env: &crate::light::Environment3D,
    prepared: &PreparedFrame,
    plan: &FramePlan,
    draws: &FrameDraws,
    timer: &mut FramePassRecorder<'_>,
) {
    let Some(ssr) = gpu.ssr.as_ref() else { return };
    let ssr_opts = if env.ssr.enabled && env.ssr.intensity > 1e-4 {
        env.ssr
    } else {
        crate::light::SsrOptions {
            enabled: true,
            intensity: env.ray_traced.reflection_intensity,
            max_roughness: env.ray_traced.reflection_max_roughness,
            ..crate::light::SsrOptions::default()
        }
    };
    ssr.encode(
        cx.queue,
        cx.encoder,
        &gpu.frame_bind_group,
        &gpu.instance_buf,
        &gpu.meshes,
        &gpu.materials,
        &gpu.node_morphs,
        &draws.batches.opaque,
        prepared.camera.position,
        plan.view_proj,
        plan.inv_view_proj,
        ssr_opts,
        timer,
    );
}

impl Renderer3D {
    /// 这一阶段有没有自定义通道（路径追踪的画面不停在这两个中间阶段）
    fn has_stage(&self, plan: &FramePlan, stage: CustomPassStage) -> bool {
        !plan.pt_active && passes::has_custom_passes(&self.frame.custom_passes, &self.passes, stage)
    }

    /// 场景本身：路径追踪的合成，或者光栅的阴影、不透明、半透明。`false`：渲染目标没建好，这一帧到此为止
    pub(super) fn encode_scene(
        &mut self,
        cx: &mut GpuFrameContext<'_>,
        prepared: &PreparedFrame,
        plan: &FramePlan,
        draws: &FrameDraws,
        gpu_cull_active: bool,
        timer: &mut FramePassRecorder<'_>,
    ) -> bool {
        #[cfg(feature = "raytracing")]
        if plan.pt_active {
            let Self { gpu: Some(gpu), frame, .. } = self else { return false };
            let (Some(targets), Some(pt)) = (gpu.targets.as_ref(), gpu.raytrace.as_ref()) else { return false };
            let look = passes::SceneLook::new(&frame.environment.backdrop, draws.inputs.grid, frame.shading, false, false, false, false);
            passes::encode_path_trace_overlay_pass(gpu, targets, cx, pt, &draws.shape_batches, &look, timer);
            return true;
        }
        if gpu_cull_active {
            self.encode_culled_scene(cx, prepared, plan, draws, timer)
        } else {
            self.encode_batched_scene(cx, prepared, plan, draws, timer)
        }
    }

    /// GPU 剔除后的场景：间接绘制，遮挡剔除夹在两遍不透明之间
    fn encode_culled_scene(
        &mut self,
        cx: &mut GpuFrameContext<'_>,
        prepared: &PreparedFrame,
        plan: &FramePlan,
        draws: &FrameDraws,
        timer: &mut FramePassRecorder<'_>,
    ) -> bool {
        let has_after_depth_prepass = self.has_stage(plan, CustomPassStage::AfterDepthPrepass);
        let has_after_opaque = self.has_stage(plan, CustomPassStage::AfterOpaque);
        let camera = prepared.camera;
        let FrameDraws { batches, shape_batches, inputs, .. } = draws;
        let Self { gpu: Some(gpu), gpu_culler: Some(culler), frame, scene, passes, occlusion_culling_enabled, pending_cull_rb_slot, .. } = self else {
            return false;
        };
        if !plan.use_rt_shadows {
            passes::encode_shadow_passes_gpu(gpu, culler, cx, batches, inputs.dir_shadows, &inputs.cascades, &inputs.clustered, plan.clip_active, timer);
        }
        let Some(targets) = gpu.targets.as_ref() else { return false };
        if has_after_depth_prepass {
            passes::encode_clear_targets_pass(targets, cx, false);
            let target = hdr_target(CustomPassStage::AfterDepthPrepass, gpu, targets, plan, camera, None);
            passes::run_custom_passes(scene, &frame.custom_passes, passes, cx, &target, timer);
        }
        let look = passes::SceneLook::new(&frame.environment.backdrop, inputs.grid, frame.shading, inputs.dir_shadows, false, false, plan.wboit_active);
        let (rb_slot, need_transparent) = passes::encode_opaque_passes_gpu(
            gpu,
            culler,
            targets,
            cx,
            batches,
            shape_batches,
            &look,
            camera,
            plan.view,
            plan.proj,
            &plan.frustum,
            *occlusion_culling_enabled,
            has_after_depth_prepass,
            has_after_opaque,
            timer,
        );
        *pending_cull_rb_slot = rb_slot;
        if has_after_opaque {
            let target = hdr_target(CustomPassStage::AfterOpaque, gpu, targets, plan, camera, None);
            passes::run_custom_passes(scene, &frame.custom_passes, passes, cx, &target, timer);
        }
        if need_transparent {
            passes::encode_transparent_passes(gpu, targets, cx, batches, shape_batches, &look, timer);
        }
        true
    }

    /// CPU 分好批的场景
    fn encode_batched_scene(
        &mut self,
        cx: &mut GpuFrameContext<'_>,
        prepared: &PreparedFrame,
        plan: &FramePlan,
        draws: &FrameDraws,
        timer: &mut FramePassRecorder<'_>,
    ) -> bool {
        let has_after_depth_prepass = self.has_stage(plan, CustomPassStage::AfterDepthPrepass);
        let has_after_opaque = self.has_stage(plan, CustomPassStage::AfterOpaque);
        let camera = prepared.camera;
        let FrameDraws { batches, shape_batches, inputs, .. } = draws;
        let Self { gpu: Some(gpu), frame, scene, passes, .. } = self else { return false };
        if !plan.use_rt_shadows {
            passes::encode_shadow_passes(gpu, cx, batches, inputs.dir_shadows, &inputs.clustered, plan.clip_active, timer);
        }
        let Some(targets) = gpu.targets.as_ref() else { return false };
        let motion_view = targets.motion_view.as_ref();
        if has_after_depth_prepass {
            passes::encode_clear_targets_pass(targets, cx, plan.taa_active);
            let target = hdr_target(CustomPassStage::AfterDepthPrepass, gpu, targets, plan, camera, motion_view);
            passes::run_custom_passes(scene, &frame.custom_passes, passes, cx, &target, timer);
        }
        let look = passes::SceneLook::new(
            &frame.environment.backdrop,
            inputs.grid,
            frame.shading,
            inputs.dir_shadows,
            plan.taa_active,
            plan.rt_hw_active,
            plan.wboit_active,
        );
        let need_transparent = passes::encode_opaque_passes(
            gpu,
            targets,
            cx,
            batches,
            shape_batches,
            &inputs.cap_offsets,
            &look,
            has_after_depth_prepass,
            has_after_opaque,
            timer,
        );
        if has_after_opaque {
            let target = hdr_target(CustomPassStage::AfterOpaque, gpu, targets, plan, camera, motion_view);
            passes::run_custom_passes(scene, &frame.custom_passes, passes, cx, &target, timer);
        }
        if need_transparent {
            passes::encode_transparent_passes(gpu, targets, cx, batches, shape_batches, &look, timer);
        }
        true
    }

    /// 在 HDR 目标上跑这一阶段的自定义通道
    fn run_hdr_stage(
        &mut self,
        stage: CustomPassStage,
        cx: &mut GpuFrameContext<'_>,
        prepared: &PreparedFrame,
        plan: &FramePlan,
        timer: &mut FramePassRecorder<'_>,
    ) {
        let Self { gpu: Some(gpu), frame, scene, passes, .. } = self else { return };
        let Some(targets) = gpu.targets.as_ref() else { return };
        let target = hdr_target(stage, gpu, targets, plan, prepared.camera, targets.motion_view.as_ref());
        passes::run_custom_passes(scene, &frame.custom_passes, passes, cx, &target, timer);
    }

    /// 时间抗锯齿解析：在色调映射之前执行；线框与最顶层线/点在解析之后叠画，保持清晰不糊
    fn resolve_taa(
        &mut self,
        cx: &mut GpuFrameContext<'_>,
        prepared: &PreparedFrame,
        plan: &FramePlan,
        draws: &FrameDraws,
        evaluated_joints: u64,
        timer: &mut FramePassRecorder<'_>,
    ) {
        let Self { gpu, frame, motion_history, .. } = self;
        let Some(gpu) = gpu.as_mut() else { return };
        let &PreparedFrame { seconds, camera, .. } = prepared;
        let &FramePlan { targets_rebuilt, unjittered_view_proj, taa_stationary, taa_history_valid, .. } = plan;
        if let (Some(taa_pass), Some(targets)) = (gpu.taa.as_mut(), gpu.targets.as_ref())
            && let Some(mv) = &targets.motion_view
        {
            let rebuilt = taa_pass.ensure_targets(
                cx.device,
                targets.size,
                &targets.hdr_resolved_view,
                mv,
                &targets.depth_sample_view,
                targets_rebuilt,
            );
            let hist_ok = taa_history_valid && !rebuilt;
            // 角色姿态和虚拟几何异步推进时场景版本可能没变，不能继续静帧累积。
            let dynamic = evaluated_joints != 0 || gpu.geometry.stats.uploaded_bytes != 0 || gpu.geometry.stats.hierarchy_upload_bytes != 0;
            if dynamic { motion_history.stationary_frames = 0; }
            taa_pass.encode(
                cx.queue,
                cx.encoder,
                &targets.hdr_resolved,
                hist_ok,
                taa_stationary && !dynamic,
                motion_history.stationary_frames,
                timer,
            );
        }
        if let Some(targets) = gpu.targets.as_ref() {
            passes::encode_post_taa_overlays_pass(gpu, targets, cx, &draws.batches, &draws.shape_batches, frame.shading, timer);
        }
        motion_history.end_frame(camera, unjittered_view_proj, seconds);
    }

    /// 环境光遮蔽、屏幕空间反射、泛光：写到各自的目标，色调映射时合成
    fn encode_post(
        &mut self,
        cx: &mut GpuFrameContext<'_>,
        prepared: &PreparedFrame,
        plan: &FramePlan,
        draws: &FrameDraws,
        timer: &mut FramePassRecorder<'_>,
    ) {
        let Self { gpu, frame, .. } = self;
        let Some(gpu) = gpu.as_mut() else { return };
        let &FramePlan { view_proj, inv_view_proj, allow_ssao, allow_bloom, .. } = plan;
        let env = &frame.environment;
        let Some(targets) = gpu.targets.as_ref() else { return };
        if allow_ssao
            && let (Some(post), Some(post_targets)) = (gpu.post.as_ref(), targets.post.as_ref())
        {
            post.encode_ssao(cx.queue, cx.encoder, post_targets, view_proj, inv_view_proj, ssao_options(env), timer);
        }
        #[cfg(feature = "reflections")]
        if plan.allow_ssr {
            encode_reflections(cx, gpu, env, prepared, plan, draws, timer);
        }
        #[cfg(not(feature = "reflections"))]
        let _ = (prepared, draws);
        if allow_bloom
            && let (Some(post), Some(post_targets)) = (gpu.post.as_ref(), targets.post.as_ref())
        {
            post.encode_bloom(cx.queue, cx.encoder, post_targets, env.bloom, timer);
        }
    }

    /// 色调映射到目标上
    fn encode_tonemap(&mut self, cx: &mut GpuFrameContext<'_>, timer: &mut FramePassRecorder<'_>) {
        let Self { gpu, .. } = self;
        let Some(gpu) = gpu.as_mut() else { return };
        let ts = timer.render_pass_writes("后处理");
        let mut pass = cx.encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("scene3d.tonemap_pass"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: cx.target_view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT), store: wgpu::StoreOp::Store },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: ts,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        pass.set_pipeline(&gpu.tonemap.pipeline);
        if let Some(bg) = &gpu.tonemap_bg {
            pass.set_bind_group(0, bg, &[]);
        }
        pass.draw(0..3, 0..1);
    }

    /// 选中与悬停的轮廓：用没抖动的矩阵，保持静止清晰
    fn encode_outline(
        &mut self,
        cx: &mut GpuFrameContext<'_>,
        prepared: &PreparedFrame,
        plan: &FramePlan,
        draws: &FrameDraws,
        timer: &mut FramePassRecorder<'_>,
    ) {
        let Self { gpu, frame, .. } = self;
        let Some(gpu) = gpu.as_mut() else { return };
        let &PreparedFrame { scale, target_format, .. } = prepared;
        let &FramePlan { unjittered_view_proj, .. } = plan;
        let GpuState {
            outline,
            targets: Some(targets),
            instance_buf,
            skin_buf,
            meshes,
            node_morphs,
            sample_count,
            ..
        } = gpu
        else {
            return;
        };
        let pass = outline.get_or_insert_with(|| outline::OutlinePass::new(cx.device, target_format, *sample_count));
        pass.ensure_target_format(cx.device, target_format);
        let batch_slices: [&[DrawBatch]; 3] = [&draws.batches.opaque, &draws.batches.transmission, &draws.batches.blend];
        pass.encode(
            cx.device,
            cx.queue,
            cx.encoder,
            cx.target_view,
            cx.size,
            &targets.depth_sample_view,
            targets.size,
            scale,
            unjittered_view_proj,
            frame.selection_style,
            &frame.clip_planes,
            instance_buf,
            skin_buf,
            meshes,
            node_morphs,
            &batch_slices,
            timer,
        );
    }

    /// 色调映射之后的自定义通道（变换手柄等），直接画在目标上
    fn run_after_tonemap(&mut self, cx: &mut GpuFrameContext<'_>, prepared: &PreparedFrame, plan: &FramePlan, timer: &mut FramePassRecorder<'_>) {
        let Self { gpu, frame, scene, passes, .. } = self;
        let Some(gpu) = gpu.as_mut() else { return };
        let &PreparedFrame { camera, target_format, .. } = prepared;
        let &FramePlan { unjittered_view_proj, .. } = plan;
        if let Some(targets) = gpu.targets.as_ref() {
            let after_tonemap = passes::PassTarget {
                stage: CustomPassStage::AfterTonemap,
                size: cx.size,
                color_view: cx.target_view,
                color_format: target_format,
                hdr_view: &targets.hdr_resolved_view,
                depth_view: None,
                depth_sample_view: &targets.depth_sample_view,
                normal_view: gbuffer_normal(gpu, plan.rt_hw_active),
                motion_view: targets.motion_view.as_ref(),
                camera,
                view_proj: unjittered_view_proj,
            };
            passes::run_custom_passes(scene, &frame.custom_passes, passes, cx, &after_tonemap, timer);
        }
    }

    /// 场景画完之后到出图：TAA、后处理、色调映射、轮廓，每一段之间都留给自定义通道
    pub(super) fn encode_finish(
        &mut self,
        cx: &mut GpuFrameContext<'_>,
        prepared: &PreparedFrame,
        plan: &FramePlan,
        draws: &FrameDraws,
        evaluated_joints: u64,
        timer: &mut FramePassRecorder<'_>,
    ) {
        self.run_hdr_stage(CustomPassStage::AfterTransparent, cx, prepared, plan, timer);
        if plan.taa_active {
            self.resolve_taa(cx, prepared, plan, draws, evaluated_joints, timer);
        }
        self.run_hdr_stage(CustomPassStage::AfterGeometry, cx, prepared, plan, timer);
        self.encode_post(cx, prepared, plan, draws, timer);
        self.run_hdr_stage(CustomPassStage::BeforeTonemap, cx, prepared, plan, timer);
        self.encode_tonemap(cx, timer);
        // 轮廓在变换手柄（AfterTonemap）之前叠加
        if plan.want_outline && draws.batches.has_outline {
            self.encode_outline(cx, prepared, plan, draws, timer);
        }
        self.run_after_tonemap(cx, prepared, plan, timer);
    }
}
