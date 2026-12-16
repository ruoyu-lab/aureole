//! 剖切面模板封盖通道：
//! - 仅在场景至少存在一个带 `cap: Some(Color)` 的剖切平面/剖切盒时按需创建管线，平时零显存、零开销；
//! - 对每个带盖平面分两步：
//!   1. 清空模板为 0，关闭深度测试与颜色写入、关闭背面剔除，只按该平面剖切所有可剖切不透明/透射实体，背面模板加一、正面模板减一；
//!   2. 全屏三角形求视线与该平面的交点（排除被其它剖切平面剖掉的区域），在模板非零处按 Reversed-Z 深度测试填盖色并写深度。
//! - 只对闭合网格有意义（开放曲面或非流形网格无法稳定计数内外）。

use aureole::gpu::wgpu;

use crate::geometry::Vertex3D;
use crate::renderer::batches::DrawBatch;
use crate::renderer::grid::HDR_FORMAT;
use crate::renderer::shaders::{clip_cap_motion_shader_source, clip_cap_shader_source};
use crate::renderer::taa::MOTION_FORMAT;
use crate::renderer::{GpuState, instance_layout, skin_layout};
use crate::scene::{MAX_GPU_CLIP_PLANES, ResolvedClipPlane};

/// 每个剖切平面盖参数的动态偏移对齐步长
const CAP_UNIFORM_STRIDE: u64 = 256;
const CAP_UNIFORM_SIZE: u64 = 48;

struct ClipCapMotionPipelines {
    stencil_static: wgpu::RenderPipeline,
    stencil_skinned: wgpu::RenderPipeline,
    fill_pipeline: wgpu::RenderPipeline,
}

pub(crate) struct ClipCapPipelines {
    bgl: wgpu::BindGroupLayout,
    uniform_buf: wgpu::Buffer,
    bind_group: wgpu::BindGroup,
    stencil_static: wgpu::RenderPipeline,
    stencil_skinned: wgpu::RenderPipeline,
    fill_pipeline: wgpu::RenderPipeline,
    motion: Option<ClipCapMotionPipelines>,
}

impl ClipCapPipelines {
    pub(crate) fn new(
        device: &wgpu::Device,
        frame_bgl: &wgpu::BindGroupLayout,
        sample_count: u32,
        depth_format: wgpu::TextureFormat,
    ) -> Self {
        let bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("scene3d.clip_cap_bgl"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: true,
                    min_binding_size: wgpu::BufferSize::new(CAP_UNIFORM_SIZE),
                },
                count: None,
            }],
        });

        let uniform_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("scene3d.clip_cap_uniforms"),
            size: CAP_UNIFORM_STRIDE * MAX_GPU_CLIP_PLANES as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("scene3d.clip_cap_bg"),
            layout: &bgl,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                    buffer: &uniform_buf,
                    offset: 0,
                    size: wgpu::BufferSize::new(CAP_UNIFORM_SIZE),
                }),
            }],
        });

        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("scene3d.clip_cap_layout"),
            bind_group_layouts: &[Some(frame_bgl), Some(&bgl)],
            immediate_size: 0,
        });

        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("scene3d.clip_cap_shader"),
            source: wgpu::ShaderSource::Wgsl(clip_cap_shader_source().into()),
        });

        let pos_layout = wgpu::VertexBufferLayout {
            array_stride: Vertex3D::STRIDE,
            step_mode: wgpu::VertexStepMode::Vertex,
            attributes: &[wgpu::VertexAttribute {
                format: wgpu::VertexFormat::Float32x3,
                offset: 0,
                shader_location: 0,
            }],
        };
        let inst_layout = instance_layout();
        let sk_layout = skin_layout();

        let make_stencil = |label: &str, entry: &str, buffers: &[Option<wgpu::VertexBufferLayout<'_>>]| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some(label),
                layout: Some(&layout),
                vertex: wgpu::VertexState {
                    module: &shader,
                    entry_point: Some(entry),
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                    buffers,
                },
                primitive: wgpu::PrimitiveState {
                    topology: wgpu::PrimitiveTopology::TriangleList,
                    front_face: wgpu::FrontFace::Ccw,
                    cull_mode: None,
                    ..Default::default()
                },
                depth_stencil: Some(wgpu::DepthStencilState {
                    format: depth_format,
                    depth_write_enabled: Some(false),
                    depth_compare: Some(wgpu::CompareFunction::Always),
                    stencil: wgpu::StencilState {
                        front: wgpu::StencilFaceState {
                            compare: wgpu::CompareFunction::Always,
                            fail_op: wgpu::StencilOperation::Keep,
                            depth_fail_op: wgpu::StencilOperation::Keep,
                            pass_op: wgpu::StencilOperation::DecrementWrap,
                        },
                        back: wgpu::StencilFaceState {
                            compare: wgpu::CompareFunction::Always,
                            fail_op: wgpu::StencilOperation::Keep,
                            depth_fail_op: wgpu::StencilOperation::Keep,
                            pass_op: wgpu::StencilOperation::IncrementWrap,
                        },
                        read_mask: 0xFF,
                        write_mask: 0xFF,
                    },
                    bias: wgpu::DepthBiasState::default(),
                }),
                multisample: wgpu::MultisampleState { count: sample_count, mask: !0, alpha_to_coverage_enabled: false },
                fragment: Some(wgpu::FragmentState {
                    module: &shader,
                    entry_point: Some("fs_stencil"),
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                    targets: &[Some(wgpu::ColorTargetState {
                        format: HDR_FORMAT,
                        blend: None,
                        write_mask: wgpu::ColorWrites::empty(),
                    })],
                }),
                multiview_mask: None,
                cache: None,
            })
        };

        let stencil_static = make_stencil("scene3d.clip_stencil_static", "vs_stencil", &[Some(pos_layout.clone()), Some(inst_layout.clone())]);
        let stencil_skinned = make_stencil(
            "scene3d.clip_stencil_skinned",
            "vs_stencil_skinned",
            &[Some(pos_layout), Some(inst_layout), Some(sk_layout)],
        );

        let stencil_nonzero = wgpu::StencilFaceState {
            compare: wgpu::CompareFunction::NotEqual,
            fail_op: wgpu::StencilOperation::Keep,
            depth_fail_op: wgpu::StencilOperation::Keep,
            pass_op: wgpu::StencilOperation::Keep,
        };
        let fill_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("scene3d.clip_cap_fill"),
            layout: Some(&layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs_fill"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                buffers: &[],
            },
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: Some(wgpu::DepthStencilState {
                format: depth_format,
                depth_write_enabled: Some(true),
                depth_compare: Some(wgpu::CompareFunction::GreaterEqual),
                stencil: wgpu::StencilState {
                    front: stencil_nonzero,
                    back: stencil_nonzero,
                    read_mask: 0xFF,
                    write_mask: 0x00,
                },
                bias: wgpu::DepthBiasState::default(),
            }),
            multisample: wgpu::MultisampleState { count: sample_count, mask: !0, alpha_to_coverage_enabled: false },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs_fill"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format: HDR_FORMAT,
                    blend: Some(wgpu::BlendState::REPLACE),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            multiview_mask: None,
            cache: None,
        });

        Self { bgl, uniform_buf, bind_group, stencil_static, stencil_skinned, fill_pipeline, motion: None }
    }

    /// 开启 TAA 运动矢量时按需创建双附件剖切封盖管线
    pub(crate) fn ensure_motion(
        &mut self,
        device: &wgpu::Device,
        frame_bgl: &wgpu::BindGroupLayout,
        ext_bgl: &wgpu::BindGroupLayout,
        sample_count: u32,
        depth_format: wgpu::TextureFormat,
    ) {
        if self.motion.is_some() {
            return;
        }
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("scene3d.clip_cap_motion_layout"),
            bind_group_layouts: &[Some(frame_bgl), Some(&self.bgl), Some(ext_bgl)],
            immediate_size: 0,
        });
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("scene3d.clip_cap_motion_shader"),
            source: wgpu::ShaderSource::Wgsl(clip_cap_motion_shader_source().into()),
        });
        let pos_layout = wgpu::VertexBufferLayout {
            array_stride: Vertex3D::STRIDE,
            step_mode: wgpu::VertexStepMode::Vertex,
            attributes: &[wgpu::VertexAttribute { format: wgpu::VertexFormat::Float32x3, offset: 0, shader_location: 0 }],
        };
        let inst_layout = instance_layout();
        let sk_layout = skin_layout();
        let make_stencil = |label: &str, entry: &str, buffers: &[Option<wgpu::VertexBufferLayout<'_>>]| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some(label),
                layout: Some(&layout),
                vertex: wgpu::VertexState {
                    module: &shader,
                    entry_point: Some(entry),
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                    buffers,
                },
                primitive: wgpu::PrimitiveState {
                    topology: wgpu::PrimitiveTopology::TriangleList,
                    front_face: wgpu::FrontFace::Ccw,
                    cull_mode: None,
                    ..Default::default()
                },
                depth_stencil: Some(wgpu::DepthStencilState {
                    format: depth_format,
                    depth_write_enabled: Some(false),
                    depth_compare: Some(wgpu::CompareFunction::Always),
                    stencil: wgpu::StencilState {
                        front: wgpu::StencilFaceState {
                            compare: wgpu::CompareFunction::Always,
                            fail_op: wgpu::StencilOperation::Keep,
                            depth_fail_op: wgpu::StencilOperation::Keep,
                            pass_op: wgpu::StencilOperation::DecrementWrap,
                        },
                        back: wgpu::StencilFaceState {
                            compare: wgpu::CompareFunction::Always,
                            fail_op: wgpu::StencilOperation::Keep,
                            depth_fail_op: wgpu::StencilOperation::Keep,
                            pass_op: wgpu::StencilOperation::IncrementWrap,
                        },
                        read_mask: 0xFF,
                        write_mask: 0xFF,
                    },
                    bias: wgpu::DepthBiasState::default(),
                }),
                multisample: wgpu::MultisampleState { count: sample_count, mask: !0, alpha_to_coverage_enabled: false },
                fragment: Some(wgpu::FragmentState {
                    module: &shader,
                    entry_point: Some("fs_stencil"),
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                    targets: &[
                        Some(wgpu::ColorTargetState { format: HDR_FORMAT, blend: None, write_mask: wgpu::ColorWrites::empty() }),
                        Some(wgpu::ColorTargetState { format: MOTION_FORMAT, blend: None, write_mask: wgpu::ColorWrites::empty() }),
                    ],
                }),
                multiview_mask: None,
                cache: None,
            })
        };
        let stencil_static = make_stencil("scene3d.clip_stencil_motion_static", "vs_stencil", &[Some(pos_layout.clone()), Some(inst_layout.clone())]);
        let stencil_skinned = make_stencil(
            "scene3d.clip_stencil_motion_skinned",
            "vs_stencil_skinned",
            &[Some(pos_layout), Some(inst_layout), Some(sk_layout)],
        );
        let stencil_nonzero = wgpu::StencilFaceState {
            compare: wgpu::CompareFunction::NotEqual,
            fail_op: wgpu::StencilOperation::Keep,
            depth_fail_op: wgpu::StencilOperation::Keep,
            pass_op: wgpu::StencilOperation::Keep,
        };
        let fill_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("scene3d.clip_cap_fill_motion"),
            layout: Some(&layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs_fill"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                buffers: &[],
            },
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: Some(wgpu::DepthStencilState {
                format: depth_format,
                depth_write_enabled: Some(true),
                depth_compare: Some(wgpu::CompareFunction::GreaterEqual),
                stencil: wgpu::StencilState { front: stencil_nonzero, back: stencil_nonzero, read_mask: 0xFF, write_mask: 0x00 },
                bias: wgpu::DepthBiasState::default(),
            }),
            multisample: wgpu::MultisampleState { count: sample_count, mask: !0, alpha_to_coverage_enabled: false },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs_fill"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                targets: &[
                    Some(wgpu::ColorTargetState {
                        format: HDR_FORMAT,
                        blend: Some(wgpu::BlendState::REPLACE),
                        write_mask: wgpu::ColorWrites::ALL,
                    }),
                    Some(wgpu::ColorTargetState {
                        format: MOTION_FORMAT,
                        blend: None,
                        write_mask: wgpu::ColorWrites::ALL,
                    }),
                ],
            }),
            multiview_mask: None,
            cache: None,
        });
        self.motion = Some(ClipCapMotionPipelines { stencil_static, stencil_skinned, fill_pipeline });
    }

    /// 一次性上传当前帧所有剖切平面的盖参数，返回需要绘制的 `(平面槽位下标, 动态偏移)`
    pub(crate) fn upload_planes(&self, queue: &wgpu::Queue, planes: &[ResolvedClipPlane]) -> Vec<u32> {
        let mut active = Vec::new();
        let count = planes.len().min(MAX_GPU_CLIP_PLANES);
        let mut buf = vec![0u8; count * CAP_UNIFORM_STRIDE as usize];
        for (idx, pl) in planes.iter().take(count).enumerate() {
            let Some(cap) = pl.cap_linear else { continue };
            let start = idx * CAP_UNIFORM_STRIDE as usize;
            let mut off = start;
            for f in [pl.normal.x, pl.normal.y, pl.normal.z, pl.distance, cap[0], cap[1], cap[2], cap[3]] {
                buf[off..off + 4].copy_from_slice(&f.to_ne_bytes());
                off += 4;
            }
            for u in [idx as u32, 0u32, 0u32, 0u32] {
                buf[off..off + 4].copy_from_slice(&u.to_ne_bytes());
                off += 4;
            }
            active.push((idx as u64 * CAP_UNIFORM_STRIDE) as u32);
        }
        if !active.is_empty() {
            queue.write_buffer(&self.uniform_buf, 0, &buf);
        }
        active
    }

    /// 在当前已清空模板缓冲的通道内为单个剖切平面标记模板并填盖
    pub(crate) fn draw_plane_cap<'a>(
        &'a self,
        pass: &mut wgpu::RenderPass<'a>,
        gpu: &'a GpuState,
        dynamic_offset: u32,
        opaque: &[DrawBatch],
        transmission: &[DrawBatch],
        with_motion: bool,
    ) {
        let (st_static, st_skinned, fill) = match (with_motion, &self.motion) {
            (true, Some(m)) => (&m.stencil_static, &m.stencil_skinned, &m.fill_pipeline),
            _ => (&self.stencil_static, &self.stencil_skinned, &self.fill_pipeline),
        };
        pass.set_bind_group(0, &gpu.frame_bind_group, &[]);
        pass.set_bind_group(1, &self.bind_group, &[dynamic_offset]);
        if with_motion && let Some(ext) = &gpu.ext_frame {
            pass.set_bind_group(2, &ext.bind_group, &[]);
        }
        pass.set_vertex_buffer(1, gpu.instance_buf.slice(..));

        for b in opaque.iter().chain(transmission.iter()) {
            if !b.clippable {
                continue;
            }
            let Some(gm) = gpu.meshes.get(&b.mesh) else { continue };
            let vb = if b.has_morph {
                gpu.node_morphs.get(&b.node).map_or(&gm.vertex_buf, |c| &c.vertex_buf)
            } else {
                &gm.vertex_buf
            };
            if b.skinned
                && let Some(sbuf) = &gm.skin_buf
            {
                pass.set_pipeline(st_skinned);
                pass.set_vertex_buffer(0, gm.vertices(vb));
                pass.set_vertex_buffer(2, sbuf.slice(..));
            } else {
                pass.set_pipeline(st_static);
                pass.set_vertex_buffer(0, gm.vertices(vb));
            }
            pass.set_index_buffer(gm.indices(), wgpu::IndexFormat::Uint32);
            pass.draw_indexed(0..gm.index_count, 0, b.first_instance..(b.first_instance + b.instance_count));
        }

        pass.set_pipeline(fill);
        pass.set_stencil_reference(0);
        pass.draw(0..3, 0..1);
    }
}
