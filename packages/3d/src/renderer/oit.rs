//! 加权混合和有界逐像素透明共用捕获与合成通道。逐像素模式仅在溢出时读取加权结果。

pub(super) mod layers;

use aureole::gpu::wgpu;

use crate::renderer::grid::HDR_FORMAT;
use crate::renderer::taa::MOTION_FORMAT;

const COMPOSITE: &str = r#"
@group(0) @binding(0) var accum_tex: texture_2d<f32>;
@group(0) @binding(1) var reveal_tex: texture_2d<f32>;

struct VsOut {
    @builtin(position) pos: vec4<f32>,
};

@vertex
fn vs_main(@builtin(vertex_index) vid: u32) -> VsOut {
    let verts = array<vec2<f32>, 3>(
        vec2<f32>(-1.0, -1.0),
        vec2<f32>( 3.0, -1.0),
        vec2<f32>(-1.0,  3.0),
    );
    var out: VsOut;
    out.pos = vec4<f32>(verts[vid], 0.0, 1.0);
    return out;
}

fn weighted(px: vec2<i32>) -> vec4<f32> {
    let revealage = clamp(textureLoad(reveal_tex, px, 0).r, 0.0, 1.0);
    if (revealage >= 0.9999) {
        discard;
    }
    let accum = textureLoad(accum_tex, px, 0);
    let safe_w = max(accum.a, 1e-5);
    let avg_color = clamp(accum.rgb / safe_w, vec3<f32>(0.0), vec3<f32>(65504.0));
    let out_alpha = clamp(1.0 - revealage, 0.0, 1.0);
    return vec4<f32>(avg_color * out_alpha, out_alpha);
}
"#;

fn composite_shader(layered: bool, samples: u32) -> String {
    let mut source = COMPOSITE.to_owned();
    if layered { source.push_str(&include_str!("oit/resolve.wgsl").replace("SAMPLES", &format!("{samples}u"))); }
    let (input, color) = match (layered, samples > 1) {
        (true, true) => (", @builtin(sample_index) sample_id: u32", "resolve_layers(px, sample_id)"),
        (true, false) => ("", "resolve_layers(px, 0u)"),
        (false, _) => ("", "weighted(px)"),
    };
    source.push_str(&format!("@fragment fn fs_main(in: VsOut{input}) -> @location(0) vec4<f32> {{
        let px = vec2<i32>(in.pos.xy);
        return {color};
    }}"));
    source
}

pub(crate) struct WboitTargets {
    pub(crate) size: [u32; 2],
    _accum_msaa: Option<wgpu::Texture>,
    pub(crate) accum_msaa_view: Option<wgpu::TextureView>,
    _accum_resolved: wgpu::Texture,
    pub(crate) accum_resolved_view: wgpu::TextureView,
    _reveal_msaa: Option<wgpu::Texture>,
    pub(crate) reveal_msaa_view: Option<wgpu::TextureView>,
    _reveal_resolved: wgpu::Texture,
    pub(crate) reveal_resolved_view: wgpu::TextureView,
    pub(crate) composite_bg: wgpu::BindGroup,
    layers: Option<layers::Layers>,
}

/// WBOIT 累积目标与合成管线管理器
pub(crate) struct WboitResources {
    bgl: wgpu::BindGroupLayout,
    pub(super) capture: Option<wgpu::BindGroupLayout>,
    pub(super) capacity: u8,
    sample_count: u32,
    depth_format: wgpu::TextureFormat,
    composite_pipe: wgpu::RenderPipeline,
    composite_motion_pipe: Option<wgpu::RenderPipeline>,
    pub(crate) targets: Option<WboitTargets>,
}

impl WboitResources {
    pub(crate) fn new(device: &wgpu::Device, sample_count: u32, depth_format: wgpu::TextureFormat, capacity: u8) -> Self {
        let tex_ro = |binding| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Texture {
                sample_type: wgpu::TextureSampleType::Float { filterable: false },
                view_dimension: wgpu::TextureViewDimension::D2,
                multisampled: false,
            },
            count: None,
        };
        let capture = (capacity != 0).then(|| layers::capture_layout(device, sample_count));
        let mut entries = vec![tex_ro(0), tex_ro(1)];
        if capture.is_some() {
            entries.extend([layers::storage(2, true), layers::storage(3, true)]);
        }
        let bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("scene3d.wboit_bgl"),
            entries: &entries,
        });
        let composite_pipe = create_composite_pipeline(device, &bgl, sample_count, depth_format, false, capacity != 0);
        Self { bgl, capture, capacity, sample_count, depth_format, composite_pipe, composite_motion_pipe: None, targets: None }
    }

    /// 确保两张 WBOIT 累积目标与当前渲染尺寸匹配；同时按需建运动矢量模式的合成管线
    pub(crate) fn ensure_targets(&mut self, device: &wgpu::Device, size: [u32; 2], depth: &wgpu::TextureView, with_motion: bool) {
        if with_motion && self.composite_motion_pipe.is_none() {
            self.composite_motion_pipe = Some(create_composite_pipeline(device, &self.bgl, self.sample_count, self.depth_format, true, self.capacity != 0));
        }
        let size = [size[0].max(1), size[1].max(1)];
        if self.targets.as_ref().is_some_and(|t| t.size == size && t.layers.as_ref().is_none_or(|l| l.depth == *depth)) {
            return;
        }
        let extent = wgpu::Extent3d { width: size[0], height: size[1], depth_or_array_layers: 1 };
        let make_pair = |label_msaa: &str, label_res: &str| {
            let (msaa_tex, msaa_view) = if self.sample_count > 1 {
                let tex = device.create_texture(&wgpu::TextureDescriptor {
                    label: Some(label_msaa),
                    size: extent,
                    mip_level_count: 1,
                    sample_count: self.sample_count,
                    dimension: wgpu::TextureDimension::D2,
                    format: HDR_FORMAT,
                    usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
                    view_formats: &[],
                });
                let view = tex.create_view(&wgpu::TextureViewDescriptor::default());
                (Some(tex), Some(view))
            } else {
                (None, None)
            };
            let res_tex = device.create_texture(&wgpu::TextureDescriptor {
                label: Some(label_res),
                size: extent,
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: HDR_FORMAT,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
            });
            let res_view = res_tex.create_view(&wgpu::TextureViewDescriptor::default());
            (msaa_tex, msaa_view, res_tex, res_view)
        };

        let (accum_msaa, accum_msaa_view, accum_resolved, accum_resolved_view) =
            make_pair("scene3d.wboit_accum_msaa", "scene3d.wboit_accum");
        let (reveal_msaa, reveal_msaa_view, reveal_resolved, reveal_resolved_view) =
            make_pair("scene3d.wboit_reveal_msaa", "scene3d.wboit_reveal");

        let layers = self.capture.as_ref().map(|layout| layers::Layers::new(device, layout, depth, size, self.capacity, self.sample_count));
        let mut entries = vec![
            wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&accum_resolved_view) },
            wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(&reveal_resolved_view) },
        ];
        if let Some(layers) = &layers {
            entries.extend([
                wgpu::BindGroupEntry { binding: 2, resource: layers.counts.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 3, resource: layers.colors.as_entire_binding() },
            ]);
        }
        let composite_bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("scene3d.wboit_composite_bg"),
            layout: &self.bgl,
            entries: &entries,
        });

        self.targets = Some(WboitTargets {
            size,
            _accum_msaa: accum_msaa,
            accum_msaa_view,
            _accum_resolved: accum_resolved,
            accum_resolved_view,
            _reveal_msaa: reveal_msaa,
            reveal_msaa_view,
            _reveal_resolved: reveal_resolved,
            reveal_resolved_view,
            composite_bg,
            layers,
        });
    }

    /// 每次合成覆盖的行数。普通加权混合一次覆盖整个视口。
    pub(super) fn rows(&self) -> u32 {
        self.targets.as_ref().and_then(|t| t.layers.as_ref()).map_or(u32::MAX, |l| l.rows)
    }

    pub(super) fn bind_layers(&self, pass: &mut wgpu::RenderPass<'_>, extended: bool) {
        if let Some(layers) = self.targets.as_ref().and_then(|t| t.layers.as_ref()) {
            pass.set_bind_group(if extended { 3 } else { 2 }, &layers.bind, &[]);
        }
    }

    pub(super) fn output(&self) -> super::shaders::PbrOutputMode {
        if self.capacity > 0 {
            super::shaders::PbrOutputMode::Layers(self.sample_count)
        } else {
            super::shaders::PbrOutputMode::Wboit
        }
    }

    pub(crate) fn begin_accum_pass<'e>(
        &'e self,
        encoder: &'e mut wgpu::CommandEncoder,
        depth_view: &'e wgpu::TextureView,
        timestamp_writes: Option<wgpu::RenderPassTimestampWrites<'e>>,
    ) -> Option<wgpu::RenderPass<'e>> {
        let t = self.targets.as_ref()?;
        if let Some(layers) = &t.layers {
            encoder.clear_buffer(&layers.counts, 0, None);
        }
        let (accum_view, accum_resolve) = match &t.accum_msaa_view {
            Some(m) => (m, Some(&t.accum_resolved_view)),
            None => (&t.accum_resolved_view, None),
        };
        let (reveal_view, reveal_resolve) = match &t.reveal_msaa_view {
            Some(m) => (m, Some(&t.reveal_resolved_view)),
            None => (&t.reveal_resolved_view, None),
        };
        Some(encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("scene3d.wboit_accum_pass"),
            color_attachments: &[
                Some(wgpu::RenderPassColorAttachment {
                    view: accum_view,
                    depth_slice: None,
                    resolve_target: accum_resolve,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color { r: 0.0, g: 0.0, b: 0.0, a: 0.0 }),
                        store: wgpu::StoreOp::Store,
                    },
                }),
                Some(wgpu::RenderPassColorAttachment {
                    view: reveal_view,
                    depth_slice: None,
                    resolve_target: reveal_resolve,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color { r: 1.0, g: 1.0, b: 1.0, a: 1.0 }),
                        store: wgpu::StoreOp::Store,
                    },
                }),
            ],
            depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                view: depth_view,
                depth_ops: None,
                stencil_ops: None,
            }),
            timestamp_writes,
            occlusion_query_set: None,
            multiview_mask: None,
        }))
    }

    /// 在主 HDR 通道中绘制全屏合成三角形
    pub(crate) fn draw_composite<'a>(&'a self, pass: &mut wgpu::RenderPass<'a>, with_motion: bool) {
        let Some(t) = &self.targets else { return };
        let pipe = if with_motion {
            self.composite_motion_pipe.as_ref().unwrap_or(&self.composite_pipe)
        } else {
            &self.composite_pipe
        };
        pass.set_pipeline(pipe);
        pass.set_bind_group(0, &t.composite_bg, &[]);
        pass.draw(0..3, 0..1);
    }
}

/// WBOIT 累积通道的两个颜色目标混合配置（供 PBR WBOIT 管线变体使用）
pub(crate) fn wboit_color_targets() -> [Option<wgpu::ColorTargetState>; 2] {
    [
        // @location(0) accum：加法混合 (One, One)
        Some(wgpu::ColorTargetState {
            format: HDR_FORMAT,
            blend: Some(wgpu::BlendState {
                color: wgpu::BlendComponent {
                    src_factor: wgpu::BlendFactor::One,
                    dst_factor: wgpu::BlendFactor::One,
                    operation: wgpu::BlendOperation::Add,
                },
                alpha: wgpu::BlendComponent {
                    src_factor: wgpu::BlendFactor::One,
                    dst_factor: wgpu::BlendFactor::One,
                    operation: wgpu::BlendOperation::Add,
                },
            }),
            write_mask: wgpu::ColorWrites::ALL,
        }),
        // @location(1) reveal：乘积混合 dst = dst * (1 - src)
        Some(wgpu::ColorTargetState {
            format: HDR_FORMAT,
            blend: Some(wgpu::BlendState {
                color: wgpu::BlendComponent {
                    src_factor: wgpu::BlendFactor::Zero,
                    dst_factor: wgpu::BlendFactor::OneMinusSrc,
                    operation: wgpu::BlendOperation::Add,
                },
                alpha: wgpu::BlendComponent {
                    src_factor: wgpu::BlendFactor::Zero,
                    dst_factor: wgpu::BlendFactor::OneMinusSrcAlpha,
                    operation: wgpu::BlendOperation::Add,
                },
            }),
            write_mask: wgpu::ColorWrites::ALL,
        }),
    ]
}

fn create_composite_pipeline(
    device: &wgpu::Device,
    bgl: &wgpu::BindGroupLayout,
    sample_count: u32,
    depth_format: wgpu::TextureFormat,
    with_motion: bool,
    layered: bool,
) -> wgpu::RenderPipeline {
    let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("scene3d.wboit_composite_shader"),
        source: wgpu::ShaderSource::Wgsl(composite_shader(layered, sample_count).into()),
    });
    let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some("scene3d.wboit_composite_layout"),
        bind_group_layouts: &[Some(bgl)],
        immediate_size: 0,
    });
    let targets_single = [Some(wgpu::ColorTargetState {
        format: HDR_FORMAT,
        blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
        write_mask: wgpu::ColorWrites::ALL,
    })];
    let targets_motion = [
        Some(wgpu::ColorTargetState {
            format: HDR_FORMAT,
            blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
            write_mask: wgpu::ColorWrites::ALL,
        }),
        Some(wgpu::ColorTargetState {
            format: MOTION_FORMAT,
            blend: None,
            write_mask: wgpu::ColorWrites::empty(),
        }),
    ];
    let targets: &[Option<wgpu::ColorTargetState>] = if with_motion { &targets_motion } else { &targets_single };
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("scene3d.wboit_composite_pipeline"),
        layout: Some(&layout),
        vertex: wgpu::VertexState {
            module: &shader,
            entry_point: Some("vs_main"),
            compilation_options: wgpu::PipelineCompilationOptions::default(),
            buffers: &[],
        },
        primitive: wgpu::PrimitiveState::default(),
        depth_stencil: Some(wgpu::DepthStencilState {
            format: depth_format,
            depth_write_enabled: Some(false),
            depth_compare: Some(wgpu::CompareFunction::Always),
            stencil: wgpu::StencilState::default(),
            bias: wgpu::DepthBiasState::default(),
        }),
        multisample: wgpu::MultisampleState { count: sample_count, mask: !0, alpha_to_coverage_enabled: false },
        fragment: Some(wgpu::FragmentState {
            module: &shader,
            entry_point: Some("fs_main"),
            compilation_options: wgpu::PipelineCompilationOptions::default(),
            targets,
        }),
        multiview_mask: None,
        cache: None,
    })
}
