//! 按需建：管线和渲染目标在某一帧第一次要用时才建。
//!
//! 一个视口启动时以前要建 8 套材质管线、线框、后处理、屏幕空间反射、拾取的管线（约 29 ms），
//! 现在只建这一帧真用到的；全屏的折射副本、泛光和环境光遮蔽的目标也只在开了对应效果时才占显存。

mod compile;

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use aureole::gpu::wgpu;

use crate::geometry::CUSTOM_STRIDE;
use crate::renderer::batches::{DrawBatch, FrameBatches};
use crate::renderer::clip::ClipCapPipelines;
use crate::renderer::frame::ShaderChange;
use crate::renderer::grid::{HDR_FORMAT, WirePipelines};
use crate::renderer::oit::WboitResources;
use crate::renderer::pick::GpuPickPass;
use crate::renderer::post::PostPipelines;
use crate::renderer::shaders::{PbrOutputMode, build_pbr_shader_source};
use crate::renderer::taa::{ExtFrameResources, TaaPass};
use crate::renderer::{FrameTargets, GpuState, create_pbr_pipeline};
use crate::scene::{MaterialId, ShaderId};

/// 一个主光栅通道的预热请求。直接传材质编号表示普通网格和独立实例。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MaterialWarmup {
    /// 场景里的材质编号，预热时读取当时的材质和着色器版本。
    pub mat: MaterialId,
    /// 是否要预热带骨骼蒙皮的变体。
    pub skinned: bool,
}

impl From<MaterialId> for MaterialWarmup {
    fn from(mat: MaterialId) -> Self {
        Self { mat, skinned: false }
    }
}

/// 一套材质管线的几种变体：用哪个着色器、蒙皮与否、混合与否、双面与否、是否绑定扩展帧组、输出形态
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct PbrKey {
    /// 自定义着色器（编号和版本）；`None` 是标准着色
    pub(crate) shader: Option<(ShaderId, u64)>,
    pub(crate) skinned: bool,
    pub(crate) blend: bool,
    pub(crate) double_sided: bool,
    pub(crate) ext_group: bool,
    pub(crate) output_mode: PbrOutputMode,
}

/// 一个自定义着色器在这块 GPU 上的样子
struct CustomShader {
    version: u64,
    source: Arc<str>,
    /// 用户源码是否定义了自定义顶点阶段 `fn vertex(input, v)`
    has_vertex: bool,
    /// 某个变体（`ext_group, output_mode`）编译失败后整个自定义着色器回退到标准着色
    failed: bool,
    /// 按 `(ext_group, output_mode)` 缓存编译好的着色器模块
    modules: HashMap<(bool, PbrOutputMode), wgpu::ShaderModule>,
}

/// 自定义着色器在显卡上出的错：(编号, 版本, 原因)
pub(crate) type ShaderFailure = (ShaderId, u64, String);

/// 材质管线：标准着色器和布局一开始就有（便宜），各个变体、扩展变体和自定义着色器第一次画到时才建
pub(crate) struct PbrPipelines {
    ticket: Option<compile::Ticket>,
    layout: wgpu::PipelineLayout,
    ext_layout: Option<wgpu::PipelineLayout>,
    layered_layouts: [Option<wgpu::PipelineLayout>; 2],
    glass_layouts: [Option<wgpu::PipelineLayout>; 2],
    shader: wgpu::ShaderModule,
    std_variant_shaders: HashMap<(bool, PbrOutputMode), wgpu::ShaderModule>,
    sample_count: u32,
    depth_format: wgpu::TextureFormat,
    variants: HashMap<PbrKey, wgpu::RenderPipeline>,
    custom: HashMap<ShaderId, CustomShader>,
}

impl PbrPipelines {
    pub(crate) fn new(
        layout: wgpu::PipelineLayout,
        shader: wgpu::ShaderModule,
        sample_count: u32,
        depth_format: wgpu::TextureFormat,
    ) -> Self {
        Self {
            ticket: None,
            layout,
            ext_layout: None,
            layered_layouts: [None, None],
            glass_layouts: [None, None],
            shader,
            std_variant_shaders: HashMap::new(),
            sample_count,
            depth_format,
            variants: HashMap::new(),
            custom: HashMap::new(),
        }
    }

    pub(super) fn compiling(&self) -> bool {
        self.ticket.is_some()
    }

    pub(super) fn count(&self) -> usize {
        self.variants.len()
    }

    /// 运行中切换采样数时更新 `sample_count` 并清空已建管线变体（按需重建）
    pub(crate) fn set_sample_count(&mut self, sample_count: u32) {
        if self.sample_count != sample_count {
            self.sample_count = sample_count;
            self.ticket = None;
            self.layered_layouts = [None, None];
            self.variants.clear();
        }
    }

    /// 按需创建包含 `@group(2)` 扩展帧绑定的管线布局
    pub(crate) fn ensure_ext_layout(
        &mut self,
        device: &wgpu::Device,
        frame_bgl: &wgpu::BindGroupLayout,
        mat_bgl: &wgpu::BindGroupLayout,
        ext_bgl: &wgpu::BindGroupLayout,
    ) {
        if self.ext_layout.is_none() {
            self.ext_layout = Some(device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some("scene3d.pbr_ext_pipeline_layout"),
                bind_group_layouts: &[Some(frame_bgl), Some(mat_bgl), Some(ext_bgl)],
                immediate_size: 0,
            }));
        }
    }

    /// 自定义着色器新加、换了代码或删了：换了代码的丢掉旧模块和旧管线（下次用到时按新代码建）
    pub(crate) fn sync_shaders(&mut self, changes: Vec<ShaderChange>, live: Option<&HashSet<ShaderId>>) {
        for c in changes {
            self.variants.retain(|k, _| k.shader.is_none_or(|(id, _)| id != c.id));
            let (has_vertex, _) = crate::shader::shader_entry_points(&c.source);
            self.custom.insert(
                c.id,
                CustomShader { version: c.version, source: c.source, has_vertex, failed: false, modules: HashMap::new() },
            );
        }
        if let Some(live) = live {
            self.custom.retain(|id, _| live.contains(id));
            self.variants.retain(|k, _| k.shader.is_none_or(|(id, _)| live.contains(&id)));
        }
        self.discard_stale();
    }

    /// 材质套的着色器现在能不能用：没登记、删了或在这块 GPU 上编译失败的按标准着色
    pub(crate) fn usable(&self, shader: Option<ShaderId>) -> Option<(ShaderId, u64)> {
        let id = shader?;
        let c = self.custom.get(&id)?;
        (!c.failed).then_some((id, c.version))
    }

    /// 材质套的自定义着色器是否可用且定义了 `fn vertex`
    pub(crate) fn has_vertex_shader(&self, shader: Option<ShaderId>) -> bool {
        let Some(id) = shader else { return false };
        self.custom.get(&id).is_some_and(|c| !c.failed && c.has_vertex)
    }

    /// 返回自定义顶点着色器的 `(ShaderId, version, source)`；未定义 `vertex` 或编译失败时返回 `None`
    pub(crate) fn vertex_shader_source(&self, shader: Option<ShaderId>) -> Option<(ShaderId, u64, &str)> {
        let id = shader?;
        let c = self.custom.get(&id)?;
        (!c.failed && c.has_vertex).then_some((id, c.version, c.source.as_ref()))
    }

    /// 自定义着色器在这块 GPU 上用不了：丢掉它的模块和管线，改建标准着色的变体
    fn fail(&mut self, device: &wgpu::Device, key: PbrKey, message: String) -> Option<ShaderFailure> {
        let (id, version) = key.shader?;
        if let Some(c) = self.custom.get_mut(&id) {
            c.failed = true;
            c.modules.clear();
        }
        self.variants.retain(|k, _| k.shader.is_none_or(|(other, _)| other != id));
        self.discard_stale();
        self.ensure(device, PbrKey { shader: None, ..key });
        Some((id, version, message))
    }

    pub(crate) fn get(&self, key: PbrKey) -> Option<&wgpu::RenderPipeline> {
        self.variants.get(&key)
    }
}

/// 在错误范围里建 GPU 对象：出错时拿到原因，不交给设备的未捕获错误处理（那会让整帧失效）。
/// 本机的 wgpu 建对象时就校验完了，弹出范围拿到的结果是现成的，不用等
fn catching<T>(device: &wgpu::Device, build: impl FnOnce() -> T) -> Result<T, String> {
    let internal = device.push_error_scope(wgpu::ErrorFilter::Internal);
    let validation = device.push_error_scope(wgpu::ErrorFilter::Validation);
    let value = build();
    let errors = [ready_now(validation.pop()), ready_now(internal.pop())];
    match errors.into_iter().flatten().next() {
        Some(error) => Err(error.to_string()),
        None => Ok(value),
    }
}

/// 取一个已经有结果的 future 的结果（还没有结果时当作没有错）
fn ready_now<T>(future: impl Future<Output = Option<T>>) -> Option<T> {
    let mut future = std::pin::pin!(future);
    let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
    match future.as_mut().poll(&mut cx) {
        std::task::Poll::Ready(value) => value,
        std::task::Poll::Pending => None,
    }
}

/// 这一帧要用到的东西
pub(crate) struct FrameNeeds {
    pub(crate) staging: bool,
    pub(crate) shading: crate::ShadingMode,
    pub(crate) post: bool,
    pub(crate) reflections: bool,
    pub(crate) wireframe: bool,
    pub(crate) picking: bool,
    pub(crate) clip_caps: bool,
    pub(crate) clip_active: bool,
    pub(crate) motion: bool,
    pub(crate) ext_group: bool,
    pub(crate) wboit: bool,
    pub(crate) transparency_layers: u8,
    pub(crate) depth_layers: usize,
}

/// 建好之后哪些绑定组要重建，哪些自定义着色器在显卡上出了错
#[derive(Default)]
pub(crate) struct Rebind {
    pub(crate) frame: bool,
    pub(crate) tonemap: bool,
    pub(crate) shader_errors: Vec<ShaderFailure>,
}

/// 把这一帧要用、还没建的管线和目标建上
pub(crate) fn prepare(
    gpu: &mut GpuState,
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    batches: &FrameBatches,
    needs: &FrameNeeds,
    warmup: &mut std::collections::VecDeque<MaterialWarmup>,
) -> Rebind {
    let mut rebind = Rebind::default();
    rebind.shader_errors.extend(gpu.pbr.collect(device));
    let need_ext = needs.ext_group || needs.motion;
    if need_ext {
        let ext = gpu.ext_frame.get_or_insert_with(|| {
            ExtFrameResources::new(device, queue, &gpu.default_white_lin_view, &gpu.fallback_black_view)
        });
        gpu.pbr.ensure_ext_layout(device, &gpu.frame_bgl, &gpu.mat_bgl, &ext.bgl);
    }
    if needs.motion {
        if gpu.taa.is_none() {
            gpu.taa = Some(TaaPass::new(device));
        }
        if let Some(ext) = &gpu.ext_frame {
            gpu.aux.ensure_motion(device, &gpu.frame_bgl, &ext.bgl, gpu.sample_count, gpu.depth_format);
        }
    }

    let main_output = if needs.motion { PbrOutputMode::Motion } else { PbrOutputMode::Standard };
    let layer_layout = |capture: &wgpu::BindGroupLayout| {
        let mut layouts = vec![Some(&gpu.frame_bgl), Some(&gpu.mat_bgl)];
        if need_ext { layouts.push(Some(&gpu.ext_frame.as_ref().unwrap().bgl)); }
        layouts.push(Some(capture));
        device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("scene3d.pbr_layers"), bind_group_layouts: &layouts, immediate_size: 0,
        })
    };
    let layered_glass = needs.depth_layers >= 2;
    if layered_glass && !batches.transmission.is_empty() && let Some(targets) = &gpu.targets {
        super::refraction::Depths::ensure(&mut gpu.glass, device, queue, targets.size, gpu.sample_count, needs.depth_layers);
    } else {
        gpu.glass = None;
    }
    let glass_output = if layered_glass && (gpu.glass.is_some() || !warmup.is_empty()) {
        gpu.pbr.glass_layouts[usize::from(need_ext)].get_or_insert_with(|| match &gpu.glass {
            Some(depths) => layer_layout(&depths.layout),
            None => layer_layout(&super::refraction::Depths::layout(device)),
        });
        PbrOutputMode::Glass { samples: gpu.sample_count, motion: needs.motion }
    } else {
        main_output
    };
    let blend_output = if needs.wboit && (!batches.blend.is_empty() || !warmup.is_empty()) {
        if gpu.wboit.as_ref().is_some_and(|w| w.capacity != needs.transparency_layers) {
            gpu.wboit = None;
        }
        let oit = gpu.wboit.get_or_insert_with(|| {
            WboitResources::new(device, gpu.sample_count, gpu.depth_format, needs.transparency_layers)
        });
        if let Some(capture) = &oit.capture {
            gpu.pbr.layered_layouts[usize::from(need_ext)].get_or_insert_with(|| layer_layout(capture));
        }
        if !batches.blend.is_empty() && let Some(targets) = gpu.targets.as_ref() {
            oit.ensure_targets(device, targets.size, &targets.depth_sample_view, needs.motion);
        }
        oit.output()
    } else {
        gpu.wboit = None;
        main_output
    };

    let mut zero_custom = 0u64;
    for (list, blend, output_mode) in [
        (&batches.opaque, false, main_output),
        (&batches.transmission, false, glass_output),
        (&batches.blend, true, blend_output),
    ] {
        for b in list {
            let key = pbr_key(gpu, b, blend, need_ext, output_mode);
            rebind.shader_errors.extend(gpu.pbr.ensure(device, key));
            // 自定义着色器画没有自定义顶点数据的网格：绑一块够长的全零数据
            if gpu.pbr.usable(b.shader).is_some()
                && let Some(gm) = gpu.meshes.get(&b.mesh)
                && gm.custom_buf.is_none()
            {
                zero_custom = zero_custom.max(u64::from(gm.vertex_count.max(1)) * CUSTOM_STRIDE);
            }
        }
    }
    // 先满足本帧绘制。每个视口最多一个后台任务，每帧也限制检查缓存命中和失效请求的数量。
    let limit = if needs.staging { warmup.len() } else { 64 };
    for _ in 0..limit {
        if gpu.pbr.compiling() { break; }
        let Some(request) = warmup.pop_front() else { break };
        let Some(mat) = gpu.materials.get(&request.mat).map(|m| &m.cached) else { continue };
        let mode = super::batches::draw_mode(needs.shading, mat.transmission, mat.alpha_mode, mat.double_sided);
        let key = PbrKey {
            shader: gpu.pbr.usable(mat.shader),
            skinned: request.skinned,
            blend: mode.blend,
            double_sided: mode.double_sided,
            ext_group: need_ext,
            output_mode: if mode.blend { blend_output } else if mode.transmission { glass_output } else { main_output },
        };
        if needs.staging {
            // 整套管线已在工作线程上，直接编译，不再向同一个队列嵌套派发。
            rebind.shader_errors.extend(gpu.pbr.ensure(device, key));
        } else if !gpu.pbr.variants.contains_key(&key) {
            if !gpu.pbr.submit(device, key) {
                warmup.push_front(request);
            }
            break;
        }
    }
    for b in &batches.shadow {
        if let Some((sid, ver, src)) = gpu.pbr.vertex_shader_source(b.shader) {
            let skinned = b.skinned && gpu.meshes.get(&b.mesh).is_some_and(|m| m.skin_buf.is_some());
            gpu.shadow.ensure_custom(device, &gpu.mat_bgl, sid, ver, src, skinned, needs.clip_active);
            if let Some(gm) = gpu.meshes.get(&b.mesh)
                && gm.custom_buf.is_none()
            {
                zero_custom = zero_custom.max(u64::from(gm.vertex_count.max(1)) * CUSTOM_STRIDE);
            }
        }
    }
    if zero_custom > gpu.zero_custom.as_ref().map_or(0, wgpu::Buffer::size) {
        gpu.zero_custom = Some(device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("scene3d.zero_custom_vb"),
            size: zero_custom.next_power_of_two(),
            usage: wgpu::BufferUsages::VERTEX,
            mapped_at_creation: false,
        }));
    }
    if needs.wireframe && gpu.wire.is_none() {
        gpu.wire = Some(WirePipelines::new(device, &gpu.frame_bgl, gpu.sample_count, gpu.depth_format));
    }
    if needs.clip_caps {
        let cap = gpu
            .clip_cap
            .get_or_insert_with(|| ClipCapPipelines::new(device, &gpu.frame_bgl, gpu.sample_count, gpu.depth_format));
        if needs.motion
            && let Some(ext) = &gpu.ext_frame
        {
            cap.ensure_motion(device, &gpu.frame_bgl, &ext.bgl, gpu.sample_count, gpu.depth_format);
        }
    }
    if needs.post {
        let post = gpu.post.get_or_insert_with(|| PostPipelines::new(device, gpu.sample_count));
        if let Some(targets) = gpu.targets.as_mut()
            && targets.post.is_none()
        {
            targets.post = Some(post.create_targets(device, targets.size, &targets.hdr_resolved_view, &targets.depth_sample_view));
            rebind.tonemap = true;
        }
    }
    #[cfg(feature = "reflections")]
    if needs.reflections && gpu.ssr.is_none() {
        gpu.ssr = Some(crate::renderer::ssr::SsrResources::new(device, queue, &gpu.frame_bgl, &gpu.mat_bgl, gpu.sample_count));
    }
    #[cfg(not(feature = "reflections"))]
    let _ = (needs.reflections, queue);
    if !batches.transmission.is_empty()
        && let Some(targets) = gpu.targets.as_mut()
        && targets.scene_color_copy.is_none()
    {
        targets.scene_color_copy = Some(scene_color_copy(device, targets.size));
        rebind.frame = true;
    }
    if needs.picking && gpu.pick_pass.is_none() {
        gpu.pick_pass = Some(GpuPickPass::new(device));
    }
    rebind
}

/// 这一批用哪种材质管线：网格真有蒙皮数据时才用蒙皮管线，自定义着色器能用时才用它（和画的时候一样判断）
pub(crate) fn pbr_key(gpu: &GpuState, b: &DrawBatch, blend: bool, ext_group: bool, output_mode: PbrOutputMode) -> PbrKey {
    let skinned = b.skinned && gpu.meshes.get(&b.mesh).is_some_and(|m| m.skin_buf.is_some());
    PbrKey {
        shader: gpu.pbr.usable(b.shader),
        skinned,
        blend,
        double_sided: b.double_sided,
        ext_group: ext_group || output_mode.motion(),
        output_mode,
    }
}

/// 透射玻璃折射时采样的不透明背景副本（全分辨率，只在这一帧有透射物体时才建）
fn scene_color_copy(device: &wgpu::Device, size: [u32; 2]) -> (wgpu::Texture, wgpu::TextureView) {
    let tex = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("scene3d.scene_color_copy"),
        size: wgpu::Extent3d { width: size[0], height: size[1], depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: HDR_FORMAT,
        usage: wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::TEXTURE_BINDING,
        view_formats: &[],
    });
    let view = tex.create_view(&wgpu::TextureViewDescriptor::default());
    (tex, view)
}

/// 色调映射的输入：没开的效果绑一张 1×1 的黑图（着色器里按强度跳过）
pub(crate) fn tonemap_bind_group(gpu: &GpuState, device: &wgpu::Device, targets: &FrameTargets) -> wgpu::BindGroup {
    let black = &gpu.fallback_black_view;
    let bloom = targets.post.as_ref().map_or(black, |p| p.bloom_view());
    let ssao = targets.post.as_ref().map_or(black, |p| p.ssao_view());
    #[cfg(feature = "reflections")]
    let ssr = gpu.ssr.as_ref().map_or(black, |s| s.final_view());
    #[cfg(not(feature = "reflections"))]
    let ssr = black;
    gpu.tonemap.create_bind_group(device, &targets.hdr_resolved_view, bloom, ssao, ssr, &targets.depth_sample_view)
}
