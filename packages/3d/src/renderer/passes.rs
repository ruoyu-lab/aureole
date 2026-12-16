//! 这一帧的各个渲染通道：投影（方向光分级阴影、局部光阴影图集）、主通道、透射通道、自定义通道。

use aureole::gpu::{GpuFrameContext, wgpu};

use crate::camera::Camera3D;
use crate::light::{EnvironmentBackdrop, GroundGrid};
use crate::math::{Frustum, Mat4};
use crate::pbr::ShadingMode;
use crate::renderer::batches::{DrawBatch, FrameBatches, ShadowBatch};
use crate::renderer::gpu_cull::GpuCuller;
use crate::renderer::gpu_timer::FramePassRecorder;
use crate::renderer::shapes::ShapeBatch;
use crate::renderer::lighting::{ClusteredLightFrame, LOCAL_SHADOW_UNIFORM_STRIDE};
use crate::renderer::shadow::{CASCADE_COUNT, CASCADE_UNIFORM_STRIDE, CascadeData};
use crate::renderer::demand::pbr_key;
use crate::renderer::shaders::PbrOutputMode;
use crate::renderer::{FrameTargets, GpuState};
use crate::extend::{CustomPassContext, CustomPassHook, CustomPassStage};
use crate::scene::{Scene3D, SharedPass};

/// 投影的深度通道：方向光三级阴影，再按需画局部光阴影图集（每个光只画和它视锥相交的物体）
pub(crate) fn encode_shadow_passes(
    gpu: &GpuState,
    cx: &mut GpuFrameContext<'_>,
    batches: &FrameBatches,
    dir_shadows: bool,
    clustered: &ClusteredLightFrame,
    clip_active: bool,
    timer: &mut FramePassRecorder<'_>,
) {
    if dir_shadows {
        for c_idx in 0..CASCADE_COUNT {
            let ts = timer.render_pass_writes("阴影");
            let mut pass = depth_pass(cx.encoder, "scene3d.csm_shadow_pass", &gpu.shadow.layer_views[c_idx], ts);
            if !batches.shadow.is_empty() {
                pass.set_bind_group(0, &gpu.shadow.bind_group, &[(c_idx as u64 * CASCADE_UNIFORM_STRIDE) as u32]);
                pass.set_vertex_buffer(1, gpu.instance_buf.slice(..));
                draw_shadow_batches(&mut pass, gpu, batches.shadow.iter(), clip_active);
            }
        }
    }
    if let Some((local_bg, layer_views)) = gpu.local_shadow.prepare_pass(cx.queue, &clustered.shadow_slots, cx.time.as_secs_f32()) {
        for slot in &clustered.shadow_slots {
            let ts = timer.render_pass_writes("阴影");
            let mut pass = depth_pass(cx.encoder, "scene3d.local_shadow_pass", &layer_views[slot.layer as usize], ts);
            if !batches.shadow.is_empty() {
                pass.set_bind_group(0, local_bg, &[(u64::from(slot.layer) * LOCAL_SHADOW_UNIFORM_STRIDE) as u32]);
                pass.set_vertex_buffer(1, gpu.instance_buf.slice(..));
                let visible = batches.shadow.iter().filter(|b| b.world_aabb.is_none_or(|aabb| slot.frustum.intersects_aabb(aabb)));
                draw_shadow_batches(&mut pass, gpu, visible, clip_active);
            }
        }
    }
}

/// GPU 驱动视锥剔除的阴影通道：每一级方向光 CSM 与每个局部光阴影层都在 GPU 上按光源视锥剔除并间接绘制，
/// 同时兼容渲染剩余 CPU 投影批次（蒙皮/变形节点）
#[allow(clippy::too_many_arguments)]
pub(crate) fn encode_shadow_passes_gpu(
    gpu: &GpuState,
    culler: &GpuCuller,
    cx: &mut GpuFrameContext<'_>,
    batches: &FrameBatches,
    dir_shadows: bool,
    cascades: &CascadeData,
    clustered: &ClusteredLightFrame,
    clip_active: bool,
    timer: &mut FramePassRecorder<'_>,
) {
    let mut frustums = Vec::new();
    if dir_shadows {
        for vp in &cascades.light_vp {
            frustums.push(Frustum::from_view_proj_standard_z(*vp));
        }
    }
    for slot in &clustered.shadow_slots {
        frustums.push(slot.frustum);
    }
    culler.upload_shadow_frustums(cx.queue, &frustums);

    let mut f_idx = 0usize;
    if dir_shadows {
        for c_idx in 0..CASCADE_COUNT {
            let drew_gpu = culler.encode_shadow_cull(cx.device, cx.encoder, f_idx, timer);
            f_idx += 1;
            let ts = timer.render_pass_writes("阴影");
            let mut pass = depth_pass(cx.encoder, "scene3d.csm_shadow_pass_gpu", &gpu.shadow.layer_views[c_idx], ts);
            if drew_gpu || !batches.shadow.is_empty() {
                pass.set_bind_group(0, &gpu.shadow.bind_group, &[(c_idx as u64 * CASCADE_UNIFORM_STRIDE) as u32]);
                if drew_gpu {
                    culler.draw_shadow_pass(&mut pass, gpu, clip_active);
                }
                if !batches.shadow.is_empty() {
                    pass.set_vertex_buffer(1, gpu.instance_buf.slice(..));
                    draw_shadow_batches(&mut pass, gpu, batches.shadow.iter(), clip_active);
                }
            }
        }
    }
    if let Some((local_bg, layer_views)) = gpu.local_shadow.prepare_pass(cx.queue, &clustered.shadow_slots, cx.time.as_secs_f32()) {
        for slot in &clustered.shadow_slots {
            let drew_gpu = culler.encode_shadow_cull(cx.device, cx.encoder, f_idx, timer);
            f_idx += 1;
            let ts = timer.render_pass_writes("阴影");
            let mut pass = depth_pass(cx.encoder, "scene3d.local_shadow_pass_gpu", &layer_views[slot.layer as usize], ts);
            if drew_gpu || !batches.shadow.is_empty() {
                pass.set_bind_group(0, local_bg, &[(u64::from(slot.layer) * LOCAL_SHADOW_UNIFORM_STRIDE) as u32]);
                if drew_gpu {
                    culler.draw_shadow_pass(&mut pass, gpu, clip_active);
                }
                if !batches.shadow.is_empty() {
                    pass.set_vertex_buffer(1, gpu.instance_buf.slice(..));
                    let visible = batches.shadow.iter().filter(|b| b.world_aabb.is_none_or(|aabb| slot.frustum.intersects_aabb(aabb)));
                    draw_shadow_batches(&mut pass, gpu, visible, clip_active);
                }
            }
        }
    }
}

fn depth_pass<'e>(
    encoder: &'e mut wgpu::CommandEncoder,
    label: &'static str,
    view: &wgpu::TextureView,
    timestamp_writes: Option<wgpu::RenderPassTimestampWrites<'e>>,
) -> wgpu::RenderPass<'e> {
    encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
        label: Some(label),
        color_attachments: &[],
        depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
            view,
            depth_ops: Some(wgpu::Operations { load: wgpu::LoadOp::Clear(1.0), store: wgpu::StoreOp::Store }),
            stencil_ops: None,
        }),
        timestamp_writes,
        occlusion_query_set: None,
        multiview_mask: None,
    })
}

fn draw_shadow_batches<'a>(
    pass: &mut wgpu::RenderPass<'_>,
    gpu: &GpuState,
    batches: impl Iterator<Item = &'a ShadowBatch>,
    clip_active: bool,
) {
    for b in batches {
        let Some(gm) = gpu.meshes.get(&b.mesh) else { continue };
        let vb = if b.has_morph { gpu.node_morphs.get(&b.node).map_or(&gm.vertex_buf, |c| &c.vertex_buf) } else { &gm.vertex_buf };
        let skinned = b.skinned && gm.skin_buf.is_some();
        if let Some((sid, ver, _)) = gpu.pbr.vertex_shader_source(b.shader)
            && let Some(pipe) = gpu.shadow.get_custom(sid, ver, skinned, clip_active)
            && let Some(gmat) = gpu.materials.get(&b.mat)
            && let Some(custom_buf) = gm.custom_buf.as_ref().or(gpu.zero_custom.as_ref())
        {
            pass.set_pipeline(pipe);
            pass.set_bind_group(1, &gmat.bind_group, &[]);
            pass.set_vertex_buffer(0, gm.vertices(vb));
            if skinned && let Some(sbuf) = &gm.skin_buf {
                pass.set_vertex_buffer(2, sbuf.slice(..));
            }
            pass.set_vertex_buffer(3, custom_buf.slice(..));
        } else if skinned
            && let Some(sbuf) = &gm.skin_buf
        {
            pass.set_pipeline(gpu.shadow.pipeline(true, clip_active));
            pass.set_vertex_buffer(0, gm.vertices(vb));
            pass.set_vertex_buffer(2, sbuf.slice(..));
        } else {
            pass.set_pipeline(gpu.shadow.pipeline(false, clip_active));
            pass.set_vertex_buffer(0, gm.vertices(vb));
        }
        pass.set_index_buffer(gm.indices(), wgpu::IndexFormat::Uint32);
        pass.draw_indexed(0..gm.index_count, 0, b.first_instance..(b.first_instance + b.instance_count));
    }
}

/// 主 HDR 通道（不透明、背景、参考网格；没有透射玻璃时连半透明一起画），有透射玻璃时再接一个透射通道
pub(crate) struct SceneLook {
    pub(crate) backdrop_visible: bool,
    pub(crate) grid: GroundGrid,
    pub(crate) shading: ShadingMode,
    pub(crate) dir_shadows: bool,
    pub(crate) with_motion: bool,
    pub(crate) ext_group: bool,
    pub(crate) wboit: bool,
}

impl SceneLook {
    pub(crate) fn new(
        backdrop: &EnvironmentBackdrop,
        grid: GroundGrid,
        shading: ShadingMode,
        dir_shadows: bool,
        with_motion: bool,
        ext_group: bool,
        wboit: bool,
    ) -> Self {
        Self {
            backdrop_visible: !matches!(backdrop, EnvironmentBackdrop::Transparent),
            grid,
            shading,
            dir_shadows,
            with_motion,
            ext_group,
            wboit,
        }
    }
}

/// 在 `AfterDepthPrepass` 之前预清空 HDR 颜色、反向深度（以及开启 TAA 时的运动矢量），使该阶段的自定义通道能安全读写
pub(crate) fn encode_clear_targets_pass(targets: &FrameTargets, cx: &mut GpuFrameContext<'_>, with_motion: bool) {
    let _pass = hdr_pass(cx.encoder, targets, "scene3d.pre_clear_pass", true, false, with_motion, None);
}

/// 不透明几何通道（常规 CPU 剔除路径）：绘制不透明物体、剖面盖、天空盒与深度测试叠加层。
/// 当不存在 `AfterOpaque` 钩子、透射玻璃、WBOIT 与独立半透明计时需求时，顺手把常规半透明批次合在同一个通道里；
/// 否则返回 `true` 表示半透明/透射阶段留待 `AfterOpaque` 钩子之后的 [`encode_transparent_passes`] 完成。
#[allow(clippy::too_many_arguments)]
pub(crate) fn encode_opaque_passes(
    gpu: &GpuState,
    targets: &FrameTargets,
    cx: &mut GpuFrameContext<'_>,
    batches: &FrameBatches,
    shapes: &[ShapeBatch],
    cap_offsets: &[u32],
    look: &SceneLook,
    pre_cleared: bool,
    split_transparent: bool,
    timer: &mut FramePassRecorder<'_>,
) -> bool {
    let wire = look.shading == ShadingMode::WireframeOverlay;
    let has_transmission = !batches.transmission.is_empty();
    let has_caps = !cap_offsets.is_empty() && gpu.clip_cap.is_some();
    let use_wboit = look.wboit && !batches.blend.is_empty() && gpu.wboit.is_some();
    let defer_crisp_overlays = look.with_motion;
    let main_output = if look.with_motion { PbrOutputMode::Motion } else { PbrOutputMode::Standard };
    let separate_transparent = split_transparent || has_transmission || use_wboit || (!batches.blend.is_empty() && timer.is_enabled());
    let clear_first = !pre_cleared;

    if has_caps {
        // 带剖面盖：先画不透明几何体，再逐平面用模板缓冲填盖并写深度，最后画天空与叠加层
        {
            let ts = timer.render_pass_writes("主通道");
            let mut pass = hdr_pass(cx.encoder, targets, "scene3d.main_hdr_opaque_pass", clear_first, false, look.with_motion, ts);
            pass.set_bind_group(0, &gpu.frame_bind_group, &[]);
            draw_pbr_batches(&mut pass, gpu, &batches.opaque, false, main_output, look.ext_group);
        }
        if let Some(clip_cap) = &gpu.clip_cap {
            for &offset in cap_offsets {
                let ts = timer.render_pass_writes("主通道");
                let mut pass = hdr_pass(cx.encoder, targets, "scene3d.clip_cap_pass", false, true, look.with_motion, ts);
                clip_cap.draw_plane_cap(&mut pass, gpu, offset, &batches.opaque, &batches.transmission, look.with_motion);
            }
        }
        {
            let ts = timer.render_pass_writes("主通道");
            let mut pass = hdr_pass(cx.encoder, targets, "scene3d.main_hdr_post_cap_pass", false, false, look.with_motion, ts);
            pass.set_bind_group(0, &gpu.frame_bind_group, &[]);
            draw_skybox(&mut pass, gpu, look);
            draw_depth_tested_overlays(&mut pass, gpu, shapes, look);
            if !separate_transparent {
                if wire && !defer_crisp_overlays {
                    draw_wireframe_batches(&mut pass, gpu, &batches.opaque);
                    draw_wireframe_batches(&mut pass, gpu, &batches.blend);
                }
                draw_pbr_batches(&mut pass, gpu, &batches.blend, true, main_output, look.ext_group);
                if !defer_crisp_overlays {
                    draw_on_top_overlays(&mut pass, gpu, shapes);
                }
            } else if wire && !defer_crisp_overlays {
                draw_wireframe_batches(&mut pass, gpu, &batches.opaque);
            }
        }
    } else {
        let ts = timer.render_pass_writes("主通道");
        let mut pass = hdr_pass(cx.encoder, targets, "scene3d.main_hdr_pass", clear_first, false, look.with_motion, ts);
        pass.set_bind_group(0, &gpu.frame_bind_group, &[]);
        draw_pbr_batches(&mut pass, gpu, &batches.opaque, false, main_output, look.ext_group);
        draw_skybox(&mut pass, gpu, look);
        draw_depth_tested_overlays(&mut pass, gpu, shapes, look);
        if !separate_transparent {
            if wire && !defer_crisp_overlays {
                draw_wireframe_batches(&mut pass, gpu, &batches.opaque);
                draw_wireframe_batches(&mut pass, gpu, &batches.blend);
            }
            draw_pbr_batches(&mut pass, gpu, &batches.blend, true, main_output, look.ext_group);
            if !defer_crisp_overlays {
                draw_on_top_overlays(&mut pass, gpu, shapes);
            }
        } else if wire && !defer_crisp_overlays {
            draw_wireframe_batches(&mut pass, gpu, &batches.opaque);
        }
    }

    separate_transparent
}

/// 透射玻璃与半透明几何通道（在 `CustomPassStage::AfterOpaque` 之后执行）
#[allow(clippy::too_many_arguments)]
pub(crate) fn encode_transparent_passes(
    gpu: &GpuState,
    targets: &FrameTargets,
    cx: &mut GpuFrameContext<'_>,
    batches: &FrameBatches,
    shapes: &[ShapeBatch],
    look: &SceneLook,
    timer: &mut FramePassRecorder<'_>,
) {
    let wire = look.shading == ShadingMode::WireframeOverlay;
    let has_transmission = !batches.transmission.is_empty();
    let has_blend = !batches.blend.is_empty();
    let use_wboit = look.wboit && has_blend && gpu.wboit.is_some();
    let defer_crisp_overlays = look.with_motion;
    let main_output = if look.with_motion { PbrOutputMode::Motion } else { PbrOutputMode::Standard };
    let has_on_top = !defer_crisp_overlays && gpu.shapes.is_some() && shapes.iter().any(|b| b.on_top && b.count > 0);

    // 由远及近读上一层已经解析的颜色。普通透明和辅助层只在最后合成一次。
    if has_transmission {
        let extent = wgpu::Extent3d { width: targets.size[0], height: targets.size[1], depth_or_array_layers: 1 };
        let extended = look.ext_group || look.with_motion;
        let glass_group = if extended { 3 } else { 2 };
        let layers = if let Some(depths) = &gpu.glass {
            cx.encoder.clear_buffer(&depths.buffer, 0, None);
            let ts = timer.render_pass_writes("透明");
            let mut pass = hdr_pass(cx.encoder, targets, "scene3d.glass_capture", false, false, look.with_motion, ts);
            pass.set_bind_group(0, &gpu.frame_bind_group, &[]);
            pass.set_bind_group(glass_group, &depths.binds[depths.layers], &[]);
            draw_pbr_batches(&mut pass, gpu, &batches.transmission, false, depths.output(look.with_motion), extended);
            depths.layers
        } else {
            batches.transmission_ends.len()
        };
        let mut start = 0;
        for layer in 0..layers {
            if let Some((copy, _)) = &targets.scene_color_copy {
                cx.encoder.copy_texture_to_texture(targets.hdr_resolved.as_image_copy(), copy.as_image_copy(), extent);
            }
            let ts = timer.render_pass_writes("透明");
            let mut pass = hdr_pass(cx.encoder, targets, "scene3d.transmission_hdr_pass", false, false, look.with_motion, ts);
            pass.set_bind_group(0, &gpu.frame_bind_group, &[]);
            if let Some(depths) = &gpu.glass {
                pass.set_bind_group(glass_group, &depths.binds[layers - 1 - layer], &[]);
                draw_pbr_batches(&mut pass, gpu, &batches.transmission, false, depths.output(look.with_motion), extended);
            } else {
                let end = batches.transmission_ends[layer];
                draw_pbr_batches(&mut pass, gpu, &batches.transmission[start..end], false, main_output, look.ext_group);
                start = end;
            }
            if layer + 1 < layers {
                continue;
            }
            if !use_wboit {
                draw_pbr_batches(&mut pass, gpu, &batches.blend, true, main_output, look.ext_group);
                if wire && !defer_crisp_overlays {
                    draw_wireframe_batches(&mut pass, gpu, &batches.transmission);
                    draw_wireframe_batches(&mut pass, gpu, &batches.blend);
                }
                if !defer_crisp_overlays {
                    draw_on_top_overlays(&mut pass, gpu, shapes);
                }
            } else if wire && !defer_crisp_overlays {
                draw_wireframe_batches(&mut pass, gpu, &batches.transmission);
            }
        }
    } else if !use_wboit && (has_blend || has_on_top) {
        let ts = timer.render_pass_writes("透明");
        let mut pass = hdr_pass(cx.encoder, targets, "scene3d.transparent_hdr_pass", false, false, look.with_motion, ts);
        pass.set_bind_group(0, &gpu.frame_bind_group, &[]);
        if has_blend {
            draw_pbr_batches(&mut pass, gpu, &batches.blend, true, main_output, look.ext_group);
            if wire && !defer_crisp_overlays {
                draw_wireframe_batches(&mut pass, gpu, &batches.blend);
            }
        }
        if has_on_top {
            draw_on_top_overlays(&mut pass, gpu, shapes);
        }
    }

    if use_wboit && let Some(oit) = &gpu.wboit {
        let extended = look.ext_group || look.with_motion;
        let [width, height] = targets.size;
        let rows = oit.rows().min(height);
        for y in (0..height).step_by(rows as usize) {
            let h = rows.min(height - y);
            let ts = timer.render_pass_writes("透明");
            if let Some(mut pass) = oit.begin_accum_pass(cx.encoder, &targets.depth_view, ts) {
                pass.set_scissor_rect(0, y, width, h);
                pass.set_bind_group(0, &gpu.frame_bind_group, &[]);
                oit.bind_layers(&mut pass, extended);
                draw_pbr_batches(&mut pass, gpu, &batches.blend, true, oit.output(), extended);
            }
            let ts = timer.render_pass_writes("透明");
            let mut pass = hdr_pass(cx.encoder, targets, "scene3d.oit_composite", false, false, look.with_motion, ts);
            pass.set_scissor_rect(0, y, width, h);
            oit.draw_composite(&mut pass, look.with_motion);
            if !defer_crisp_overlays && y + h == height {
                pass.set_scissor_rect(0, 0, width, height);
                if wire {
                    pass.set_bind_group(0, &gpu.frame_bind_group, &[]);
                    draw_wireframe_batches(&mut pass, gpu, &batches.blend);
                }
                draw_on_top_overlays(&mut pass, gpu, shapes);
            }
        }
    }
}

/// GPU 驱动的两遍遮挡剔除主不透明通道：返回 `(统计回读槽, 是否需要后续执行透明通道)`
#[allow(clippy::too_many_arguments)]
pub(crate) fn encode_opaque_passes_gpu(
    gpu: &GpuState,
    culler: &mut GpuCuller,
    targets: &FrameTargets,
    cx: &mut GpuFrameContext<'_>,
    batches: &FrameBatches,
    shapes: &[ShapeBatch],
    look: &SceneLook,
    camera: Camera3D,
    view: Mat4,
    proj: Mat4,
    frustum: &Frustum,
    occlusion_enabled: bool,
    pre_cleared: bool,
    split_transparent: bool,
    timer: &mut FramePassRecorder<'_>,
) -> (Option<usize>, bool) {
    let has_transmission = !batches.transmission.is_empty();
    let use_wboit = look.wboit && !batches.blend.is_empty() && gpu.wboit.is_some();
    let separate_transparent = split_transparent || has_transmission || use_wboit || (!batches.blend.is_empty() && timer.is_enabled());
    let clear_first = !pre_cleared;

    // 1. 调度 Pass 1 GPU 剔除计算着色器
    let ran_p1 = culler.encode_main_pass1_cull(
        cx.device,
        cx.queue,
        cx.encoder,
        camera,
        view,
        proj,
        frustum,
        targets.size,
        occlusion_enabled,
        timer,
    );

    if occlusion_enabled && ran_p1 {
        // 2. Pass 1 光栅通道（Clear HDR 与反向深度）：画出 Pass 1 间接批次 + 剩余 CPU 不透明批次
        {
            let ts = timer.render_pass_writes("主通道");
            let mut pass = hdr_pass(cx.encoder, targets, "scene3d.main_hdr_gpu_pass1", clear_first, false, false, ts);
            pass.set_bind_group(0, &gpu.frame_bind_group, &[]);
            culler.draw_main_pass(&mut pass, gpu);
            draw_pbr_batches(&mut pass, gpu, &batches.opaque, false, PbrOutputMode::Standard, false);
        }
        // 3. 用 Pass 1 写出的本帧深度构建保守最小深度金字塔（Hi-Z）
        culler.encode_build_hiz(cx.device, cx.queue, cx.encoder, &targets.depth_sample_view, targets.size, gpu.sample_count, timer);
        // 4. Pass 2 计算着色器：用本帧最新深度金字塔测所有 Pass 1 未画出的物体，新露出的当帧立即补画
        culler.encode_main_pass2_cull(cx.device, cx.encoder, timer);
        // 5. Pass 2 光栅通道（Load 保留 Pass 1 颜色和深度）：补画 Pass 2 物体，再画天空/网格/叠加层
        {
            let ts = timer.render_pass_writes("主通道");
            let mut pass = hdr_pass(cx.encoder, targets, "scene3d.main_hdr_gpu_pass2", false, false, false, ts);
            pass.set_bind_group(0, &gpu.frame_bind_group, &[]);
            culler.draw_main_pass(&mut pass, gpu);
            draw_skybox(&mut pass, gpu, look);
            draw_depth_tested_overlays(&mut pass, gpu, shapes, look);
            if !separate_transparent {
                draw_pbr_batches(&mut pass, gpu, &batches.blend, true, PbrOutputMode::Standard, false);
                draw_on_top_overlays(&mut pass, gpu, shapes);
            }
        }
        // 6. 用包含 Pass 1 + Pass 2 全部不透明遮挡体的完整深度刷新 Hi-Z，供下一帧 Pass 1 使用
        culler.encode_build_hiz(cx.device, cx.queue, cx.encoder, &targets.depth_sample_view, targets.size, gpu.sample_count, timer);
    } else {
        // 单遍（仅 GPU 视锥剔除或空场景）：一趟直接画完
        let ts = timer.render_pass_writes("主通道");
        let mut pass = hdr_pass(cx.encoder, targets, "scene3d.main_hdr_gpu_single", clear_first, false, false, ts);
        pass.set_bind_group(0, &gpu.frame_bind_group, &[]);
        if ran_p1 {
            culler.draw_main_pass(&mut pass, gpu);
        }
        draw_pbr_batches(&mut pass, gpu, &batches.opaque, false, PbrOutputMode::Standard, false);
        draw_skybox(&mut pass, gpu, look);
        draw_depth_tested_overlays(&mut pass, gpu, shapes, look);
        if !separate_transparent {
            draw_pbr_batches(&mut pass, gpu, &batches.blend, true, PbrOutputMode::Standard, false);
            draw_on_top_overlays(&mut pass, gpu, shapes);
        }
    }

    let rb_slot = if ran_p1 { culler.encode_copy_stats(cx.encoder) } else { None };
    (rb_slot, separate_transparent)
}

/// TAA 解析完成之后叠加线框与最顶层线/点（直接画到解析后的 `hdr_resolved` 上，不经过时间抗锯齿、不污染历史缓冲）
pub(crate) fn encode_post_taa_overlays_pass(
    gpu: &GpuState,
    targets: &FrameTargets,
    cx: &mut GpuFrameContext<'_>,
    batches: &FrameBatches,
    shapes: &[ShapeBatch],
    shading: ShadingMode,
    timer: &mut FramePassRecorder<'_>,
) {
    let wire = shading == ShadingMode::WireframeOverlay && gpu.wire.is_some();
    let has_on_top = gpu.shapes.is_some() && shapes.iter().any(|b| b.on_top && b.count > 0);
    if !wire && !has_on_top {
        return;
    }
    let ts = timer.render_pass_writes("时间抗锯齿");
    let mut pass = hdr_pass(cx.encoder, targets, "scene3d.post_taa_overlays_pass", false, false, false, ts);
    pass.set_bind_group(0, &gpu.frame_bind_group, &[]);
    if wire {
        draw_wireframe_batches(&mut pass, gpu, &batches.opaque);
        draw_wireframe_batches(&mut pass, gpu, &batches.transmission);
        draw_wireframe_batches(&mut pass, gpu, &batches.blend);
    }
    if has_on_top {
        draw_on_top_overlays(&mut pass, gpu, shapes);
    }
}

/// 路径追踪合成与叠加通道：先把路径追踪输出的 HDR 颜色与首次命中反向深度写进主 HDR / 深度目标，
/// 再叠加参考网格与线/点（带深度测试与总在最上面两层）
#[cfg(feature = "raytracing")]
pub(crate) fn encode_path_trace_overlay_pass(
    gpu: &GpuState,
    targets: &FrameTargets,
    cx: &mut GpuFrameContext<'_>,
    pt: &crate::raytrace::PathTracer,
    shapes: &[ShapeBatch],
    look: &SceneLook,
    timer: &mut FramePassRecorder<'_>,
) {
    let ts = timer.render_pass_writes("路径追踪");
    let mut pass = hdr_pass(cx.encoder, targets, "scene3d.pt_compose_pass", true, false, false, ts);
    pt.draw_blit(&mut pass);
    pass.set_bind_group(0, &gpu.frame_bind_group, &[]);
    draw_depth_tested_overlays(&mut pass, gpu, shapes, look);
    draw_on_top_overlays(&mut pass, gpu, shapes);
}

fn draw_skybox<'a>(pass: &mut wgpu::RenderPass<'a>, gpu: &'a GpuState, look: &SceneLook) {
    if !look.backdrop_visible {
        return;
    }
    if look.with_motion
        && let (Some(pipe), Some(ext)) = (&gpu.aux.skybox_motion, &gpu.ext_frame)
    {
        pass.set_pipeline(pipe);
        pass.set_bind_group(1, &ext.bind_group, &[]);
    } else {
        pass.set_pipeline(gpu.aux.skybox());
    }
    pass.draw(0..3, 0..1);
}

/// 参与深度测试的叠加层：参考网格（含接触阴影）与被物体遮挡的线和点
fn draw_depth_tested_overlays<'a>(pass: &mut wgpu::RenderPass<'a>, gpu: &'a GpuState, shapes: &[ShapeBatch], look: &SceneLook) {
    if look.grid.visible || (look.grid.shadow_catcher && look.dir_shadows) {
        if look.with_motion
            && let (Some(pipe), Some(ext)) = (&gpu.aux.grid_motion, &gpu.ext_frame)
        {
            pass.set_pipeline(pipe);
            pass.set_bind_group(1, &ext.bind_group, &[]);
        } else {
            pass.set_pipeline(gpu.aux.grid());
        }
        pass.draw(0..3, 0..1);
    }
    if let Some(pipelines) = &gpu.shapes {
        pipelines.draw(pass, gpu, shapes, false, look.with_motion);
    }
}

/// 总在最上面的叠加层：不受深度遮挡的线和点
fn draw_on_top_overlays<'a>(pass: &mut wgpu::RenderPass<'a>, gpu: &'a GpuState, shapes: &[ShapeBatch]) {
    if let Some(pipelines) = &gpu.shapes {
        pass.set_bind_group(0, &gpu.frame_bind_group, &[]);
        pipelines.draw(pass, gpu, shapes, true, false);
    }
}

fn hdr_pass<'e>(
    encoder: &'e mut wgpu::CommandEncoder,
    targets: &'e FrameTargets,
    label: &'static str,
    clear: bool,
    clear_stencil: bool,
    with_motion: bool,
    timestamp_writes: Option<wgpu::RenderPassTimestampWrites<'e>>,
) -> wgpu::RenderPass<'e> {
    let (color_view, resolve_target) = match &targets.hdr_msaa_view {
        Some(msaa) => (msaa, Some(&targets.hdr_resolved_view)),
        None => (&targets.hdr_resolved_view, None),
    };
    let (color_load, depth_load) =
        if clear { (wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT), wgpu::LoadOp::Clear(0.0)) } else { (wgpu::LoadOp::Load, wgpu::LoadOp::Load) };
    let stencil_load = if clear || clear_stencil { wgpu::LoadOp::Clear(0) } else { wgpu::LoadOp::Load };
    let hdr_att = Some(wgpu::RenderPassColorAttachment {
        view: color_view,
        depth_slice: None,
        resolve_target,
        ops: wgpu::Operations { load: color_load, store: wgpu::StoreOp::Store },
    });
    let motion_att = if with_motion {
        targets.motion_view.as_ref().map(|mv| wgpu::RenderPassColorAttachment {
            view: mv,
            depth_slice: None,
            resolve_target: None,
            ops: wgpu::Operations {
                load: if clear { wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT) } else { wgpu::LoadOp::Load },
                store: wgpu::StoreOp::Store,
            },
        })
    } else {
        None
    };
    let two_attachments = [hdr_att.clone(), motion_att];
    let one_attachment = [hdr_att];
    let color_attachments: &[Option<wgpu::RenderPassColorAttachment<'_>>] = if with_motion && targets.motion_view.is_some() {
        &two_attachments
    } else {
        &one_attachment
    };
    encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
        label: Some(label),
        color_attachments,
        depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
            view: &targets.depth_view,
            depth_ops: Some(wgpu::Operations { load: depth_load, store: wgpu::StoreOp::Store }),
            stencil_ops: Some(wgpu::Operations { load: stencil_load, store: wgpu::StoreOp::Store }),
        }),
        timestamp_writes,
        occlusion_query_set: None,
        multiview_mask: None,
    })
}

pub(crate) fn draw_pbr_batches<'a>(
    pass: &mut wgpu::RenderPass<'a>,
    gpu: &'a GpuState,
    batches: &[DrawBatch],
    blend: bool,
    output_mode: PbrOutputMode,
    ext_group: bool,
) {
    if batches.is_empty() {
        return;
    }
    let need_ext = ext_group || output_mode.motion();
    if need_ext && let Some(ext) = &gpu.ext_frame {
        pass.set_bind_group(2, &ext.bind_group, &[]);
    }
    let want_motion = output_mode.motion();
    pass.set_vertex_buffer(1, gpu.instance_buf.slice(..));
    for b in batches {
        let (Some(gm), Some(gmat)) = (gpu.meshes.get(&b.mesh), gpu.materials.get(&b.mat)) else {
            continue;
        };
        let key = pbr_key(gpu, b, blend, need_ext, output_mode);
        let Some(pipeline) = gpu.pbr.get(key) else { continue };
        let morph_cache = if b.has_morph { gpu.node_morphs.get(&b.node) } else { None };
        let vb = morph_cache.map_or(&gm.vertex_buf, |c| &c.vertex_buf);
        pass.set_pipeline(pipeline);
        pass.set_bind_group(1, &gmat.bind_group, &[]);
        pass.set_vertex_buffer(0, gm.vertices(vb));
        if key.skinned
            && let Some(sbuf) = &gm.skin_buf
        {
            pass.set_vertex_buffer(2, sbuf.slice(..));
        }
        if key.shader.is_some() {
            // 网格没有自定义顶点数据时绑全零的（准备这一帧时按最大的网格建好了）
            let Some(custom) = gm.custom_buf.as_ref().or(gpu.zero_custom.as_ref()) else { continue };
            pass.set_vertex_buffer(3, custom.slice(..));
        }
        if want_motion {
            let prev_vb = gpu.node_morphs.get(&b.node)
                .filter(|c| c.mesh_id == b.mesh && c.mesh_version == gm.version)
                .map_or(vb, |c| c.previous(&gm.vertex_buf));
            pass.set_vertex_buffer(4, gm.vertices(prev_vb));
        }
        pass.set_index_buffer(gm.indices(), wgpu::IndexFormat::Uint32);
        if !gpu.hierarchy.draw(pass, b) && !gpu.geometry.draw(pass, b) {
            pass.draw_indexed(0..gm.index_count, 0, b.first_instance..(b.first_instance + b.instance_count));
        }
    }
}

pub(crate) fn draw_wireframe_batches<'a>(pass: &mut wgpu::RenderPass<'a>, gpu: &'a GpuState, batches: &[DrawBatch]) {
    let Some(wire) = gpu.wire.as_ref() else { return };
    if batches.is_empty() {
        return;
    }
    pass.set_vertex_buffer(1, gpu.instance_buf.slice(..));
    for b in batches {
        let Some(gm) = gpu.meshes.get(&b.mesh) else { continue };
        let Some((wbuf, wcount)) = &gm.wire_index_buf else { continue };
        let vb = if b.has_morph {
            gpu.node_morphs.get(&b.node).map_or(&gm.vertex_buf, |c| &c.vertex_buf)
        } else {
            &gm.vertex_buf
        };
        if b.skinned
            && let Some(sbuf) = &gm.skin_buf
        {
            pass.set_pipeline(&wire.wireframe_skinned);
            pass.set_vertex_buffer(0, gm.vertices(vb));
            pass.set_vertex_buffer(2, sbuf.slice(..));
        } else {
            pass.set_pipeline(&wire.wireframe);
            pass.set_vertex_buffer(0, gm.vertices(vb));
        }
        pass.set_index_buffer(wbuf.slice(..), wgpu::IndexFormat::Uint32);
        pass.draw_indexed(0..*wcount, 0, b.first_instance..(b.first_instance + b.instance_count));
    }
}

/// 自定义通道画到哪
pub(crate) struct PassTarget<'a> {
    pub(crate) stage: CustomPassStage,
    /// 颜色目标的尺寸（画到 HDR 目标时是渲染分辨率，见 `ResizeLag`）
    pub(crate) size: [u32; 2],
    pub(crate) color_view: &'a wgpu::TextureView,
    pub(crate) color_format: wgpu::TextureFormat,
    pub(crate) hdr_view: &'a wgpu::TextureView,
    pub(crate) depth_view: Option<&'a wgpu::TextureView>,
    pub(crate) depth_sample_view: &'a wgpu::TextureView,
    pub(crate) normal_view: Option<&'a wgpu::TextureView>,
    pub(crate) motion_view: Option<&'a wgpu::TextureView>,
    pub(crate) camera: Camera3D,
    pub(crate) view_proj: Mat4,
}

/// 检查本帧是否有任何场景级或视口级自定义通道注册在指定阶段
pub(crate) fn has_custom_passes(scene_passes: &[SharedPass], own: &[Box<dyn CustomPassHook>], stage: CustomPassStage) -> bool {
    scene_passes.iter().any(|h| crate::lock(h).stage() == stage) || own.iter().any(|h| h.stage() == stage)
}

/// 跑这一阶段的自定义通道：先场景上登记的（不锁着场景，各自有锁），再这个视口自己的（变换手柄等，画在最上面）
pub(crate) fn run_custom_passes(
    scene: &Scene3D,
    scene_passes: &[SharedPass],
    own: &mut [Box<dyn CustomPassHook>],
    cx: &mut GpuFrameContext<'_>,
    target: &PassTarget<'_>,
    timer: &mut FramePassRecorder<'_>,
) {
    let run = |hook: &mut dyn CustomPassHook, cx: &mut GpuFrameContext<'_>, timer: &mut FramePassRecorder<'_>| {
        if hook.stage() != target.stage {
            return;
        }
        let mut ctx = CustomPassContext {
            scene,
            device: cx.device,
            queue: cx.queue,
            encoder: cx.encoder,
            color_view: target.color_view,
            color_format: target.color_format,
            hdr_view: target.hdr_view,
            depth_view: target.depth_view,
            depth_sample_view: target.depth_sample_view,
            normal_view: target.normal_view,
            motion_view: target.motion_view,
            timer: timer.helper(),
            size: target.size,
            camera: target.camera,
            view_proj: target.view_proj,
            time: cx.time.as_secs_f32(),
        };
        hook.encode(&mut ctx);
    };
    for hook in scene_passes {
        run(&mut **crate::lock(hook), cx, timer);
    }
    for hook in own {
        run(&mut **hook, cx, timer);
    }
}
