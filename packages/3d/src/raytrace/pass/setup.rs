//! 路径追踪管线、绑定组布局、相机参数与帧统一缓冲打包辅助函数。

use super::*;

pub(super) fn create_frame_bgl(device: &wgpu::Device) -> wgpu::BindGroupLayout {
    device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("scene3d.pt_frame_bgl"),
        entries: &[
            wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::COMPUTE,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: NonZeroU64::new(PT_UNIFORM_SIZE),
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 1,
                visibility: wgpu::ShaderStages::COMPUTE,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Float { filterable: false },
                    view_dimension: wgpu::TextureViewDimension::D2Array,
                    multisampled: false,
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 2,
                visibility: wgpu::ShaderStages::COMPUTE,
                ty: wgpu::BindingType::StorageTexture {
                    access: wgpu::StorageTextureAccess::WriteOnly,
                    format: wgpu::TextureFormat::Rgba32Float,
                    view_dimension: wgpu::TextureViewDimension::D2Array,
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 3,
                visibility: wgpu::ShaderStages::COMPUTE,
                ty: wgpu::BindingType::StorageTexture {
                    access: wgpu::StorageTextureAccess::WriteOnly,
                    format: HDR_FORMAT,
                    view_dimension: wgpu::TextureViewDimension::D2Array,
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 4,
                visibility: wgpu::ShaderStages::COMPUTE,
                ty: wgpu::BindingType::StorageTexture {
                    access: wgpu::StorageTextureAccess::WriteOnly,
                    format: wgpu::TextureFormat::R32Float,
                    view_dimension: wgpu::TextureViewDimension::D2,
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 5,
                visibility: wgpu::ShaderStages::COMPUTE,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Float { filterable: true },
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 6,
                visibility: wgpu::ShaderStages::COMPUTE,
                ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 7,
                visibility: wgpu::ShaderStages::COMPUTE,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Float { filterable: false },
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 8,
                visibility: wgpu::ShaderStages::COMPUTE,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Float { filterable: true },
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 9,
                visibility: wgpu::ShaderStages::COMPUTE,
                ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 10,
                visibility: wgpu::ShaderStages::COMPUTE,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Uint,
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            },
        ],
    })
}

pub(super) fn create_adaptive_bgl(device: &wgpu::Device) -> wgpu::BindGroupLayout {
    let ro_tex = |binding: u32, sample_type| wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::COMPUTE,
        ty: wgpu::BindingType::Texture {
            sample_type,
            view_dimension: wgpu::TextureViewDimension::D2,
            multisampled: false,
        },
        count: None,
    };
    device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("scene3d.pt_adaptive_bgl"),
        entries: &[
            wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::COMPUTE,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: NonZeroU64::new(ADAPTIVE_PARAM_SIZE),
                },
                count: None,
            },
            ro_tex(1, wgpu::TextureSampleType::Float { filterable: false }),
            ro_tex(2, wgpu::TextureSampleType::Float { filterable: false }),
            ro_tex(3, wgpu::TextureSampleType::Uint),
            wgpu::BindGroupLayoutEntry {
                binding: 4,
                visibility: wgpu::ShaderStages::COMPUTE,
                ty: wgpu::BindingType::StorageTexture {
                    access: wgpu::StorageTextureAccess::WriteOnly,
                    format: wgpu::TextureFormat::R32Uint,
                    view_dimension: wgpu::TextureViewDimension::D2,
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 5,
                visibility: wgpu::ShaderStages::COMPUTE,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Storage { read_only: false },
                    has_dynamic_offset: false,
                    min_binding_size: NonZeroU64::new(ADAPTIVE_STATS_SIZE),
                },
                count: None,
            },
        ],
    })
}

pub(super) fn create_adaptive_pipeline(device: &wgpu::Device, bgl: &wgpu::BindGroupLayout) -> wgpu::ComputePipeline {
    let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("scene3d.pt_adaptive_shader"),
        source: wgpu::ShaderSource::Wgsl(ADAPTIVE_CHECK_WGSL.into()),
    });
    let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some("scene3d.pt_adaptive_layout"),
        bind_group_layouts: &[Some(bgl)],
        immediate_size: 0,
    });
    device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
        label: Some("scene3d.pt_adaptive_pipeline"),
        layout: Some(&layout),
        module: &shader,
        entry_point: Some("main"),
        compilation_options: wgpu::PipelineCompilationOptions::default(),
        cache: None,
    })
}

pub(super) fn create_scene_bgl(device: &wgpu::Device, hardware_rt: bool) -> wgpu::BindGroupLayout {
    let ro_buf = |binding: u32, min_size: u64| wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::COMPUTE,
        ty: wgpu::BindingType::Buffer {
            ty: wgpu::BufferBindingType::Storage { read_only: true },
            has_dynamic_offset: false,
            min_binding_size: NonZeroU64::new(min_size),
        },
        count: None,
    };
    let mut entries = Vec::with_capacity(9);
    if hardware_rt {
        entries.push(wgpu::BindGroupLayoutEntry {
            binding: 0,
            visibility: wgpu::ShaderStages::COMPUTE,
            ty: wgpu::BindingType::AccelerationStructure { vertex_return: false },
            count: None,
        });
    } else {
        entries.push(ro_buf(0, BVH_NODE_STRIDE));
    }
    entries.push(ro_buf(1, POOL_VERTEX_STRIDE));
    entries.push(ro_buf(2, 4));
    entries.push(ro_buf(3, 4));
    entries.push(ro_buf(4, INSTANCE_RECORD_STRIDE));
    entries.push(ro_buf(5, PT_MAT_STRIDE));
    entries.push(ro_buf(6, PT_LIGHT_STRIDE));
    entries.push(ro_buf(7, 16));
    if hardware_rt {
        entries.push(ro_buf(8, BVH_NODE_STRIDE));
    }

    device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some(if hardware_rt { "scene3d.pt_hw_scene_bgl" } else { "scene3d.pt_sw_scene_bgl" }),
        entries: &entries,
    })
}

pub(super) fn compile_compute_pipeline(
    device: &wgpu::Device,
    hardware_rt: bool,
    supports_binding_array: bool,
    features: PtShaderFeatures,
    frame_bgl: &wgpu::BindGroupLayout,
    scene_bgl: &wgpu::BindGroupLayout,
    tex_bgl: &wgpu::BindGroupLayout,
) -> wgpu::ComputePipeline {
    let wgsl = build_path_trace_wgsl(hardware_rt, supports_binding_array, features);
    let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some(if hardware_rt { "scene3d.pt_hw_shader" } else { "scene3d.pt_sw_shader" }),
        source: wgpu::ShaderSource::Wgsl(wgsl.into()),
    });
    create_compute_pipeline(device, &shader, frame_bgl, scene_bgl, tex_bgl)
}

pub(super) fn create_compute_pipeline(
    device: &wgpu::Device,
    shader: &wgpu::ShaderModule,
    frame_bgl: &wgpu::BindGroupLayout,
    scene_bgl: &wgpu::BindGroupLayout,
    tex_bgl: &wgpu::BindGroupLayout,
) -> wgpu::ComputePipeline {
    let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some("scene3d.pt_compute_layout"),
        bind_group_layouts: &[Some(frame_bgl), Some(scene_bgl), Some(tex_bgl)],
        immediate_size: 0,
    });
    device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
        label: Some("scene3d.pt_compute_pipeline"),
        layout: Some(&layout),
        module: shader,
        entry_point: Some("main"),
        compilation_options: wgpu::PipelineCompilationOptions::default(),
        cache: None,
    })
}

pub(super) fn create_blit_pipeline(
    device: &wgpu::Device,
    blit_bgl: &wgpu::BindGroupLayout,
    sample_count: u32,
    depth_format: wgpu::TextureFormat,
) -> wgpu::RenderPipeline {
    let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("scene3d.pt_blit_shader"),
        source: wgpu::ShaderSource::Wgsl(PT_BLIT_WGSL.into()),
    });
    let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some("scene3d.pt_blit_layout"),
        bind_group_layouts: &[Some(blit_bgl)],
        immediate_size: 0,
    });
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("scene3d.pt_blit_pipeline"),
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
            depth_write_enabled: Some(true),
            depth_compare: Some(wgpu::CompareFunction::Always),
            stencil: wgpu::StencilState::default(),
            bias: wgpu::DepthBiasState::default(),
        }),
        multisample: wgpu::MultisampleState { count: sample_count, mask: !0, alpha_to_coverage_enabled: false },
        fragment: Some(wgpu::FragmentState {
            module: &shader,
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
}

pub(super) fn build_frame_bgs(
    device: &wgpu::Device,
    bgl: &wgpu::BindGroupLayout,
    uniform_buf: &wgpu::Buffer,
    targets: &PtTargets,
    ibl: &IblResources,
    scene_data: &PtSceneData,
) -> [[wgpu::BindGroup; 2]; 2] {
    std::array::from_fn(|ping| {
        let accum_in = &targets.accum_array_views[ping];
        let accum_out = &targets.accum_array_views[1 - ping];
        std::array::from_fn(|tile_p| {
            device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("scene3d.pt_frame_bg"),
                layout: bgl,
                entries: &[
                    wgpu::BindGroupEntry { binding: 0, resource: uniform_buf.as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(accum_in) },
                    wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::TextureView(accum_out) },
                    wgpu::BindGroupEntry { binding: 3, resource: wgpu::BindingResource::TextureView(&targets.gbuf_array_view) },
                    wgpu::BindGroupEntry { binding: 4, resource: wgpu::BindingResource::TextureView(&targets.depth_view) },
                    wgpu::BindGroupEntry { binding: 5, resource: wgpu::BindingResource::TextureView(&ibl.env_view) },
                    wgpu::BindGroupEntry { binding: 6, resource: wgpu::BindingResource::Sampler(&ibl.env_sampler) },
                    wgpu::BindGroupEntry { binding: 7, resource: wgpu::BindingResource::TextureView(&scene_data.env_cdf_view) },
                    wgpu::BindGroupEntry { binding: 8, resource: wgpu::BindingResource::TextureView(&scene_data.brdf_view) },
                    wgpu::BindGroupEntry { binding: 9, resource: wgpu::BindingResource::Sampler(&scene_data.brdf_sampler) },
                    wgpu::BindGroupEntry { binding: 10, resource: wgpu::BindingResource::TextureView(&targets.tile_state_views[tile_p]) },
                ],
            })
        })
    })
}

pub(super) fn build_scene_bg(
    device: &wgpu::Device,
    bgl: &wgpu::BindGroupLayout,
    hw_accel: Option<&AccelState>,
    sw_bvh: Option<&SoftwareBvhState>,
    pool: &GeometryPool,
    scene_data: &PtSceneData,
    light_accel: &LightAccelData,
) -> wgpu::BindGroup {
    if let Some(hw) = hw_accel {
        device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("scene3d.pt_hw_scene_bg"),
            layout: bgl,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: hw.tlas.as_binding() },
                wgpu::BindGroupEntry { binding: 1, resource: pool.vertex_buf.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 2, resource: pool.index_buf.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 3, resource: hw.motion_bvh_prims_buf.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 4, resource: hw.instance_buf.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 5, resource: scene_data.mat_buf.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 6, resource: light_accel.light_buf.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 7, resource: light_accel.accel_buf.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 8, resource: hw.motion_bvh_nodes_buf.as_entire_binding() },
            ],
        })
    } else {
        let sw = sw_bvh.expect("软件模式应持有 SoftwareBvhState");
        device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("scene3d.pt_sw_scene_bg"),
            layout: bgl,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: sw.bvh_nodes_buf.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 1, resource: pool.vertex_buf.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 2, resource: pool.index_buf.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 3, resource: sw.bvh_prims_buf.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 4, resource: sw.instance_buf.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 5, resource: scene_data.mat_buf.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 6, resource: light_accel.light_buf.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 7, resource: light_accel.accel_buf.as_entire_binding() },
            ],
        })
    }
}

/// 将光栅 `DofOptions`（或 `PathTraceOptions` 显式覆盖）换算为薄透镜物理半径（世界单位/米）与清晰对焦距离。
///
/// 换算依据：光栅景深在焦平面 `f` 附近的弥散圆半径为 `CoC_px ≈ (|z - f| / max(f, 0.5)) * aperture * max_blur`；
/// 透视薄透镜相机在相同景深处的屏幕弥散圆半径为 `CoC_px = (|z - f| / z) * (R * H) / (2 * f * tan(fov_y / 2))`。
/// 令两者在焦平面附近的斜率一致，解得等效透镜半径 `R = (2 * max(f, 0.5) * tan(fov_y / 2) / H) * aperture * max_blur`。
pub(super) fn resolve_dof_lens(camera: Camera3D, size: [u32; 2], options: &PathTraceOptions, env: &Environment3D) -> (f32, f32) {
    let focus = options.focus_distance.unwrap_or(env.dof.focus_distance).max(0.05);
    match camera.projection {
        Projection3D::Perspective { fov_y, .. } => {
            let radius = match options.aperture {
                Some(r) => r.max(0.0),
                None if env.dof.enabled && env.dof.aperture > 1e-5 && env.dof.max_blur > 0.05 => {
                    let h = size[1].max(1) as f32;
                    let half_h = focus.max(0.5) * (fov_y * 0.5).tan();
                    (2.0 * half_h / h) * env.dof.aperture.max(0.0) * env.dof.max_blur.clamp(0.0, 24.0)
                }
                None => 0.0,
            };
            (radius, focus)
        }
        Projection3D::Orthographic { .. } => (0.0, focus),
    }
}

pub(super) fn camera_basis_and_quat(camera: Camera3D) -> (Vec3, Vec3, Vec3, Quat, f32) {
    let fwd = (camera.target - camera.position).normalize_or_zero();
    let right = fwd.cross(camera.up).normalize_or_zero();
    let up = right.cross(fwd).normalize_or_zero();
    // 右手相机局部基：(X=right, Y=up, Z=-forward)
    let q = quat_from_basis(right, up, -fwd);
    let scale = match camera.projection {
        Projection3D::Perspective { fov_y, .. } => (fov_y * 0.5).tan().max(1e-4),
        Projection3D::Orthographic { half_height, .. } => half_height.max(1e-4),
    };
    (right, up, fwd, q, scale)
}

pub(super) fn cameras_differ(a: Camera3D, b: Camera3D) -> bool {
    (a.position - b.position).length_squared() > 1e-8
        || (a.target - b.target).length_squared() > 1e-8
        || (a.up - b.up).length_squared() > 1e-8
        || a.projection != b.projection
}

#[allow(clippy::too_many_arguments)]
pub(super) fn pack_pt_uniform(
    camera: Camera3D,
    prev_camera: Camera3D,
    camera_has_motion: bool,
    aspect: f32,
    view_proj: Mat4,
    inv_view_proj: Mat4,
    size: [u32; 2],
    prev_samples: u32,
    spp: u32,
    options: &PathTraceOptions,
    adaptive_threshold: f32,
    lens_radius: f32,
    focus_dist: f32,
    motion_span: f32,
    env: &Environment3D,
    dir_light: Option<crate::light::DirectionalLight>,
    light_accel: &LightAccelData,
    has_volume_mats: bool,
    env_has_cdf: bool,
    tlas_bvh_root: u32,
    debug_flags: PathTraceDebugFlags,
    clip_planes: &[ResolvedClipPlane],
) -> Vec<u8> {
    let mut out = Vec::with_capacity(PT_UNIFORM_SIZE as usize);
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

    let (is_ortho, near, pixel_cone_spread) = match camera.projection {
        Projection3D::Perspective { fov_y, near } => {
            let spread = (2.0 * (fov_y * 0.5).tan() / size[1].max(1) as f32).atan();
            (0.0_f32, near, spread)
        }
        Projection3D::Orthographic { half_height, near, .. } => {
            let pixel_w = 2.0 * half_height.max(1e-4) / size[1].max(1) as f32;
            (1.0_f32, near, pixel_w)
        }
    };
    let (cam_right, cam_up, forward, curr_q_raw, curr_cam_scale) = camera_basis_and_quat(camera);
    let (_, _, _, prev_q, prev_cam_scale) = camera_basis_and_quat(prev_camera);
    let curr_q = align_quat_hemisphere(prev_q, curr_q_raw);

    push_f4(&mut out, [camera.position.x, camera.position.y, camera.position.z, is_ortho]);
    push_f4(&mut out, [forward.x, forward.y, forward.z, near]);
    push_u4(&mut out, [size[0], size[1], prev_samples, spp]);
    push_u4(&mut out, [options.max_bounces.clamp(1, 32), light_accel.local_light_count, ENV_WIDTH, ENV_HEIGHT]);
    let clip_count = clip_planes.len().min(MAX_GPU_CLIP_PLANES) as u32;
    let tiles_x = size[0].div_ceil(8);
    push_u4(&mut out, [tlas_bvh_root, clip_count, u32::from(has_volume_mats), tiles_x]);
    push_f4(
        &mut out,
        [options.clamp_indirect.max(0.0), env.ibl_intensity.max(0.0), env.rotation, if env_has_cdf { 1.0 } else { 0.0 }],
    );

    let (dl_to_light, dl_intensity, dl_color) = match dir_light {
        Some(l) => ((-l.direction).normalize_or_zero(), l.intensity.max(0.0), l.color),
        None => (crate::math::Vec3::Y, 0.0, [0.0, 0.0, 0.0]),
    };
    push_f4(&mut out, [dl_to_light.x, dl_to_light.y, dl_to_light.z, dl_intensity]);
    push_f4(&mut out, [dl_color[0], dl_color[1], dl_color[2], 0.0]);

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

    let fog = env.fog;
    let fog_density = if fog.enabled { fog.density.max(0.0) } else { 0.0 };
    push_f4(&mut out, [if env.dark_backdrop { 1.0 } else { 0.0 }, fog_density, fog.start.max(0.0), fog.height_base]);
    push_f4(&mut out, [fog.color[0], fog.color[1], fog.color[2], fog.height_falloff.max(0.0)]);
    push_f4(&mut out, [fog.inscattering_color[0], fog.inscattering_color[1], fog.inscattering_color[2], fog.max_opacity.clamp(0.0, 1.0)]);
    push_f4(&mut out, [if fog.enabled { fog.inscattering_intensity.max(0.0) } else { 0.0 }, 0.0, 0.0, 0.0]);

    // 景深、相机运动插值、光锥与光源加速表参数（8 个 vec4 = 128 字节）
    push_f4(&mut out, [cam_right.x, cam_right.y, cam_right.z, curr_cam_scale]);
    push_f4(&mut out, [cam_up.x, cam_up.y, cam_up.z, aspect.max(1e-4)]);
    push_f4(&mut out, [lens_radius, focus_dist, pixel_cone_spread, motion_span]);
    push_f4(&mut out, [prev_camera.position.x, prev_camera.position.y, prev_camera.position.z, prev_cam_scale]);
    push_f4(&mut out, [prev_q.x, prev_q.y, prev_q.z, prev_q.w]);
    push_f4(&mut out, [curr_q.x, curr_q.y, curr_q.z, curr_q.w]);
    let flags = u32::from(camera_has_motion) | debug_flags.bits();
    push_u4(&mut out, [light_accel.light_bvh_node_count, light_accel.emissive_v4_offset, light_accel.emissive_count, flags]);
    let inv_em_power = if light_accel.emissive_total_power > 1e-8 { 1.0 / light_accel.emissive_total_power } else { 0.0 };
    push_f4(&mut out, [light_accel.emissive_total_power, inv_em_power, adaptive_threshold, 0.0]);

    for i in 0..MAX_GPU_CLIP_PLANES {
        let v = clip_planes.get(i).map_or([0.0_f32; 4], |p| [p.normal.x, p.normal.y, p.normal.z, p.distance]);
        push_f4(&mut out, v);
    }
    for i in 0..MAX_GPU_CLIP_PLANES {
        let cap = clip_planes
            .get(i)
            .and_then(|p| p.cap_linear)
            .map_or([0.0_f32; 4], |c| [c[0], c[1], c[2], 1.0]);
        push_f4(&mut out, cap);
    }

    debug_assert_eq!(out.len(), PT_UNIFORM_SIZE as usize);
    out
}
