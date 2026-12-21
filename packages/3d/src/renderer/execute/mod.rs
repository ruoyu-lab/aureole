//! 单帧渲染主执行流程：同步资源、路径追踪或光栅分批、GPU 剔除、混合光追、通道编码、拾取回读与统计回写。

mod frame_prep;

use super::*;
use frame_prep::PreparedFrame;

impl GpuSurfaceRenderer for Renderer3D {
    fn render(&mut self, cx: &mut GpuFrameContext<'_>) {
        let mut cpu_timer = cpu_timer::Timer::new(self.stats.is_some());
        let staging = self.preparation.staging;
        // 渲染线程上推进动画改场景时不再叫这个视口自己（自己连续出帧），同一个场景的别的视口照常叫
        let scene_handle = self.scene.clone();
        let _rendering = scene_handle.rendering_scope(self.watch);

        let Some(PreparedFrame {
            seconds,
            scale,
            any_driver_active,
            cam_rev,
            camera,
            pt_target,
            #[cfg(feature = "raytracing")]
            hw_ray_query_ok,
            #[cfg(feature = "raytracing")]
            pt_options,
            #[cfg(feature = "raytracing")]
            want_hw,
            want_pt,
            want_cpu_meshes,
            adaptive,
            tier,
            glass_layers,
            aa,
            aa_changed,
            transparency_mode,
            target_format,
            pre_frustum,
            initial_changes,
        }) = self.prepare_frame(cx, staging)
        else {
            return;
        };
        #[cfg(feature = "raytracing")]
        let (mut pt_samples, mut pt_target, mut pt_hardware, mut pt_software, mut pt_needs_more, mut pt_conv_ratio, mut pt_avg_samples) =
            (0u32, pt_target, false, false, false, 0.0_f32, 0.0_f32);
        #[cfg(not(feature = "raytracing"))]
        let (pt_samples, pt_hardware, pt_software, pt_needs_more, pt_conv_ratio, pt_avg_samples) =
            (0u32, false, false, false, 0.0_f32, 0.0_f32);
        #[cfg(feature = "raytracing")]
        let Self {
            gpu,
            frame,
            scene,
            camera: camera_ctrl,
            passes,
            pick_queue,
            readbacks,
            stats,
            damping_handle,
            resize_settle,
            motion_history,
            gpu_culling_policy,
            occlusion_culling_enabled,
            force_single_indirect,
            gpu_culler,
            gpu_culler_probed,
            pending_cull_rb_slot,
            last_extra_instances,
            last_extra_triangles,
            pass_timer,
            pass_timer_probed,
            offscreen_mode,
            pt_converged,
            pt_last_target,
            last_pt_cam_rev,
            last_pt_cam_change_time,
            pt_motion,
            pt_debug_flags,
            ..
        } = self;
        #[cfg(not(feature = "raytracing"))]
        let Self {
            gpu,
            frame,
            scene,
            camera: camera_ctrl,
            passes,
            pick_queue,
            readbacks,
            stats,
            damping_handle,
            resize_settle,
            motion_history,
            gpu_culling_policy,
            occlusion_culling_enabled,
            force_single_indirect,
            gpu_culler,
            gpu_culler_probed,
            pending_cull_rb_slot,
            last_extra_instances,
            last_extra_triangles,
            pass_timer,
            pass_timer_probed,
            ..
        } = self;
        let Some(gpu) = gpu.as_mut() else { return };

        self.frame_id = self.frame_id.wrapping_add(1);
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
        let mut timer = match pass_timer.as_mut() {
            Some(t) => t.begin_frame(
                cx.device,
                cx.encoder,
                self.frame_id,
                self.frame_id.wrapping_sub(1).is_multiple_of(u64::from(interval)),
            ),
            None => gpu_timer::FramePassRecorder::disabled(),
        };

        // 运行中切换抗锯齿导致采样数改变时，重建依赖采样数的目标与管线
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

        let prepare_ms = cpu_timer.split();
        // 3. 推进流式预算与后台重载（按本帧相机视锥与距离做 LRU 降级和按需恢复），再捕获场景与同步资源
        gpu.geometry.retire(&mut gpu.meshes);
        // 首帧已经为环境初始化捕获一次，所有资源只共用一次上传额度。
        let changes = initial_changes.unwrap_or_else(|| {
            if !staging {
                scene.tick_streaming(&camera, &pre_frustum, cx.gpu_id, self.watch.map(|token| (token, cx.time)));
            }
            frame.capture(
                scene,
                |id| gpu.meshes.get(&id).is_none_or(|m| m.wire_index_buf.is_none()),
                want_cpu_meshes,
            )
        });
        #[cfg(feature = "raytracing")]
        if !want_pt && hw_ray_query_ok && frame.environment.ray_traced.has_enabled_effects() {
            frame.ensure_cpu_meshes(scene);
        }
        let uploads = {
            let mut stream = crate::lock(&scene.shared.streaming);
            let budget = stream.upload_budget;
            let stamp = self.watch.map(|_| (cx.gpu_id, cx.time));
            let jobs = stream.upload_job_budget;
            stream.uploads.begin(stamp, budget, jobs)
        };
        resources::sync_resources(gpu, cx, scene, changes, &uploads);
        let ui_textures_changed = !staging && resources::sync_ui_textures(gpu, cx, &frame.ui_textures);
        #[cfg(not(feature = "raytracing"))]
        let _ = ui_textures_changed;
        let resources_ms = cpu_timer.split();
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
        let mut need_rebind_frame_bg = targets_rebuilt;
        if gpu.env_version != frame.env_version {
            gpu.ibl.rebuild_environment(cx.device, cx.queue, &frame.environment);
            gpu.env_version = frame.env_version;
            need_rebind_frame_bg = true;
        }

        // 4. 相机矩阵（未抖动）与路径追踪计算前置调度（软件 BVH 后台构建未完成时无缝回落当帧光栅，不卡渲染线程）
        let aspect = (cx.size[0].max(1) as f32) / (cx.size[1].max(1) as f32);
        let view = camera.view_matrix();
        let unjittered_proj = camera.projection_matrix(aspect);
        let unjittered_view_proj = unjittered_proj * view;
        let unjittered_inv_view_proj = unjittered_view_proj.inverse().unwrap_or(Mat4::IDENTITY);

        #[cfg(feature = "raytracing")]
        let (pt_active, stats_render_size) = if let Some(options) = pt_options.as_ref() {
            pt_motion.advance(frame, camera, frame.revision, cam_rev, seconds, options.shutter > 1e-6);
            // 相机版本在最近 0.15 秒内变化过（且非离屏成图）时走降分辨率预览
            let is_preview = if !*offscreen_mode && options.preview_scale < 0.999 {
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
            };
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
                    &mut timer,
                )
            };
            match outcome {
                crate::raytrace::PathTraceOutcome::Prepared => (true, pt_size),
                crate::raytrace::PathTraceOutcome::BuildingBvh => {
                    // 软件 BVH 后台线程仍在构建：本帧显示光栅画面，保持连续出帧等待建完切换
                    gpu.was_path_traced = false;
                    pt_needs_more = true;
                    *pt_converged = false;
                    (false, render_size)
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
                    pt_samples = accumulated;
                    pt_target = target;
                    *pt_last_target = target;
                    pt_hardware = hardware;
                    pt_software = !hardware;
                    pt_conv_ratio = converged_ratio;
                    pt_avg_samples = avg_samples;
                    pt_needs_more = is_preview || !all_converged;
                    *pt_converged = !pt_needs_more;
                    (true, pt_size)
                }
            }
        } else {
            gpu.was_path_traced = false;
            *pt_converged = true;
            *last_pt_cam_rev = None;
            *last_pt_cam_change_time = None;
            (false, render_size)
        };
        #[cfg(not(feature = "raytracing"))]
        let (pt_active, stats_render_size) = (false, render_size);

        // 4.5 TAA 投影抖动与上一帧视图投影准备（未开 TAA 时零开销直通）
        let taa_active = !pt_active && aa == Antialiasing::Taa;
        let wboit_active = !pt_active && transparency_mode != TransparencyMode::Sorted;
        let pixel_glass = !pt_active && self.refraction_mode == RefractionMode::PerPixel && glass_layers > 1;
        let pixel_blend = wboit_active && matches!(transparency_mode, TransparencyMode::PerPixel { .. });
        let supports_layers = (pixel_glass || pixel_blend) && {
            let flags = cx.adapter.get_downlevel_capabilities().flags;
            let limits = cx.device.limits();
            flags.contains(wgpu::DownlevelFlags::FRAGMENT_WRITABLE_STORAGE)
                && (gpu.sample_count == 1 || flags.contains(wgpu::DownlevelFlags::MULTISAMPLED_SHADING))
                && limits.max_storage_buffers_per_shader_stage >= 7
                && limits.max_bind_groups >= 4
        };
        let transparency_layers = match transparency_mode {
            TransparencyMode::PerPixel { layers } if supports_layers && pixel_blend => layers.clamp(1, 8),
            _ => 0,
        };
        let depth_layers = if pixel_glass && supports_layers {
            let limits = cx.device.limits();
            refraction::capacity(render_size, gpu.sample_count, glass_layers, limits.max_storage_buffer_binding_size.min(limits.max_buffer_size))
        } else { 0 };
        let batch_layers = if depth_layers >= 2 || pt_active { 1 } else { glass_layers };
        let (proj, view_proj, inv_view_proj, prev_view_proj, prev_camera_pos, prev_time, taa_stationary, taa_history_valid) = if taa_active {
            let (prev_vp, prev_pos, prev_t, stationary) = motion_history.begin_frame(
                camera,
                unjittered_view_proj,
                render_size,
                frame.revision,
                cam_rev,
                seconds,
                targets_rebuilt || aa_changed,
            );
            let (j_proj, _jpx) = taa::jitter_projection(unjittered_proj, render_size, motion_history.frame_index);
            let j_vp = j_proj * view;
            let j_inv = j_vp.inverse().unwrap_or(Mat4::IDENTITY);
            (j_proj, j_vp, j_inv, prev_vp, prev_pos, prev_t, stationary, motion_history.history_valid)
        } else {
            if motion_history.history_valid {
                motion_history.clear();
            }
            (
                unjittered_proj,
                unjittered_view_proj,
                unjittered_inv_view_proj,
                unjittered_view_proj,
                camera.position,
                seconds,
                false,
                false,
            )
        };
        let frustum = Frustum::from_view_proj_reverse_z(unjittered_view_proj);

        // 5. 剔除、分批（锁外面；路径追踪本帧生效且无拾取/轮廓需求时跳过光栅分批）
        let has_pending_pick_queries = pick_queue.as_ref().is_some_and(GpuPickQueue::has_pending);
        let want_outline = frame.has_outline && frame.selection_style.width > 0.05;
        let env = &frame.environment;
        let (dir_light, grid, shading) = (frame.directional_light, frame.grid, frame.shading);

        // 后处理与混合光追开关（建模用的着色方式及路径追踪模式不做光栅后处理与混合光追）
        let lit = !pt_active && matches!(shading, ShadingMode::Pbr | ShadingMode::WireframeOverlay);
        let rt_requested = lit && env.ray_traced.has_enabled_effects();
        #[cfg(feature = "raytracing")]
        let rt_hw_active = rt_requested && hw_ray_query_ok && tier == QualityTier::High;
        #[cfg(not(feature = "raytracing"))]
        let rt_hw_active = false;
        let rt_fallback = rt_requested && !rt_hw_active;
        let use_rt_shadows = rt_hw_active && env.ray_traced.shadows;
        let use_rt_ao = rt_hw_active && env.ray_traced.ambient_occlusion;
        let use_rt_refl = rt_hw_active && env.ray_traced.reflections;

        let allow_ssao = lit && tier != QualityTier::Economy && !use_rt_ao && (env.ssao.enabled || (rt_fallback && env.ray_traced.ambient_occlusion));
        let allow_bloom = lit && tier != QualityTier::Economy && env.bloom.enabled && env.bloom.intensity > 1e-4;
        let allow_ssr = cfg!(feature = "reflections")
            && tier == QualityTier::High
            && lit
            && !use_rt_refl
            && ((env.ssr.enabled && env.ssr.intensity > 1e-4) || (rt_fallback && env.ray_traced.reflections));
        let allow_dof = lit && tier == QualityTier::High && env.dof.enabled && env.dof.max_blur > 0.05;
        let has_clip_caps = !pt_active && frame.clip_planes.iter().any(|p| p.cap_linear.is_some());

        // 判断本帧是否启用 GPU 驱动剔除（需要间接绘制支持，且不在需要 CPU 批次列表的特殊辅助通道帧中）
        let policy_wants_gpu_cull = match *gpu_culling_policy {
            GpuCullingPolicy::Enabled => true,
            GpuCullingPolicy::Disabled => false,
            GpuCullingPolicy::Auto => {
                !frame.instance_batches.is_empty()
                    || frame.nodes.iter().map(|n| n.instances.len().max(1)).sum::<usize>() >= AUTO_GPU_CULL_THRESHOLD
            }
        };
        let can_use_gpu_cull = policy_wants_gpu_cull
            && !pt_active
            && !taa_active
            && !rt_hw_active
            && !allow_ssr
            && !has_pending_pick_queries
            && !want_outline
            && !has_clip_caps
            && shading != ShadingMode::WireframeOverlay
            && shading != ShadingMode::XRay;
        if can_use_gpu_cull && !*gpu_culler_probed {
            *gpu_culler = gpu_cull::GpuCuller::try_new(cx.device, cx.adapter);
            *gpu_culler_probed = true;
        }
        let gpu_cull_active = if can_use_gpu_cull
            && let Some(culler) = gpu_culler.as_mut()
        {
            culler.strategy = if *force_single_indirect {
                gpu_cull::IndirectDrawStrategy::SingleDrawIndirect
            } else {
                gpu_cull::IndirectDrawStrategy::MultiDrawIndirect
            };
            // 收取上一帧提交完成的统计回读（此时上一帧 encoder 已提交，安全 map_async）
            let prev_slot = pending_cull_rb_slot.take();
            let _ = culler.poll_stats(cx.device, prev_slot, false);
            culler.sync_scene(cx, gpu, frame);
            culler.instance_count() > 0
        } else {
            if let Some(culler) = gpu_culler.as_mut() {
                culler.invalidate_hiz();
            }
            false
        };

        let hierarchy_support = if pt_active || frame.hierarchies.is_empty() || *gpu_culling_policy == GpuCullingPolicy::Disabled {
            None
        } else {
            hierarchy::Support::detect(cx, self.geometry_budget)
        };
        let mut batches = if pt_active && !has_pending_pick_queries && !want_outline {
            batches::FrameBatches::default()
        } else if gpu_cull_active
            && let Some(culler) = gpu_culler.as_ref()
        {
            batches::build_batches(
                gpu,
                cx.device,
                cx.queue,
                frame,
                &camera,
                &frustum,
                true,
                hierarchy_support.as_ref(),
                None,
                Some(&culler.managed_nodes),
                Some(&culler.managed_batches),
                batch_layers,
            )
        } else {
            batches::build_batches(
                gpu,
                cx.device,
                cx.queue,
                frame,
                &camera,
                &frustum,
                !pt_active,
                hierarchy_support.as_ref(),
                if taa_active { Some(&mut *motion_history) } else { None },
                None,
                None,
                batch_layers,
            )
        };

        if !pt_active {
            virtual_geometry::prepare(
                gpu,
                frame,
                &mut batches,
                scene,
                cx,
                &camera,
                render_size[1],
                &frustum,
                self.geometry_budget,
                &uploads,
                *gpu_culling_policy != GpuCullingPolicy::Disabled,
                staging,
            );
        }

        // 这一帧要用、还没建的管线和目标现在建
        let clip_active = !frame.clip_planes.is_empty();
        let needs = demand::FrameNeeds {
            staging,
            shading,
            post: allow_ssao || allow_bloom,
            reflections: allow_ssr,
            wireframe: !pt_active && shading == ShadingMode::WireframeOverlay,
            picking: has_pending_pick_queries || self.preparation.picking,
            clip_caps: has_clip_caps,
            clip_active,
            motion: taa_active,
            ext_group: rt_hw_active,
            wboit: wboit_active,
            transparency_layers,
            depth_layers,
        };
        let empty_batches = batches::FrameBatches::default();
        let rebind = demand::prepare(gpu, cx.device, cx.queue, if pt_active { &empty_batches } else { &batches }, &needs, &mut self.warmup);
        for (id, version, message) in rebind.shader_errors {
            scene.record_shader_error(id, version, message);
        }
        if gpu_cull_active
            && let Some(culler) = gpu_culler.as_ref()
        {
            for (id, version, message) in culler.prepare_pipelines(gpu, cx.device) {
                scene.record_shader_error(id, version, message);
            }
        }
        let (shape_batches, shape_bytes) = shapes::build_shape_batches(gpu, frame, &frustum, cx.scale_factor.max(0.5));
        if !shape_batches.is_empty() {
            let pipelines =
                gpu.shapes.get_or_insert_with(|| shapes::ShapePipelines::new(cx.device, &gpu.frame_bgl, gpu.sample_count, gpu.depth_format));
            if taa_active && let Some(ext) = &gpu.ext_frame {
                pipelines.ensure_motion(cx.device, &gpu.frame_bgl, &ext.bgl, gpu.sample_count, gpu.depth_format);
            }
            pipelines.upload(cx.device, cx.queue, &shape_bytes);
        }
        need_rebind_frame_bg |= rebind.frame;
        let rebind_tonemap = targets_rebuilt || rebind.tonemap;

        // 6. 这一帧的缓冲：实例、蒙皮矩阵、分簇光源、局部光阴影矩阵
        if !pt_active || has_pending_pick_queries || batches.has_outline {
            need_rebind_frame_bg |= upload_frame_buffers(gpu, cx, &mut batches);
        }
        let clustered = if pt_active {
            build_clustered_lights(camera, view, proj, &[], &[])
        } else {
            let c = build_clustered_lights(camera, view, proj, &frame.point_lights, &frame.spot_lights);
            need_rebind_frame_bg |= upload_light_buffers(gpu, cx, &c);
            c
        };
        if need_rebind_frame_bg
            && let Some(targets) = gpu.targets.as_ref()
        {
            let scene_copy = targets.scene_color_copy.as_ref().map_or(&gpu.fallback_black_view, |(_, view)| view);
            gpu.frame_bind_group = build_frame_bind_group(
                cx.device,
                &gpu.frame_bgl,
                &gpu.frame_uniform_buf,
                &gpu.ibl,
                &gpu.shadow,
                &gpu.skin_buf,
                scene_copy,
                &gpu.local_lights_buf,
                &gpu.cluster_buf,
                gpu.local_shadow.array_view(),
                &gpu.local_shadow_vp_buf,
            );
        }

        // 方向光三级阴影矩阵（启用光追阴影时跳过光栅阴影通道）和这一帧的统一参数
        let dir_shadows = !pt_active && !use_rt_shadows && dir_light.is_some_and(|l| l.cast_shadows && l.intensity > 1e-4);
        let cascades = match dir_light.filter(|_| dir_shadows) {
            Some(dl) => {
                let data = compute_cascades(camera, aspect, dl.direction, dl.shadow_distance);
                gpu.shadow.write_cascades(cx.queue, &data, seconds);
                data
            }
            None => shadow::CascadeData::default(),
        };
        if !pt_active && !use_rt_shadows && clip_active && (dir_shadows || !clustered.shadow_slots.is_empty()) {
            gpu.shadow.write_clip_planes(cx.queue, &frame.clip_planes);
        }
        let cap_offsets = if has_clip_caps {
            gpu.clip_cap.as_ref().map_or_else(Vec::new, |cap| cap.upload_planes(cx.queue, &frame.clip_planes))
        } else {
            Vec::new()
        };
        // 路径追踪或光追阴影跳过了光栅阴影图，地面网格不采样未更新的光栅阴影图
        let grid_for_frame = if pt_active || use_rt_shadows { GroundGrid { shadow_catcher: false, ..grid } } else { grid };
        let frame_bytes = pack_frame_uniform(&FrameInputs {
            camera,
            view,
            view_proj,
            inv_view_proj,
            time: seconds,
            viewport_px: render_size,
            env,
            dir_light,
            clustered: &clustered,
            grid: grid_for_frame,
            shading,
            max_env_mip: gpu.ibl.max_mip,
            cascades: &cascades,
            origin: frame.origin,
            clip_planes: &frame.clip_planes,
        });
        cx.queue.write_buffer(&gpu.frame_uniform_buf, 0, &frame_bytes);

        if staging {
            hierarchy::encode(
                gpu,
                frame,
                &batches,
                scene,
                cx,
                &camera,
                &frustum,
                render_size[1],
                self.geometry_budget,
                &uploads,
                hierarchy_support.as_ref(),
                &mut timer,
                false,
                true,
            );
            #[cfg(feature = "animation")]
            if !batches.animations.is_empty() {
                gpu.animator.prepare(cx.device);
            }
            prepare::finish(gpu, cx, &batches, gpu_culler.as_mut(), want_outline, rt_hw_active);
            timer.finish();
            return;
        }

        let batches_ms = cpu_timer.split();
        let motion_rebind=taa_active && gpu.ext_frame.as_mut().is_some_and(|ext|ext.upload_prev_buffers(cx,&batches));
        #[cfg(feature="animation")]
        let (animation_active,evaluated_joints,animation_upload_bytes)={
            let history=gpu.ext_frame.as_ref().filter(|_|taa_active).map(|ext|&ext.prev_skin_buf);
            gpu.animator.evaluate(cx,&batches.animations,&gpu.skin_buf,history,seconds);
            (gpu.animator.continuous,gpu.animator.evaluated,gpu.animator.uploaded)
        };
        #[cfg(not(feature="animation"))]
        let (animation_active,evaluated_joints,animation_upload_bytes)=(false,0,0);

        if pt_active {
            // 光追直接消费原始网格。保留已上传的层次，切回光栅时沿用。
            gpu.hierarchy.suspend(frame, self.geometry_budget, scene);
        } else {
            hierarchy::encode(
                gpu,
                frame,
                &batches,
                scene,
                cx,
                &camera,
                &frustum,
                render_size[1],
                self.geometry_budget,
                &uploads,
                hierarchy_support.as_ref(),
                &mut timer,
                stats.is_some(),
                false,
            );
        }

        // 6.5 混合光追前置通道与 `@group(2)` 扩展帧数据上传（未开 TAA 且未开混合光追时完全跳过，零开销）
        #[cfg(feature = "raytracing")]
        let (hybrid_local_shadow_idx, hybrid_rebind_ext, hybrid_needs_more) = if rt_hw_active {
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
                    active_local_lights: clustered.active_lights,
                    meshes,
                    materials,
                    textures,
                    node_morphs,
                    opaque_batches: &batches.opaque,
                    default_white_view: default_white_lin_view,
                    ibl,
                    ui_textures_changed,
                    env,
                    dir_light,
                    point_lights: &frame.point_lights,
                    spot_lights: &frame.spot_lights,
                },
                &mut timer,
            );
            (res.local_shadow_indices, res.rebind_ext, hybrid.needs_more_frames())
        } else {
            if let Some(hybrid) = gpu.hybrid_rt.as_mut() {
                hybrid.reset_history();
            }
            ([-1i32; 4], false, false)
        };
        #[cfg(not(feature = "raytracing"))]
        let (hybrid_local_shadow_idx, hybrid_rebind_ext, hybrid_needs_more) = ([-1i32; 4], false, false);

        if (taa_active || rt_hw_active)
            && let Some(ext) = gpu.ext_frame.as_mut()
        {
            let ext_rebind = hybrid_rebind_ext || targets_rebuilt || motion_rebind;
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
                hybrid_local_shadow_idx,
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

        // 色调映射的输入（泛光、环境光遮蔽、屏幕空间反射的结果）变了就重新绑
        #[cfg(feature = "reflections")]
        let ssr_rebuilt = match (gpu.ssr.as_mut(), gpu.targets.as_ref()) {
            (Some(ssr), Some(targets)) => {
                ssr.ensure_targets(cx.device, targets.size, &targets.hdr_resolved_view, &targets.depth_sample_view, allow_ssr, targets_rebuilt)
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
        let ssao_opts = if env.ssao.enabled && env.ssao.intensity > 1e-4 {
            env.ssao
        } else {
            crate::light::SsaoOptions {
                enabled: true,
                radius: env.ray_traced.ao_radius.clamp(0.1, 4.0),
                intensity: env.ray_traced.ao_intensity.clamp(0.0, 2.5),
                ..crate::light::SsaoOptions::default()
            }
        };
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

        // 7. 通道：路径追踪合成 + 叠加层，或 光栅（投影 + 深度预通道后 + 主通道 + 不透明后 + 透明 + 透明后 + TAA + 几何后 + 后处理 + 色调映射前 + 色调映射 + 色调映射后）
        #[cfg(feature = "raytracing")]
        let gbuf_normal_view = gpu.hybrid_rt.as_ref().filter(|_| rt_hw_active).and_then(|h| h.normal_view());
        #[cfg(not(feature = "raytracing"))]
        let gbuf_normal_view: Option<&wgpu::TextureView> = None;

        let has_after_depth_prepass = !pt_active && passes::has_custom_passes(&frame.custom_passes, passes, CustomPassStage::AfterDepthPrepass);
        let has_after_opaque = !pt_active && passes::has_custom_passes(&frame.custom_passes, passes, CustomPassStage::AfterOpaque);

        #[cfg(feature = "raytracing")]
        if pt_active {
            let (Some(targets), Some(pt)) = (gpu.targets.as_ref(), gpu.raytrace.as_ref()) else {
                timer.finish();
                return;
            };
            passes::encode_path_trace_overlay_pass(
                gpu,
                targets,
                cx,
                pt,
                &shape_batches,
                &passes::SceneLook::new(&env.backdrop, grid_for_frame, shading, false, false, false, false),
                &mut timer,
            );
        } else if gpu_cull_active
            && let Some(culler) = gpu_culler.as_mut()
        {
            if !use_rt_shadows {
                passes::encode_shadow_passes_gpu(gpu, culler, cx, &batches, dir_shadows, &cascades, &clustered, clip_active, &mut timer);
            }
            let Some(targets) = gpu.targets.as_ref() else {
                timer.finish();
                return;
            };
            if has_after_depth_prepass {
                passes::encode_clear_targets_pass(targets, cx, false);
                let target = passes::PassTarget {
                    stage: CustomPassStage::AfterDepthPrepass,
                    size: targets.size,
                    color_view: &targets.hdr_resolved_view,
                    color_format: HDR_FORMAT,
                    hdr_view: &targets.hdr_resolved_view,
                    depth_view: if gpu.sample_count == 1 { Some(&targets.depth_view) } else { None },
                    depth_sample_view: &targets.depth_sample_view,
                    normal_view: gbuf_normal_view,
                    motion_view: None,
                    camera,
                    view_proj,
                };
                passes::run_custom_passes(scene, &frame.custom_passes, passes, cx, &target, &mut timer);
            }
            let look = passes::SceneLook::new(&env.backdrop, grid_for_frame, shading, dir_shadows, false, false, wboit_active);
            let (rb_slot, need_transparent) = passes::encode_opaque_passes_gpu(
                gpu,
                culler,
                targets,
                cx,
                &batches,
                &shape_batches,
                &look,
                camera,
                view,
                proj,
                &frustum,
                *occlusion_culling_enabled,
                has_after_depth_prepass,
                has_after_opaque,
                &mut timer,
            );
            *pending_cull_rb_slot = rb_slot;
            if has_after_opaque {
                let target = passes::PassTarget {
                    stage: CustomPassStage::AfterOpaque,
                    size: targets.size,
                    color_view: &targets.hdr_resolved_view,
                    color_format: HDR_FORMAT,
                    hdr_view: &targets.hdr_resolved_view,
                    depth_view: if gpu.sample_count == 1 { Some(&targets.depth_view) } else { None },
                    depth_sample_view: &targets.depth_sample_view,
                    normal_view: gbuf_normal_view,
                    motion_view: None,
                    camera,
                    view_proj,
                };
                passes::run_custom_passes(scene, &frame.custom_passes, passes, cx, &target, &mut timer);
            }
            if need_transparent {
                passes::encode_transparent_passes(gpu, targets, cx, &batches, &shape_batches, &look, &mut timer);
            }
        } else {
            if !use_rt_shadows {
                passes::encode_shadow_passes(gpu, cx, &batches, dir_shadows, &clustered, clip_active, &mut timer);
            }
            let Some(targets) = gpu.targets.as_ref() else {
                timer.finish();
                return;
            };
            if has_after_depth_prepass {
                passes::encode_clear_targets_pass(targets, cx, taa_active);
                let target = passes::PassTarget {
                    stage: CustomPassStage::AfterDepthPrepass,
                    size: targets.size,
                    color_view: &targets.hdr_resolved_view,
                    color_format: HDR_FORMAT,
                    hdr_view: &targets.hdr_resolved_view,
                    depth_view: if gpu.sample_count == 1 { Some(&targets.depth_view) } else { None },
                    depth_sample_view: &targets.depth_sample_view,
                    normal_view: gbuf_normal_view,
                    motion_view: targets.motion_view.as_ref(),
                    camera,
                    view_proj,
                };
                passes::run_custom_passes(scene, &frame.custom_passes, passes, cx, &target, &mut timer);
            }
            let look = passes::SceneLook::new(&env.backdrop, grid_for_frame, shading, dir_shadows, taa_active, rt_hw_active, wboit_active);
            let need_transparent = passes::encode_opaque_passes(
                gpu,
                targets,
                cx,
                &batches,
                &shape_batches,
                &cap_offsets,
                &look,
                has_after_depth_prepass,
                has_after_opaque,
                &mut timer,
            );
            if has_after_opaque {
                let target = passes::PassTarget {
                    stage: CustomPassStage::AfterOpaque,
                    size: targets.size,
                    color_view: &targets.hdr_resolved_view,
                    color_format: HDR_FORMAT,
                    hdr_view: &targets.hdr_resolved_view,
                    depth_view: if gpu.sample_count == 1 { Some(&targets.depth_view) } else { None },
                    depth_sample_view: &targets.depth_sample_view,
                    normal_view: gbuf_normal_view,
                    motion_view: targets.motion_view.as_ref(),
                    camera,
                    view_proj,
                };
                passes::run_custom_passes(scene, &frame.custom_passes, passes, cx, &target, &mut timer);
            }
            if need_transparent {
                passes::encode_transparent_passes(gpu, targets, cx, &batches, &shape_batches, &look, &mut timer);
            }
        }
        #[cfg(not(feature = "raytracing"))]
        if gpu_cull_active
            && let Some(culler) = gpu_culler.as_mut()
        {
            passes::encode_shadow_passes_gpu(gpu, culler, cx, &batches, dir_shadows, &cascades, &clustered, clip_active, &mut timer);
            let Some(targets) = gpu.targets.as_ref() else {
                timer.finish();
                return;
            };
            if has_after_depth_prepass {
                passes::encode_clear_targets_pass(targets, cx, false);
                let target = passes::PassTarget {
                    stage: CustomPassStage::AfterDepthPrepass,
                    size: targets.size,
                    color_view: &targets.hdr_resolved_view,
                    color_format: HDR_FORMAT,
                    hdr_view: &targets.hdr_resolved_view,
                    depth_view: if gpu.sample_count == 1 { Some(&targets.depth_view) } else { None },
                    depth_sample_view: &targets.depth_sample_view,
                    normal_view: gbuf_normal_view,
                    motion_view: None,
                    camera,
                    view_proj,
                };
                passes::run_custom_passes(scene, &frame.custom_passes, passes, cx, &target, &mut timer);
            }
            let look = passes::SceneLook::new(&env.backdrop, grid_for_frame, shading, dir_shadows, false, false, wboit_active);
            let (rb_slot, need_transparent) = passes::encode_opaque_passes_gpu(
                gpu,
                culler,
                targets,
                cx,
                &batches,
                &shape_batches,
                &look,
                camera,
                view,
                proj,
                &frustum,
                *occlusion_culling_enabled,
                has_after_depth_prepass,
                has_after_opaque,
                &mut timer,
            );
            *pending_cull_rb_slot = rb_slot;
            if has_after_opaque {
                let target = passes::PassTarget {
                    stage: CustomPassStage::AfterOpaque,
                    size: targets.size,
                    color_view: &targets.hdr_resolved_view,
                    color_format: HDR_FORMAT,
                    hdr_view: &targets.hdr_resolved_view,
                    depth_view: if gpu.sample_count == 1 { Some(&targets.depth_view) } else { None },
                    depth_sample_view: &targets.depth_sample_view,
                    normal_view: gbuf_normal_view,
                    motion_view: None,
                    camera,
                    view_proj,
                };
                passes::run_custom_passes(scene, &frame.custom_passes, passes, cx, &target, &mut timer);
            }
            if need_transparent {
                passes::encode_transparent_passes(gpu, targets, cx, &batches, &shape_batches, &look, &mut timer);
            }
        } else {
            passes::encode_shadow_passes(gpu, cx, &batches, dir_shadows, &clustered, clip_active, &mut timer);
            let Some(targets) = gpu.targets.as_ref() else {
                timer.finish();
                return;
            };
            if has_after_depth_prepass {
                passes::encode_clear_targets_pass(targets, cx, taa_active);
                let target = passes::PassTarget {
                    stage: CustomPassStage::AfterDepthPrepass,
                    size: targets.size,
                    color_view: &targets.hdr_resolved_view,
                    color_format: HDR_FORMAT,
                    hdr_view: &targets.hdr_resolved_view,
                    depth_view: if gpu.sample_count == 1 { Some(&targets.depth_view) } else { None },
                    depth_sample_view: &targets.depth_sample_view,
                    normal_view: gbuf_normal_view,
                    motion_view: targets.motion_view.as_ref(),
                    camera,
                    view_proj,
                };
                passes::run_custom_passes(scene, &frame.custom_passes, passes, cx, &target, &mut timer);
            }
            let look = passes::SceneLook::new(&env.backdrop, grid_for_frame, shading, dir_shadows, taa_active, false, wboit_active);
            let need_transparent = passes::encode_opaque_passes(
                gpu,
                targets,
                cx,
                &batches,
                &shape_batches,
                &cap_offsets,
                &look,
                has_after_depth_prepass,
                has_after_opaque,
                &mut timer,
            );
            if has_after_opaque {
                let target = passes::PassTarget {
                    stage: CustomPassStage::AfterOpaque,
                    size: targets.size,
                    color_view: &targets.hdr_resolved_view,
                    color_format: HDR_FORMAT,
                    hdr_view: &targets.hdr_resolved_view,
                    depth_view: if gpu.sample_count == 1 { Some(&targets.depth_view) } else { None },
                    depth_sample_view: &targets.depth_sample_view,
                    normal_view: gbuf_normal_view,
                    motion_view: targets.motion_view.as_ref(),
                    camera,
                    view_proj,
                };
                passes::run_custom_passes(scene, &frame.custom_passes, passes, cx, &target, &mut timer);
            }
            if need_transparent {
                passes::encode_transparent_passes(gpu, targets, cx, &batches, &shape_batches, &look, &mut timer);
            }
        }

        // 透明几何通道后（TAA 解析之前）自定义通道
        if let Some(targets) = gpu.targets.as_ref() {
            let after_transparent = passes::PassTarget {
                stage: CustomPassStage::AfterTransparent,
                size: targets.size,
                color_view: &targets.hdr_resolved_view,
                color_format: HDR_FORMAT,
                hdr_view: &targets.hdr_resolved_view,
                depth_view: if gpu.sample_count == 1 { Some(&targets.depth_view) } else { None },
                depth_sample_view: &targets.depth_sample_view,
                normal_view: gbuf_normal_view,
                motion_view: targets.motion_view.as_ref(),
                camera,
                view_proj,
            };
            passes::run_custom_passes(scene, &frame.custom_passes, passes, cx, &after_transparent, &mut timer);
        }

        // 时间抗锯齿解析：在色调映射之前执行；线框与最顶层线/点在解析之后叠画，保持清晰不糊
        if taa_active {
            let taa_rebuilt = if let (Some(taa_pass), Some(targets)) = (gpu.taa.as_mut(), gpu.targets.as_ref())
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
                    &mut timer,
                );
                rebuilt
            } else {
                false
            };
            let _ = taa_rebuilt;
            if let Some(targets) = gpu.targets.as_ref() {
                passes::encode_post_taa_overlays_pass(gpu, targets, cx, &batches, &shape_batches, shading, &mut timer);
            }
            motion_history.end_frame(camera, unjittered_view_proj, seconds);
        }

        let Some(targets) = gpu.targets.as_ref() else {
            timer.finish();
            return;
        };
        let after_geometry = passes::PassTarget {
            stage: CustomPassStage::AfterGeometry,
            size: targets.size,
            color_view: &targets.hdr_resolved_view,
            color_format: HDR_FORMAT,
            hdr_view: &targets.hdr_resolved_view,
            depth_view: if gpu.sample_count == 1 { Some(&targets.depth_view) } else { None },
            depth_sample_view: &targets.depth_sample_view,
            normal_view: gbuf_normal_view,
            motion_view: targets.motion_view.as_ref(),
            camera,
            view_proj,
        };
        passes::run_custom_passes(scene, &frame.custom_passes, passes, cx, &after_geometry, &mut timer);
        if allow_ssao
            && let (Some(post), Some(post_targets)) = (gpu.post.as_ref(), targets.post.as_ref())
        {
            post.encode_ssao(cx.queue, cx.encoder, post_targets, view_proj, inv_view_proj, ssao_opts, &mut timer);
        }
        #[cfg(feature = "reflections")]
        if allow_ssr && let Some(ssr) = gpu.ssr.as_ref() {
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
                &batches.opaque,
                camera.position,
                view_proj,
                inv_view_proj,
                ssr_opts,
                &mut timer,
            );
        }
        if allow_bloom
            && let (Some(post), Some(post_targets)) = (gpu.post.as_ref(), targets.post.as_ref())
        {
            post.encode_bloom(cx.queue, cx.encoder, post_targets, env.bloom, &mut timer);
        }
        let before_tonemap = passes::PassTarget {
            stage: CustomPassStage::BeforeTonemap,
            size: targets.size,
            color_view: &targets.hdr_resolved_view,
            color_format: HDR_FORMAT,
            hdr_view: &targets.hdr_resolved_view,
            depth_view: if gpu.sample_count == 1 { Some(&targets.depth_view) } else { None },
            depth_sample_view: &targets.depth_sample_view,
            normal_view: gbuf_normal_view,
            motion_view: targets.motion_view.as_ref(),
            camera,
            view_proj,
        };
        passes::run_custom_passes(scene, &frame.custom_passes, passes, cx, &before_tonemap, &mut timer);
        {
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
        // 选中与悬停轮廓：在色调映射之后、变换手柄（AfterTonemap）之前叠加；使用未抖动矩阵保持轮廓静止清晰
        if want_outline && batches.has_outline {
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
                timer.finish();
                return;
            };
            let pass = outline.get_or_insert_with(|| outline::OutlinePass::new(cx.device, target_format, *sample_count));
            pass.ensure_target_format(cx.device, target_format);
            let batch_slices: [&[DrawBatch]; 3] = [&batches.opaque, &batches.transmission, &batches.blend];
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
                &mut timer,
            );
        }
        #[cfg(feature = "raytracing")]
        let gbuf_normal_view_end = gpu.hybrid_rt.as_ref().filter(|_| rt_hw_active).and_then(|h| h.normal_view());
        #[cfg(not(feature = "raytracing"))]
        let gbuf_normal_view_end: Option<&wgpu::TextureView> = None;
        if let Some(targets) = gpu.targets.as_ref() {
            let after_tonemap = passes::PassTarget {
                stage: CustomPassStage::AfterTonemap,
                size: cx.size,
                color_view: cx.target_view,
                color_format: target_format,
                hdr_view: &targets.hdr_resolved_view,
                depth_view: None,
                depth_sample_view: &targets.depth_sample_view,
                normal_view: gbuf_normal_view_end,
                motion_view: targets.motion_view.as_ref(),
                camera,
                view_proj: unjittered_view_proj,
            };
            passes::run_custom_passes(scene, &frame.custom_passes, passes, cx, &after_tonemap, &mut timer);
        }
        timer.finish();

        // 7. 按像素拾取：这一帧排上 ID 通道和回读，结果到了的交出去（不等 GPU）
        if let Some(pick_queue) = pick_queue {
            let queries = pick_queue.drain_pending();
            if !queries.is_empty() {
                let batch_slices: [&[DrawBatch]; 3] = [&batches.opaque, &batches.transmission, &batches.blend];
                let Some(pick_pass) = gpu.pick_pass.as_mut() else { return };
                let (done, pending) = pick_pass.submit_queries(
                    cx.device,
                    cx.queue,
                    cx.size,
                    cx.scale_factor,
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

        // 统一更新视口连续出帧状态：相机滑行、动画/粒子、未完成拾取、尺寸未稳定、路径追踪或 TAA/混合光追静止收敛期间保持连续，都停下后释放
        if let Some(handle) = damping_handle {
            let taa_needs_more = taa_active && motion_history.needs_more_frames();
            let need_continuous = camera_ctrl.is_settling()
                || any_driver_active
                || !readbacks.is_empty()
                || pick_queue.as_ref().is_some_and(GpuPickQueue::has_pending)
                || render_size != cx.size
                || pt_needs_more
                || taa_needs_more
                || hybrid_needs_more
                || !self.warmup.is_empty() || gpu.pbr.compiling()
                || animation_active
                || gpu.geometry.stats.pending_pages>0
                || scene.has_pending_streaming();
            if need_continuous {
                handle.set_continuous(true);
            } else if camera_ctrl.revision() == cam_rev {
                // 只在没有新输入写进相机时放掉，不吞掉正在进行的拖动
                handle.set_continuous(false);
            }
        }

        // 8. 这一帧的统计
        if cx.dt > 1e-4 && cx.dt < 0.25 {
            gpu.smoothed_dt = if gpu.smoothed_dt <= 1e-5 { cx.dt } else { gpu.smoothed_dt * 0.88 + cx.dt * 0.12 };
        }
        if let Some(stats) = stats {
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
            let (gpu_drawn_inst, gpu_drawn_tris, gpu_fc, gpu_oc) = if gpu_cull_active
                && let Some(culler) = gpu_culler.as_ref()
            {
                draw_calls += culler.main_groups.len() as u32;
                let s = culler.last_stats;
                let (inst_est, tri_est) = if culler.has_readback {
                    (s.drawn_instances, s.drawn_triangles)
                } else {
                    (culler.instance_count(), culler.total_src_triangles)
                };
                instances = instances.saturating_add(inst_est);
                triangles = triangles.saturating_add(tri_est);
                (inst_est, tri_est, s.frustum_culled, s.occlusion_culled)
            } else {
                (0, 0, 0, 0)
            };
            stats.update(RenderStats3D {
                geometry: gpu.geometry.stats,
                #[cfg(feature = "raytracing")]
                ray_geometry: gpu.rt_accel.as_ref().filter(|_| pt_options.is_some() || rt_hw_active).map_or_else(Default::default, |rt| rt.pool.stats),
                evaluated_joints,
                animation_upload_bytes,
                rejected_animations:batches.rejected_animations,
                quality_tier: tier,
                pipelines_pending: false,
                pipeline_preparations: self.preparation.completed,
                transparency_layers: if batches.blend.is_empty() { 0 } else { transparency_layers },
                refraction_layers: if pt_active { 0 } else { gpu.glass.as_ref().map_or(batches.transmission_ends.len(), |d| d.layers) },
                per_pixel_refraction: gpu.glass.is_some(),
                fps,
                frame_ms,
                cpu: CpuTimings3D {
                    prepare: prepare_ms,
                    resources: resources_ms,
                    batches: batches_ms,
                    encode: cpu_timer.split(),
                },
                draw_calls,
                triangles,
                instances,
                visible_nodes: draw_calls.saturating_sub(gpu.geometry.extra_draws),
                culled_nodes: batches.culled.saturating_add(gpu_fc).saturating_add(gpu_oc),
                active_lights: if pt_active { (frame.point_lights.len() + frame.spot_lights.len()) as u32 } else { clustered.active_lights },
                local_shadow_casters: if use_rt_shadows { 0 } else { clustered.local_shadow_casters },
                resolution: cx.size,
                render_resolution: stats_render_size,
                path_trace_samples: pt_samples,
                path_trace_target: pt_target,
                path_trace_hardware: pt_hardware,
                path_trace_software: pt_software,
                path_trace_converged_ratio: pt_conv_ratio,
                path_trace_avg_samples: pt_avg_samples,
                ray_traced_shadows: use_rt_shadows,
                ray_traced_ao: use_rt_ao,
                ray_traced_reflections: use_rt_refl,
                ray_traced_fallback: rt_fallback,
                gpu_culling: gpu_cull_active,
                gpu_drawn_instances: gpu_drawn_inst,
                gpu_drawn_triangles: gpu_drawn_tris,
                gpu_frustum_culled: gpu_fc,
                gpu_skipped_pages: gpu_culler.as_ref().filter(|_| gpu_cull_active).map_or(0, |c| c.last_stats.skipped_pages),
                resident_instances: if pt_active { 0 } else { batches.resident_slots() },
                resident_upload_bytes: if pt_active { 0 } else {
                    gpu.resident.bytes + gpu.ext_frame.as_ref().filter(|_| taa_active).map_or(0, |ext| ext.resident.bytes)
                },
                gpu_dense_pages: gpu_culler.as_ref().filter(|_| gpu_cull_active).map_or(0, |c| c.last_stats.dense_pages),
                gpu_occlusion_culled: gpu_oc,
                frame_id: self.frame_id,
                pass_frame_id: pass_timer.as_ref().and_then(|t| t.last_frame()),
                gpu_span_ms: pass_timer.as_ref().and_then(|t| t.span_ms()),
                pass_timings: pass_timer.as_ref().map_or_else(Vec::new, gpu_timer::PassGpuTimer::last_timings),
            });
        }
    }
}
