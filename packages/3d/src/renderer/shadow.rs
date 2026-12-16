//! 3 级级联软阴影（CSM）：纹理像素网格对齐（消除阴影抖动）+ 硬件比较采样 + 仅深度通道管线。

use std::collections::{HashMap, HashSet};

use aureole::gpu::wgpu;

use crate::camera::{Camera3D, Projection3D};
use crate::geometry::Vertex3D;
use crate::math::{Mat4, Vec3};
use crate::renderer::shaders::{SHADOW_WGSL, custom_shadow_shader_source};
use crate::renderer::{custom_layout, instance_layout, skin_layout, vertex_layout};
use crate::scene::{MAX_GPU_CLIP_PLANES, ResolvedClipPlane, ShaderId};

/// 阴影剖切参数统一缓冲字节数（`vec4<u32>` + 12 个 `vec4<f32>` = 208 字节）
pub(crate) const CLIP_UNIFORM_SIZE: u64 = 16 + (MAX_GPU_CLIP_PLANES as u64) * 16;

/// 打包剖切平面列表到统一缓冲格式（208 字节：`clip_info` + 12 个 `vec4<f32>`）
pub(crate) fn pack_clip_uniform(planes: &[ResolvedClipPlane], out: &mut Vec<u8>) {
    let count = planes.len().min(MAX_GPU_CLIP_PLANES) as u32;
    for u in [count, 0u32, 0u32, 0u32] {
        out.extend_from_slice(&u.to_ne_bytes());
    }
    for i in 0..MAX_GPU_CLIP_PLANES {
        let v = planes.get(i).map_or([0.0_f32; 4], |p| [p.normal.x, p.normal.y, p.normal.z, p.distance]);
        for f in v {
            out.extend_from_slice(&f.to_ne_bytes());
        }
    }
}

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
    pub(crate) clip_buf: wgpu::Buffer,
    pub(crate) bgl: wgpu::BindGroupLayout,
    pub(crate) bind_group: wgpu::BindGroup,
    device: wgpu::Device,
    layout: wgpu::PipelineLayout,
    shader: std::sync::OnceLock<wgpu::ShaderModule>,
    pipelines: [std::sync::OnceLock<wgpu::RenderPipeline>; 4],
    /// 自定义 `vertex(input, v)` 着色器阴影管线缓存，键为 `(ShaderId, version, skinned, with_clip)`
    custom_pipelines: HashMap<(ShaderId, u64, bool, bool), wgpu::RenderPipeline>,
}

impl ShadowResources {
    pub(crate) fn new(
        device: &wgpu::Device,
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

        let clip_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("scene3d.shadow_clip_uniform"),
            size: CLIP_UNIFORM_SIZE,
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
                        min_binding_size: std::num::NonZeroU64::new(80),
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
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: std::num::NonZeroU64::new(CLIP_UNIFORM_SIZE),
                    },
                    count: None,
                },
            ],
        });

        let bind_group = build_shadow_bg(device, &bgl, &uniform_buf, skin_buf, &clip_buf);

        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("scene3d.csm_pipeline_layout"),
            bind_group_layouts: &[Some(&bgl)],
            immediate_size: 0,
        });

        Self {
            _texture: texture,
            array_view,
            layer_views,
            sampler,
            uniform_buf,
            clip_buf,
            bgl,
            bind_group,
            device: device.clone(),
            layout: pipeline_layout,
            shader: Default::default(),
            pipelines: Default::default(),
            custom_pipelines: HashMap::new(),
        }
    }

    // 无阴影的首帧不编译阴影管线。方向光和局部光按实际使用的顶点布局共用变体。
    pub(crate) fn pipeline(&self, skinned: bool, with_clip: bool) -> &wgpu::RenderPipeline {
        let slot = usize::from(skinned) + 2 * usize::from(with_clip);
        self.pipelines[slot].get_or_init(|| self.create_pipeline(skinned, with_clip))
    }

    fn create_pipeline(&self, skinned: bool, with_clip: bool) -> wgpu::RenderPipeline {
        let shader = self.shader.get_or_init(|| self.device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("scene3d.csm_shader"),
            source: wgpu::ShaderSource::Wgsl(SHADOW_WGSL.into()),
        }));

        let vertex_pos_layout = wgpu::VertexBufferLayout {
            array_stride: Vertex3D::STRIDE,
            step_mode: wgpu::VertexStepMode::Vertex,
            attributes: &[wgpu::VertexAttribute {
                format: wgpu::VertexFormat::Float32x3,
                offset: 0,
                shader_location: 0,
            }],
        };

        let entry = match (skinned, with_clip) {
            (false, false) => "vs_main",
            (true, false) => "vs_skinned",
            (false, true) => "vs_main_clip",
            (true, true) => "vs_skinned_clip",
        };
        let layouts = [Some(vertex_pos_layout), Some(instance_layout()), Some(skin_layout())];
        let buffers = &layouts[..if skinned { 3 } else { 2 }];
        self.device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some(if with_clip { "scene3d.csm_clip_pipeline" } else { "scene3d.csm_pipeline" }),
            layout: Some(&self.layout),
            vertex: wgpu::VertexState {
                module: shader,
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
            fragment: with_clip.then_some(wgpu::FragmentState {
                module: shader,
                entry_point: Some("fs_clip"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                targets: &[],
            }),
            multiview_mask: None,
            cache: None,
        })
    }

    /// 清理已删除或更新版本的自定义顶点阴影管线
    pub(crate) fn retain_custom_shaders(&mut self, live: Option<&HashSet<ShaderId>>, changed: &[ShaderId]) {
        if !changed.is_empty() {
            self.custom_pipelines.retain(|(id, _, _, _), _| !changed.contains(id));
        }
        if let Some(live) = live {
            self.custom_pipelines.retain(|(id, _, _, _), _| live.contains(id));
        }
    }

    /// 按需编译带自定义 `vertex(input, v)` 的阴影深度管线
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn ensure_custom(
        &mut self,
        device: &wgpu::Device,
        mat_bgl: &wgpu::BindGroupLayout,
        id: ShaderId,
        version: u64,
        source: &str,
        skinned: bool,
        with_clip: bool,
    ) {
        let key = (id, version, skinned, with_clip);
        if self.custom_pipelines.contains_key(&key) {
            return;
        }
        let (wgsl, _) = custom_shadow_shader_source(source);
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("scene3d.csm_custom_vertex_shader"),
            source: wgpu::ShaderSource::Wgsl(wgsl.into()),
        });
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("scene3d.csm_custom_vertex_layout"),
            bind_group_layouts: &[Some(&self.bgl), Some(mat_bgl)],
            immediate_size: 0,
        });
        let entry = match (skinned, with_clip) {
            (false, false) => "vs_main",
            (true, false) => "vs_skinned",
            (false, true) => "vs_main_clip",
            (true, true) => "vs_skinned_clip",
        };
        let buffers = [Some(vertex_layout()), Some(instance_layout()), skinned.then(skin_layout), Some(custom_layout())];
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("scene3d.csm_custom_vertex_pipeline"),
            layout: Some(&layout),
            vertex: wgpu::VertexState {
                module: &module,
                entry_point: Some(entry),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                buffers: &buffers,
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
            fragment: with_clip.then_some(wgpu::FragmentState {
                module: &module,
                entry_point: Some("fs_clip"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                targets: &[],
            }),
            multiview_mask: None,
            cache: None,
        });
        self.custom_pipelines.insert(key, pipeline);
    }

    pub(crate) fn get_custom(&self, id: ShaderId, version: u64, skinned: bool, with_clip: bool) -> Option<&wgpu::RenderPipeline> {
        self.custom_pipelines.get(&(id, version, skinned, with_clip))
    }

    pub(crate) fn rebind_skin(&mut self, device: &wgpu::Device, skin_buf: &wgpu::Buffer) {
        self.bind_group = build_shadow_bg(device, &self.bgl, &self.uniform_buf, skin_buf, &self.clip_buf);
    }

    /// 上传当前帧生效的剖切平面供阴影通道裁切（被剖掉的部分不投影）
    pub(crate) fn write_clip_planes(&self, queue: &wgpu::Queue, planes: &[ResolvedClipPlane]) {
        let mut bytes = Vec::with_capacity(CLIP_UNIFORM_SIZE as usize);
        pack_clip_uniform(planes, &mut bytes);
        queue.write_buffer(&self.clip_buf, 0, &bytes);
    }

    /// 上传当帧 3 级 `light_vp` 矩阵与当前帧时间到动态偏移 uniform 缓冲
    pub(crate) fn write_cascades(&self, queue: &wgpu::Queue, cascades: &CascadeData, time: f32) {
        let mut buf = vec![0u8; (CASCADE_UNIFORM_STRIDE as usize) * CASCADE_COUNT];
        let time_bytes = time.to_ne_bytes();
        for (i, mat) in cascades.light_vp.iter().enumerate() {
            let mut slice = Vec::with_capacity(64);
            mat.write_bytes(&mut slice);
            let start = i * CASCADE_UNIFORM_STRIDE as usize;
            buf[start..start + 64].copy_from_slice(&slice);
            buf[start + 64..start + 68].copy_from_slice(&time_bytes);
        }
        queue.write_buffer(&self.uniform_buf, 0, &buf);
    }
}

fn build_shadow_bg(
    device: &wgpu::Device,
    bgl: &wgpu::BindGroupLayout,
    uniform_buf: &wgpu::Buffer,
    skin_buf: &wgpu::Buffer,
    clip_buf: &wgpu::Buffer,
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
                    size: std::num::NonZeroU64::new(80),
                }),
            },
            wgpu::BindGroupEntry { binding: 1, resource: skin_buf.as_entire_binding() },
            wgpu::BindGroupEntry { binding: 2, resource: clip_buf.as_entire_binding() },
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
        // 相机中心在跟随它的光空间中恒为零，用固定世界锚点的余量修正投影。
        let origin = light_view.transform_point3(Vec3::ZERO);
        let snapped_x = origin.x - (origin.x / texel_size).round() * texel_size;
        let snapped_y = origin.y - (origin.y / texel_size).round() * texel_size;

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
