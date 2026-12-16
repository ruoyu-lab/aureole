//! 渲染器 GPU 设备初始化、帧目标与缓冲管理、以及各类 Uniform 打包。
//! 由 `renderer/mod.rs` 拆出，使 `mod.rs` 专注 `Renderer3D` 对外接口与单帧调度主干。

use std::collections::HashMap;

use aureole::gpu::{GpuFrameContext, wgpu};

use crate::camera::{Camera3D, Projection3D};
use crate::light::{DirectionalLight, Environment3D, EnvironmentBackdrop, GroundGrid, ToneMapping};
use crate::math::{DVec3, Mat4, Vec3};
use crate::pbr::{AlphaMode, Material3D, ShadingMode};
use crate::renderer::{batches, demand, resources};
use crate::renderer::grid::{AuxPipelines, HDR_FORMAT, TonemapPass};
use crate::renderer::ibl::IblResources;
use crate::renderer::lighting::{
    ClusteredLightFrame, LOCAL_LIGHT_STRIDE, LOCAL_SHADOW_VP_UNIFORM_SIZE, LocalShadowResources, TOTAL_CLUSTERS,
};
use crate::renderer::shaders::{PbrOutputMode, pbr_shader_source};
use crate::renderer::shadow::{self, SHADOW_MAP_SIZE, ShadowResources};
use crate::renderer::taa::MOTION_FORMAT;
use crate::scene::ResolvedClipPlane;

use super::{
    Antialiasing, FRAME_UNIFORM_SIZE, FrameTargets, GpuState, MAT_UNIFORM_SIZE, custom_layout, instance_layout, prev_pos_layout, skin_layout,
    vertex_layout,
};

/// 传这一帧的实例、蒙皮矩阵（缓冲不够大时翻倍重建）。返回帧绑定组要不要重建
pub(crate) fn upload_frame_buffers(gpu: &mut GpuState, cx: &mut GpuFrameContext<'_>, batches: &mut batches::FrameBatches) -> bool {
    let mut rebind = false;
    let needed = batches.instance_bytes.len() as u64 + batches.resident_slots() * super::INSTANCE_STRIDE;
    let replaced = needed > gpu.instance_capacity;
    if replaced {
        let size = needed.next_power_of_two().max(4096).min(cx.device.limits().max_buffer_size);
        gpu.instance_buf = cx.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("scene3d.instance_buf"), size,
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::STORAGE,
            mapped_at_creation: false,
        });
        gpu.instance_capacity = size;
    }
    if !batches.instance_bytes.is_empty() {
        cx.queue.write_buffer(&gpu.instance_buf, 0, &batches.instance_bytes);
    }
    gpu.resident.upload(cx, &gpu.instance_buf, batches, false, replaced);
    if batches.skin_bytes.is_empty() && batches.gpu_skin_bytes==0 {
        Mat4::IDENTITY.write_bytes(&mut batches.skin_bytes);
    }
    let skin_needed = batches.skin_bytes.len() as u64 + batches.gpu_skin_bytes;
    if skin_needed > gpu.skin_capacity {
        let limits=cx.device.limits();
        let next_cap = skin_needed.next_power_of_two().max(4096).min(limits.max_storage_buffer_binding_size).min(limits.max_buffer_size);
        gpu.skin_buf = cx.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("scene3d.skin_matrices_buf"),
            size: next_cap,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        gpu.skin_capacity = next_cap;
        gpu.shadow.rebind_skin(cx.device, &gpu.skin_buf);
        gpu.local_shadow.rebind_skin(cx.device, &gpu.shadow.bgl, &gpu.skin_buf, &gpu.shadow.clip_buf);
        rebind = true;
    }
    if !batches.skin_bytes.is_empty() {cx.queue.write_buffer(&gpu.skin_buf, 0, &batches.skin_bytes);}
    rebind
}

/// 传分簇光源表和局部光阴影矩阵（缓冲不够大时重建）。返回帧绑定组要不要重建
pub(crate) fn upload_light_buffers(gpu: &mut GpuState, cx: &GpuFrameContext<'_>, clustered: &ClusteredLightFrame) -> bool {
    let mut rebind = false;
    let lights_needed = clustered.light_bytes.len() as u64;
    if lights_needed > gpu.local_lights_capacity {
        let next_cap = lights_needed.next_power_of_two().max(4096);
        gpu.local_lights_buf = cx.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("scene3d.local_lights_buf"),
            size: next_cap,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        gpu.local_lights_capacity = next_cap;
        rebind = true;
    }
    cx.queue.write_buffer(&gpu.local_lights_buf, 0, &clustered.light_bytes);
    let mut cluster_bytes = Vec::with_capacity(clustered.cluster_u32s.len() * 4);
    for &u in &clustered.cluster_u32s {
        cluster_bytes.extend_from_slice(&u.to_ne_bytes());
    }
    let cluster_needed = cluster_bytes.len() as u64;
    if cluster_needed > gpu.cluster_capacity {
        let next_cap = cluster_needed.next_power_of_two().max(65536);
        gpu.cluster_buf = cx.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("scene3d.cluster_data_buf"),
            size: next_cap,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        gpu.cluster_capacity = next_cap;
        rebind = true;
    }
    cx.queue.write_buffer(&gpu.cluster_buf, 0, &cluster_bytes);
    cx.queue.write_buffer(&gpu.local_shadow_vp_buf, 0, &clustered.shadow_vp_bytes);
    if gpu.local_shadow.ensure_atlas(cx.device, &gpu.shadow.bgl, &gpu.skin_buf, &gpu.shadow.clip_buf, !clustered.shadow_slots.is_empty()) {
        rebind = true;
    }
    rebind
}

/// 按请求抗锯齿方式与适配器能力计算实际渲染采样数（不支持 4× MSAA 时自动回退 1×）
pub(crate) fn resolve_sample_count(adapter: &wgpu::Adapter, depth_format: wgpu::TextureFormat, aa: Antialiasing) -> u32 {
    match aa {
        Antialiasing::Msaa(n) if n > 1 => {
            let hdr_msaa = adapter.get_texture_format_features(HDR_FORMAT).flags.contains(wgpu::TextureFormatFeatureFlags::MULTISAMPLE_X4);
            let depth_msaa = adapter
                .get_texture_format_features(depth_format)
                .flags
                .contains(wgpu::TextureFormatFeatureFlags::MULTISAMPLE_X4);
            if hdr_msaa && depth_msaa { 4 } else { 1 }
        }
        _ => 1,
    }
}

pub(crate) fn init_gpu_state(
    cx: &GpuFrameContext<'_>,
    target_format: wgpu::TextureFormat,
    env: &Environment3D,
    env_version: u64,
    antialiasing: Antialiasing,
) -> GpuState {
    let device = cx.device;
    let queue = cx.queue;

    let depth_format = if device.features().contains(wgpu::Features::DEPTH32FLOAT_STENCIL8) {
        wgpu::TextureFormat::Depth32FloatStencil8
    } else {
        wgpu::TextureFormat::Depth24PlusStencil8
    };
    let sample_count = resolve_sample_count(cx.adapter, depth_format, antialiasing);

    let frame_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("scene3d.frame_bgl"),
        entries: &[
            wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: std::num::NonZeroU64::new(FRAME_UNIFORM_SIZE),
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 1,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Float { filterable: true },
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 2,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 3,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Float { filterable: true },
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 4,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 5,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Depth,
                    view_dimension: wgpu::TextureViewDimension::D2Array,
                    multisampled: false,
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 6,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Comparison),
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 7,
                visibility: wgpu::ShaderStages::VERTEX,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Storage { read_only: true },
                    has_dynamic_offset: false,
                    min_binding_size: std::num::NonZeroU64::new(64),
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 8,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Float { filterable: true },
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 9,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Storage { read_only: true },
                    has_dynamic_offset: false,
                    min_binding_size: std::num::NonZeroU64::new(LOCAL_LIGHT_STRIDE as u64),
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 10,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Storage { read_only: true },
                    has_dynamic_offset: false,
                    min_binding_size: std::num::NonZeroU64::new(4),
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 11,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Depth,
                    view_dimension: wgpu::TextureViewDimension::D2Array,
                    multisampled: false,
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 12,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: std::num::NonZeroU64::new(LOCAL_SHADOW_VP_UNIFORM_SIZE),
                },
                count: None,
            },
        ],
    });

    let tex_2d = |binding| wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::FRAGMENT,
        ty: wgpu::BindingType::Texture {
            sample_type: wgpu::TextureSampleType::Float { filterable: true },
            view_dimension: wgpu::TextureViewDimension::D2,
            multisampled: false,
        },
        count: None,
    };
    let mat_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("scene3d.mat_bgl"),
        entries: &[
            wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: std::num::NonZeroU64::new(MAT_UNIFORM_SIZE),
                },
                count: None,
            },
            tex_2d(1),
            tex_2d(2),
            tex_2d(3),
            wgpu::BindGroupLayoutEntry {
                binding: 4,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                count: None,
            },
            tex_2d(5),
            tex_2d(6),
            // 给自定义着色器自己采样的两张贴图和采样器
            tex_2d(7),
            tex_2d(8),
            wgpu::BindGroupLayoutEntry {
                binding: 9,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                count: None,
            },
        ],
    });

    let frame_uniform_buf = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("scene3d.frame_uniform"),
        size: FRAME_UNIFORM_SIZE,
        usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });

    let local_lights_capacity = 4096u64;
    let local_lights_buf = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("scene3d.local_lights_buf"),
        size: local_lights_capacity,
        usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });

    let cluster_capacity = ((TOTAL_CLUSTERS * 2 + 1) * 4).next_power_of_two().max(65536) as u64;
    let cluster_buf = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("scene3d.cluster_data_buf"),
        size: cluster_capacity,
        usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });

    let local_shadow_vp_buf = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("scene3d.local_shadow_vp_uniform"),
        size: LOCAL_SHADOW_VP_UNIFORM_SIZE,
        usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });

    let skin_capacity = 4096u64;
    let skin_buf = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("scene3d.skin_matrices_buf"),
        size: skin_capacity,
        usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let mut id_bytes = Vec::with_capacity(64);
    Mat4::IDENTITY.write_bytes(&mut id_bytes);
    queue.write_buffer(&skin_buf, 0, &id_bytes);

    let ibl = IblResources::new(device, queue, env);
    let shadow = ShadowResources::new(device, &skin_buf);
    let local_shadow = LocalShadowResources::new(device);
    let (fallback_black, fallback_black_view) = create_1x1_texture(device, queue, [0, 0, 0, 255], false, "scene3d.fallback_black");
    let frame_bind_group = build_frame_bind_group(
        device,
        &frame_bgl,
        &frame_uniform_buf,
        &ibl,
        &shadow,
        &skin_buf,
        &fallback_black_view,
        &local_lights_buf,
        &cluster_buf,
        local_shadow.array_view(),
        &local_shadow_vp_buf,
    );

    let pbr_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("scene3d.pbr_shader"),
        source: wgpu::ShaderSource::Wgsl(pbr_shader_source().into()),
    });
    let pbr_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some("scene3d.pbr_pipeline_layout"),
        bind_group_layouts: &[Some(&frame_bgl), Some(&mat_bgl)],
        immediate_size: 0,
    });

    let pbr = demand::PbrPipelines::new(pbr_layout, pbr_shader, sample_count, depth_format);
    let aux = AuxPipelines::new(device, &frame_bgl, sample_count, depth_format);
    let tonemap = TonemapPass::new(device, target_format, sample_count);

    let mat_sampler = device.create_sampler(&wgpu::SamplerDescriptor {
        label: Some("scene3d.mat_sampler"),
        address_mode_u: wgpu::AddressMode::Repeat,
        address_mode_v: wgpu::AddressMode::Repeat,
        mag_filter: wgpu::FilterMode::Linear,
        min_filter: wgpu::FilterMode::Linear,
        mipmap_filter: wgpu::MipmapFilterMode::Linear,
        anisotropy_clamp: 16,
        ..Default::default()
    });

    // 像素画贴图：放大不平滑，缩小照常（各向异性过滤要求全部平滑，这里不用）
    let mat_sampler_pixelated = device.create_sampler(&wgpu::SamplerDescriptor {
        label: Some("scene3d.mat_sampler_pixelated"),
        address_mode_u: wgpu::AddressMode::Repeat,
        address_mode_v: wgpu::AddressMode::Repeat,
        mag_filter: wgpu::FilterMode::Nearest,
        min_filter: wgpu::FilterMode::Linear,
        mipmap_filter: wgpu::MipmapFilterMode::Linear,
        ..Default::default()
    });

    let (default_white_srgb, default_white_srgb_view) = create_1x1_texture(device, queue, [255, 255, 255, 255], true, "scene3d.white_srgb");
    let (default_white_lin, default_white_lin_view) = create_1x1_texture(device, queue, [255, 255, 255, 255], false, "scene3d.white_lin");
    let (default_normal, default_normal_view) = create_1x1_texture(device, queue, [128, 128, 255, 255], false, "scene3d.flat_normal");

    let instance_capacity = 4096u64;
    let instance_buf = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("scene3d.instance_buf"),
        size: instance_capacity,
        usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::STORAGE,
        mapped_at_creation: false,
    });

    GpuState {
        gpu_id: cx.gpu_id,
        sample_count,
        depth_format,
        frame_bgl,
        mat_bgl,
        frame_uniform_buf,
        local_lights_buf,
        local_lights_capacity,
        cluster_buf,
        cluster_capacity,
        local_shadow_vp_buf,
        local_shadow,
        frame_bind_group,
        pbr,
        aux,
        wire: None,
        clip_cap: None,
        shadow,
        ibl,
        post: None,
        #[cfg(feature = "reflections")]
        ssr: None,
        tonemap,
        pick_pass: None,
        outline: None,
        _fallback_black: fallback_black,
        fallback_black_view,
        smoothed_dt: 0.0,
        env_version,
        mat_sampler,
        mat_sampler_pixelated,
        _default_white_srgb: default_white_srgb,
        default_white_srgb_view,
        _default_white_lin: default_white_lin,
        default_white_lin_view,
        _default_normal: default_normal,
        default_normal_view,
        geometry: Default::default(),
        hierarchy: Default::default(),
        #[cfg(feature="animation")]
        animator: Default::default(),
        meshes: HashMap::new(),
        mesh_sync_gen: 0,
        uploading_meshes: false,
        shared_generation: 0,
        node_morphs: HashMap::new(),
        textures: HashMap::new(),
        lines: HashMap::new(),
        points: HashMap::new(),
        shapes: None,
        materials: HashMap::new(),
        instance_buf,
        instance_capacity,
        resident: Default::default(),
        skin_buf,
        skin_capacity,
        zero_custom: None,
        targets: None,
        tonemap_bg: None,
        resize: ResizeLag::default(),
        mipmaps: resources::MipGenerator::new(),
        ext_frame: None,
        taa: None,
        wboit: None,
        glass: None,
        #[cfg(feature = "raytracing")]
        rt_accel: None,
        #[cfg(feature = "raytracing")]
        hybrid_rt: None,
        #[cfg(feature = "raytracing")]
        raytrace: None,
        #[cfg(feature = "raytracing")]
        was_path_traced: false,
    }
}

/// 材质管线的一个变体（`shader` 是标准或这个变体的自定义着色器模块）。
/// 顶点缓冲：0 顶点、1 实例、2 蒙皮（蒙皮时）、3 自定义顶点数据（自定义着色器时）、4 上一帧顶点位置（输出运动矢量时）
pub(crate) fn create_pbr_pipeline(
    device: &wgpu::Device,
    layout: &wgpu::PipelineLayout,
    shader: &wgpu::ShaderModule,
    sample_count: u32,
    depth_format: wgpu::TextureFormat,
    key: demand::PbrKey,
) -> wgpu::RenderPipeline {
    let demand::PbrKey { shader: custom, skinned, blend, double_sided, ext_group: _, output_mode } = key;
    let custom = custom.is_some();
    let want_motion = output_mode.motion();
    let is_wboit = matches!(output_mode, PbrOutputMode::Wboit | PbrOutputMode::Layers(_));
    let cull_mode = if double_sided { None } else { Some(wgpu::Face::Back) };
    let buffers = [
        Some(vertex_layout()),
        Some(instance_layout()),
        skinned.then(skin_layout),
        custom.then(custom_layout),
        want_motion.then(prev_pos_layout),
    ];
    let used = if want_motion {
        5
    } else if custom {
        4
    } else if skinned {
        3
    } else {
        2
    };
    let buffers = &buffers[..used];
    let std_targets = [Some(wgpu::ColorTargetState {
        format: HDR_FORMAT,
        blend: Some(if blend { wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING } else { wgpu::BlendState::REPLACE }),
        write_mask: wgpu::ColorWrites::ALL,
    })];
    let motion_targets = [
        Some(wgpu::ColorTargetState {
            format: HDR_FORMAT,
            blend: Some(if blend { wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING } else { wgpu::BlendState::REPLACE }),
            write_mask: wgpu::ColorWrites::ALL,
        }),
        Some(wgpu::ColorTargetState {
            format: MOTION_FORMAT,
            blend: None,
            write_mask: wgpu::ColorWrites::ALL,
        }),
    ];
    let wboit_targets = crate::renderer::oit::wboit_color_targets();
    let targets: &[Option<wgpu::ColorTargetState>] = match output_mode {
        PbrOutputMode::Standard | PbrOutputMode::Glass { motion: false, .. } => &std_targets,
        PbrOutputMode::Motion | PbrOutputMode::Glass { motion: true, .. } => &motion_targets,
        PbrOutputMode::Wboit | PbrOutputMode::Layers(_) => &wboit_targets,
    };
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some(if is_wboit {
            "scene3d.pbr_wboit"
        } else if blend {
            "scene3d.pbr_blend"
        } else {
            "scene3d.pbr_opaque"
        }),
        layout: Some(layout),
        vertex: wgpu::VertexState {
            module: shader,
            entry_point: Some(if skinned { "vs_skinned" } else { "vs_main" }),
            compilation_options: wgpu::PipelineCompilationOptions::default(),
            buffers,
        },
        primitive: wgpu::PrimitiveState {
            topology: wgpu::PrimitiveTopology::TriangleList,
            front_face: wgpu::FrontFace::Ccw,
            cull_mode,
            ..Default::default()
        },
        depth_stencil: Some(wgpu::DepthStencilState {
            format: depth_format,
            depth_write_enabled: Some(!blend && !is_wboit),
            depth_compare: Some(wgpu::CompareFunction::GreaterEqual),
            stencil: wgpu::StencilState::default(),
            bias: wgpu::DepthBiasState::default(),
        }),
        multisample: wgpu::MultisampleState { count: sample_count, mask: !0, alpha_to_coverage_enabled: false },
        fragment: Some(wgpu::FragmentState {
            module: shader,
            entry_point: Some("fs_main"),
            compilation_options: wgpu::PipelineCompilationOptions::default(),
            targets,
        }),
        multiview_mask: None,
        cache: None,
    })
}

pub(crate) fn build_frame_bind_group(
    device: &wgpu::Device,
    bgl: &wgpu::BindGroupLayout,
    uniform_buf: &wgpu::Buffer,
    ibl: &IblResources,
    shadow: &ShadowResources,
    skin_buf: &wgpu::Buffer,
    scene_color_view: &wgpu::TextureView,
    local_lights_buf: &wgpu::Buffer,
    cluster_buf: &wgpu::Buffer,
    local_shadow_view: &wgpu::TextureView,
    local_shadow_vp_buf: &wgpu::Buffer,
) -> wgpu::BindGroup {
    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("scene3d.frame_bg"),
        layout: bgl,
        entries: &[
            wgpu::BindGroupEntry { binding: 0, resource: uniform_buf.as_entire_binding() },
            wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(&ibl.env_view) },
            wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::Sampler(&ibl.env_sampler) },
            wgpu::BindGroupEntry { binding: 3, resource: wgpu::BindingResource::TextureView(&ibl.brdf_view) },
            wgpu::BindGroupEntry { binding: 4, resource: wgpu::BindingResource::Sampler(&ibl.brdf_sampler) },
            wgpu::BindGroupEntry { binding: 5, resource: wgpu::BindingResource::TextureView(&shadow.array_view) },
            wgpu::BindGroupEntry { binding: 6, resource: wgpu::BindingResource::Sampler(&shadow.sampler) },
            wgpu::BindGroupEntry { binding: 7, resource: skin_buf.as_entire_binding() },
            wgpu::BindGroupEntry { binding: 8, resource: wgpu::BindingResource::TextureView(scene_color_view) },
            wgpu::BindGroupEntry { binding: 9, resource: local_lights_buf.as_entire_binding() },
            wgpu::BindGroupEntry { binding: 10, resource: cluster_buf.as_entire_binding() },
            wgpu::BindGroupEntry { binding: 11, resource: wgpu::BindingResource::TextureView(local_shadow_view) },
            wgpu::BindGroupEntry { binding: 12, resource: local_shadow_vp_buf.as_entire_binding() },
        ],
    })
}

/// 连续改尺寸时渲染目标晚一点重建：重建一套（4 倍抗锯齿的 HDR、深度、后处理目标）在大视口上要十几毫秒，
/// 拖停靠布局的分隔条时每帧都重建会卡。上次重建以后不到 `settle` 秒又变了尺寸时沿用现有的（画的时候拉伸），
/// 拖着时最多每 `settle` 秒重建一次，停下来以后再按准确尺寸重建
#[derive(Default)]
pub(crate) struct ResizeLag {
    last_rebuild: Option<f32>,
}

impl ResizeLag {
    /// 这一帧按多大画：`wanted` 是目标尺寸，`current` 是现有渲染目标的尺寸，`now` 是秒
    pub(crate) fn render_size(&mut self, wanted: [u32; 2], current: Option<[u32; 2]>, now: f32, settle: f32) -> [u32; 2] {
        let wanted = wanted.map(|v| v.max(1));
        match current {
            Some(current) if current == wanted => wanted,
            Some(current) if self.last_rebuild.is_some_and(|t| now >= t && now - t < settle) => current,
            _ => {
                self.last_rebuild = Some(now);
                wanted
            }
        }
    }
}

pub(crate) fn ensure_frame_targets(
    gpu: &mut GpuState,
    device: &wgpu::Device,
    size: [u32; 2],
    want_hdr_storage: bool,
    want_motion: bool,
) -> bool {
    let size = [size[0].max(1), size[1].max(1)];
    let prev_storage = gpu.targets.as_ref().is_some_and(|t| t.hdr_storage);
    let hdr_storage = want_hdr_storage || prev_storage;
    if let Some(targets) = gpu.targets.as_mut()
        && targets.size == size
        && targets.hdr_storage == hdr_storage
    {
        if want_motion && targets.motion_view.is_none() {
            let extent = wgpu::Extent3d { width: size[0], height: size[1], depth_or_array_layers: 1 };
            let tex = device.create_texture(&wgpu::TextureDescriptor {
                label: Some("scene3d.motion_vectors"),
                size: extent,
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: MOTION_FORMAT,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
            });
            let view = tex.create_view(&wgpu::TextureViewDescriptor::default());
            targets._motion_tex = Some(tex);
            targets.motion_view = Some(view);
        } else if !want_motion && targets.motion_view.is_some() {
            targets._motion_tex = None;
            targets.motion_view = None;
        }
        return false;
    }
    let extent = wgpu::Extent3d { width: size[0], height: size[1], depth_or_array_layers: 1 };

    let (hdr_msaa, hdr_msaa_view) = if gpu.sample_count > 1 {
        let tex = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("scene3d.hdr_msaa"),
            size: extent,
            mip_level_count: 1,
            sample_count: gpu.sample_count,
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

    let mut hdr_usage =
        wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_SRC | wgpu::TextureUsages::COPY_DST;
    if hdr_storage {
        hdr_usage |= wgpu::TextureUsages::STORAGE_BINDING;
    }
    let hdr_resolved = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("scene3d.hdr_resolved"),
        size: extent,
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: HDR_FORMAT,
        usage: hdr_usage,
        view_formats: &[],
    });
    let hdr_resolved_view = hdr_resolved.create_view(&wgpu::TextureViewDescriptor::default());

    let (motion_tex, motion_view) = if want_motion {
        let tex = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("scene3d.motion_vectors"),
            size: extent,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: MOTION_FORMAT,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        });
        let view = tex.create_view(&wgpu::TextureViewDescriptor::default());
        (Some(tex), Some(view))
    } else {
        (None, None)
    };

    let depth_tex = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("scene3d.depth_reverse_z"),
        size: extent,
        mip_level_count: 1,
        sample_count: gpu.sample_count,
        dimension: wgpu::TextureDimension::D2,
        format: gpu.depth_format,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
        view_formats: &[],
    });
    let depth_view = depth_tex.create_view(&wgpu::TextureViewDescriptor::default());
    let depth_sample_view = depth_tex.create_view(&wgpu::TextureViewDescriptor {
        aspect: wgpu::TextureAspect::DepthOnly,
        ..Default::default()
    });

    gpu.targets = Some(FrameTargets {
        size,
        hdr_storage,
        _hdr_msaa: hdr_msaa,
        hdr_msaa_view,
        hdr_resolved,
        hdr_resolved_view,
        _motion_tex: motion_tex,
        motion_view,
        scene_color_copy: None,
        _depth_tex: depth_tex,
        depth_view,
        depth_sample_view,
        post: None,
    });
    true
}

fn create_1x1_texture(device: &wgpu::Device, queue: &wgpu::Queue, rgba: [u8; 4], srgb: bool, label: &str) -> (wgpu::Texture, wgpu::TextureView) {
    let format = if srgb { wgpu::TextureFormat::Rgba8UnormSrgb } else { wgpu::TextureFormat::Rgba8Unorm };
    let tex = device.create_texture(&wgpu::TextureDescriptor {
        label: Some(label),
        size: wgpu::Extent3d { width: 1, height: 1, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    queue.write_texture(
        tex.as_image_copy(),
        &rgba,
        wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(4), rows_per_image: Some(1) },
        wgpu::Extent3d { width: 1, height: 1, depth_or_array_layers: 1 },
    );
    let view = tex.create_view(&wgpu::TextureViewDescriptor::default());
    (tex, view)
}

pub(crate) fn create_mat_buffer(device: &wgpu::Device, queue: &wgpu::Queue, mat: &Material3D) -> wgpu::Buffer {
    let bytes = pack_mat_uniform(mat);
    create_buffer_init(device, queue, "scene3d.mat_ub", &bytes, wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST)
}

pub(crate) fn build_mat_bind_group(device: &wgpu::Device, gpu: &GpuState, uniform_buf: &wgpu::Buffer, mat: &Material3D) -> wgpu::BindGroup {
    let base_view = mat
        .base_color_texture
        .and_then(|id| gpu.textures.get(&id))
        .map_or(&gpu.default_white_srgb_view, |t| &t.view);
    let mr_view = mat
        .metallic_roughness_texture
        .and_then(|id| gpu.textures.get(&id))
        .map_or(&gpu.default_white_lin_view, |t| &t.view);
    let nrm_view = mat
        .normal_texture
        .and_then(|id| gpu.textures.get(&id))
        .map_or(&gpu.default_normal_view, |t| &t.view);
    let occ_view = mat
        .occlusion_texture
        .and_then(|id| gpu.textures.get(&id))
        .map_or(&gpu.default_white_lin_view, |t| &t.view);
    let em_view = mat
        .emissive_texture
        .and_then(|id| gpu.textures.get(&id))
        .map_or(&gpu.default_white_srgb_view, |t| &t.view);
    let shader_view = |slot: usize| mat.shader_textures[slot].and_then(|id| gpu.textures.get(&id)).map_or(&gpu.default_white_lin_view, |t| &t.view);

    let sampler = if mat.pixelated { &gpu.mat_sampler_pixelated } else { &gpu.mat_sampler };

    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("scene3d.mat_bg"),
        layout: &gpu.mat_bgl,
        entries: &[
            wgpu::BindGroupEntry { binding: 0, resource: uniform_buf.as_entire_binding() },
            wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(base_view) },
            wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::TextureView(mr_view) },
            wgpu::BindGroupEntry { binding: 3, resource: wgpu::BindingResource::TextureView(nrm_view) },
            wgpu::BindGroupEntry { binding: 4, resource: wgpu::BindingResource::Sampler(sampler) },
            wgpu::BindGroupEntry { binding: 5, resource: wgpu::BindingResource::TextureView(occ_view) },
            wgpu::BindGroupEntry { binding: 6, resource: wgpu::BindingResource::TextureView(em_view) },
            wgpu::BindGroupEntry { binding: 7, resource: wgpu::BindingResource::TextureView(shader_view(0)) },
            wgpu::BindGroupEntry { binding: 8, resource: wgpu::BindingResource::TextureView(shader_view(1)) },
            wgpu::BindGroupEntry { binding: 9, resource: wgpu::BindingResource::Sampler(sampler) },
        ],
    })
}

pub(crate) fn pack_mat_uniform(mat: &Material3D) -> [u8; MAT_UNIFORM_SIZE as usize] {
    let mut out = Vec::with_capacity(MAT_UNIFORM_SIZE as usize);
    let alpha_cutoff = match mat.alpha_mode {
        AlphaMode::Mask(c) => c,
        _ => -1.0,
    };
    let (sin_r, cos_r) = mat.uv_rotation.sin_cos();
    let floats: [f32; 32] = [
        mat.base_color[0],
        mat.base_color[1],
        mat.base_color[2],
        mat.base_color[3],
        mat.emissive[0],
        mat.emissive[1],
        mat.emissive[2],
        alpha_cutoff,
        mat.metallic,
        mat.roughness,
        mat.reflectance,
        mat.clearcoat,
        mat.clearcoat_roughness,
        mat.normal_scale,
        if mat.unlit { 1.0 } else { 0.0 },
        if mat.normal_texture.is_some() { 1.0 } else { 0.0 },
        mat.transmission,
        mat.ior,
        mat.thickness,
        mat.occlusion_strength,
        mat.attenuation_color[0],
        mat.attenuation_color[1],
        mat.attenuation_color[2],
        // 两个都不到 4096：乘开以后 f32 存得下，不损失精度
        f32::from(mat.tile_grid[0].clamp(1, 4095)) * 4096.0 + f32::from(mat.tile_grid[1].clamp(1, 4095)),
        mat.uv_scale[0],
        mat.uv_scale[1],
        mat.uv_offset[0],
        mat.uv_offset[1],
        cos_r,
        sin_r,
        // uv_rot_flags.z 与 shade_pbr 对应。材质级条件保证采样导数所需的一致控制流。
        (u32::from(mat.emissive_texture.is_some())
            | (u32::from(mat.base_color_texture.is_some()) << 1)
            | (u32::from(mat.metallic_roughness_texture.is_some()) << 2)
            | (u32::from(mat.occlusion_texture.is_some()) << 3)) as f32,
        if matches!(mat.alpha_mode, AlphaMode::Blend) { 1.0 } else { 0.0 },
    ];
    // 后面接自定义着色器的四组参数
    for f in floats.into_iter().chain(mat.params.into_iter().flatten()) {
        out.extend_from_slice(&f.to_ne_bytes());
    }
    let mut arr = [0u8; MAT_UNIFORM_SIZE as usize];
    arr.copy_from_slice(&out);
    arr
}

/// 这一帧的统一参数要用到的东西
pub(crate) struct FrameInputs<'a> {
    pub(super) camera: Camera3D,
    pub(super) view: Mat4,
    pub(super) view_proj: Mat4,
    pub(super) inv_view_proj: Mat4,
    pub(super) time: f32,
    pub(super) viewport_px: [u32; 2],
    pub(super) env: &'a Environment3D,
    pub(super) dir_light: Option<DirectionalLight>,
    pub(super) clustered: &'a ClusteredLightFrame,
    pub(super) grid: GroundGrid,
    pub(super) shading: ShadingMode,
    pub(super) max_env_mip: f32,
    pub(super) cascades: &'a shadow::CascadeData,
    /// 场景原点（网格对齐世界用）
    pub(super) origin: DVec3,
    /// 当前帧生效的归一化剖切平面列表
    pub(super) clip_planes: &'a [ResolvedClipPlane],
}

pub(crate) fn pack_frame_uniform(input: &FrameInputs<'_>) -> Vec<u8> {
    let FrameInputs {
        camera,
        view,
        view_proj,
        inv_view_proj,
        time,
        viewport_px,
        env,
        dir_light,
        clustered,
        grid,
        shading,
        max_env_mip,
        cascades,
        origin,
        clip_planes,
    } = *input;
    let mut out = Vec::with_capacity(FRAME_UNIFORM_SIZE as usize);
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

    view_proj.write_bytes(&mut out);
    inv_view_proj.write_bytes(&mut out);
    view.write_bytes(&mut out);
    push_f4(&mut out, [camera.position.x, camera.position.y, camera.position.z, time]);

    let (dl_to_light, dl_intensity, dl_color, dl_cast) = match dir_light {
        Some(l) => ((-l.direction).normalize_or_zero(), l.intensity, l.color, if l.cast_shadows { 1.0 } else { 0.0 }),
        None => (Vec3::Y, 0.0, [0.0, 0.0, 0.0], 0.0),
    };
    push_f4(&mut out, [dl_to_light.x, dl_to_light.y, dl_to_light.z, dl_intensity]);
    push_f4(&mut out, [dl_color[0], dl_color[1], dl_color[2], dl_cast]);

    push_f4(&mut out, [env.ibl_intensity, env.rotation, max_env_mip, env.exposure]);

    let (bg_lin, bg_mode) = if env.hdr.is_some()
        && matches!(env.backdrop, EnvironmentBackdrop::Studio | EnvironmentBackdrop::Sky | EnvironmentBackdrop::Gradient { .. })
    {
        ([0.0, 0.0, 0.0, 1.0], 4.0)
    } else {
        match env.backdrop {
            EnvironmentBackdrop::Studio => {
                let c = if env.dark_backdrop { env.dark_studio_color } else { env.light_studio_color };
                (c.to_linear(), 0.0)
            }
            EnvironmentBackdrop::Sky | EnvironmentBackdrop::Gradient { .. } => ([0.0, 0.0, 0.0, 1.0], 1.0),
            EnvironmentBackdrop::Solid(c) => (c.to_linear(), 2.0),
            EnvironmentBackdrop::Transparent => ([0.0, 0.0, 0.0, 0.0], 3.0),
        }
    };
    push_f4(&mut out, [bg_lin[0], bg_lin[1], bg_lin[2], bg_mode]);

    let tm_mode_f = match env.tone_mapping {
        ToneMapping::AgX => 0.0,
        ToneMapping::Aces => 1.0,
        ToneMapping::None => 2.0,
    };
    push_f4(&mut out, [if env.dark_backdrop { 1.0 } else { 0.0 }, tm_mode_f, grid.y, grid.cell_size]);
    push_f4(
        &mut out,
        [
            if grid.visible { 1.0 } else { 0.0 },
            grid.fade_distance,
            if grid.shadow_catcher { 1.0 } else { 0.0 },
            grid.shadow_opacity,
        ],
    );

    for m in &cascades.light_vp {
        m.write_bytes(&mut out);
    }
    push_f4(
        &mut out,
        [cascades.splits[0], cascades.splits[1], cascades.splits[2], 1.0 / SHADOW_MAP_SIZE as f32],
    );

    let shading_u32 = match shading {
        ShadingMode::Pbr => 0u32,
        ShadingMode::MatCap => 1u32,
        ShadingMode::WireframeOverlay => 2u32,
        ShadingMode::Normals => 3u32,
        ShadingMode::XRay => 4u32,
    };
    let is_ortho = u32::from(matches!(camera.projection, Projection3D::Orthographic { .. }));
    push_u4(
        &mut out,
        [clustered.active_lights, clustered.shadow_slots.len() as u32, shading_u32, is_ortho],
    );

    let fog = env.fog;
    let fog_density = if fog.enabled { fog.density.max(0.0) } else { 0.0 };
    push_f4(&mut out, [fog.color[0], fog.color[1], fog.color[2], fog_density]);
    push_f4(
        &mut out,
        [
            fog.start.max(0.0),
            fog.height_base,
            fog.height_falloff.max(0.0),
            fog.max_opacity.clamp(0.0, 1.0),
        ],
    );
    push_f4(
        &mut out,
        [
            fog.inscattering_color[0],
            fog.inscattering_color[1],
            fog.inscattering_color[2],
            if fog.enabled { fog.inscattering_intensity.max(0.0) } else { 0.0 },
        ],
    );

    push_f4(&mut out, [clustered.z_near, clustered.z_far, clustered.inv_depth_scale, 0.0]);
    let w = viewport_px[0].max(1) as f32;
    let h = viewport_px[1].max(1) as f32;
    push_f4(&mut out, [w, h, 1.0 / w, 1.0 / h]);
    // 原点除以最粗一级格子（一万个小格）的余数：双精度里算，余数不超过一万格，放进单精度误差约万分之一格
    let coarsest = f64::from(grid.cell_size.max(0.01)) * 10_000.0;
    push_f4(&mut out, [origin.x.rem_euclid(coarsest) as f32, origin.z.rem_euclid(coarsest) as f32, -origin.x as f32, -origin.z as f32]);
    shadow::pack_clip_uniform(clip_planes, &mut out);

    debug_assert_eq!(out.len(), FRAME_UNIFORM_SIZE as usize);
    out
}

pub(crate) fn create_buffer_init(device: &wgpu::Device, queue: &wgpu::Queue, label: &str, bytes: &[u8], usage: wgpu::BufferUsages) -> wgpu::Buffer {
    let padded_len = (bytes.len() as u64).max(4).next_multiple_of(4);
    let buf = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some(label),
        size: padded_len,
        usage: usage | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    if bytes.len() as u64 == padded_len {
        queue.write_buffer(&buf, 0, bytes);
    } else {
        let mut padded = vec![0u8; padded_len as usize];
        padded[..bytes.len()].copy_from_slice(bytes);
        queue.write_buffer(&buf, 0, &padded);
    }
    buf
}
