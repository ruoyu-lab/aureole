//! 这一帧的各个渲染通道：投影（方向光分级阴影、局部光阴影图集）、主通道、透射通道、自定义通道。

use aureole::gpu::{GpuFrameContext, wgpu};

use crate::camera::Camera3D;
use crate::light::{EnvironmentBackdrop, GroundGrid};
use crate::math::Mat4;
use crate::pbr::ShadingMode;
use crate::renderer::batches::{DrawBatch, FrameBatches, ShadowBatch};
use crate::renderer::shapes::ShapeBatch;
use crate::renderer::lighting::{ClusteredLightFrame, LOCAL_SHADOW_UNIFORM_STRIDE};
use crate::renderer::shadow::{CASCADE_COUNT, CASCADE_UNIFORM_STRIDE};
use crate::renderer::demand::pbr_key;
use crate::renderer::{FrameTargets, GpuState};
use crate::extend::{CustomPassContext, CustomPassHook, CustomPassStage};
use crate::scene::{Scene3D, SharedPass};

/// 投影的深度通道：方向光三级阴影，再按需画局部光阴影图集（每个光只画和它视锥相交的物体）
pub(crate) fn encode_shadow_passes(gpu: &GpuState, cx: &mut GpuFrameContext<'_>, batches: &FrameBatches, dir_shadows: bool, clustered: &ClusteredLightFrame) {
    if dir_shadows {
        for c_idx in 0..CASCADE_COUNT {
            let mut pass = depth_pass(cx.encoder, "scene3d.csm_shadow_pass", &gpu.shadow.layer_views[c_idx]);
            if !batches.shadow.is_empty() {
                pass.set_bind_group(0, &gpu.shadow.bind_group, &[(c_idx as u64 * CASCADE_UNIFORM_STRIDE) as u32]);
                pass.set_vertex_buffer(1, gpu.instance_buf.slice(..));
                draw_shadow_batches(&mut pass, gpu, batches.shadow.iter());
            }
        }
    }
    if let Some((local_bg, layer_views)) = gpu.local_shadow.prepare_pass(cx.queue, &clustered.shadow_slots) {
        for slot in &clustered.shadow_slots {
            let mut pass = depth_pass(cx.encoder, "scene3d.local_shadow_pass", &layer_views[slot.layer as usize]);
            if !batches.shadow.is_empty() {
                pass.set_bind_group(0, local_bg, &[(u64::from(slot.layer) * LOCAL_SHADOW_UNIFORM_STRIDE) as u32]);
                pass.set_vertex_buffer(1, gpu.instance_buf.slice(..));
                let visible = batches.shadow.iter().filter(|b| b.world_aabb.is_none_or(|aabb| slot.frustum.intersects_aabb(aabb)));
                draw_shadow_batches(&mut pass, gpu, visible);
            }
        }
    }
}

fn depth_pass<'e>(encoder: &'e mut wgpu::CommandEncoder, label: &'static str, view: &wgpu::TextureView) -> wgpu::RenderPass<'e> {
    encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
        label: Some(label),
        color_attachments: &[],
        depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
            view,
            depth_ops: Some(wgpu::Operations { load: wgpu::LoadOp::Clear(1.0), store: wgpu::StoreOp::Store }),
            stencil_ops: None,
        }),
        timestamp_writes: None,
        occlusion_query_set: None,
        multiview_mask: None,
    })
}

fn draw_shadow_batches<'a>(pass: &mut wgpu::RenderPass<'_>, gpu: &GpuState, batches: impl Iterator<Item = &'a ShadowBatch>) {
    for b in batches {
        let Some(gm) = gpu.meshes.get(&b.mesh) else { continue };
        let vb = if b.has_morph { gpu.node_morphs.get(&b.node).map_or(&gm.vertex_buf, |c| &c.vertex_buf) } else { &gm.vertex_buf };
        if b.skinned
            && let Some(sbuf) = &gm.skin_buf
        {
            pass.set_pipeline(&gpu.shadow.skinned_pipeline);
            pass.set_vertex_buffer(0, vb.slice(..));
            pass.set_vertex_buffer(2, sbuf.slice(..));
        } else {
            pass.set_pipeline(&gpu.shadow.pipeline);
            pass.set_vertex_buffer(0, vb.slice(..));
        }
        pass.set_index_buffer(gm.index_buf.slice(..), wgpu::IndexFormat::Uint32);
        pass.draw_indexed(0..gm.index_count, 0, b.first_instance..(b.first_instance + b.instance_count));
    }
}

/// 主 HDR 通道（不透明、背景、参考网格；没有透射玻璃时连半透明一起画），有透射玻璃时再接一个透射通道
pub(crate) struct SceneLook {
    pub(crate) backdrop_visible: bool,
    pub(crate) grid: GroundGrid,
    pub(crate) shading: ShadingMode,
    pub(crate) dir_shadows: bool,
}

impl SceneLook {
    pub(crate) fn new(backdrop: &EnvironmentBackdrop, grid: GroundGrid, shading: ShadingMode, dir_shadows: bool) -> Self {
        Self { backdrop_visible: !matches!(backdrop, EnvironmentBackdrop::Transparent), grid, shading, dir_shadows }
    }
}

pub(crate) fn encode_geometry_passes(
    gpu: &GpuState,
    targets: &FrameTargets,
    cx: &mut GpuFrameContext<'_>,
    batches: &FrameBatches,
    shapes: &[ShapeBatch],
    look: &SceneLook,
) {
    let wire = look.shading == ShadingMode::WireframeOverlay;
    let has_transmission = !batches.transmission.is_empty();
    {
        let mut pass = hdr_pass(cx.encoder, targets, "scene3d.main_hdr_pass", true);
        pass.set_bind_group(0, &gpu.frame_bind_group, &[]);
        draw_pbr_batches(&mut pass, gpu, &batches.opaque, false);
        if look.backdrop_visible {
            pass.set_pipeline(&gpu.aux.skybox);
            pass.draw(0..3, 0..1);
        }
        if look.grid.visible || (look.grid.shadow_catcher && look.dir_shadows) {
            pass.set_pipeline(&gpu.aux.grid);
            pass.draw(0..3, 0..1);
        }
        // 被挡的线和点画在不透明物体之后、半透明之前（半透明的东西后面的线能透出来）
        if let Some(pipelines) = &gpu.shapes {
            pipelines.draw(&mut pass, gpu, shapes, false);
        }
        if !has_transmission {
            if wire {
                draw_wireframe_batches(&mut pass, gpu, &batches.opaque);
                draw_wireframe_batches(&mut pass, gpu, &batches.blend);
            }
            draw_pbr_batches(&mut pass, gpu, &batches.blend, true);
            // 总在最上面的线和点最后画
            if let Some(pipelines) = &gpu.shapes {
                pass.set_bind_group(0, &gpu.frame_bind_group, &[]);
                pipelines.draw(&mut pass, gpu, shapes, true);
            }
        }
    }
    // 透射玻璃：先把不透明背景拷一份给折射采样，再画玻璃和半透明
    if has_transmission {
        let extent = wgpu::Extent3d { width: targets.size[0], height: targets.size[1], depth_or_array_layers: 1 };
        if let Some((copy, _)) = &targets.scene_color_copy {
            cx.encoder.copy_texture_to_texture(targets.hdr_resolved.as_image_copy(), copy.as_image_copy(), extent);
        }
        let mut pass = hdr_pass(cx.encoder, targets, "scene3d.transmission_hdr_pass", false);
        pass.set_bind_group(0, &gpu.frame_bind_group, &[]);
        draw_pbr_batches(&mut pass, gpu, &batches.transmission, false);
        draw_pbr_batches(&mut pass, gpu, &batches.blend, true);
        if wire {
            draw_wireframe_batches(&mut pass, gpu, &batches.opaque);
            draw_wireframe_batches(&mut pass, gpu, &batches.transmission);
            draw_wireframe_batches(&mut pass, gpu, &batches.blend);
        }
        if let Some(pipelines) = &gpu.shapes {
            pass.set_bind_group(0, &gpu.frame_bind_group, &[]);
            pipelines.draw(&mut pass, gpu, shapes, true);
        }
    }
}

fn hdr_pass<'e>(encoder: &'e mut wgpu::CommandEncoder, targets: &FrameTargets, label: &'static str, clear: bool) -> wgpu::RenderPass<'e> {
    let (color_view, resolve_target) = match &targets.hdr_msaa_view {
        Some(msaa) => (msaa, Some(&targets.hdr_resolved_view)),
        None => (&targets.hdr_resolved_view, None),
    };
    let (color_load, depth_load) =
        if clear { (wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT), wgpu::LoadOp::Clear(0.0)) } else { (wgpu::LoadOp::Load, wgpu::LoadOp::Load) };
    encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
        label: Some(label),
        color_attachments: &[Some(wgpu::RenderPassColorAttachment {
            view: color_view,
            depth_slice: None,
            resolve_target,
            ops: wgpu::Operations { load: color_load, store: wgpu::StoreOp::Store },
        })],
        depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
            view: &targets.depth_view,
            depth_ops: Some(wgpu::Operations { load: depth_load, store: wgpu::StoreOp::Store }),
            stencil_ops: None,
        }),
        timestamp_writes: None,
        occlusion_query_set: None,
        multiview_mask: None,
    })
}

pub(crate) fn draw_pbr_batches<'a>(pass: &mut wgpu::RenderPass<'a>, gpu: &'a GpuState, batches: &[DrawBatch], blend: bool) {
    if batches.is_empty() {
        return;
    }
    pass.set_vertex_buffer(1, gpu.instance_buf.slice(..));
    for b in batches {
        let (Some(gm), Some(gmat)) = (gpu.meshes.get(&b.mesh), gpu.materials.get(&b.mat)) else {
            continue;
        };
        let key = pbr_key(gpu, b, blend);
        let Some(pipeline) = gpu.pbr.get(key) else { continue };
        let vb = if b.has_morph { gpu.node_morphs.get(&b.node).map_or(&gm.vertex_buf, |c| &c.vertex_buf) } else { &gm.vertex_buf };
        pass.set_pipeline(pipeline);
        pass.set_bind_group(1, &gmat.bind_group, &[]);
        pass.set_vertex_buffer(0, vb.slice(..));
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
        pass.set_index_buffer(gm.index_buf.slice(..), wgpu::IndexFormat::Uint32);
        pass.draw_indexed(0..gm.index_count, 0, b.first_instance..(b.first_instance + b.instance_count));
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
            pass.set_vertex_buffer(0, vb.slice(..));
            pass.set_vertex_buffer(2, sbuf.slice(..));
        } else {
            pass.set_pipeline(&wire.wireframe);
            pass.set_vertex_buffer(0, vb.slice(..));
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
    pub(crate) depth_view: Option<&'a wgpu::TextureView>,
    pub(crate) camera: Camera3D,
    pub(crate) view_proj: Mat4,
}

/// 跑这一阶段的自定义通道：先场景上登记的（不锁着场景，各自有锁），再这个视口自己的（变换手柄等，画在最上面）
pub(crate) fn run_custom_passes(
    scene: &Scene3D,
    scene_passes: &[SharedPass],
    own: &mut [Box<dyn CustomPassHook>],
    cx: &mut GpuFrameContext<'_>,
    target: &PassTarget<'_>,
) {
    let run = |hook: &mut dyn CustomPassHook, cx: &mut GpuFrameContext<'_>| {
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
            depth_view: target.depth_view,
            size: target.size,
            camera: target.camera,
            view_proj: target.view_proj,
            time: cx.time,
        };
        hook.encode(&mut ctx);
    };
    for hook in scene_passes {
        run(&mut **crate::lock(hook), cx);
    }
    for hook in own {
        run(&mut **hook, cx);
    }
}
