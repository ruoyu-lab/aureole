//! 画线和点：每段（每点）一个实例，顶点着色器里按屏幕像素展开成四边形；每个节点一份参数（模型矩阵、颜色、线宽、虚线），
//! 放在一个动态偏移的统一缓冲里。管线第一次画到线或点时才建。

use aureole::gpu::wgpu;

use crate::lines::{DepthMode, POINT_STRIDE, SEGMENT_STRIDE};
use crate::math::Mat4;
use crate::renderer::frame::FrameData;
use crate::renderer::grid::HDR_FORMAT;
use crate::renderer::shaders::{shape_motion_shader_source, shape_shader_source};
use crate::renderer::taa::MOTION_FORMAT;
use crate::renderer::GpuState;

/// 每个节点一份参数，按动态偏移取；偏移要对齐到 256 字节（各家显卡统一的最小要求）
const DRAW_STRIDE: u64 = 256;
const DRAW_SIZE: u64 = 112;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ShapeKind {
    Lines,
    Points,
}

/// 这一帧画的一个线节点或点节点
pub(crate) struct ShapeBatch {
    pub(crate) kind: ShapeKind,
    /// 线段集或点集的编号（`LinesId` / `PointsId` 里的数）
    pub(crate) shape: u32,
    pub(crate) count: u32,
    /// 这个节点的参数在统一缓冲里的偏移
    pub(crate) offset: u32,
    pub(crate) on_top: bool,
    #[cfg(feature = "editing")]
    msaa_cage: bool,
}

pub(crate) struct ShapePipelines {
    draw_bgl: wgpu::BindGroupLayout,
    draw_buf: wgpu::Buffer,
    draw_capacity: u64,
    draw_bg: wgpu::BindGroup,
    #[cfg(feature = "editing")]
    cage_lines: wgpu::RenderPipeline,
    #[cfg(feature = "editing")]
    cage_points: wgpu::RenderPipeline,
    lines_test: wgpu::RenderPipeline,
    lines_top: wgpu::RenderPipeline,
    points_test: wgpu::RenderPipeline,
    points_top: wgpu::RenderPipeline,
    lines_test_motion: Option<wgpu::RenderPipeline>,
    points_test_motion: Option<wgpu::RenderPipeline>,
}

impl ShapePipelines {
    pub(crate) fn new(device: &wgpu::Device, frame_bgl: &wgpu::BindGroupLayout, sample_count: u32, depth_format: wgpu::TextureFormat) -> Self {
        let draw_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("scene3d.shape_draw_bgl"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: true,
                    min_binding_size: wgpu::BufferSize::new(DRAW_SIZE),
                },
                count: None,
            }],
        });
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("scene3d.shape_layout"),
            bind_group_layouts: &[Some(frame_bgl), Some(&draw_bgl)],
            immediate_size: 0,
        });
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("scene3d.shape_shader"),
            source: wgpu::ShaderSource::Wgsl(shape_shader_source().into()),
        });
        const SEGMENT_ATTRS: &[wgpu::VertexAttribute] = &[
            wgpu::VertexAttribute { format: wgpu::VertexFormat::Float32x3, offset: 0, shader_location: 0 },
            wgpu::VertexAttribute { format: wgpu::VertexFormat::Float32x3, offset: 12, shader_location: 1 },
            wgpu::VertexAttribute { format: wgpu::VertexFormat::Float32x4, offset: 24, shader_location: 2 },
            wgpu::VertexAttribute { format: wgpu::VertexFormat::Float32x4, offset: 40, shader_location: 3 },
        ];
        const POINT_ATTRS: &[wgpu::VertexAttribute] = &[
            wgpu::VertexAttribute { format: wgpu::VertexFormat::Float32x3, offset: 0, shader_location: 0 },
            wgpu::VertexAttribute { format: wgpu::VertexFormat::Float32x4, offset: 12, shader_location: 1 },
        ];
        let segments = wgpu::VertexBufferLayout { array_stride: SEGMENT_STRIDE, step_mode: wgpu::VertexStepMode::Instance, attributes: SEGMENT_ATTRS };
        let points = wgpu::VertexBufferLayout { array_stride: POINT_STRIDE, step_mode: wgpu::VertexStepMode::Instance, attributes: POINT_ATTRS };
        let make = |vs: &str, fs: &str, buffer: &wgpu::VertexBufferLayout<'_>, on_top: bool| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some("scene3d.shape_pipeline"),
                layout: Some(&layout),
                vertex: wgpu::VertexState {
                    module: &shader,
                    entry_point: Some(vs),
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                    buffers: &[Some(buffer.clone())],
                },
                primitive: wgpu::PrimitiveState { topology: wgpu::PrimitiveTopology::TriangleStrip, ..Default::default() },
                // 被挡住的：反向深度比较、写深度（线挡住后面的线）；总在最上面的：不比较、不写
                depth_stencil: Some(wgpu::DepthStencilState {
                    format: depth_format,
                    depth_write_enabled: Some(!on_top),
                    depth_compare: Some(if on_top { wgpu::CompareFunction::Always } else { wgpu::CompareFunction::GreaterEqual }),
                    stencil: wgpu::StencilState::default(),
                    bias: wgpu::DepthBiasState::default(),
                }),
                multisample: wgpu::MultisampleState { count: sample_count, mask: !0, alpha_to_coverage_enabled: false },
                fragment: Some(wgpu::FragmentState {
                    module: &shader,
                    entry_point: Some(fs),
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
        #[cfg(feature = "editing")]
        let cage_lines = make("vs_line", "fs_cage", &segments, false);
        #[cfg(feature = "editing")]
        let cage_points = make("vs_point", "fs_cage", &points, false);
        let lines_test = make("vs_line", "fs_line", &segments, false);
        let lines_top = make("vs_line", "fs_line", &segments, true);
        let points_test = make("vs_point", "fs_point", &points, false);
        let points_top = make("vs_point", "fs_point", &points, true);
        let draw_capacity = DRAW_STRIDE * 16;
        let draw_buf = draw_buffer(device, draw_capacity);
        let draw_bg = draw_bind_group(device, &draw_bgl, &draw_buf);
        Self {
            draw_bgl,
            draw_buf,
            draw_capacity,
            draw_bg,
            #[cfg(feature = "editing")]
            cage_lines,
            #[cfg(feature = "editing")]
            cage_points,
            lines_test,
            lines_top,
            points_test,
            points_top,
            lines_test_motion: None,
            points_test_motion: None,
        }
    }

    /// 开启 TAA 运动矢量输出时按需创建双附件（HDR + Motion）的深度测试线/点管线
    pub(crate) fn ensure_motion(
        &mut self,
        device: &wgpu::Device,
        frame_bgl: &wgpu::BindGroupLayout,
        ext_bgl: &wgpu::BindGroupLayout,
        sample_count: u32,
        depth_format: wgpu::TextureFormat,
    ) {
        if self.lines_test_motion.is_some() {
            return;
        }
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("scene3d.shape_motion_layout"),
            bind_group_layouts: &[Some(frame_bgl), Some(&self.draw_bgl), Some(ext_bgl)],
            immediate_size: 0,
        });
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("scene3d.shape_motion_shader"),
            source: wgpu::ShaderSource::Wgsl(shape_motion_shader_source().into()),
        });
        const SEGMENT_ATTRS: &[wgpu::VertexAttribute] = &[
            wgpu::VertexAttribute { format: wgpu::VertexFormat::Float32x3, offset: 0, shader_location: 0 },
            wgpu::VertexAttribute { format: wgpu::VertexFormat::Float32x3, offset: 12, shader_location: 1 },
            wgpu::VertexAttribute { format: wgpu::VertexFormat::Float32x4, offset: 24, shader_location: 2 },
            wgpu::VertexAttribute { format: wgpu::VertexFormat::Float32x4, offset: 40, shader_location: 3 },
        ];
        const POINT_ATTRS: &[wgpu::VertexAttribute] = &[
            wgpu::VertexAttribute { format: wgpu::VertexFormat::Float32x3, offset: 0, shader_location: 0 },
            wgpu::VertexAttribute { format: wgpu::VertexFormat::Float32x4, offset: 12, shader_location: 1 },
        ];
        let segments = wgpu::VertexBufferLayout { array_stride: SEGMENT_STRIDE, step_mode: wgpu::VertexStepMode::Instance, attributes: SEGMENT_ATTRS };
        let points = wgpu::VertexBufferLayout { array_stride: POINT_STRIDE, step_mode: wgpu::VertexStepMode::Instance, attributes: POINT_ATTRS };
        let make = |vs: &str, fs: &str, buffer: &wgpu::VertexBufferLayout<'_>| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some("scene3d.shape_motion_pipeline"),
                layout: Some(&layout),
                vertex: wgpu::VertexState {
                    module: &shader,
                    entry_point: Some(vs),
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                    buffers: &[Some(buffer.clone())],
                },
                primitive: wgpu::PrimitiveState { topology: wgpu::PrimitiveTopology::TriangleStrip, ..Default::default() },
                depth_stencil: Some(wgpu::DepthStencilState {
                    format: depth_format,
                    depth_write_enabled: Some(true),
                    depth_compare: Some(wgpu::CompareFunction::GreaterEqual),
                    stencil: wgpu::StencilState::default(),
                    bias: wgpu::DepthBiasState::default(),
                }),
                multisample: wgpu::MultisampleState { count: sample_count, mask: !0, alpha_to_coverage_enabled: false },
                fragment: Some(wgpu::FragmentState {
                    module: &shader,
                    entry_point: Some(fs),
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                    targets: &[
                        Some(wgpu::ColorTargetState {
                            format: HDR_FORMAT,
                            blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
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
            })
        };
        self.lines_test_motion = Some(make("vs_line", "fs_line", &segments));
        self.points_test_motion = Some(make("vs_point", "fs_point", &points));
    }

    /// 传这一帧各节点的参数（不够大时翻倍重建）
    pub(crate) fn upload(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        let needed = bytes.len() as u64;
        if needed > self.draw_capacity {
            self.draw_capacity = needed.next_power_of_two().max(DRAW_STRIDE * 16);
            self.draw_buf = draw_buffer(device, self.draw_capacity);
            self.draw_bg = draw_bind_group(device, &self.draw_bgl, &self.draw_buf);
        }
        queue.write_buffer(&self.draw_buf, 0, bytes);
    }

    /// 画这一层（被挡的或最上面的）线和点；调用前帧绑定组（第 0 组）已经设好；`with_motion` 为真时使用双附件运动矢量管线
    pub(crate) fn draw<'a>(&'a self, pass: &mut wgpu::RenderPass<'a>, gpu: &'a GpuState, batches: &[ShapeBatch], on_top: bool, with_motion: bool) {
        if with_motion
            && !on_top
            && let Some(ext) = &gpu.ext_frame
        {
            pass.set_bind_group(2, &ext.bind_group, &[]);
        }
        for b in batches.iter().filter(|b| b.on_top == on_top && b.count > 0) {
            let (pipeline, shape) = match b.kind {
                ShapeKind::Lines => {
                    let p = if on_top {
                        &self.lines_top
                    } else if with_motion {
                        self.lines_test_motion.as_ref().unwrap_or(&self.lines_test)
                    } else {
                        &self.lines_test
                    };
                    (p, gpu.lines.get(&crate::scene::LinesId(b.shape)))
                }
                ShapeKind::Points => {
                    let p = if on_top {
                        &self.points_top
                    } else if with_motion {
                        self.points_test_motion.as_ref().unwrap_or(&self.points_test)
                    } else {
                        &self.points_test
                    };
                    (p, gpu.points.get(&crate::scene::PointsId(b.shape)))
                }
            };
            #[cfg(feature = "editing")]
            let pipeline = match b.kind {
                ShapeKind::Lines if b.msaa_cage => &self.cage_lines,
                ShapeKind::Points if b.msaa_cage => &self.cage_points,
                _ => pipeline,
            };
            let Some(shape) = shape else { continue };
            pass.set_pipeline(pipeline);
            pass.set_bind_group(1, &self.draw_bg, &[b.offset]);
            pass.set_vertex_buffer(0, shape.buf.slice(..));
            pass.draw(0..4, 0..b.count);
        }
    }
}

fn draw_buffer(device: &wgpu::Device, size: u64) -> wgpu::Buffer {
    device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("scene3d.shape_draw_buf"),
        size,
        usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    })
}

fn draw_bind_group(device: &wgpu::Device, layout: &wgpu::BindGroupLayout, buf: &wgpu::Buffer) -> wgpu::BindGroup {
    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("scene3d.shape_draw_bg"),
        layout,
        entries: &[wgpu::BindGroupEntry {
            binding: 0,
            resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding { buffer: buf, offset: 0, size: wgpu::BufferSize::new(DRAW_SIZE) }),
        }],
    })
}

/// 这一帧要画的线和点：剔掉视野外的，排出每个节点的参数（逻辑像素换成物理像素）
pub(crate) fn build_shape_batches(gpu: &GpuState, frame: &FrameData, frustum: &crate::math::Frustum, scale: f32) -> (Vec<ShapeBatch>, Vec<u8>) {
    let mut batches = Vec::new();
    let mut bytes = Vec::new();
    let mut push = |kind: ShapeKind,
                    shape: u32,
                    count: u32,
                    world: Mat4,
                    bounds: crate::math::Aabb,
                    params: [f32; 4],
                    color: [f32; 4],
                    round: bool,
                    node: u32,
                    clippable: bool,
                    depth: DepthMode,
                    cage_flags: u32| {
        if count == 0 || (!bounds.is_empty() && !frustum.intersects_aabb(bounds.transform(world))) {
            return;
        }
        let offset = bytes.len() as u32;
        world.write_bytes(&mut bytes);
        for f in color.into_iter().chain(params) {
            bytes.extend_from_slice(&f.to_ne_bytes());
        }
        // 多重采样已有逐样本覆盖率，无需额外撑开一圈像素再手工混合。
        let msaa_cage = cage_flags != 0 && gpu.sample_count > 1 && depth == DepthMode::Test && (!clippable || frame.clip_planes.is_empty());
        let flags = cage_flags | (u32::from(msaa_cage) << 2);
        for u in [u32::from(round), node, u32::from(clippable), flags] {
            bytes.extend_from_slice(&u.to_ne_bytes());
        }
        bytes.resize(offset as usize + DRAW_STRIDE as usize, 0);
        batches.push(ShapeBatch {
            kind, shape, count, offset, on_top: depth == DepthMode::OnTop,
            #[cfg(feature = "editing")]
            msaa_cage,
        });
    };
    for d in &frame.line_draws {
        let Some(shape) = gpu.lines.get(&d.shape) else { continue };
        let s = d.style;
        let [dash_on, dash_off] = s.dash.map_or([0.0, 0.0], |[on, off]| [on * scale, off * scale]);
        // 编辑笼子里没选中的边：密到糊成一片时淡出（选中的边、悬停高亮、用户自己画的线照常画）
        #[cfg(feature = "editing")]
        let cage_flags = if d.shape == crate::renderer::frame::CAGE_EDGES_ID { frame.cage_flags() } else { 0 };
        #[cfg(not(feature = "editing"))]
        let cage_flags = 0;
        push(
            ShapeKind::Lines,
            d.shape.0,
            shape.count,
            d.world,
            shape.bounds,
            [s.width.max(0.5) * scale, dash_on, dash_off, s.depth_bias],
            s.color,
            false,
            d.node.0,
            d.clippable,
            s.depth,
            cage_flags,
        );
    }
    for d in &frame.point_draws {
        let Some(shape) = gpu.points.get(&d.shape) else { continue };
        let s = d.style;
        #[cfg(feature = "editing")]
        let bias = if d.node.0 >= crate::renderer::frame::INTERNAL_RESOURCE_BASE { 2.5e-3 } else { 2e-4 };
        #[cfg(not(feature = "editing"))]
        let bias = 2e-4;
        #[cfg(feature = "editing")]
        let cage_flags = if d.shape == crate::renderer::frame::CAGE_VERTS_ID { frame.cage_flags() } else { 0 };
        #[cfg(not(feature = "editing"))]
        let cage_flags = 0;
        push(
            ShapeKind::Points,
            d.shape.0,
            shape.count,
            d.world,
            shape.bounds,
            [s.size.max(1.0) * scale, 0.0, 0.0, bias],
            s.color,
            s.round,
            d.node.0,
            d.clippable,
            s.depth,
            cage_flags,
        );
    }
    (batches, bytes)
}
