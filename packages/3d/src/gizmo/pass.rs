//! 3D 变换操控器（Gizmo）叠加渲染通道：
//! 在色调映射之后直接绘制于视口目标纹理之上（自带独立清空的 Reversed-Z 深度缓冲），
//! 保证红/绿/蓝/高亮金操控柄永不被场景几何体遮挡、手柄之间正确自遮挡且不受 Bloom/SSAO/色调映射色偏影响。

use aureole::gpu::wgpu;

use crate::gizmo::{GizmoRenderSnapshot, GizmoVertex, build_gizmo_vertices};
use crate::math::{Mat4, Vec3};

const GIZMO_WGSL: &str = r#"
struct GizmoUniform {
    view_proj: mat4x4<f32>,
    camera_pos: vec4<f32>,
};

@group(0) @binding(0)
var<uniform> u: GizmoUniform;

struct VsIn {
    @location(0) position: vec3<f32>,
    @location(1) normal: vec3<f32>,
    @location(2) color: vec4<f32>,
};

struct VsOut {
    @builtin(position) clip: vec4<f32>,
    @location(0) world_pos: vec3<f32>,
    @location(1) normal: vec3<f32>,
    @location(2) color: vec4<f32>,
};

@vertex
fn vs_main(in: VsIn) -> VsOut {
    var out: VsOut;
    out.clip = u.view_proj * vec4<f32>(in.position, 1.0);
    out.world_pos = in.position;
    out.normal = in.normal;
    out.color = in.color;
    return out;
}

@fragment
fn fs_main(in: VsOut) -> @location(0) vec4<f32> {
    let n = normalize(in.normal);
    let v = normalize(u.camera_pos.xyz - in.world_pos);
    let l = normalize(vec3<f32>(0.45, 0.85, 0.55));
    let ndl = abs(dot(n, l));
    let ndv = abs(dot(n, v));
    // 清晰柔和的雕塑双面补光，确保在浅/深背景与任意视角下都层次分明
    let shade = 0.52 + 0.34 * ndl + 0.18 * pow(ndv, 1.5);
    let rgb = clamp(in.color.rgb * shade, vec3<f32>(0.0), vec3<f32>(1.0));
    let a = in.color.a;
    return vec4<f32>(rgb * a, a);
}
"#;

pub(crate) struct GizmoPass {
    bgl: wgpu::BindGroupLayout,
    shader: wgpu::ShaderModule,
    pipeline: wgpu::RenderPipeline,
    target_format: wgpu::TextureFormat,
    uniform_buf: wgpu::Buffer,
    bind_group: wgpu::BindGroup,
    vertex_buf: wgpu::Buffer,
    vertex_capacity: u64,
    depth_size: [u32; 2],
    depth_tex: Option<(wgpu::Texture, wgpu::TextureView)>,
}

impl GizmoPass {
    pub(crate) fn new(device: &wgpu::Device, target_format: wgpu::TextureFormat) -> Self {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("scene3d.gizmo_shader"),
            source: wgpu::ShaderSource::Wgsl(GIZMO_WGSL.into()),
        });
        let bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("scene3d.gizmo_bgl"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: wgpu::BufferSize::new(80),
                },
                count: None,
            }],
        });
        let pipeline = build_gizmo_pipeline(device, &shader, &bgl, target_format);
        let uniform_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("scene3d.gizmo_uniform"),
            size: 80,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("scene3d.gizmo_bg"),
            layout: &bgl,
            entries: &[wgpu::BindGroupEntry { binding: 0, resource: uniform_buf.as_entire_binding() }],
        });
        let initial_cap = 4096 * 40;
        let vertex_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("scene3d.gizmo_vbuf"),
            size: initial_cap,
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        Self {
            bgl,
            shader,
            pipeline,
            target_format,
            uniform_buf,
            bind_group,
            vertex_buf,
            vertex_capacity: initial_cap,
            depth_size: [0, 0],
            depth_tex: None,
        }
    }

    pub(crate) fn ensure_target_format(&mut self, device: &wgpu::Device, target_format: wgpu::TextureFormat) {
        if self.target_format != target_format {
            self.pipeline = build_gizmo_pipeline(device, &self.shader, &self.bgl, target_format);
            self.target_format = target_format;
        }
    }

    fn ensure_depth(&mut self, device: &wgpu::Device, size: [u32; 2]) -> &wgpu::TextureView {
        if self.depth_tex.is_none() || self.depth_size != size {
            let tex = device.create_texture(&wgpu::TextureDescriptor {
                label: Some("scene3d.gizmo_depth"),
                size: wgpu::Extent3d { width: size[0].max(1), height: size[1].max(1), depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Depth32Float,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
                view_formats: &[],
            });
            let view = tex.create_view(&wgpu::TextureViewDescriptor::default());
            self.depth_tex = Some((tex, view));
            self.depth_size = size;
        }
        &self.depth_tex.as_ref().expect("gizmo depth created").1
    }

    pub(crate) fn encode(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        target_view: &wgpu::TextureView,
        size: [u32; 2],
        view_proj: Mat4,
        camera_pos: Vec3,
        snap: GizmoRenderSnapshot,
    ) {
        let verts = build_gizmo_vertices(snap);
        if verts.is_empty() {
            return;
        }
        let bytes = GizmoVertex::to_bytes(&verts);
        let need = bytes.len() as u64;
        if need > self.vertex_capacity {
            let cap = need.next_power_of_two();
            self.vertex_buf = device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("scene3d.gizmo_vbuf"),
                size: cap,
                usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            self.vertex_capacity = cap;
        }
        queue.write_buffer(&self.vertex_buf, 0, &bytes);

        let mut u_bytes = Vec::with_capacity(80);
        view_proj.write_bytes(&mut u_bytes);
        for f in [camera_pos.x, camera_pos.y, camera_pos.z, 1.0_f32] {
            u_bytes.extend_from_slice(&f.to_ne_bytes());
        }
        queue.write_buffer(&self.uniform_buf, 0, &u_bytes);

        let depth_view = self.ensure_depth(device, size);
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("scene3d.gizmo_pass"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: target_view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations { load: wgpu::LoadOp::Load, store: wgpu::StoreOp::Store },
            })],
            depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                view: depth_view,
                depth_ops: Some(wgpu::Operations { load: wgpu::LoadOp::Clear(0.0), store: wgpu::StoreOp::Discard }),
                stencil_ops: None,
            }),
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        pass.set_pipeline(&self.pipeline);
        pass.set_bind_group(0, &self.bind_group, &[]);
        pass.set_vertex_buffer(0, self.vertex_buf.slice(..need));
        pass.draw(0..verts.len() as u32, 0..1);
    }
}

fn build_gizmo_pipeline(
    device: &wgpu::Device,
    shader: &wgpu::ShaderModule,
    bgl: &wgpu::BindGroupLayout,
    target_format: wgpu::TextureFormat,
) -> wgpu::RenderPipeline {
    const ATTRS: &[wgpu::VertexAttribute] = &[
        wgpu::VertexAttribute { format: wgpu::VertexFormat::Float32x3, offset: 0, shader_location: 0 },
        wgpu::VertexAttribute { format: wgpu::VertexFormat::Float32x3, offset: 12, shader_location: 1 },
        wgpu::VertexAttribute { format: wgpu::VertexFormat::Float32x4, offset: 24, shader_location: 2 },
    ];
    let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some("scene3d.gizmo_layout"),
        bind_group_layouts: &[Some(bgl)],
        immediate_size: 0,
    });
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("scene3d.gizmo_pipeline"),
        layout: Some(&layout),
        vertex: wgpu::VertexState {
            module: shader,
            entry_point: Some("vs_main"),
            compilation_options: Default::default(),
            buffers: &[Some(wgpu::VertexBufferLayout {
                array_stride: 40,
                step_mode: wgpu::VertexStepMode::Vertex,
                attributes: ATTRS,
            })],
        },
        fragment: Some(wgpu::FragmentState {
            module: shader,
            entry_point: Some("fs_main"),
            compilation_options: Default::default(),
            targets: &[Some(wgpu::ColorTargetState {
                format: target_format,
                blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                write_mask: wgpu::ColorWrites::ALL,
            })],
        }),
        primitive: wgpu::PrimitiveState {
            topology: wgpu::PrimitiveTopology::TriangleList,
            cull_mode: None,
            ..Default::default()
        },
        depth_stencil: Some(wgpu::DepthStencilState {
            format: wgpu::TextureFormat::Depth32Float,
            depth_write_enabled: Some(true),
            depth_compare: Some(wgpu::CompareFunction::GreaterEqual),
            stencil: Default::default(),
            bias: Default::default(),
        }),
        multisample: wgpu::MultisampleState { count: 1, mask: !0, alpha_to_coverage_enabled: false },
        multiview_mask: None,
        cache: None,
    })
}
