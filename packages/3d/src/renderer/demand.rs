//! 按需建：管线和渲染目标在某一帧第一次要用时才建。
//!
//! 一个视口启动时以前要建 8 套材质管线、线框、后处理、屏幕空间反射、拾取的管线（约 29 ms），
//! 现在只建这一帧真用到的；全屏的折射副本、泛光和环境光遮蔽的目标也只在开了对应效果时才占显存。

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use aureole::gpu::wgpu;

use crate::geometry::CUSTOM_STRIDE;
use crate::renderer::batches::{DrawBatch, FrameBatches};
use crate::renderer::frame::ShaderChange;
use crate::renderer::grid::{HDR_FORMAT, WirePipelines};
use crate::renderer::pick::GpuPickPass;
use crate::renderer::post::PostPipelines;
use crate::renderer::shaders::custom_pbr_shader_source;
use crate::renderer::{FrameTargets, GpuState, create_pbr_pipeline};
use crate::scene::ShaderId;

/// 一套材质管线的几种变体：用哪个着色器、蒙皮与否、混合与否、双面与否
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct PbrKey {
    /// 自定义着色器（编号和版本）；`None` 是标准着色
    pub(crate) shader: Option<(ShaderId, u64)>,
    pub(crate) skinned: bool,
    pub(crate) blend: bool,
    pub(crate) double_sided: bool,
}

/// 一个自定义着色器在这块 GPU 上的样子
struct CustomShader {
    version: u64,
    source: Arc<str>,
    /// 第一次用到时编译；编译或建管线失败时是 `Err`，用它的材质按标准着色画
    module: Option<Result<wgpu::ShaderModule, ()>>,
}

/// 自定义着色器在显卡上出的错：(编号, 版本, 原因)
pub(crate) type ShaderFailure = (ShaderId, u64, String);

/// 材质管线：标准着色器和布局一开始就有（便宜），各个变体和自定义着色器第一次画到时才建
pub(crate) struct PbrPipelines {
    layout: wgpu::PipelineLayout,
    shader: wgpu::ShaderModule,
    sample_count: u32,
    variants: HashMap<PbrKey, wgpu::RenderPipeline>,
    custom: HashMap<ShaderId, CustomShader>,
}

impl PbrPipelines {
    pub(crate) fn new(layout: wgpu::PipelineLayout, shader: wgpu::ShaderModule, sample_count: u32) -> Self {
        Self { layout, shader, sample_count, variants: HashMap::new(), custom: HashMap::new() }
    }

    /// 自定义着色器新加、换了代码或删了：换了代码的丢掉旧模块和旧管线（下次用到时按新代码建）
    pub(crate) fn sync_shaders(&mut self, changes: Vec<ShaderChange>, live: Option<&HashSet<ShaderId>>) {
        for c in changes {
            self.variants.retain(|k, _| k.shader.is_none_or(|(id, _)| id != c.id));
            self.custom.insert(c.id, CustomShader { version: c.version, source: c.source, module: None });
        }
        if let Some(live) = live {
            self.custom.retain(|id, _| live.contains(id));
            self.variants.retain(|k, _| k.shader.is_none_or(|(id, _)| live.contains(&id)));
        }
    }

    /// 材质套的着色器现在能不能用：没登记、删了或在这块 GPU 上编译失败的按标准着色
    pub(crate) fn usable(&self, shader: Option<ShaderId>) -> Option<(ShaderId, u64)> {
        let id = shader?;
        let c = self.custom.get(&id)?;
        (!matches!(c.module, Some(Err(())))).then_some((id, c.version))
    }

    /// 建这个变体（还没建的话）。自定义着色器在错误范围里编译、建管线：出错时记下原因、
    /// 这个着色器以后按标准着色画（不让它的错变成整帧提交失败），返回原因
    fn ensure(&mut self, device: &wgpu::Device, key: PbrKey) -> Option<ShaderFailure> {
        if self.variants.contains_key(&key) {
            return None;
        }
        let Some((id, _)) = key.shader else {
            let pipeline = create_pbr_pipeline(device, &self.layout, &self.shader, self.sample_count, key);
            self.variants.insert(key, pipeline);
            return None;
        };
        let c = self.custom.get_mut(&id)?;
        if c.module.is_none() {
            let (source, _) = custom_pbr_shader_source(&c.source);
            let compiled = catching(device, || {
                device.create_shader_module(wgpu::ShaderModuleDescriptor { label: Some("scene3d.custom_shader"), source: wgpu::ShaderSource::Wgsl(source.into()) })
            });
            match compiled {
                Ok(module) => c.module = Some(Ok(module)),
                Err(message) => return self.fail(device, key, message),
            }
        }
        let Some(Ok(module)) = &c.module else { return None };
        let built = catching(device, || {
            create_pbr_pipeline(device, &self.layout, module, self.sample_count, key)
        });
        match built {
            Ok(pipeline) => {
                self.variants.insert(key, pipeline);
                None
            }
            Err(message) => self.fail(device, key, message),
        }
    }

    /// 自定义着色器在这块 GPU 上用不了：丢掉它的模块和管线，改建标准着色的变体
    fn fail(&mut self, device: &wgpu::Device, key: PbrKey, message: String) -> Option<ShaderFailure> {
        let (id, version) = key.shader?;
        if let Some(c) = self.custom.get_mut(&id) {
            c.module = Some(Err(()));
        }
        self.variants.retain(|k, _| k.shader.is_none_or(|(other, _)| other != id));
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
    pub(crate) post: bool,
    pub(crate) reflections: bool,
    pub(crate) wireframe: bool,
    pub(crate) picking: bool,
}

/// 建好之后哪些绑定组要重建，哪些自定义着色器在显卡上出了错
#[derive(Default)]
pub(crate) struct Rebind {
    pub(crate) frame: bool,
    pub(crate) tonemap: bool,
    pub(crate) shader_errors: Vec<ShaderFailure>,
}

/// 把这一帧要用、还没建的管线和目标建上
pub(crate) fn prepare(gpu: &mut GpuState, device: &wgpu::Device, queue: &wgpu::Queue, batches: &FrameBatches, needs: &FrameNeeds) -> Rebind {
    let mut rebind = Rebind::default();
    let mut zero_custom = 0u64;
    for (list, blend) in [(&batches.opaque, false), (&batches.transmission, false), (&batches.blend, true)] {
        for b in list {
            let key = pbr_key(gpu, b, blend);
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
    if zero_custom > gpu.zero_custom.as_ref().map_or(0, wgpu::Buffer::size) {
        gpu.zero_custom = Some(device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("scene3d.zero_custom_vb"),
            size: zero_custom.next_power_of_two(),
            usage: wgpu::BufferUsages::VERTEX,
            mapped_at_creation: false,
        }));
    }
    if needs.wireframe && gpu.wire.is_none() {
        gpu.wire = Some(WirePipelines::new(device, &gpu.frame_bgl, gpu.sample_count));
    }
    if needs.post {
        let post = gpu.post.get_or_insert_with(|| PostPipelines::new(device, gpu.sample_count));
        if let Some(targets) = gpu.targets.as_mut()
            && targets.post.is_none()
        {
            targets.post = Some(post.create_targets(device, targets.size, &targets.hdr_resolved_view, &targets.depth_view));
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
pub(crate) fn pbr_key(gpu: &GpuState, b: &DrawBatch, blend: bool) -> PbrKey {
    let skinned = b.skinned && gpu.meshes.get(&b.mesh).is_some_and(|m| m.skin_buf.is_some());
    PbrKey { shader: gpu.pbr.usable(b.shader), skinned, blend, double_sided: b.double_sided }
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
    gpu.tonemap.create_bind_group(device, &targets.hdr_resolved_view, bloom, ssao, ssr, &targets.depth_view)
}
