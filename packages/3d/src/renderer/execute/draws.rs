//! 编码之前的准备：剔除、分批、建管线，把这一帧的数据传上去。

use super::*;

/// 这一帧要画的东西，和随它们传上去的数据
pub(super) struct FrameDraws {
    pub(super) batches: batches::FrameBatches,
    pub(super) hierarchy_support: Option<hierarchy::Support>,
    pub(super) shape_batches: Vec<shapes::ShapeBatch>,
    pub(super) rebind_tonemap: bool,
    pub(super) inputs: UploadedInputs,
}

/// 帧统一参数里后面各通道还要用的部分
pub(super) struct UploadedInputs {
    pub(super) clustered: lighting::ClusteredLightFrame,
    pub(super) dir_shadows: bool,
    pub(super) cascades: shadow::CascadeData,
    pub(super) cap_offsets: Vec<u32>,
    pub(super) grid: GroundGrid,
}

impl Renderer3D {
    /// 这一帧能不能由 GPU 剔除；能的话把场景同步过去
    pub(super) fn sync_gpu_culler(&mut self, cx: &mut GpuFrameContext<'_>, plan: &FramePlan) -> bool {
        let Self { gpu, frame, gpu_culling_policy, force_single_indirect, gpu_culler, gpu_culler_probed, pending_cull_rb_slot, .. } = self;
        let Some(gpu) = gpu.as_mut() else { return false };
        let &FramePlan { pt_active, taa_active, has_pending_pick_queries, want_outline, rt_hw_active, allow_ssr, has_clip_caps, .. } = plan;
        let shading = frame.shading;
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
        if can_use_gpu_cull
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
        }
    }

    /// 分批，并给虚拟几何选好这一帧的页
    pub(super) fn build_frame_batches(
        &mut self,
        cx: &mut GpuFrameContext<'_>,
        prepared: &PreparedFrame,
        plan: &FramePlan,
        gpu_cull_active: bool,
        uploads: &crate::streaming::uploads::FrameUploads,
    ) -> Option<(batches::FrameBatches, Option<hierarchy::Support>)> {
        let staging = self.preparation.staging;
        let geometry_budget = self.geometry_budget;
        let Self { gpu, frame, scene, motion_history, gpu_culling_policy, gpu_culler, .. } = self;
        let gpu = gpu.as_mut()?;
        let &PreparedFrame { camera, .. } = prepared;
        let &FramePlan { render_size, frustum, pt_active, taa_active, batch_layers, has_pending_pick_queries, want_outline, .. } = plan;
        let hierarchy_support = if pt_active || frame.hierarchies.is_empty() || *gpu_culling_policy == GpuCullingPolicy::Disabled {
            None
        } else {
            hierarchy::Support::detect(cx, geometry_budget)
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
                geometry_budget,
                uploads,
                *gpu_culling_policy != GpuCullingPolicy::Disabled,
                staging,
            );
        }
        Some((batches, hierarchy_support))
    }

    /// 这一帧要用、还没建的管线和目标现在建；返回线面形状的批次和要重建的绑定组
    pub(super) fn prepare_pipelines(&mut self, cx: &mut GpuFrameContext<'_>, plan: &FramePlan, batches: &batches::FrameBatches, gpu_cull_active: bool) -> Option<(Vec<shapes::ShapeBatch>, bool, bool)> {
        let Self { gpu, preparation, warmup, frame, scene, gpu_culler, .. } = self;
        let gpu = gpu.as_mut()?;
        let &FramePlan { frustum, pt_active, taa_active, wboit_active, transparency_layers, depth_layers, has_pending_pick_queries, rt_hw_active, allow_ssao, allow_bloom, allow_ssr, has_clip_caps, clip_active, .. } = plan;
        let needs = demand::FrameNeeds {
            staging: preparation.staging,
            shading: frame.shading,
            post: allow_ssao || allow_bloom,
            reflections: allow_ssr,
            wireframe: !pt_active && frame.shading == ShadingMode::WireframeOverlay,
            picking: has_pending_pick_queries || preparation.picking,
            clip_caps: has_clip_caps,
            clip_active,
            motion: taa_active,
            ext_group: rt_hw_active,
            wboit: wboit_active,
            transparency_layers,
            depth_layers,
        };
        let empty_batches = batches::FrameBatches::default();
        let rebind = demand::prepare(gpu, cx.device, cx.queue, if pt_active { &empty_batches } else { batches }, &needs, warmup);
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
        Some((shape_batches, rebind.frame, rebind.tonemap))
    }

    /// 传实例、蒙皮矩阵、分簇光源、局部光阴影矩阵；缓冲换过就重建帧绑定组
    pub(super) fn upload_frame_data(
        &mut self,
        cx: &mut GpuFrameContext<'_>,
        prepared: &PreparedFrame,
        plan: &FramePlan,
        batches: &mut batches::FrameBatches,
        mut need_rebind_frame_bg: bool,
    ) -> Option<lighting::ClusteredLightFrame> {
        let Self { gpu, frame, .. } = self;
        let gpu = gpu.as_mut()?;
        let &PreparedFrame { camera, .. } = prepared;
        let &FramePlan { view, proj, pt_active, has_pending_pick_queries, .. } = plan;
        if !pt_active || has_pending_pick_queries || batches.has_outline {
            need_rebind_frame_bg |= upload_frame_buffers(gpu, cx, batches);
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
        Some(clustered)
    }

    /// 传方向光的阴影矩阵、剖切面和这一帧的统一参数
    pub(super) fn upload_frame_uniform(
        &mut self,
        cx: &GpuFrameContext<'_>,
        prepared: &PreparedFrame,
        plan: &FramePlan,
        clustered: lighting::ClusteredLightFrame,
    ) -> Option<UploadedInputs> {
        let Self { gpu, frame, .. } = self;
        let gpu = gpu.as_mut()?;
        let &PreparedFrame { seconds, camera, .. } = prepared;
        let &FramePlan { render_size, aspect, view, view_proj, inv_view_proj, pt_active, use_rt_shadows, has_clip_caps, clip_active, .. } = plan;
        let env = &frame.environment;
        let (dir_light, grid, shading) = (frame.directional_light, frame.grid, frame.shading);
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
        Some(UploadedInputs { clustered, dir_shadows, cascades, cap_offsets, grid: grid_for_frame })
    }

    /// 剔除之后到编码之前的全部准备
    pub(super) fn build_draws(
        &mut self,
        cx: &mut GpuFrameContext<'_>,
        prepared: &PreparedFrame,
        plan: &FramePlan,
        gpu_cull_active: bool,
        rebind_frame: bool,
        uploads: &crate::streaming::uploads::FrameUploads,
    ) -> Option<FrameDraws> {
        let (mut batches, hierarchy_support) = self.build_frame_batches(cx, prepared, plan, gpu_cull_active, uploads)?;
        let (shape_batches, frame_changed, tonemap_changed) = self.prepare_pipelines(cx, plan, &batches, gpu_cull_active)?;
        let clustered = self.upload_frame_data(cx, prepared, plan, &mut batches, rebind_frame || frame_changed)?;
        let inputs = self.upload_frame_uniform(cx, prepared, plan, clustered)?;
        let rebind_tonemap = plan.targets_rebuilt || tonemap_changed;
        Some(FrameDraws { batches, hierarchy_support, shape_batches, rebind_tonemap, inputs })
    }
}
