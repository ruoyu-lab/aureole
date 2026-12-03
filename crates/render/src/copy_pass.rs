//! 共用内存的设备上，搬一块像素用一个渲染通道，不用拷贝命令：背景模糊、混合模式拷出背后的内容，
//! 外部纹理（CEF 视图）交来的新内容。
//!
//! Metal 上只要用到拷贝命令，驱动就给进程另分约 80 MB（M4 Pro），停用一两秒才放掉；有背景模糊、混合模式又一直在动的画面
//! 每帧都拷，这一块就一直占着。画东西时渲染那一块本来就占着，改成画一遍不多占。
//!
//! 源纹理按位置原样取（`textureLoad`，不插值），写进目标的一块；sRGB 的纹理两边都用不编码的视图，字节原样不变，
//! 和拷贝命令一样（纹理池的纹理建的时候带上这个视图格式）。拷出背后的内容时新纹理里拷的那块之外是 0（拷贝命令留着旧内容，
//! 那里本来就没人读）。源是调用方给的目标（不在纹理池里，不一定能采样）时照旧用拷贝命令。

use std::collections::HashMap;

use crate::pipeline::{COMPILE_LOG, shader_module};

const SHADER: &str = include_str!("shaders/copy.wgsl");

/// 不编码的格式：sRGB 的换成对应的线性格式，别的不变
pub(crate) fn raw_format(format: wgpu::TextureFormat) -> wgpu::TextureFormat {
    format.remove_srgb_suffix()
}

pub(crate) struct CopyPass {
    module: wgpu::ShaderModule,
    layout: wgpu::BindGroupLayout,
    pipeline_layout: wgpu::PipelineLayout,
    /// 按（不编码的）格式，第一次用到时建
    pipelines: HashMap<wgpu::TextureFormat, wgpu::RenderPipeline>,
}

impl CopyPass {
    pub(crate) fn new(device: &wgpu::Device) -> Self {
        let module = shader_module(device, "copy behind", wgpu::ShaderSource::Wgsl(SHADER.into()));
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("copy behind"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Float { filterable: false },
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            }],
        });
        let pipeline_layout =
            device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor { label: Some("copy behind"), bind_group_layouts: &[Some(&layout)], immediate_size: 0 });
        Self { module, layout, pipeline_layout, pipelines: HashMap::new() }
    }

    /// 把 `source` 里从 `from` 开始的 `size` 一块写到 `target` 的 `to`（两张纹理不编码的格式一样，都有不编码的视图）。
    /// `clear`：先把整张目标清成 0（不读原来的内容），不然留着这块以外的
    #[allow(clippy::too_many_arguments, reason = "源、目标各自的纹理和位置，大小，清不清")]
    pub(crate) fn encode(
        &mut self,
        device: &wgpu::Device,
        commands: &mut wgpu::CommandEncoder,
        source: &wgpu::Texture,
        from: [u32; 2],
        target: &wgpu::Texture,
        to: [u32; 2],
        size: [u32; 2],
        clear: bool,
    ) {
        let format = raw_format(source.format());
        let raw = |texture: &wgpu::Texture| texture.create_view(&wgpu::TextureViewDescriptor { format: Some(format), ..Default::default() });
        let (source_view, target_view) = (raw(source), raw(target));
        let pipeline = self.pipelines.entry(format).or_insert_with(|| {
            let start = std::time::Instant::now();
            let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some("copy behind"),
                layout: Some(&self.pipeline_layout),
                vertex: wgpu::VertexState { module: &self.module, entry_point: Some("vs_main"), compilation_options: Default::default(), buffers: &[] },
                fragment: Some(wgpu::FragmentState {
                    module: &self.module,
                    entry_point: Some("fs_main"),
                    compilation_options: Default::default(),
                    targets: &[Some(wgpu::ColorTargetState { format, blend: None, write_mask: wgpu::ColorWrites::ALL })],
                }),
                primitive: wgpu::PrimitiveState { topology: wgpu::PrimitiveTopology::TriangleList, ..Default::default() },
                depth_stencil: None,
                multisample: Default::default(),
                multiview_mask: None,
                cache: None,
            });
            tracing::debug!(target: COMPILE_LOG, "拷出背后内容的管线（{format:?}）：{:.1} ms", start.elapsed().as_secs_f64() * 1000.0);
            pipeline
        });
        let bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("copy behind"),
            layout: &self.layout,
            entries: &[wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&source_view) }],
        });
        let mut pass = commands.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("copy behind"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &target_view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations { load: if clear { wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT) } else { wgpu::LoadOp::Load }, store: wgpu::StoreOp::Store },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        let ([x, y], [width, height]) = (to, size);
        pass.set_viewport(x as f32, y as f32, width as f32, height as f32, 0.0, 1.0);
        pass.set_scissor_rect(x, y, width, height);
        pass.set_pipeline(pipeline);
        pass.set_bind_group(0, &bind, &[]);
        // 目标里的位置到源里差多少，各加 32768 打包在实例编号里（纹理边长不超过 16384，各占 16 位，最大也到不了 u32 的上限）
        let delta = |a: u32, b: u32| (a as i32 - b as i32 + 32768).clamp(0, 0xffff) as u32;
        let packed = delta(from[0], x) | (delta(from[1], y) << 16);
        pass.draw(0..3, packed..packed + 1);
    }
}
