//! 光栅视口混合光追：
//! - 仅在启用 `Environment3D::ray_traced` 且 GPU 支持硬件光线查询时按需构建与执行，未启用时零显存、零开销；
//! - 直接复用路径追踪的 [`SharedRtAccel`] 几何池、动画变形与硬件加速结构（场景静止不重建）；
//! - 包含 G-Buffer 预通道（世界着色法线、几何法线、粗糙度与 Reversed-Z 深度）、硬件光线查询软阴影（方向光角直径 + 局部光球半径）、
//!   短光线环境光遮蔽与 GGX 波瓣镜面光追反射（命中处直接光 + 环境光简化着色，超粗糙度阈值退回环境贴图），
//!   以及时间重投影累积与边缘感知 À-Trous 空间双边降噪。

mod shaders;

use shaders::{HYBRID_DENOISE_WGSL, hybrid_gbuf_shader_source, hybrid_rt_compute_wgsl};

use std::collections::HashMap;
use std::num::NonZeroU64;

use aureole::gpu::wgpu;

use crate::camera::Camera3D;
use crate::light::{DirectionalLight, Environment3D, PointLight, SpotLight};
use crate::math::{Mat4, Vec3};
use crate::raytrace::geometry_pool::POOL_VERTEX_STRIDE;
use crate::raytrace::scene_data::PT_MAT_STRIDE;
use crate::raytrace::{INSTANCE_RECORD_STRIDE, SharedRtAccel};
use crate::renderer::batches::DrawBatch;
use crate::renderer::frame::FrameData;
use crate::renderer::grid::HDR_FORMAT;
use crate::renderer::ibl::IblResources;
use crate::renderer::lighting::LOCAL_LIGHT_STRIDE;
use crate::renderer::shadow::{CLIP_UNIFORM_SIZE, pack_clip_uniform};
use crate::renderer::{GpuMaterial, GpuMesh, GpuTexture, NodeMorphCache, instance_layout, skin_layout, vertex_layout};
use crate::scene::{MaterialId, MeshId, NodeId, TextureId};

/// 混合光追在场景与相机静止时收敛所需的累积帧数
pub(crate) const HYBRID_CONVERGE_FRAMES: u32 = 16;

/// `HybridUniform` 字节大小：`2*mat4(128) + 6*vec4(96) + 3*LocalLight(192) + clip(208) = 624`
const HYBRID_UNIFORM_SIZE: u64 = 128 + 96 + 192 + CLIP_UNIFORM_SIZE;

const DENOISE_UNIFORM_SIZE: u64 = 160;

/// 单路混合光追效果（阴影 / AO / 反射）的时间历史与降噪目标
struct EffectTargets {
    _raw: wgpu::Texture,
    raw_view: wgpu::TextureView,
    _hist: [wgpu::Texture; 2],
    hist_views: [wgpu::TextureView; 2],
    _tmp: wgpu::Texture,
    tmp_view: wgpu::TextureView,
    _final_tex: wgpu::Texture,
    final_view: wgpu::TextureView,
}

impl EffectTargets {
    fn new(device: &wgpu::Device, size: [u32; 2], label: &str) -> Self {
        let extent = wgpu::Extent3d { width: size[0], height: size[1], depth_or_array_layers: 1 };
        let make = |suffix: &str| {
            let tex = device.create_texture(&wgpu::TextureDescriptor {
                label: Some(&format!("scene3d.hybrid_{label}_{suffix}")),
                size: extent,
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: HDR_FORMAT,
                usage: wgpu::TextureUsages::STORAGE_BINDING | wgpu::TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
            });
            let view = tex.create_view(&wgpu::TextureViewDescriptor::default());
            (tex, view)
        };
        let (raw, raw_view) = make("raw");
        let (h0, hv0) = make("hist0");
        let (h1, hv1) = make("hist1");
        let (tmp, tmp_view) = make("tmp");
        let (final_tex, final_view) = make("final");
        Self {
            _raw: raw,
            raw_view,
            _hist: [h0, h1],
            hist_views: [hv0, hv1],
            _tmp: tmp,
            tmp_view,
            _final_tex: final_tex,
            final_view,
        }
    }
}

struct HybridTargets {
    size: [u32; 2],
    _gbuf_depth: [wgpu::Texture; 2],
    gbuf_depth_views: [wgpu::TextureView; 2],
    _gbuf_nrm_rough: [wgpu::Texture; 2],
    gbuf_nrm_views: [wgpu::TextureView; 2],
    _gbuf_geom: wgpu::Texture,
    gbuf_geom_view: wgpu::TextureView,
    shadow: EffectTargets,
    ao: EffectTargets,
    refl: EffectTargets,
}

/// 单帧混合光追调度的输出信息
pub(crate) struct HybridFrameResult {
    /// 混合光追最终纹理句柄是否重建（需要重建 `@group(2)` 扩展帧绑定组）
    pub(crate) rebind_ext: bool,
    /// 最多 3 盏获得光追阴影通道（`g, b, a`）的局部光在 `local_lights` 中的下标（未用为 `-1`）
    pub(crate) local_shadow_indices: [i32; 4],
}

/// 混合光追每帧输入
pub(crate) struct HybridFrameInput<'a> {
    pub(crate) frame: &'a FrameData,
    pub(crate) time: f32,
    pub(crate) camera: Camera3D,
    pub(crate) cam_rev: u64,
    pub(crate) view_proj: Mat4,
    pub(crate) inv_view_proj: Mat4,
    pub(crate) unjittered_view_proj: Mat4,
    pub(crate) size: [u32; 2],
    pub(crate) frame_bg: &'a wgpu::BindGroup,
    pub(crate) instance_buf: &'a wgpu::Buffer,
    pub(crate) local_lights_buf: &'a wgpu::Buffer,
    pub(crate) active_local_lights: u32,
    pub(crate) meshes: &'a HashMap<MeshId, GpuMesh>,
    pub(crate) materials: &'a HashMap<MaterialId, GpuMaterial>,
    pub(crate) textures: &'a HashMap<TextureId, GpuTexture>,
    pub(crate) node_morphs: &'a HashMap<NodeId, NodeMorphCache>,
    pub(crate) opaque_batches: &'a [DrawBatch],
    pub(crate) default_white_view: &'a wgpu::TextureView,
    pub(crate) ibl: &'a IblResources,
    pub(crate) ui_textures_changed: bool,
    pub(crate) env: &'a Environment3D,
    pub(crate) dir_light: Option<DirectionalLight>,
    pub(crate) point_lights: &'a [PointLight],
    pub(crate) spot_lights: &'a [SpotLight],
}

/// 光栅视口混合光追管线与目标管理器（仅在开启混合光追且设备支持硬件光线查询时按需创建）
pub(crate) struct HybridRayTracer {
    gbuf_pipe_cull: wgpu::RenderPipeline,
    gbuf_pipe_double: wgpu::RenderPipeline,
    gbuf_skinned_cull: wgpu::RenderPipeline,
    gbuf_skinned_double: wgpu::RenderPipeline,
    rt_g0_bgl: wgpu::BindGroupLayout,
    rt_g1_bgl: wgpu::BindGroupLayout,
    shadow_pipe: wgpu::ComputePipeline,
    ao_pipe: wgpu::ComputePipeline,
    refl_pipe: wgpu::ComputePipeline,
    uniform_buf: wgpu::Buffer,
    denoise_bgl: wgpu::BindGroupLayout,
    temporal_pipe: wgpu::ComputePipeline,
    atrous_pipe: wgpu::ComputePipeline,
    denoise_uniform_align: u64,
    denoise_uniform_buf: wgpu::Buffer,
    targets: Option<HybridTargets>,
    ping: usize,
    frame_index: u32,
    stationary_frames: u32,
    history_valid: bool,
    last_scene_rev: u64,
    last_cam_rev: u64,
    last_env_ver: u64,
    prev_unjit_vp: Option<Mat4>,
    last_tex_count: u32,
}

impl HybridRayTracer {
    pub(crate) fn new(
        device: &wgpu::Device,
        frame_bgl: &wgpu::BindGroupLayout,
        mat_bgl: &wgpu::BindGroupLayout,
        rt: &SharedRtAccel,
    ) -> Self {
        let gbuf_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("scene3d.hybrid_gbuf_shader"),
            source: wgpu::ShaderSource::Wgsl(hybrid_gbuf_shader_source().into()),
        });
        let gbuf_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("scene3d.hybrid_gbuf_layout"),
            bind_group_layouts: &[Some(frame_bgl), Some(mat_bgl)],
            immediate_size: 0,
        });
        let make_gbuf = |cull: Option<wgpu::Face>, skinned: bool| {
            let static_bufs = [Some(vertex_layout()), Some(instance_layout())];
            let skinned_bufs = [Some(vertex_layout()), Some(instance_layout()), Some(skin_layout())];
            let buffers: &[Option<wgpu::VertexBufferLayout<'_>>] = if skinned { &skinned_bufs } else { &static_bufs };
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some("scene3d.hybrid_gbuf_pipe"),
                layout: Some(&gbuf_layout),
                vertex: wgpu::VertexState {
                    module: &gbuf_shader,
                    entry_point: Some(if skinned { "vs_skinned" } else { "vs_main" }),
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                    buffers,
                },
                primitive: wgpu::PrimitiveState {
                    topology: wgpu::PrimitiveTopology::TriangleList,
                    front_face: wgpu::FrontFace::Ccw,
                    cull_mode: cull,
                    ..Default::default()
                },
                depth_stencil: Some(wgpu::DepthStencilState {
                    format: wgpu::TextureFormat::Depth32Float,
                    depth_write_enabled: Some(true),
                    depth_compare: Some(wgpu::CompareFunction::GreaterEqual),
                    stencil: wgpu::StencilState::default(),
                    bias: wgpu::DepthBiasState::default(),
                }),
                multisample: wgpu::MultisampleState::default(),
                fragment: Some(wgpu::FragmentState {
                    module: &gbuf_shader,
                    entry_point: Some("fs_main"),
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                    targets: &[
                        Some(wgpu::ColorTargetState {
                            format: HDR_FORMAT,
                            blend: Some(wgpu::BlendState::REPLACE),
                            write_mask: wgpu::ColorWrites::ALL,
                        }),
                        Some(wgpu::ColorTargetState {
                            format: HDR_FORMAT,
                            blend: Some(wgpu::BlendState::REPLACE),
                            write_mask: wgpu::ColorWrites::ALL,
                        }),
                    ],
                }),
                multiview_mask: None,
                cache: None,
            })
        };
        let gbuf_pipe_cull = make_gbuf(Some(wgpu::Face::Back), false);
        let gbuf_pipe_double = make_gbuf(None, false);
        let gbuf_skinned_cull = make_gbuf(Some(wgpu::Face::Back), true);
        let gbuf_skinned_double = make_gbuf(None, true);

        let rt_g0_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("scene3d.hybrid_rt_g0_bgl"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: NonZeroU64::new(HYBRID_UNIFORM_SIZE),
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Depth,
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: false },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 3,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: false },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 4,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 5,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 6,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::StorageTexture {
                        access: wgpu::StorageTextureAccess::WriteOnly,
                        format: HDR_FORMAT,
                        view_dimension: wgpu::TextureViewDimension::D2,
                    },
                    count: None,
                },
            ],
        });

        let ro_storage = |binding, min_size| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::COMPUTE,
            ty: wgpu::BindingType::Buffer {
                ty: wgpu::BufferBindingType::Storage { read_only: true },
                has_dynamic_offset: false,
                min_binding_size: NonZeroU64::new(min_size),
            },
            count: None,
        };
        let rt_g1_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("scene3d.hybrid_rt_g1_bgl"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::AccelerationStructure { vertex_return: false },
                    count: None,
                },
                ro_storage(1, POOL_VERTEX_STRIDE),
                ro_storage(2, 4),
                ro_storage(3, INSTANCE_RECORD_STRIDE),
                ro_storage(4, PT_MAT_STRIDE),
                ro_storage(5, LOCAL_LIGHT_STRIDE as u64),
            ],
        });

        let (shadow_pipe, ao_pipe, refl_pipe) =
            compile_hybrid_rt_pipelines(device, &rt_g0_bgl, &rt_g1_bgl, &rt.tex_bgl, rt.supports_binding_array);

        let uniform_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("scene3d.hybrid_rt_uniform"),
            size: HYBRID_UNIFORM_SIZE,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        let ro_tex_nf = |binding| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::COMPUTE,
            ty: wgpu::BindingType::Texture {
                sample_type: wgpu::TextureSampleType::Float { filterable: false },
                view_dimension: wgpu::TextureViewDimension::D2,
                multisampled: false,
            },
            count: None,
        };
        let ro_depth = |binding| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::COMPUTE,
            ty: wgpu::BindingType::Texture {
                sample_type: wgpu::TextureSampleType::Depth,
                view_dimension: wgpu::TextureViewDimension::D2,
                multisampled: false,
            },
            count: None,
        };
        let denoise_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("scene3d.hybrid_denoise_bgl"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: true,
                        min_binding_size: NonZeroU64::new(DENOISE_UNIFORM_SIZE),
                    },
                    count: None,
                },
                ro_tex_nf(1),
                ro_tex_nf(2),
                ro_depth(3),
                ro_tex_nf(4),
                ro_depth(5),
                ro_tex_nf(6),
                wgpu::BindGroupLayoutEntry {
                    binding: 7,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::StorageTexture {
                        access: wgpu::StorageTextureAccess::WriteOnly,
                        format: HDR_FORMAT,
                        view_dimension: wgpu::TextureViewDimension::D2,
                    },
                    count: None,
                },
            ],
        });

        let denoise_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("scene3d.hybrid_denoise_shader"),
            source: wgpu::ShaderSource::Wgsl(HYBRID_DENOISE_WGSL.into()),
        });
        let denoise_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("scene3d.hybrid_denoise_layout"),
            bind_group_layouts: &[Some(&denoise_bgl)],
            immediate_size: 0,
        });
        let temporal_pipe = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some("scene3d.hybrid_temporal_pipe"),
            layout: Some(&denoise_layout),
            module: &denoise_shader,
            entry_point: Some("cs_temporal"),
            compilation_options: wgpu::PipelineCompilationOptions::default(),
            cache: None,
        });
        let atrous_pipe = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some("scene3d.hybrid_atrous_pipe"),
            layout: Some(&denoise_layout),
            module: &denoise_shader,
            entry_point: Some("cs_atrous"),
            compilation_options: wgpu::PipelineCompilationOptions::default(),
            cache: None,
        });

        // 3 个效果 × (1 时间 + 2 空间步长) = 9 个槽位
        let denoise_uniform_align = u64::from(device.limits().min_uniform_buffer_offset_alignment).max(DENOISE_UNIFORM_SIZE);
        let denoise_uniform_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("scene3d.hybrid_denoise_uniform"),
            size: denoise_uniform_align * 12,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        Self {
            gbuf_pipe_cull,
            gbuf_pipe_double,
            gbuf_skinned_cull,
            gbuf_skinned_double,
            rt_g0_bgl,
            rt_g1_bgl,
            shadow_pipe,
            ao_pipe,
            refl_pipe,
            uniform_buf,
            denoise_bgl,
            temporal_pipe,
            atrous_pipe,
            denoise_uniform_align,
            denoise_uniform_buf,
            targets: None,
            ping: 0,
            frame_index: 0,
            stationary_frames: 0,
            history_valid: false,
            last_scene_rev: u64::MAX,
            last_cam_rev: u64::MAX,
            last_env_ver: u64::MAX,
            prev_unjit_vp: None,
            last_tex_count: rt.tex_array_count,
        }
    }

    pub(crate) fn shadow_view(&self) -> Option<&wgpu::TextureView> {
        self.targets.as_ref().map(|t| &t.shadow.final_view)
    }

    pub(crate) fn ao_view(&self) -> Option<&wgpu::TextureView> {
        self.targets.as_ref().map(|t| &t.ao.final_view)
    }

    pub(crate) fn refl_view(&self) -> Option<&wgpu::TextureView> {
        self.targets.as_ref().map(|t| &t.refl.final_view)
    }

    /// 最近一帧 G-Buffer 写入的世界空间着色法线视图（`Rgba16Float`，`xyz` 为法线、`w` 为粗糙度）
    pub(crate) fn normal_view(&self) -> Option<&wgpu::TextureView> {
        self.targets.as_ref().map(|t| &t.gbuf_nrm_views[self.ping])
    }

    pub(crate) fn needs_more_frames(&self) -> bool {
        self.stationary_frames > 0 && self.stationary_frames < HYBRID_CONVERGE_FRAMES
    }

    pub(crate) fn reset_history(&mut self) {
        self.history_valid = false;
        self.stationary_frames = 0;
    }

    fn ensure_targets(&mut self, device: &wgpu::Device, size: [u32; 2]) -> bool {
        let size = [size[0].max(1), size[1].max(1)];
        if self.targets.as_ref().is_some_and(|t| t.size == size) {
            return false;
        }
        let extent = wgpu::Extent3d { width: size[0], height: size[1], depth_or_array_layers: 1 };
        let make_depth = |label| {
            let tex = device.create_texture(&wgpu::TextureDescriptor {
                label: Some(label),
                size: extent,
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Depth32Float,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
            });
            let view = tex.create_view(&wgpu::TextureViewDescriptor::default());
            (tex, view)
        };
        let make_color = |label| {
            let tex = device.create_texture(&wgpu::TextureDescriptor {
                label: Some(label),
                size: extent,
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: HDR_FORMAT,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
            });
            let view = tex.create_view(&wgpu::TextureViewDescriptor::default());
            (tex, view)
        };
        let (d0, dv0) = make_depth("scene3d.hybrid_gbuf_depth0");
        let (d1, dv1) = make_depth("scene3d.hybrid_gbuf_depth1");
        let (n0, nv0) = make_color("scene3d.hybrid_gbuf_nrm0");
        let (n1, nv1) = make_color("scene3d.hybrid_gbuf_nrm1");
        let (geom, geom_view) = make_color("scene3d.hybrid_gbuf_geom");

        self.targets = Some(HybridTargets {
            size,
            _gbuf_depth: [d0, d1],
            gbuf_depth_views: [dv0, dv1],
            _gbuf_nrm_rough: [n0, n1],
            gbuf_nrm_views: [nv0, nv1],
            _gbuf_geom: geom,
            gbuf_geom_view: geom_view,
            shadow: EffectTargets::new(device, size, "shadow"),
            ao: EffectTargets::new(device, size, "ao"),
            refl: EffectTargets::new(device, size, "refl"),
        });
        self.ping = 0;
        self.history_valid = false;
        self.stationary_frames = 0;
        true
    }

    /// 同步共享几何池/加速结构，执行 G-Buffer 预通道、混合光追计算与时空降噪
    pub(crate) fn encode(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        rt: &mut SharedRtAccel,
        input: &HybridFrameInput<'_>,
        timer: &mut crate::renderer::gpu_timer::FramePassRecorder<'_>,
    ) -> HybridFrameResult {
        let size = [input.size[0].max(1), input.size[1].max(1)];
        let rt_opts = input.env.ray_traced;

        // 1. 同步共享几何池、材质贴图与硬件加速结构（场景静止时不重建 BLAS/TLAS）
        let (_, _, tex_bgl_rebuilt) = rt.sync_pool_and_data(
            device,
            queue,
            encoder,
            input.meshes,
            input.frame,
            input.materials,
            input.textures,
            input.default_white_view,
            input.ui_textures_changed,
        );
        if tex_bgl_rebuilt || self.last_tex_count != rt.tex_array_count {
            self.last_tex_count = rt.tex_array_count;
            let (sp, ap, rp) =
                compile_hybrid_rt_pipelines(device, &self.rt_g0_bgl, &self.rt_g1_bgl, &rt.tex_bgl, rt.supports_binding_array);
            self.shadow_pipe = sp;
            self.ao_pipe = ap;
            self.refl_pipe = rp;
        }
        let empty_prev = HashMap::new();
        let _ = rt.sync_hardware_accel(device, queue, encoder, input.frame, input.materials, input.time, false, 0, &empty_prev);

        let rebind_ext = self.ensure_targets(device, size);
        let write_slot = 1 - self.ping;
        let read_slot = self.ping;

        let stationary = self.history_valid
            && self.last_scene_rev == input.frame.revision
            && self.last_cam_rev == input.cam_rev
            && self.last_env_ver == input.frame.env_version;
        if stationary {
            self.stationary_frames = self.stationary_frames.saturating_add(1).min(HYBRID_CONVERGE_FRAMES);
        } else {
            self.stationary_frames = 1;
        }

        let Some(t) = self.targets.as_ref() else {
            return HybridFrameResult { rebind_ext, local_shadow_indices: [-1; 4] };
        };

        // 2. G-Buffer 预通道（写入当前 write_slot 的深度与法线/粗糙度，以及几何法线）
        {
            let ts = timer.render_pass_writes("深度预通道");
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("scene3d.hybrid_gbuf_pass"),
                color_attachments: &[
                    Some(wgpu::RenderPassColorAttachment {
                        view: &t.gbuf_nrm_views[write_slot],
                        depth_slice: None,
                        resolve_target: None,
                        ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT), store: wgpu::StoreOp::Store },
                    }),
                    Some(wgpu::RenderPassColorAttachment {
                        view: &t.gbuf_geom_view,
                        depth_slice: None,
                        resolve_target: None,
                        ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT), store: wgpu::StoreOp::Store },
                    }),
                ],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: &t.gbuf_depth_views[write_slot],
                    depth_ops: Some(wgpu::Operations { load: wgpu::LoadOp::Clear(0.0), store: wgpu::StoreOp::Store }),
                    stencil_ops: None,
                }),
                timestamp_writes: ts,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            if !input.opaque_batches.is_empty() {
                pass.set_bind_group(0, input.frame_bg, &[]);
                pass.set_vertex_buffer(1, input.instance_buf.slice(..));
                for b in input.opaque_batches {
                    let (Some(gm), Some(gmat)) = (input.meshes.get(&b.mesh), input.materials.get(&b.mat)) else {
                        continue;
                    };
                    let vb = if b.has_morph {
                        input.node_morphs.get(&b.node).map_or(&gm.vertex_buf, |c| &c.vertex_buf)
                    } else {
                        &gm.vertex_buf
                    };
                    let skinned = b.skinned && gm.skin_buf.is_some();
                    let pipe = match (skinned, b.double_sided) {
                        (false, false) => &self.gbuf_pipe_cull,
                        (false, true) => &self.gbuf_pipe_double,
                        (true, false) => &self.gbuf_skinned_cull,
                        (true, true) => &self.gbuf_skinned_double,
                    };
                    pass.set_pipeline(pipe);
                    pass.set_bind_group(1, &gmat.bind_group, &[]);
                    pass.set_vertex_buffer(0, gm.vertices(vb));
                    if skinned && let Some(sbuf) = &gm.skin_buf {
                        pass.set_vertex_buffer(2, sbuf.slice(..));
                    }
                    pass.set_index_buffer(gm.indices(), wgpu::IndexFormat::Uint32);
                    pass.draw_indexed(0..gm.index_count, 0, b.first_instance..(b.first_instance + b.instance_count));
                }
            }
        }

        // 3. 打包前 3 盏投射阴影的局部光并上传 HybridUniform
        let (local_shadow_indices, local_shadow_packed, local_shadow_count) =
            collect_local_shadow_lights(input.point_lights, input.spot_lights);
        let prev_vp = self.prev_unjit_vp.unwrap_or(input.unjittered_view_proj);
        let uniform_bytes = pack_hybrid_uniform(
            input.inv_view_proj,
            prev_vp,
            input.camera.position,
            input.dir_light,
            input.env,
            input.ibl.max_mip,
            input.active_local_lights,
            size,
            self.frame_index,
            local_shadow_count,
            &local_shadow_packed,
            &input.frame.clip_planes,
        );
        queue.write_buffer(&self.uniform_buf, 0, &uniform_bytes);

        let (Some(hw_accel), Some(tex_bg)) = (rt.hw_accel.as_ref(), rt.scene_data.tex_bind_group.as_ref()) else {
            return HybridFrameResult { rebind_ext, local_shadow_indices: [-1; 4] };
        };

        let rt_g1_bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("scene3d.hybrid_rt_g1_bg"),
            layout: &self.rt_g1_bgl,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: hw_accel.tlas.as_binding() },
                wgpu::BindGroupEntry { binding: 1, resource: rt.pool.vertex_buf.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 2, resource: rt.pool.index_buf.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 3, resource: hw_accel.instance_buf.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 4, resource: rt.scene_data.mat_buf.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 5, resource: input.local_lights_buf.as_entire_binding() },
            ],
        });

        let wg_x = size[0].div_ceil(8);
        let wg_y = size[1].div_ceil(8);

        let make_rt_g0 = |out_view: &wgpu::TextureView| {
            device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("scene3d.hybrid_rt_g0_bg"),
                layout: &self.rt_g0_bgl,
                entries: &[
                    wgpu::BindGroupEntry { binding: 0, resource: self.uniform_buf.as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(&t.gbuf_depth_views[write_slot]) },
                    wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::TextureView(&t.gbuf_nrm_views[write_slot]) },
                    wgpu::BindGroupEntry { binding: 3, resource: wgpu::BindingResource::TextureView(&t.gbuf_geom_view) },
                    wgpu::BindGroupEntry { binding: 4, resource: wgpu::BindingResource::TextureView(&input.ibl.env_view) },
                    wgpu::BindGroupEntry { binding: 5, resource: wgpu::BindingResource::Sampler(&input.ibl.env_sampler) },
                    wgpu::BindGroupEntry { binding: 6, resource: wgpu::BindingResource::TextureView(out_view) },
                ],
            })
        };

        // 4. 按需运行各启用的混合光追子效果（光线查询 → 时间累积 → 2 轮边缘感知空间双边滤波）
        let mut denoise_slot = 0u64;
        let run_effect = |encoder: &mut wgpu::CommandEncoder,
                          timer: &mut crate::renderer::gpu_timer::FramePassRecorder<'_>,
                          pipe: &wgpu::ComputePipeline,
                          eff: &EffectTargets,
                          mode_u32: u32,
                          denoise_slot: &mut u64| {
            // 4.1 硬件光线查询计算通道
            let g0_bg = make_rt_g0(&eff.raw_view);
            {
                let ts = timer.compute_pass_writes("混合光追");
                let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                    label: Some("scene3d.hybrid_rt_trace_pass"),
                    timestamp_writes: ts,
                });
                pass.set_pipeline(pipe);
                pass.set_bind_group(0, &g0_bg, &[]);
                pass.set_bind_group(1, &rt_g1_bg, &[]);
                pass.set_bind_group(2, tex_bg, &[]);
                pass.dispatch_workgroups(wg_x, wg_y, 1);
            }

            // 4.2 时间重投影累积：raw + hist[read] -> hist[write]
            let off_t = (*denoise_slot) * self.denoise_uniform_align;
            *denoise_slot += 1;
            let bytes_t = pack_denoise_uniform(
                input.inv_view_proj,
                prev_vp,
                size,
                1,
                mode_u32,
                self.history_valid,
                stationary,
                self.stationary_frames,
            );
            queue.write_buffer(&self.denoise_uniform_buf, off_t, &bytes_t);
            let bg_t = make_denoise_bg(
                device,
                &self.denoise_bgl,
                &self.denoise_uniform_buf,
                &eff.raw_view,
                &eff.hist_views[read_slot],
                &t.gbuf_depth_views[write_slot],
                &t.gbuf_nrm_views[write_slot],
                &t.gbuf_depth_views[read_slot],
                &t.gbuf_nrm_views[read_slot],
                &eff.hist_views[write_slot],
            );
            {
                let ts = timer.compute_pass_writes("混合光追");
                let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                    label: Some("scene3d.hybrid_temporal_pass"),
                    timestamp_writes: ts,
                });
                pass.set_pipeline(&self.temporal_pipe);
                pass.set_bind_group(0, &bg_t, &[off_t as u32]);
                pass.dispatch_workgroups(wg_x, wg_y, 1);
            }

            // 4.3 空间双边滤波第 1 轮（步长 1）：hist[write] -> tmp
            let off_s1 = (*denoise_slot) * self.denoise_uniform_align;
            *denoise_slot += 1;
            let bytes_s1 = pack_denoise_uniform(input.inv_view_proj, prev_vp, size, 1, mode_u32, true, stationary, self.stationary_frames);
            queue.write_buffer(&self.denoise_uniform_buf, off_s1, &bytes_s1);
            let bg_s1 = make_denoise_bg(
                device,
                &self.denoise_bgl,
                &self.denoise_uniform_buf,
                &eff.hist_views[write_slot],
                &eff.hist_views[read_slot],
                &t.gbuf_depth_views[write_slot],
                &t.gbuf_nrm_views[write_slot],
                &t.gbuf_depth_views[read_slot],
                &t.gbuf_nrm_views[read_slot],
                &eff.tmp_view,
            );
            {
                let ts = timer.compute_pass_writes("混合光追");
                let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                    label: Some("scene3d.hybrid_atrous1_pass"),
                    timestamp_writes: ts,
                });
                pass.set_pipeline(&self.atrous_pipe);
                pass.set_bind_group(0, &bg_s1, &[off_s1 as u32]);
                pass.dispatch_workgroups(wg_x, wg_y, 1);
            }

            // 4.4 空间双边滤波第 2 轮（步长 2）：tmp -> final
            let off_s2 = (*denoise_slot) * self.denoise_uniform_align;
            *denoise_slot += 1;
            let bytes_s2 = pack_denoise_uniform(input.inv_view_proj, prev_vp, size, 2, mode_u32, true, stationary, self.stationary_frames);
            queue.write_buffer(&self.denoise_uniform_buf, off_s2, &bytes_s2);
            let bg_s2 = make_denoise_bg(
                device,
                &self.denoise_bgl,
                &self.denoise_uniform_buf,
                &eff.tmp_view,
                &eff.hist_views[read_slot],
                &t.gbuf_depth_views[write_slot],
                &t.gbuf_nrm_views[write_slot],
                &t.gbuf_depth_views[read_slot],
                &t.gbuf_nrm_views[read_slot],
                &eff.final_view,
            );
            {
                let ts = timer.compute_pass_writes("混合光追");
                let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                    label: Some("scene3d.hybrid_atrous2_pass"),
                    timestamp_writes: ts,
                });
                pass.set_pipeline(&self.atrous_pipe);
                pass.set_bind_group(0, &bg_s2, &[off_s2 as u32]);
                pass.dispatch_workgroups(wg_x, wg_y, 1);
            }
        };

        if rt_opts.shadows {
            run_effect(encoder, timer, &self.shadow_pipe, &t.shadow, 0, &mut denoise_slot);
        }
        if rt_opts.ambient_occlusion {
            run_effect(encoder, timer, &self.ao_pipe, &t.ao, 1, &mut denoise_slot);
        }
        if rt_opts.reflections {
            run_effect(encoder, timer, &self.refl_pipe, &t.refl, 2, &mut denoise_slot);
        }

        // 翻转 ping-pong 并更新跨帧历史键
        self.ping = write_slot;
        self.frame_index = self.frame_index.wrapping_add(1);
        self.history_valid = true;
        self.last_scene_rev = input.frame.revision;
        self.last_cam_rev = input.cam_rev;
        self.last_env_ver = input.frame.env_version;
        self.prev_unjit_vp = Some(input.unjittered_view_proj);
        let _ = input.view_proj;

        HybridFrameResult { rebind_ext, local_shadow_indices }
    }
}

fn compile_hybrid_rt_pipelines(
    device: &wgpu::Device,
    g0_bgl: &wgpu::BindGroupLayout,
    g1_bgl: &wgpu::BindGroupLayout,
    tex_bgl: &wgpu::BindGroupLayout,
    supports_binding_array: bool,
) -> (wgpu::ComputePipeline, wgpu::ComputePipeline, wgpu::ComputePipeline) {
    let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("scene3d.hybrid_rt_shader"),
        source: wgpu::ShaderSource::Wgsl(hybrid_rt_compute_wgsl(supports_binding_array).into()),
    });
    let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some("scene3d.hybrid_rt_layout"),
        bind_group_layouts: &[Some(g0_bgl), Some(g1_bgl), Some(tex_bgl)],
        immediate_size: 0,
    });
    let make = |label, entry| {
        device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some(label),
            layout: Some(&layout),
            module: &shader,
            entry_point: Some(entry),
            compilation_options: wgpu::PipelineCompilationOptions::default(),
            cache: None,
        })
    };
    (
        make("scene3d.hybrid_rt_shadows_pipe", "cs_rt_shadows"),
        make("scene3d.hybrid_rt_ao_pipe", "cs_rt_ao"),
        make("scene3d.hybrid_rt_refl_pipe", "cs_rt_reflections"),
    )
}

#[allow(clippy::too_many_arguments)]
fn make_denoise_bg(
    device: &wgpu::Device,
    bgl: &wgpu::BindGroupLayout,
    uniform_buf: &wgpu::Buffer,
    curr_in: &wgpu::TextureView,
    hist_in: &wgpu::TextureView,
    gbuf_depth: &wgpu::TextureView,
    gbuf_nrm: &wgpu::TextureView,
    prev_depth: &wgpu::TextureView,
    prev_nrm: &wgpu::TextureView,
    dst_out: &wgpu::TextureView,
) -> wgpu::BindGroup {
    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("scene3d.hybrid_denoise_bg"),
        layout: bgl,
        entries: &[
            wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                    buffer: uniform_buf,
                    offset: 0,
                    size: NonZeroU64::new(DENOISE_UNIFORM_SIZE),
                }),
            },
            wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(curr_in) },
            wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::TextureView(hist_in) },
            wgpu::BindGroupEntry { binding: 3, resource: wgpu::BindingResource::TextureView(gbuf_depth) },
            wgpu::BindGroupEntry { binding: 4, resource: wgpu::BindingResource::TextureView(gbuf_nrm) },
            wgpu::BindGroupEntry { binding: 5, resource: wgpu::BindingResource::TextureView(prev_depth) },
            wgpu::BindGroupEntry { binding: 6, resource: wgpu::BindingResource::TextureView(prev_nrm) },
            wgpu::BindGroupEntry { binding: 7, resource: wgpu::BindingResource::TextureView(dst_out) },
        ],
    })
}

/// 按 `build_clustered_lights` 相同的遍历顺序收集最多 3 盏开启阴影的局部光及其在 `local_lights` 中的下标
fn collect_local_shadow_lights(point_lights: &[PointLight], spot_lights: &[SpotLight]) -> ([i32; 4], [[f32; 16]; 3], u32) {
    let mut indices = [-1i32; 4];
    let mut packed = [[0.0_f32; 16]; 3];
    let mut slot = 0usize;
    let mut light_idx = 0i32;

    for pl in point_lights {
        if pl.intensity <= 1e-4 || pl.range <= 1e-3 {
            continue;
        }
        if pl.cast_shadows && slot < 3 {
            indices[slot] = light_idx;
            packed[slot] = [
                pl.position.x,
                pl.position.y,
                pl.position.z,
                pl.range,
                0.0,
                -1.0,
                0.0,
                0.0,
                pl.color[0] * pl.intensity,
                pl.color[1] * pl.intensity,
                pl.color[2] * pl.intensity,
                0.0,
                0.0,
                -1.0,
                0.0,
                0.0,
            ];
            slot += 1;
        }
        light_idx += 1;
    }
    for sl in spot_lights {
        if sl.intensity <= 1e-4 || sl.range <= 1e-3 {
            continue;
        }
        if sl.cast_shadows && slot < 3 {
            let dir = sl.direction.normalize_or_zero();
            indices[slot] = light_idx;
            packed[slot] = [
                sl.position.x,
                sl.position.y,
                sl.position.z,
                sl.range,
                dir.x,
                dir.y,
                dir.z,
                1.0,
                sl.color[0] * sl.intensity,
                sl.color[1] * sl.intensity,
                sl.color[2] * sl.intensity,
                sl.inner_angle.cos(),
                sl.outer_angle.cos(),
                -1.0,
                0.0,
                0.0,
            ];
            slot += 1;
        }
        light_idx += 1;
    }
    (indices, packed, slot as u32)
}

#[allow(clippy::too_many_arguments)]
fn pack_hybrid_uniform(
    inv_view_proj: Mat4,
    prev_view_proj: Mat4,
    camera_pos: Vec3,
    dir_light: Option<DirectionalLight>,
    env: &Environment3D,
    max_env_mip: f32,
    active_local_lights: u32,
    size: [u32; 2],
    frame_index: u32,
    local_shadow_count: u32,
    local_shadow_lights: &[[f32; 16]; 3],
    clip_planes: &[crate::scene::ResolvedClipPlane],
) -> Vec<u8> {
    let mut out = Vec::with_capacity(HYBRID_UNIFORM_SIZE as usize);
    let push_f4 = |buf: &mut Vec<u8>, v: [f32; 4]| {
        for f in v {
            buf.extend_from_slice(&f.to_ne_bytes());
        }
    };
    let push_u4 = |buf: &mut Vec<u8>, v: [u32; 4]| {
        for u in v {
            buf.extend_from_slice(&u.to_ne_bytes());
        }
    };

    inv_view_proj.write_bytes(&mut out);
    prev_view_proj.write_bytes(&mut out);
    push_f4(&mut out, [camera_pos.x, camera_pos.y, camera_pos.z, 0.0]);

    let (dl_to_light, dl_intensity, dl_color, dl_cast) = match dir_light {
        Some(l) => ((-l.direction).normalize_or_zero(), l.intensity, l.color, if l.cast_shadows { 1.0 } else { 0.0 }),
        None => (Vec3::Y, 0.0, [0.0; 3], 0.0),
    };
    push_f4(&mut out, [dl_to_light.x, dl_to_light.y, dl_to_light.z, dl_intensity]);
    push_f4(&mut out, [dl_color[0], dl_color[1], dl_color[2], dl_cast]);
    push_f4(&mut out, [env.ibl_intensity, env.rotation, max_env_mip, active_local_lights as f32]);

    let rt = env.ray_traced;
    let tan_sun = (rt.sun_angular_diameter.clamp(0.0, 0.5) * 0.5).tan();
    push_f4(
        &mut out,
        [
            tan_sun,
            rt.local_light_radius.clamp(0.0, 4.0),
            rt.ao_radius.clamp(0.05, 20.0),
            rt.reflection_max_roughness.clamp(0.04, 0.95),
        ],
    );
    push_u4(&mut out, [size[0].max(1), size[1].max(1), frame_index, local_shadow_count]);

    for ll in local_shadow_lights {
        for &f in ll {
            out.extend_from_slice(&f.to_ne_bytes());
        }
    }
    pack_clip_uniform(clip_planes, &mut out);
    debug_assert_eq!(out.len(), HYBRID_UNIFORM_SIZE as usize);
    out
}

#[allow(clippy::too_many_arguments)]
fn pack_denoise_uniform(
    inv_view_proj: Mat4,
    prev_view_proj: Mat4,
    size: [u32; 2],
    step_size: u32,
    mode: u32,
    history_valid: bool,
    stationary: bool,
    accum_count: u32,
) -> [u8; DENOISE_UNIFORM_SIZE as usize] {
    let mut out = Vec::with_capacity(DENOISE_UNIFORM_SIZE as usize);
    inv_view_proj.write_bytes(&mut out);
    prev_view_proj.write_bytes(&mut out);
    for u in [size[0].max(1), size[1].max(1), step_size, mode] {
        out.extend_from_slice(&u.to_ne_bytes());
    }
    for f in [
        if history_valid { 1.0 } else { 0.0 },
        if stationary { 1.0 } else { 0.0 },
        accum_count.clamp(1, HYBRID_CONVERGE_FRAMES) as f32,
        0.0,
    ] {
        out.extend_from_slice(&f.to_ne_bytes());
    }
    let mut arr = [0u8; DENOISE_UNIFORM_SIZE as usize];
    arr.copy_from_slice(&out);
    arr
}
