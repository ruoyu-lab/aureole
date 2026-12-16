//! 辅助渲染管线集合：全屏背景（Skybox）、无限参考网格与接触阴影（Grid）、拓扑线框叠加（Wireframe）与色调映射后处理（Tonemap）。

use aureole::gpu::wgpu;

use crate::geometry::Vertex3D;
use crate::light::{ColorGradingOptions, DofOptions};
use crate::renderer::shaders::{
    grid_motion_shader_source, grid_shader_source, skybox_motion_shader_source, skybox_shader_source, tonemap_shader_source,
    wireframe_shader_source,
};
use crate::renderer::taa::MOTION_FORMAT;

pub(crate) const HDR_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba16Float;

/// 共享给主 HDR 渲染通道的辅助管线（运动矢量变体仅在开启 TAA 时按需构建）
pub(crate) struct AuxPipelines {
    device: wgpu::Device,
    layout: wgpu::PipelineLayout,
    sample_count: u32,
    depth_format: wgpu::TextureFormat,
    skybox: std::sync::OnceLock<wgpu::RenderPipeline>,
    grid: std::sync::OnceLock<wgpu::RenderPipeline>,
    pub(crate) skybox_motion: Option<wgpu::RenderPipeline>,
    pub(crate) grid_motion: Option<wgpu::RenderPipeline>,
}

/// 线框叠加（`ShadingMode::WireframeOverlay`）的管线：切到线框模式时才建
pub(crate) struct WirePipelines {
    pub(crate) wireframe: wgpu::RenderPipeline,
    pub(crate) wireframe_skinned: wgpu::RenderPipeline,
}

impl WirePipelines {
    pub(crate) fn new(device: &wgpu::Device, frame_bgl: &wgpu::BindGroupLayout, sample_count: u32, depth_format: wgpu::TextureFormat) -> Self {
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("scene3d.wireframe_layout"),
            bind_group_layouts: &[Some(frame_bgl)],
            immediate_size: 0,
        });
        let instance_layout = crate::renderer::instance_layout();
        let skin_layout = crate::renderer::skin_layout();
        let wire_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("scene3d.wireframe_shader"),
            source: wgpu::ShaderSource::Wgsl(wireframe_shader_source().into()),
        });
        let wire_pos_layout = wgpu::VertexBufferLayout {
            array_stride: Vertex3D::STRIDE,
            step_mode: wgpu::VertexStepMode::Vertex,
            attributes: &[wgpu::VertexAttribute {
                format: wgpu::VertexFormat::Float32x3,
                offset: 0,
                shader_location: 0,
            }],
        };
        let make_wire = |entry: &str, buffers: &[Option<wgpu::VertexBufferLayout<'_>>]| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some("scene3d.wireframe_pipeline"),
                layout: Some(&layout),
                vertex: wgpu::VertexState {
                    module: &wire_shader,
                    entry_point: Some(entry),
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                    buffers,
                },
                primitive: wgpu::PrimitiveState {
                    topology: wgpu::PrimitiveTopology::LineList,
                    ..Default::default()
                },
                depth_stencil: Some(wgpu::DepthStencilState {
                    format: depth_format,
                    depth_write_enabled: Some(false),
                    depth_compare: Some(wgpu::CompareFunction::GreaterEqual),
                    stencil: wgpu::StencilState::default(),
                    bias: wgpu::DepthBiasState::default(),
                }),
                multisample: wgpu::MultisampleState { count: sample_count, mask: !0, alpha_to_coverage_enabled: false },
                fragment: Some(wgpu::FragmentState {
                    module: &wire_shader,
                    entry_point: Some("fs_main"),
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                    targets: &[Some(wgpu::ColorTargetState {
                        format: HDR_FORMAT,
                        blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                        write_mask: wgpu::ColorWrites::ALL,
                    })],
                }),
                multiview_mask: None,
                cache: None,
            })
        };
        let wireframe = make_wire("vs_main", &[Some(wire_pos_layout.clone()), Some(instance_layout.clone())]);
        let wireframe_skinned = make_wire("vs_skinned", &[Some(wire_pos_layout), Some(instance_layout), Some(skin_layout)]);

        Self { wireframe, wireframe_skinned }
    }
}

impl AuxPipelines {
    pub(crate) fn new(device: &wgpu::Device, frame_bgl: &wgpu::BindGroupLayout, sample_count: u32, depth_format: wgpu::TextureFormat) -> Self {
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("scene3d.aux_pipeline_layout"),
            bind_group_layouts: &[Some(frame_bgl)],
            immediate_size: 0,
        });

        Self {
            device: device.clone(), layout, sample_count, depth_format,
            skybox: Default::default(), grid: Default::default(),
            skybox_motion: None, grid_motion: None,
        }
    }

    pub(crate) fn skybox(&self) -> &wgpu::RenderPipeline {
        self.skybox.get_or_init(|| {
            let device = &self.device;
            let layout = &self.layout;
            let sample_count = self.sample_count;
            let depth_format = self.depth_format;
            // 1. 全屏背景管线（Reversed-Z 深度 0.0，仅在未被不透明几何体遮挡处绘制）
            let sky_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some("scene3d.skybox_shader"),
                source: wgpu::ShaderSource::Wgsl(skybox_shader_source().into()),
            });
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some("scene3d.skybox_pipeline"),
                layout: Some(layout),
                vertex: wgpu::VertexState {
                    module: &sky_shader,
                    entry_point: Some("vs_main"),
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                    buffers: &[],
                },
                primitive: wgpu::PrimitiveState::default(),
                depth_stencil: Some(wgpu::DepthStencilState {
                    format: depth_format,
                    depth_write_enabled: Some(false),
                    depth_compare: Some(wgpu::CompareFunction::GreaterEqual),
                    stencil: wgpu::StencilState::default(),
                    bias: wgpu::DepthBiasState::default(),
                }),
                multisample: wgpu::MultisampleState { count: sample_count, mask: !0, alpha_to_coverage_enabled: false },
                fragment: Some(wgpu::FragmentState {
                    module: &sky_shader,
                    entry_point: Some("fs_main"),
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                    targets: &[Some(wgpu::ColorTargetState {
                        format: HDR_FORMAT,
                        blend: Some(wgpu::BlendState::REPLACE),
                        write_mask: wgpu::ColorWrites::ALL,
                    })],
                }),
                multiview_mask: None,
                cache: None,
            })
        })
    }

    pub(crate) fn grid(&self) -> &wgpu::RenderPipeline {
        self.grid.get_or_init(|| {
            let device = &self.device;
            let layout = &self.layout;
            let sample_count = self.sample_count;
            let depth_format = self.depth_format;
            // 2. 无限抗锯齿参考网格 + Shadow Catcher 接触阴影管线
            let grid_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some("scene3d.grid_shader"),
                source: wgpu::ShaderSource::Wgsl(grid_shader_source().into()),
            });
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some("scene3d.grid_pipeline"),
                layout: Some(layout),
                vertex: wgpu::VertexState {
                    module: &grid_shader,
                    entry_point: Some("vs_main"),
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                    buffers: &[],
                },
                primitive: wgpu::PrimitiveState::default(),
                depth_stencil: Some(wgpu::DepthStencilState {
                    format: depth_format,
                    depth_write_enabled: Some(false),
                    depth_compare: Some(wgpu::CompareFunction::GreaterEqual),
                    stencil: wgpu::StencilState::default(),
                    bias: wgpu::DepthBiasState::default(),
                }),
                multisample: wgpu::MultisampleState { count: sample_count, mask: !0, alpha_to_coverage_enabled: false },
                fragment: Some(wgpu::FragmentState {
                    module: &grid_shader,
                    entry_point: Some("fs_main"),
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                    targets: &[Some(wgpu::ColorTargetState {
                        format: HDR_FORMAT,
                        blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                        write_mask: wgpu::ColorWrites::ALL,
                    })],
                }),
                multiview_mask: None,
                cache: None,
            })
        })
    }

    /// 首次进入 TAA 运动矢量模式时按需创建双颜色附件（HDR + Motion）的天空与网格管线
    pub(crate) fn ensure_motion(
        &mut self,
        device: &wgpu::Device,
        frame_bgl: &wgpu::BindGroupLayout,
        ext_bgl: &wgpu::BindGroupLayout,
        sample_count: u32,
        depth_format: wgpu::TextureFormat,
    ) {
        if self.skybox_motion.is_some() {
            return;
        }
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("scene3d.aux_motion_layout"),
            bind_group_layouts: &[Some(frame_bgl), Some(ext_bgl)],
            immediate_size: 0,
        });
        let motion_target = Some(wgpu::ColorTargetState {
            format: MOTION_FORMAT,
            blend: None,
            write_mask: wgpu::ColorWrites::ALL,
        });

        let sky_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("scene3d.skybox_motion_shader"),
            source: wgpu::ShaderSource::Wgsl(skybox_motion_shader_source().into()),
        });
        self.skybox_motion = Some(device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("scene3d.skybox_motion_pipeline"),
            layout: Some(&layout),
            vertex: wgpu::VertexState {
                module: &sky_shader,
                entry_point: Some("vs_main"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                buffers: &[],
            },
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: Some(wgpu::DepthStencilState {
                format: depth_format,
                depth_write_enabled: Some(false),
                depth_compare: Some(wgpu::CompareFunction::GreaterEqual),
                stencil: wgpu::StencilState::default(),
                bias: wgpu::DepthBiasState::default(),
            }),
            multisample: wgpu::MultisampleState { count: sample_count, mask: !0, alpha_to_coverage_enabled: false },
            fragment: Some(wgpu::FragmentState {
                module: &sky_shader,
                entry_point: Some("fs_main"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                targets: &[
                    Some(wgpu::ColorTargetState {
                        format: HDR_FORMAT,
                        blend: Some(wgpu::BlendState::REPLACE),
                        write_mask: wgpu::ColorWrites::ALL,
                    }),
                    motion_target.clone(),
                ],
            }),
            multiview_mask: None,
            cache: None,
        }));

        let grid_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("scene3d.grid_motion_shader"),
            source: wgpu::ShaderSource::Wgsl(grid_motion_shader_source().into()),
        });
        self.grid_motion = Some(device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("scene3d.grid_motion_pipeline"),
            layout: Some(&layout),
            vertex: wgpu::VertexState {
                module: &grid_shader,
                entry_point: Some("vs_main"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                buffers: &[],
            },
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: Some(wgpu::DepthStencilState {
                format: depth_format,
                depth_write_enabled: Some(false),
                depth_compare: Some(wgpu::CompareFunction::GreaterEqual),
                stencil: wgpu::StencilState::default(),
                bias: wgpu::DepthBiasState::default(),
            }),
            multisample: wgpu::MultisampleState { count: sample_count, mask: !0, alpha_to_coverage_enabled: false },
            fragment: Some(wgpu::FragmentState {
                module: &grid_shader,
                entry_point: Some("fs_main"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                targets: &[
                    Some(wgpu::ColorTargetState {
                        format: HDR_FORMAT,
                        blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                        write_mask: wgpu::ColorWrites::ALL,
                    }),
                    motion_target,
                ],
            }),
            multiview_mask: None,
            cache: None,
        }));
    }
}

/// 后处理色调映射管线与资源（把解析后的线性 HDR + DOF + SSR + Bloom + SSAO + 色彩分级合成输出到 `GpuFrameContext::target_view`）
pub(crate) struct TonemapPass {
    pub(crate) bgl: wgpu::BindGroupLayout,
    pub(crate) sampler: wgpu::Sampler,
    pub(crate) uniform_buf: wgpu::Buffer,
    pub(crate) pipeline: wgpu::RenderPipeline,
    pub(crate) target_format: wgpu::TextureFormat,
    multisampled: bool,
}

impl TonemapPass {
    pub(crate) fn new(device: &wgpu::Device, target_format: wgpu::TextureFormat, sample_count: u32) -> Self {
        let multisampled = sample_count > 1;
        let tex_entry = |binding| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Texture {
                sample_type: wgpu::TextureSampleType::Float { filterable: true },
                view_dimension: wgpu::TextureViewDimension::D2,
                multisampled: false,
            },
            count: None,
        };
        let bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("scene3d.tonemap_bgl"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: std::num::NonZeroU64::new(80),
                    },
                    count: None,
                },
                tex_entry(1),
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
                tex_entry(3),
                tex_entry(4),
                tex_entry(5),
                wgpu::BindGroupLayoutEntry {
                    binding: 6,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Depth,
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled,
                    },
                    count: None,
                },
            ],
        });

        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("scene3d.tonemap_sampler"),
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });

        let uniform_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("scene3d.tonemap_uniform"),
            size: 80,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        let pipeline = create_tonemap_pipeline(device, &bgl, target_format, multisampled);
        Self { bgl, sampler, uniform_buf, pipeline, target_format, multisampled }
    }

    pub(crate) fn ensure_target_format(&mut self, device: &wgpu::Device, format: wgpu::TextureFormat) {
        if self.target_format != format {
            self.pipeline = create_tonemap_pipeline(device, &self.bgl, format, self.multisampled);
            self.target_format = format;
        }
    }

    pub(crate) fn create_bind_group(
        &self,
        device: &wgpu::Device,
        hdr_view: &wgpu::TextureView,
        bloom_view: &wgpu::TextureView,
        ssao_view: &wgpu::TextureView,
        ssr_view: &wgpu::TextureView,
        depth_view: &wgpu::TextureView,
    ) -> wgpu::BindGroup {
        device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("scene3d.tonemap_bg"),
            layout: &self.bgl,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: self.uniform_buf.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(hdr_view) },
                wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::Sampler(&self.sampler) },
                wgpu::BindGroupEntry { binding: 3, resource: wgpu::BindingResource::TextureView(bloom_view) },
                wgpu::BindGroupEntry { binding: 4, resource: wgpu::BindingResource::TextureView(ssao_view) },
                wgpu::BindGroupEntry { binding: 5, resource: wgpu::BindingResource::TextureView(ssr_view) },
                wgpu::BindGroupEntry { binding: 6, resource: wgpu::BindingResource::TextureView(depth_view) },
            ],
        })
    }

    pub(crate) fn write_params(
        &self,
        queue: &wgpu::Queue,
        exposure: f32,
        tone_mapping_mode: u32,
        bloom_intensity: f32,
        ssao_intensity: f32,
        ssr_intensity: f32,
        dof: DofOptions,
        grading: ColorGradingOptions,
        cam_near: f32,
        ortho_range: Option<(f32, f32)>,
        full_size: [u32; 2],
    ) {
        let fw = full_size[0].max(1) as f32;
        let fh = full_size[1].max(1) as f32;
        let (is_ortho, o_near, o_far) = match ortho_range {
            Some((n, f)) => (1.0_f32, n, f),
            None => (0.0_f32, 0.1, 100.0),
        };
        let vals: [f32; 20] = [
            if exposure.is_finite() { exposure.min(65504.0) } else { 1.0 },
            tone_mapping_mode as f32,
            bloom_intensity,
            ssao_intensity,
            ssr_intensity,
            dof.focus_distance.max(0.2),
            dof.aperture.max(0.0),
            if dof.enabled { dof.max_blur.clamp(0.0, 24.0) } else { 0.0 },
            cam_near.max(0.01),
            is_ortho,
            1.0 / fw,
            1.0 / fh,
            grading.saturation.clamp(0.0, 2.5),
            grading.contrast.clamp(0.2, 2.5),
            grading.temperature.clamp(-1.0, 1.0),
            grading.vignette.clamp(0.0, 1.0),
            o_near,
            o_far,
            fw,
            fh,
        ];
        let mut bytes = [0u8; 80];
        for (i, f) in vals.into_iter().enumerate() {
            bytes[i * 4..(i + 1) * 4].copy_from_slice(&f.to_ne_bytes());
        }
        queue.write_buffer(&self.uniform_buf, 0, &bytes);
    }
}

fn create_tonemap_pipeline(
    device: &wgpu::Device,
    bgl: &wgpu::BindGroupLayout,
    target_format: wgpu::TextureFormat,
    multisampled: bool,
) -> wgpu::RenderPipeline {
    let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("scene3d.tonemap_shader"),
        source: wgpu::ShaderSource::Wgsl(tonemap_shader_source(multisampled).into()),
    });
    let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some("scene3d.tonemap_layout"),
        bind_group_layouts: &[Some(bgl)],
        immediate_size: 0,
    });
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("scene3d.tonemap_pipeline"),
        layout: Some(&layout),
        vertex: wgpu::VertexState {
            module: &shader,
            entry_point: Some("vs_main"),
            compilation_options: wgpu::PipelineCompilationOptions::default(),
            buffers: &[],
        },
        primitive: wgpu::PrimitiveState::default(),
        depth_stencil: None,
        multisample: wgpu::MultisampleState::default(),
        fragment: Some(wgpu::FragmentState {
            module: &shader,
            entry_point: Some("fs_main"),
            compilation_options: wgpu::PipelineCompilationOptions::default(),
            targets: &[Some(wgpu::ColorTargetState {
                format: target_format,
                blend: Some(wgpu::BlendState::REPLACE),
                write_mask: wgpu::ColorWrites::ALL,
            })],
        }),
        multiview_mask: None,
        cache: None,
    })
}
