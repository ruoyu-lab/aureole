//! 3 级级联软阴影（CSM）：纹理像素网格对齐（消除阴影抖动）+ 硬件比较采样 + 仅深度通道管线。

use aureole::gpu::wgpu;

use crate::camera::{Camera3D, Projection3D};
use crate::geometry::Vertex3D;
use crate::math::{Mat4, Vec3};
use crate::renderer::shaders::SHADOW_WGSL;

/// 级联数量
pub(crate) const CASCADE_COUNT: usize = 3;
/// 单级阴影贴图边长（3 层 `Depth32Float` 共 12 MB，清晰与内存平衡）
pub(crate) const SHADOW_MAP_SIZE: u32 = 1024;
/// 每级 Uniform 对齐步长（满足 WebGPU/Metal/Vulkan `min_uniform_buffer_offset_alignment = 256`）
pub(crate) const CASCADE_UNIFORM_STRIDE: u64 = 256;

/// 当帧计算好的 3 级级联阴影视图投影矩阵与视距分割点
#[derive(Clone, Copy, Debug)]
pub(crate) struct CascadeData {
    pub(crate) light_vp: [Mat4; CASCADE_COUNT],
    pub(crate) splits: [f32; CASCADE_COUNT],
}

impl Default for CascadeData {
    fn default() -> Self {
        Self { light_vp: [Mat4::IDENTITY; CASCADE_COUNT], splits: [6.0, 16.0, 32.0] }
    }
}

/// GPU 级联阴影资源（3 层深度纹理数组、单层写视图、比较采样器与深度渲染管线）
pub(crate) struct ShadowResources {
    pub(crate) _texture: wgpu::Texture,
    pub(crate) array_view: wgpu::TextureView,
    pub(crate) layer_views: [wgpu::TextureView; CASCADE_COUNT],
    pub(crate) sampler: wgpu::Sampler,
    pub(crate) uniform_buf: wgpu::Buffer,
    pub(crate) bgl: wgpu::BindGroupLayout,
    pub(crate) bind_group: wgpu::BindGroup,
    pub(crate) pipeline: wgpu::RenderPipeline,
    pub(crate) skinned_pipeline: wgpu::RenderPipeline,
}

impl ShadowResources {
    pub(crate) fn new(
        device: &wgpu::Device,
        instance_layout: wgpu::VertexBufferLayout<'_>,
        skin_layout: wgpu::VertexBufferLayout<'_>,
        skin_buf: &wgpu::Buffer,
    ) -> Self {
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("scene3d.csm_shadow_map"),
            size: wgpu::Extent3d {
                width: SHADOW_MAP_SIZE,
                height: SHADOW_MAP_SIZE,
                depth_or_array_layers: CASCADE_COUNT as u32,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Depth32Float,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        });

        let array_view = texture.create_view(&wgpu::TextureViewDescriptor {
            label: Some("scene3d.csm_array_view"),
            dimension: Some(wgpu::TextureViewDimension::D2Array),
            ..Default::default()
        });

        let layer_views = std::array::from_fn(|i| {
            texture.create_view(&wgpu::TextureViewDescriptor {
                label: Some("scene3d.csm_layer_view"),
                dimension: Some(wgpu::TextureViewDimension::D2),
                base_array_layer: i as u32,
                array_layer_count: Some(1),
                ..Default::default()
            })
        });

        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("scene3d.csm_compare_sampler"),
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            compare: Some(wgpu::CompareFunction::LessEqual),
            ..Default::default()
        });

        let uniform_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("scene3d.csm_cascade_uniforms"),
            size: CASCADE_UNIFORM_STRIDE * CASCADE_COUNT as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        let bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("scene3d.csm_bgl"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::VERTEX,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: true,
                        min_binding_size: std::num::NonZeroU64::new(64),
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::VERTEX,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Storage { read_only: true },
                        has_dynamic_offset: false,
                        min_binding_size: std::num::NonZeroU64::new(64),
                    },
                    count: None,
                },
            ],
        });

        let bind_group = build_shadow_bg(device, &bgl, &uniform_buf, skin_buf);

        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("scene3d.csm_shader"),
            source: wgpu::ShaderSource::Wgsl(SHADOW_WGSL.into()),
        });

        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("scene3d.csm_pipeline_layout"),
            bind_group_layouts: &[Some(&bgl)],
            immediate_size: 0,
        });

        let vertex_pos_layout = wgpu::VertexBufferLayout {
            array_stride: Vertex3D::STRIDE,
            step_mode: wgpu::VertexStepMode::Vertex,
            attributes: &[wgpu::VertexAttribute {
                format: wgpu::VertexFormat::Float32x3,
                offset: 0,
                shader_location: 0,
            }],
        };

        let make_pipe = |entry: &str, buffers: &[Option<wgpu::VertexBufferLayout<'_>>]| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some("scene3d.csm_pipeline"),
                layout: Some(&pipeline_layout),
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
                    format: wgpu::TextureFormat::Depth32Float,
                    depth_write_enabled: Some(true),
                    depth_compare: Some(wgpu::CompareFunction::LessEqual),
                    stencil: wgpu::StencilState::default(),
                    bias: wgpu::DepthBiasState { constant: 2, slope_scale: 1.5, clamp: 0.0 },
                }),
                multisample: wgpu::MultisampleState::default(),
                fragment: None,
                multiview_mask: None,
                cache: None,
            })
        };

        let pipeline = make_pipe("vs_main", &[Some(vertex_pos_layout.clone()), Some(instance_layout.clone())]);
        let skinned_pipeline = make_pipe("vs_skinned", &[Some(vertex_pos_layout), Some(instance_layout), Some(skin_layout)]);

        Self { _texture: texture, array_view, layer_views, sampler, uniform_buf, bgl, bind_group, pipeline, skinned_pipeline }
    }

    pub(crate) fn rebind_skin(&mut self, device: &wgpu::Device, skin_buf: &wgpu::Buffer) {
        self.bind_group = build_shadow_bg(device, &self.bgl, &self.uniform_buf, skin_buf);
    }

    /// 上传当帧 3 级 `light_vp` 矩阵到动态偏移 uniform 缓冲
    pub(crate) fn write_cascades(&self, queue: &wgpu::Queue, cascades: &CascadeData) {
        let mut buf = vec![0u8; (CASCADE_UNIFORM_STRIDE as usize) * CASCADE_COUNT];
        for (i, mat) in cascades.light_vp.iter().enumerate() {
            let mut slice = Vec::with_capacity(64);
            mat.write_bytes(&mut slice);
            let start = i * CASCADE_UNIFORM_STRIDE as usize;
            buf[start..start + 64].copy_from_slice(&slice);
        }
        queue.write_buffer(&self.uniform_buf, 0, &buf);
    }
}

fn build_shadow_bg(
    device: &wgpu::Device,
    bgl: &wgpu::BindGroupLayout,
    uniform_buf: &wgpu::Buffer,
    skin_buf: &wgpu::Buffer,
) -> wgpu::BindGroup {
    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("scene3d.csm_bg"),
        layout: bgl,
        entries: &[
            wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                    buffer: uniform_buf,
                    offset: 0,
                    size: std::num::NonZeroU64::new(64),
                }),
            },
            wgpu::BindGroupEntry { binding: 1, resource: skin_buf.as_entire_binding() },
        ],
    })
}

/// 根据相机视锥和主方向光计算 3 级纹理像素对齐的紧密正交阴影矩阵
pub(crate) fn compute_cascades(camera: Camera3D, aspect: f32, light_direction: Vec3, shadow_distance: f32) -> CascadeData {
    let max_dist = shadow_distance.clamp(4.0, 200.0);
    let splits = [max_dist * 0.20, max_dist * 0.50, max_dist];
    let near_starts = [0.05_f32, splits[0] * 0.92, splits[1] * 0.92];

    let forward = (camera.target - camera.position).normalize_or_zero();
    let right = forward.cross(camera.up).normalize_or_zero();
    let cam_up = right.cross(forward).normalize_or_zero();

    let l_dir = light_direction.normalize_or_zero();
    let light_up = if l_dir.y.abs() > 0.95 { Vec3::Z } else { Vec3::Y };

    let mut light_vp = [Mat4::IDENTITY; CASCADE_COUNT];

    for i in 0..CASCADE_COUNT {
        let z0 = near_starts[i];
        let z1 = splits[i];

        // 计算该级联切片在世界空间中的 8 个视锥角点
        let corners = frustum_slice_corners(camera, forward, right, cam_up, aspect, z0, z1);
        let mut center = Vec3::ZERO;
        for c in corners {
            center += c;
        }
        center = center / 8.0;

        let mut radius = 0.0_f32;
        for c in corners {
            radius = radius.max((c - center).length());
        }
        // 取整到 1/16 单位并略微留边，稳定阴影分辨率
        radius = (radius * 16.0).ceil() / 16.0 + 0.5;

        let pullback = (radius * 2.5).max(32.0);
        let light_eye = center - l_dir * pullback;
        let light_view = Mat4::look_at_rh(light_eye, center, light_up);

        // 在光空间按单个阴影纹理像素步长对齐，杜绝相机平移旋转时的阴影边缘抖动
        let texel_size = (radius * 2.0) / SHADOW_MAP_SIZE as f32;
        let center_ls = light_view.transform_point3(center);
        let snapped_x = (center_ls.x / texel_size).floor() * texel_size;
        let snapped_y = (center_ls.y / texel_size).floor() * texel_size;

        let proj = Mat4::orthographic_rh(
            snapped_x - radius,
            snapped_x + radius,
            snapped_y - radius,
            snapped_y + radius,
            0.1,
            pullback + radius * 2.5,
        );
        light_vp[i] = proj * light_view;
    }

    CascadeData { light_vp, splits }
}

fn frustum_slice_corners(
    camera: Camera3D,
    forward: Vec3,
    right: Vec3,
    up: Vec3,
    aspect: f32,
    z0: f32,
    z1: f32,
) -> [Vec3; 8] {
    let (h0, w0, h1, w1) = match camera.projection {
        Projection3D::Perspective { fov_y, .. } => {
            let tan_half = (fov_y * 0.5).tan();
            let h0 = z0 * tan_half;
            let h1 = z1 * tan_half;
            (h0, h0 * aspect, h1, h1 * aspect)
        }
        Projection3D::Orthographic { half_height, .. } => {
            let h = half_height.max(0.5);
            let w = h * aspect;
            (h, w, h, w)
        }
    };

    let c0 = camera.position + forward * z0;
    let c1 = camera.position + forward * z1;
    [
        c0 - right * w0 - up * h0,
        c0 + right * w0 - up * h0,
        c0 + right * w0 + up * h0,
        c0 - right * w0 + up * h0,
        c1 - right * w1 - up * h1,
        c1 + right * w1 - up * h1,
        c1 + right * w1 + up * h1,
        c1 - right * w1 + up * h1,
    ]
}
