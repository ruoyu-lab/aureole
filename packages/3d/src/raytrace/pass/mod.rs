//! 路径追踪每帧调度与渲染管线：统一管理硬件光线查询与软件 BVH 双后端、动画顶点变形、
//! 渐进累积与一阶/二阶矩、首次命中辅助图、边缘感知降噪及全屏放大合成通道。

mod setup;

use setup::*;

use std::collections::HashMap;
use std::num::NonZeroU64;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use aureole::gpu::{GpuSurfaceHandle, wgpu};

use crate::camera::{Camera3D, Projection3D};
use crate::light::{Environment3D, EnvironmentBackdrop};
use crate::math::{Mat4, Quat, Vec3};
use crate::raytrace::PathTraceOptions;
use crate::raytrace::accel::{AccelState, INSTANCE_RECORD_STRIDE, align_quat_hemisphere, quat_from_basis};
use crate::raytrace::bvh::{BVH_NODE_STRIDE, SoftwareBvhState, SwBvhStatus};
use crate::raytrace::denoise::{AtrousDenoiser, DenoiseContext, Denoiser};
use crate::raytrace::geometry_pool::{GeometryPool, POOL_VERTEX_STRIDE};
use crate::raytrace::light_accel::{LightAccelData, PT_LIGHT_STRIDE};
use crate::raytrace::scene_data::{PT_MAT_STRIDE, PtSceneData};
use crate::raytrace::shader::{PT_BLIT_WGSL, PtShaderFeatures, build_path_trace_wgsl};
use crate::raytrace::shared::SharedRtAccel;
use crate::renderer::frame::FrameData;
use crate::renderer::grid::HDR_FORMAT;
use crate::renderer::ibl::{ENV_HEIGHT, ENV_WIDTH, IblResources};
use crate::renderer::{GpuMaterial, GpuTexture};
use crate::scene::{MAX_GPU_CLIP_PLANES, MaterialId, NodeId, ResolvedClipPlane, TextureId};

const PT_UNIFORM_SIZE: u64 = 464 + (MAX_GPU_CLIP_PLANES as u64) * 32;
const BLIT_UNIFORM_SIZE: u64 = 16;
const ADAPTIVE_PARAM_SIZE: u64 = 32;
const ADAPTIVE_STATS_SIZE: u64 = 8;
const ADAPTIVE_CHECK_INTERVAL: u32 = 16;

/// 8×8 像素块自适应采样收敛统计计算着色器：
/// 对每块计算块内平均亮度归一化后的像素相对标准误差（RMS 与最大值），低于阈值时置 `tile_state[tile_idx] = 1` 停止继续采样，
/// 同时原子汇总全图已收敛块数与总块样本数供 CPU 回读与统计。
const ADAPTIVE_CHECK_WGSL: &str = r#"
struct AdaptiveParams {
    // x = width, y = height, z = tiles_x, w = tiles_y
    info: vec4<u32>,
    // x = noise_threshold, y = min_samples_bg, z = min_samples_fg, w = fog_active (> 0.5)
    thresh: vec4<f32>,
};

@group(0) @binding(0) var<uniform> ap: AdaptiveParams;
@group(0) @binding(1) var moments_tex: texture_2d<f32>;
@group(0) @binding(2) var normal_tex: texture_2d<f32>;
@group(0) @binding(3) var tile_state_in: texture_2d<u32>;
@group(0) @binding(4) var tile_state_out: texture_storage_2d<r32uint, write>;
@group(0) @binding(5) var<storage, read_write> stats_out: array<atomic<u32>>;

var<workgroup> sh_luma: array<f32, 64>;
var<workgroup> sh_cnt: array<f32, 64>;
var<workgroup> sh_fg: array<u32, 64>;
var<workgroup> sh_max_n: array<f32, 64>;
var<workgroup> sh_rse2: array<f32, 64>;
var<workgroup> sh_max_rse: array<f32, 64>;
var<workgroup> sh_not_ready: array<u32, 64>;

@compute @workgroup_size(8, 8, 1)
fn main(
    @builtin(workgroup_id) wg_id: vec3<u32>,
    @builtin(local_invocation_id) local_id: vec3<u32>,
) {
    let lid = local_id.y * 8u + local_id.x;
    let tile_coord = vec2<i32>(i32(wg_id.x), i32(wg_id.y));
    let px = vec2<u32>(wg_id.x * 8u + local_id.x, wg_id.y * 8u + local_id.y);
    let in_bounds = px.x < ap.info.x && px.y < ap.info.y;
    let already_conv = textureLoad(tile_state_in, tile_coord, 0).r != 0u;

    var m = vec4<f32>(0.0);
    var is_fg = false;
    if (in_bounds) {
        m = textureLoad(moments_tex, vec2<i32>(px), 0);
        is_fg = textureLoad(normal_tex, vec2<i32>(px), 0).a >= 0.5;
    }

    sh_luma[lid] = select(0.0, max(m.y, 0.0), in_bounds);
    sh_cnt[lid] = select(0.0, 1.0, in_bounds);
    sh_fg[lid] = select(0u, select(0u, 1u, is_fg), in_bounds);
    sh_max_n[lid] = select(0.0, max(m.z, 1.0), in_bounds);
    workgroupBarrier();

    for (var stride = 32u; stride > 0u; stride = stride >> 1u) {
        if (lid < stride) {
            sh_luma[lid] += sh_luma[lid + stride];
            sh_cnt[lid] += sh_cnt[lid + stride];
            sh_fg[lid] += sh_fg[lid + stride];
            sh_max_n[lid] = max(sh_max_n[lid], sh_max_n[lid + stride]);
        }
        workgroupBarrier();
    }

    let tile_cnt = max(sh_cnt[0], 1.0);
    let tile_mean_luma = sh_luma[0] / tile_cnt;
    let tile_has_fg = (sh_fg[0] > 0u) || (ap.thresh.w > 0.5);
    let tile_samples = sh_max_n[0];

    var rse = 0.0;
    var not_ready = 0u;
    if (in_bounds && !already_conv) {
        let px_n = max(m.z, 1.0);
        let min_n = select(ap.thresh.y, ap.thresh.z, tile_has_fg);
        if (px_n + 0.01 < min_n) {
            not_ready = 1u;
        } else {
            let single_var = select(0.0, max(m.x, 0.0) / max(px_n - 1.0, 1.0), px_n >= 2.0);
            let std_err = sqrt(max(single_var / px_n, 0.0));
            let denom = max(max(m.y, 0.0), max(tile_mean_luma * 0.2, 0.01));
            rse = std_err / denom;
        }
    }

    sh_rse2[lid] = rse * rse;
    sh_max_rse[lid] = rse;
    sh_not_ready[lid] = not_ready;
    workgroupBarrier();

    for (var stride = 32u; stride > 0u; stride = stride >> 1u) {
        if (lid < stride) {
            sh_rse2[lid] += sh_rse2[lid + stride];
            sh_max_rse[lid] = max(sh_max_rse[lid], sh_max_rse[lid + stride]);
            sh_not_ready[lid] += sh_not_ready[lid + stride];
        }
        workgroupBarrier();
    }

    if (lid == 0u) {
        var conv = already_conv;
        if (!conv && sh_not_ready[0] == 0u) {
            let rms_rse = sqrt(sh_rse2[0] / tile_cnt);
            let thr = ap.thresh.x;
            if (rms_rse <= thr && sh_max_rse[0] <= thr * 2.5) {
                conv = true;
            }
        }
        textureStore(tile_state_out, wg_id.xy, vec4<u32>(select(0u, 1u, conv), 0u, 0u, 0u));
        if (conv) {
            atomicAdd(&stats_out[0], 1u);
        }
        atomicAdd(&stats_out[1], u32(round(tile_samples)));
    }
}
"#;

/// 仅测试用：关闭指定方差缩减手段，便于在同一场景下做均方误差/方差对照测试
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct PathTraceDebugFlags {
    pub(crate) force_uniform_lights: bool,
    pub(crate) disable_emissive_nee: bool,
    pub(crate) force_mip0: bool,
    pub(crate) disable_equiangular: bool,
}

impl PathTraceDebugFlags {
    pub(crate) fn bits(self) -> u32 {
        (u32::from(self.force_uniform_lights) << 1)
            | (u32::from(self.disable_emissive_nee) << 2)
            | (u32::from(self.force_mip0) << 3)
            | (u32::from(self.disable_equiangular) << 4)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ReadbackPhase {
    Idle,
    CopiedPendingMap,
    Mapping,
}

struct AdaptiveReadbackSlot {
    buf: wgpu::Buffer,
    phase: ReadbackPhase,
    ready: Arc<AtomicBool>,
    ok: Arc<AtomicBool>,
    accum_gen: u64,
    total_tiles: u32,
}

impl AdaptiveReadbackSlot {
    fn new(device: &wgpu::Device, label: &str) -> Self {
        let buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some(label),
            size: ADAPTIVE_STATS_SIZE,
            usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        Self {
            buf,
            phase: ReadbackPhase::Idle,
            ready: Arc::new(AtomicBool::new(false)),
            ok: Arc::new(AtomicBool::new(false)),
            accum_gen: 0,
            total_tiles: 0,
        }
    }
}

/// 跨帧记录上一帧实例世界变换与相机姿态（供路径追踪运动模糊在快门区间内插值）。
///
/// 在未开启快门且未手动记录基准帧时完全跳过收集，零开销；
/// 在同一姿态渐进累积多个样本期间保持上一帧不变，仅当场景或相机真正发生变化时推进一次。
#[derive(Default)]
pub(crate) struct MotionState {
    pub(crate) prev_transforms: HashMap<(NodeId, u32), Mat4>,
    baseline_transforms: HashMap<(NodeId, u32), Mat4>,
    pub(crate) prev_camera: Option<Camera3D>,
    baseline_camera: Option<Camera3D>,
    baseline_time: Option<f32>,
    baseline_scene_rev: u64,
    baseline_cam_rev: u64,
    pub(crate) motion_dt: f32,
    pub(crate) motion_gen: u64,
    has_explicit_baseline: bool,
}

impl MotionState {
    /// 记录当前场景与相机为下一次运动模糊的“上一帧”基准（供 `OffscreenRenderer3D::record_motion_frame` 调用）
    pub(crate) fn record_baseline(&mut self, frame: &FrameData, camera: Camera3D, scene_rev: u64, cam_rev: u64, time: f32) {
        collect_frame_transforms(frame, &mut self.baseline_transforms);
        self.prev_transforms.clear();
        self.prev_camera = None;
        self.baseline_camera = Some(camera);
        self.baseline_time = Some(time);
        self.baseline_scene_rev = scene_rev;
        self.baseline_cam_rev = cam_rev;
        self.motion_dt = 0.0;
        self.has_explicit_baseline = true;
    }

    /// 每帧调用：当场景或相机相对当前基准变化时，把旧基准翻转为 `prev_*` 并记录新基准；渐进累积期间保持不变
    pub(crate) fn advance(
        &mut self,
        frame: &FrameData,
        camera: Camera3D,
        scene_rev: u64,
        cam_rev: u64,
        time: f32,
        shutter_enabled: bool,
    ) {
        if !shutter_enabled && !self.has_explicit_baseline {
            return;
        }
        if self.baseline_camera.is_none() {
            collect_frame_transforms(frame, &mut self.baseline_transforms);
            self.prev_transforms = self.baseline_transforms.clone();
            self.prev_camera = Some(camera);
            self.baseline_camera = Some(camera);
            self.baseline_time = Some(time);
            self.baseline_scene_rev = scene_rev;
            self.baseline_cam_rev = cam_rev;
            self.motion_dt = 0.0;
            return;
        }
        if scene_rev != self.baseline_scene_rev || cam_rev != self.baseline_cam_rev {
            std::mem::swap(&mut self.prev_transforms, &mut self.baseline_transforms);
            collect_frame_transforms(frame, &mut self.baseline_transforms);
            self.prev_camera = self.baseline_camera;
            self.baseline_camera = Some(camera);
            self.motion_dt = self.baseline_time.map_or(0.0, |t0| (time - t0).max(0.0));
            self.baseline_time = Some(time);
            self.baseline_scene_rev = scene_rev;
            self.baseline_cam_rev = cam_rev;
            self.motion_gen = self.motion_gen.wrapping_add(1).max(1);
        }
    }
}

fn collect_frame_transforms(frame: &FrameData, dst: &mut HashMap<(NodeId, u32), Mat4>) {
    dst.clear();
    for node in &frame.nodes {
        if node.mesh.is_none() && node.lods.is_empty() {
            continue;
        }
        if node.instances.is_empty() {
            dst.insert((node.id, 0), node.world);
        } else {
            for (sub, inst) in node.instances.iter().enumerate() {
                dst.insert((node.id, sub as u32), node.world * inst.transform.to_mat4());
            }
        }
    }
    for batch in &frame.instance_batches {
        let synth_node = NodeId(batch.id.0 | crate::scene::INSTANCE_BATCH_ID_BIT);
        for (sub, tf) in batch.transforms.iter().enumerate() {
            dst.insert((synth_node, sub as u32), tf.to_mat4());
        }
    }
}

/// 触发渐进累积重置的状态签名（不含 `denoise` / 自定义降噪器，保证开关降噪不改动累积缓冲）
#[derive(Clone, Copy, PartialEq, Eq)]
struct AccumKey {
    cam_rev: u64,
    scene_rev: u64,
    env_version: u64,
    size: [u32; 2],
    max_bounces: u32,
    clamp_indirect_bits: u32,
    origin_bits: [u64; 3],
    lens_radius_bits: u32,
    focus_dist_bits: u32,
    motion_span_bits: u32,
    motion_gen: u64,
    noise_threshold_bits: u32,
    debug_bits: u32,
    deform_time_bits: u32,
}

/// 每帧传给 [`PathTracer::encode_frame`] 的只读输入
pub(crate) struct PathTraceFrameInput<'a> {
    pub(crate) prepare_only: bool,
    pub(crate) frame: &'a FrameData,
    pub(crate) time: f32,
    pub(crate) camera: Camera3D,
    pub(crate) cam_rev: u64,
    pub(crate) view_proj: Mat4,
    pub(crate) inv_view_proj: Mat4,
    pub(crate) aspect: f32,
    /// 本帧路径追踪实际执行分辨率（相机移动预览时为降采样尺寸，静止时为全分辨率）
    pub(crate) size: [u32; 2],
    /// 本帧是否处于相机移动降分辨率预览模式（每帧清零只跑当帧并降噪放大显示）
    pub(crate) is_preview: bool,
    pub(crate) options: &'a PathTraceOptions,
    pub(crate) motion: &'a MotionState,
    pub(crate) debug_flags: PathTraceDebugFlags,
    pub(crate) gpu_meshes: &'a HashMap<crate::MeshId, crate::renderer::GpuMesh>,
    pub(crate) gpu_materials: &'a HashMap<MaterialId, GpuMaterial>,
    pub(crate) gpu_textures: &'a HashMap<TextureId, GpuTexture>,
    pub(crate) default_white_view: &'a wgpu::TextureView,
    pub(crate) ibl: &'a IblResources,
    pub(crate) ui_textures_changed: bool,
    pub(crate) force_reset: bool,
    pub(crate) offscreen_mode: bool,
    pub(crate) last_frame_dt: f32,
    pub(crate) wake_handle: Option<GpuSurfaceHandle>,
}

/// 路径追踪单帧调度结果
#[derive(Clone, Copy, Debug)]
pub(crate) enum PathTraceOutcome {
    /// 已准备好场景、加速结构与管线，未累积样本。
    Prepared,
    /// 软件求交后台线程仍在构建静态网格包围盒树，本帧暂由光栅渲染显示
    BuildingBvh,
    /// 已完成本帧路径追踪（及可选降噪）编码，可由 `draw_blit` 写进主渲染目标
    Rendered {
        accumulated: u32,
        target: u32,
        hardware: bool,
        converged_ratio: f32,
        avg_samples: f32,
        all_converged: bool,
    },
}

/// 路径追踪器（支持硬件光线查询与软件 BVH 双后端；与混合光追共用 [`SharedRtAccel`] 的几何池与硬件加速结构）
pub(crate) struct PathTracer {
    hardware_rt: bool,
    frame_bgl: wgpu::BindGroupLayout,
    scene_bgl: wgpu::BindGroupLayout,
    /// 按需编译缓存的计算管线（按运动模糊/体积/次表面特性位拼接 WGSL，未启用特性时零着色器开销）
    compute_pipelines: HashMap<PtShaderFeatures, wgpu::ComputePipeline>,
    blit_bgl: wgpu::BindGroupLayout,
    blit_pipeline: wgpu::RenderPipeline,
    blit_sample_count: u32,
    blit_sampler: wgpu::Sampler,
    blit_uniform_buf: wgpu::Buffer,
    uniform_buf: wgpu::Buffer,
    adaptive_bgl: wgpu::BindGroupLayout,
    adaptive_pipeline: wgpu::ComputePipeline,
    adaptive_param_buf: wgpu::Buffer,
    adaptive_stats_buf: wgpu::Buffer,
    adaptive_readback: [AdaptiveReadbackSlot; 2],
    sw_bvh: Option<SoftwareBvhState>,
    light_accel: LightAccelData,
    last_light_sync_rev: u64,
    last_pool_gen: u64,
    last_accel_bind_gen: u64,
    default_denoiser: AtrousDenoiser,
    targets: Option<PtTargets>,
    frame_bgs: Option<[[wgpu::BindGroup; 2]; 2]>,
    scene_bg: Option<wgpu::BindGroup>,
    accum_ping: usize,
    tile_ping: usize,
    accum_key: Option<AccumKey>,
    accum_gen: u64,
    accumulated: u32,
    auto_spp: u32,
    show_denoised: bool,
    last_denoise_sig: Option<(u32, [u32; 2], usize, u32)>,
    adaptive_enabled: bool,
    converged_ratio: f32,
    avg_samples: f32,
    all_tiles_converged: bool,
}

struct PtTargets {
    size: [u32; 2],
    tiles: [u32; 2],
    _accum: [wgpu::Texture; 2],
    accum_array_views: [wgpu::TextureView; 2],
    accum_moments_views: [wgpu::TextureView; 2],
    _gbuf_rgba16: wgpu::Texture,
    gbuf_array_view: wgpu::TextureView,
    color_view: wgpu::TextureView,
    normal_view: wgpu::TextureView,
    albedo_view: wgpu::TextureView,
    _depth: wgpu::Texture,
    depth_view: wgpu::TextureView,
    _denoised_hdr: wgpu::Texture,
    denoised_view: wgpu::TextureView,
    tile_state_tex: [wgpu::Texture; 2],
    tile_state_views: [wgpu::TextureView; 2],
    adaptive_bgs: [[wgpu::BindGroup; 2]; 2],
    blit_bg_raw: wgpu::BindGroup,
    blit_bg_denoised: wgpu::BindGroup,
}

/// 加速结构同步的结果
struct AccelSync {
    rebind: bool,
    instances_rebuilt: bool,
    /// 运动实例（硬件）或整个场景（软件）的 BVH 根
    tlas_bvh_root: u32,
}

/// 一帧路径追踪定下来的参数
struct TraceParams {
    size: [u32; 2],
    target_samples: u32,
    lens_radius: f32,
    focus_dist: f32,
    prev_camera: Camera3D,
    camera_has_motion: bool,
    /// 快门占帧间隔的比例；什么都没动时是 0
    motion_span: f32,
    fog_active: bool,
    has_volume_mats: bool,
    tlas_bvh_root: u32,
    /// 自适应采样的噪声阈值，0 表示不开
    adaptive_threshold: f32,
    features: PtShaderFeatures,
}

/// 决定累积还能不能接着用的键
fn accum_key(rt: &SharedRtAccel, input: &PathTraceFrameInput<'_>, trace: &TraceParams) -> AccumKey {
    let any_custom_vertex = input.frame.nodes.iter().any(|n| {
        rt.pool.anim_slices.contains_key(&n.id)
            && input
                .gpu_materials
                .get(&n.mat)
                .and_then(|m| m.cached.shader)
                .and_then(|sid| input.frame.shaders.get(&sid))
                .is_some_and(|(_, _, hv)| *hv)
    });
    AccumKey {
        cam_rev: input.cam_rev,
        scene_rev: input.frame.revision,
        env_version: input.frame.env_version,
        size: trace.size,
        max_bounces: input.options.max_bounces,
        clamp_indirect_bits: input.options.clamp_indirect.to_bits(),
        origin_bits: [input.frame.origin.x.to_bits(), input.frame.origin.y.to_bits(), input.frame.origin.z.to_bits()],
        lens_radius_bits: trace.lens_radius.to_bits(),
        focus_dist_bits: trace.focus_dist.to_bits(),
        motion_span_bits: trace.motion_span.to_bits(),
        motion_gen: if trace.motion_span > 0.0 { input.motion.motion_gen } else { 0 },
        noise_threshold_bits: trace.adaptive_threshold.to_bits(),
        debug_bits: input.debug_flags.bits(),
        deform_time_bits: if any_custom_vertex { input.time.to_bits() } else { 0 },
    }
}

impl PathTracer {
    /// 按需初始化路径追踪管线、布局与初始占位资源（共享 `rt` 中的几何池与硬件加速结构）
    pub(crate) fn new(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        sample_count: u32,
        depth_format: wgpu::TextureFormat,
        rt: &SharedRtAccel,
    ) -> Self {
        let hardware_rt = rt.is_hardware();
        let frame_bgl = create_frame_bgl(device);
        let scene_bgl = create_scene_bgl(device, hardware_rt);

        let blit_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("scene3d.pt_blit_bgl"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: false },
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
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: NonZeroU64::new(BLIT_UNIFORM_SIZE),
                    },
                    count: None,
                },
            ],
        });
        let blit_pipeline = create_blit_pipeline(device, &blit_bgl, sample_count, depth_format);
        let blit_sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("scene3d.pt_blit_sampler"),
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        let blit_uniform_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("scene3d.pt_blit_uniform"),
            size: BLIT_UNIFORM_SIZE,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        let uniform_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("scene3d.pt_uniform"),
            size: PT_UNIFORM_SIZE,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        let adaptive_bgl = create_adaptive_bgl(device);
        let adaptive_pipeline = create_adaptive_pipeline(device, &adaptive_bgl);
        let adaptive_param_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("scene3d.pt_adaptive_params"),
            size: ADAPTIVE_PARAM_SIZE,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let adaptive_stats_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("scene3d.pt_adaptive_stats"),
            size: ADAPTIVE_STATS_SIZE,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::COPY_SRC,
            mapped_at_creation: false,
        });
        let adaptive_readback = [
            AdaptiveReadbackSlot::new(device, "scene3d.pt_adaptive_rb0"),
            AdaptiveReadbackSlot::new(device, "scene3d.pt_adaptive_rb1"),
        ];

        let sw_bvh = (!hardware_rt).then(|| SoftwareBvhState::new(device, queue));
        let light_accel = LightAccelData::new(device, queue);

        Self {
            hardware_rt,
            frame_bgl,
            scene_bgl,
            compute_pipelines: HashMap::new(),
            blit_bgl,
            blit_pipeline,
            blit_sample_count: sample_count,
            blit_sampler,
            blit_uniform_buf,
            uniform_buf,
            adaptive_bgl,
            adaptive_pipeline,
            adaptive_param_buf,
            adaptive_stats_buf,
            adaptive_readback,
            sw_bvh,
            light_accel,
            last_light_sync_rev: u64::MAX,
            last_pool_gen: u64::MAX,
            last_accel_bind_gen: u64::MAX,
            default_denoiser: AtrousDenoiser::new(),
            targets: None,
            frame_bgs: None,
            scene_bg: None,
            accum_ping: 0,
            tile_ping: 0,
            accum_key: None,
            accum_gen: 1,
            accumulated: 0,
            auto_spp: 2,
            show_denoised: false,
            last_denoise_sig: None,
            adaptive_enabled: false,
            converged_ratio: 0.0,
            avg_samples: 0.0,
            all_tiles_converged: false,
        }
    }

    /// 切换抗锯齿采样数后按需重建路径追踪全屏合成管线
    pub(crate) fn ensure_blit_sample_count(&mut self, device: &wgpu::Device, sample_count: u32, depth_format: wgpu::TextureFormat) {
        if self.blit_sample_count != sample_count {
            self.blit_pipeline = create_blit_pipeline(device, &self.blit_bgl, sample_count, depth_format);
            self.blit_sample_count = sample_count;
        }
    }

    pub(crate) fn is_hardware(&self) -> bool {
        self.hardware_rt
    }

    /// 推进并读取已提交的自适应采样块统计回读缓冲（`blocking = true` 供离屏每轮同步收敛判定，`false` 供视口零阻塞异步更新）
    pub(crate) fn poll_adaptive_readback(&mut self, device: &wgpu::Device, blocking: bool) -> (f32, f32, bool) {
        let mut started_any = false;
        for slot in &mut self.adaptive_readback {
            if slot.phase == ReadbackPhase::CopiedPendingMap {
                slot.ready.store(false, Ordering::Release);
                slot.ok.store(false, Ordering::Release);
                let ready = Arc::clone(&slot.ready);
                let ok = Arc::clone(&slot.ok);
                slot.buf.slice(..).map_async(wgpu::MapMode::Read, move |res| {
                    ok.store(res.is_ok(), Ordering::Release);
                    ready.store(true, Ordering::Release);
                });
                slot.phase = ReadbackPhase::Mapping;
                started_any = true;
            }
        }
        let any_mapping = started_any || self.adaptive_readback.iter().any(|s| s.phase == ReadbackPhase::Mapping);
        if any_mapping {
            let _ = device.poll(if blocking { wgpu::PollType::wait_indefinitely() } else { wgpu::PollType::Poll });
        }
        for slot in &mut self.adaptive_readback {
            if slot.phase == ReadbackPhase::Mapping && slot.ready.load(Ordering::Acquire) {
                if slot.ok.load(Ordering::Acquire) {
                    if slot.accum_gen == self.accum_gen
                        && slot.total_tiles > 0
                        && let Ok(mapped) = slot.buf.slice(..).get_mapped_range()
                    {
                        let converged_tiles = u32::from_ne_bytes([mapped[0], mapped[1], mapped[2], mapped[3]]);
                        let total_tile_samples = u32::from_ne_bytes([mapped[4], mapped[5], mapped[6], mapped[7]]);
                        drop(mapped);
                        let denom = slot.total_tiles as f32;
                        self.converged_ratio = (converged_tiles as f32 / denom).clamp(0.0, 1.0);
                        self.avg_samples = total_tile_samples as f32 / denom;
                        self.all_tiles_converged = converged_tiles >= slot.total_tiles;
                    }
                    slot.buf.unmap();
                }
                slot.phase = ReadbackPhase::Idle;
            }
        }
        (self.converged_ratio, self.avg_samples, self.all_tiles_converged)
    }

    fn reset_tile_state(&mut self, queue: &wgpu::Queue) {
        self.accum_gen = self.accum_gen.wrapping_add(1).max(1);
        self.tile_ping = 0;
        self.converged_ratio = 0.0;
        self.avg_samples = 0.0;
        self.all_tiles_converged = false;
        if let Some(targets) = &self.targets {
            let [tx, ty] = targets.tiles;
            let zeros = vec![0u8; (tx * ty * 4) as usize];
            let extent = wgpu::Extent3d { width: tx, height: ty, depth_or_array_layers: 1 };
            let layout = wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(tx * 4),
                rows_per_image: Some(ty),
            };
            for tex in &targets.tile_state_tex {
                queue.write_texture(tex.as_image_copy(), &zeros, layout, extent);
            }
        }
    }

    /// 同步几何池、场景数据、动画变形与加速结构，并在未收敛时编码路径追踪计算通道与显示前降噪
    pub(crate) fn encode_frame(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        rt: &mut SharedRtAccel,
        input: &PathTraceFrameInput<'_>,
        timer: &mut crate::renderer::gpu_timer::FramePassRecorder<'_>,
    ) -> PathTraceOutcome {
        let size = [input.size[0].max(1), input.size[1].max(1)];
        let target_samples = input.options.target_samples.max(1);

        // 同步共享几何池、材质、贴图绑定数组与环境 CDF
        let (pool_rebuilt, data_sync, tex_bgl_rebuilt) = rt.sync_pool_and_data(
            device,
            queue,
            encoder,
            input.gpu_meshes,
            input.frame,
            input.gpu_materials,
            input.gpu_textures,
            input.default_white_view,
            input.ui_textures_changed,
        );
        if tex_bgl_rebuilt {
            self.compute_pipelines.clear();
        }

        let shutter_active = input.options.shutter > 1e-6 && !input.is_preview;
        let Some(accel) = self.sync_accel(device, queue, encoder, rt, input, shutter_active) else {
            return PathTraceOutcome::BuildingBvh;
        };
        let light_rebind = self.sync_lights(device, queue, rt, input, accel.instances_rebuilt);

        // 先推进异步自适应回读，再按尺寸重建累积、辅助图与降噪输出目标
        self.poll_adaptive_readback(device, false);
        let targets_rebuilt = self.ensure_targets(device, size);
        self.ensure_bind_groups(
            device,
            rt,
            input,
            targets_rebuilt || data_sync.rebind_frame,
            pool_rebuilt || data_sync.rebind_scene || accel.rebind || light_rebind,
        );
        self.write_blit_uniform(queue, input.camera);

        let trace = self.resolve_trace(rt, input, size, target_samples, shutter_active, accel.tlas_bvh_root);
        self.ensure_pipeline(device, rt, trace.features);
        if input.prepare_only {
            if shutter_active {
                self.ensure_pipeline(device, rt, PtShaderFeatures { motion: true, ..trace.features });
            }
            if input.options.denoise {
                self.default_denoiser.prepare(device, size);
            }
            return PathTraceOutcome::Prepared;
        }

        let adaptive_on = trace.adaptive_threshold > 0.0;
        self.adaptive_enabled = adaptive_on;
        self.reset_stale_accumulation(queue, rt, input, &trace, targets_rebuilt);

        // 未收敛且未达目标样本数时派发本帧路径追踪计算通道
        let need_trace =
            input.is_preview || (self.accumulated < target_samples && (!adaptive_on || !self.all_tiles_converged));
        if need_trace {
            let prev_samples = self.accumulated;
            self.encode_trace(queue, encoder, rt, input, &trace, timer);
            // 开启自适应采样时，每隔 16 个样本（以及达到目标样本上限时）按 8×8 块统计相对标准误差并标记收敛块
            let crossed_check = (prev_samples / ADAPTIVE_CHECK_INTERVAL) < (self.accumulated / ADAPTIVE_CHECK_INTERVAL)
                || self.accumulated >= target_samples;
            if adaptive_on && crossed_check {
                self.encode_adaptive_check(queue, encoder, &trace, timer);
            }
        }

        // 显示前降噪（不改动累积缓冲；仅在开启 denoise 且结果有更新或降噪参数/降噪器切换时执行）
        self.show_denoised = input.options.denoise && self.accumulated > 0;
        if self.show_denoised {
            self.encode_denoise(device, queue, encoder, input.options, size, need_trace);
        }

        let (converged_ratio, avg_samples, all_converged) = if adaptive_on {
            let avg = if self.avg_samples > 0.0 { self.avg_samples } else { self.accumulated as f32 };
            (self.converged_ratio, avg, self.all_tiles_converged || self.accumulated >= target_samples)
        } else {
            let done = !input.is_preview && self.accumulated >= target_samples;
            (if done { 1.0 } else { 0.0 }, self.accumulated as f32, done)
        };
        PathTraceOutcome::Rendered {
            accumulated: self.accumulated,
            target: target_samples,
            hardware: self.hardware_rt,
            converged_ratio,
            avg_samples,
            all_converged,
        }
    }

    /// 动画变形，同步软件 BVH 或硬件 BLAS/TLAS；软件 BVH 还在后台构建时是 `None`（交互视口不等它，先显示光栅画面）
    fn sync_accel(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        rt: &mut SharedRtAccel,
        input: &PathTraceFrameInput<'_>,
        shutter_active: bool,
    ) -> Option<AccelSync> {
        let mut sync = AccelSync { rebind: false, instances_rebuilt: false, tlas_bvh_root: u32::MAX };
        if let Some(sw) = self.sw_bvh.as_mut() {
            match sw.sync(
                device,
                queue,
                &rt.pool,
                input.frame,
                input.gpu_materials,
                &rt.scene_data.mat_indices,
                input.offscreen_mode,
                input.wake_handle.clone(),
                shutter_active,
                input.motion.motion_gen,
                &input.motion.prev_transforms,
            ) {
                SwBvhStatus::Building => return None,
                SwBvhStatus::Ready { rebind, instances_rebuilt } => {
                    sync.rebind = rebind;
                    sync.instances_rebuilt = instances_rebuilt;
                    sync.tlas_bvh_root = sw.tlas_root;
                }
            }
        }
        if rt.hw_accel.is_some() {
            let (rebind, instances_rebuilt) = rt.sync_hardware_accel(
                device,
                queue,
                encoder,
                input.frame,
                input.gpu_materials,
                input.time,
                shutter_active,
                input.motion.motion_gen,
                &input.motion.prev_transforms,
            );
            sync.rebind |= rebind;
            sync.instances_rebuilt |= instances_rebuilt;
            if let Some(hw) = rt.hw_accel.as_ref() {
                sync.tlas_bvh_root = hw.motion_tlas_root;
            }
        } else {
            // 软件模式只运行变形
            let _ = rt.deform.encode(device, queue, encoder, &rt.pool, input.frame, input.gpu_materials, input.time);
        }
        Some(sync)
    }

    /// 同步大量局部光源的 Light BVH 与自发光三角形采样表。返回要不要重建绑定组
    fn sync_lights(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        rt: &SharedRtAccel,
        input: &PathTraceFrameInput<'_>,
        instances_rebuilt: bool,
    ) -> bool {
        if self.last_light_sync_rev == input.frame.revision && !instances_rebuilt {
            return false;
        }
        self.last_light_sync_rev = input.frame.revision;
        let emissive_instances = match rt.hw_accel.as_ref() {
            Some(hw) => hw.emissive_instances.as_slice(),
            None => self.sw_bvh.as_ref().expect("软件模式应持有 SoftwareBvhState").emissive_instances.as_slice(),
        };
        self.light_accel.sync(
            device,
            queue,
            &input.frame.point_lights,
            &input.frame.spot_lights,
            emissive_instances,
            input.gpu_materials,
            &input.frame.mesh_data,
        )
    }

    /// 按需重建 `@group(0)` 与 `@group(1)` 绑定组
    fn ensure_bind_groups(
        &mut self,
        device: &wgpu::Device,
        rt: &SharedRtAccel,
        input: &PathTraceFrameInput<'_>,
        rebind_frame: bool,
        rebind_scene: bool,
    ) {
        if (rebind_frame || self.frame_bgs.is_none())
            && let Some(targets) = &self.targets
        {
            self.frame_bgs = Some(build_frame_bgs(device, &self.frame_bgl, &self.uniform_buf, targets, input.ibl, &rt.scene_data));
        }
        let accel_bind_gen = rt.hw_accel.as_ref().map_or(0, |h| h.bind_generation);
        let shared_changed = self.last_pool_gen != rt.pool.generation || self.last_accel_bind_gen != accel_bind_gen;
        if rebind_scene || shared_changed || self.scene_bg.is_none() {
            self.last_pool_gen = rt.pool.generation;
            self.last_accel_bind_gen = accel_bind_gen;
            self.scene_bg = Some(build_scene_bg(
                device,
                &self.scene_bgl,
                rt.hw_accel.as_ref(),
                self.sw_bvh.as_ref(),
                &rt.pool,
                &rt.scene_data,
                &self.light_accel,
            ));
        }
    }

    /// 更新合成通道投影参数（供线性深度换算回 Reversed-Z）
    fn write_blit_uniform(&self, queue: &wgpu::Queue, camera: Camera3D) {
        let (near, far, is_ortho) = match camera.projection {
            Projection3D::Perspective { near, .. } => (near, 0.0_f32, 0.0_f32),
            Projection3D::Orthographic { near, far, .. } => (near, far, 1.0_f32),
        };
        let mut blit_bytes = [0u8; BLIT_UNIFORM_SIZE as usize];
        for (i, f) in [near, far, is_ortho, 0.0_f32].into_iter().enumerate() {
            blit_bytes[i * 4..(i + 1) * 4].copy_from_slice(&f.to_ne_bytes());
        }
        queue.write_buffer(&self.blit_uniform_buf, 0, &blit_bytes);
    }

    /// 定下这一帧怎么追：快门、镜头、着色器特性、自适应阈值
    fn resolve_trace(
        &self,
        rt: &SharedRtAccel,
        input: &PathTraceFrameInput<'_>,
        size: [u32; 2],
        target_samples: u32,
        shutter_active: bool,
        tlas_bvh_root: u32,
    ) -> TraceParams {
        let (has_volume_mats, has_sss_mats, has_moving_insts) = match rt.hw_accel.as_ref() {
            Some(hw) => (hw.has_volume_materials, hw.has_sss_materials, hw.has_moving_instances),
            None => {
                let sw = self.sw_bvh.as_ref().expect("软件模式应持有 SoftwareBvhState");
                (sw.has_volume_materials, sw.has_sss_materials, sw.has_moving_instances)
            }
        };
        // 快门区间有效比例：关了快门为 0；有帧间隔时按 min(shutter / dt, 1)，同时间戳回退 1.0
        let motion_span = if !shutter_active {
            0.0
        } else if input.motion.motion_dt > 1e-5 {
            (input.options.shutter / input.motion.motion_dt).clamp(0.0, 1.0)
        } else {
            1.0
        };
        // 景深薄透镜参数与相机运动状态（用于累积重置键与着色器特性位）
        let (lens_radius, focus_dist) = resolve_dof_lens(input.camera, size, input.options, &input.frame.environment);
        let prev_camera = input.motion.prev_camera.unwrap_or(input.camera);
        let camera_has_motion = shutter_active && cameras_differ(prev_camera, input.camera);
        let motion_span = if camera_has_motion || has_moving_insts { motion_span } else { 0.0 };
        let fog_active = input.frame.environment.fog.enabled && input.frame.environment.fog.density > 1e-6;
        TraceParams {
            size,
            target_samples,
            lens_radius,
            focus_dist,
            prev_camera,
            camera_has_motion,
            motion_span,
            fog_active,
            has_volume_mats,
            tlas_bvh_root,
            adaptive_threshold: if !input.is_preview && input.options.noise_threshold.is_finite() {
                input.options.noise_threshold.max(0.0)
            } else {
                0.0
            },
            features: PtShaderFeatures {
                motion: motion_span > 0.0,
                volume: has_volume_mats || fog_active,
                sss: has_sss_mats,
                glass: input.gpu_materials.values().any(|m| m.cached.transmission > 0.001),
            },
        }
    }

    /// 共享同一个特性键和纹理布局。预热阶段不会改变随机序列、累积计数或调用外部降噪器
    fn ensure_pipeline(&mut self, device: &wgpu::Device, rt: &SharedRtAccel, features: PtShaderFeatures) {
        self.compute_pipelines.entry(features).or_insert_with(|| {
            compile_compute_pipeline(device, self.hardware_rt, rt.supports_binding_array, features,
                &self.frame_bgl, &self.scene_bgl, &rt.tex_bgl)
        });
    }

    /// 检查累积重置条件（相机移动预览模式每帧清零；静止模式仅在相机/场景/环境/尺寸/光学参数变化时重置）
    fn reset_stale_accumulation(
        &mut self,
        queue: &wgpu::Queue,
        rt: &SharedRtAccel,
        input: &PathTraceFrameInput<'_>,
        trace: &TraceParams,
        targets_rebuilt: bool,
    ) {
        let key = if input.is_preview {
            None
        } else {
            let key = accum_key(rt, input, trace);
            let stale = targets_rebuilt
                || input.force_reset
                || input.ui_textures_changed
                || self.accum_key != Some(key)
                || trace.target_samples < self.accumulated;
            if !stale {
                return;
            }
            Some(key)
        };
        self.accum_key = key;
        self.accumulated = 0;
        self.accum_ping = 0;
        self.last_denoise_sig = None;
        self.reset_tile_state(queue);
    }

    /// 这一帧每个像素追几条
    fn samples_this_frame(&mut self, input: &PathTraceFrameInput<'_>, target_samples: u32) -> u32 {
        if input.is_preview {
            return 1;
        }
        let prev_samples = self.accumulated;
        let remaining = target_samples - prev_samples;
        if input.options.samples_per_frame > 0 {
            input.options.samples_per_frame.clamp(1, 16)
        } else if input.offscreen_mode {
            16
        } else if prev_samples == 0 {
            1
        } else {
            if input.last_frame_dt > 1e-4 {
                if input.last_frame_dt < 0.008 {
                    self.auto_spp = (self.auto_spp + 1).min(8);
                } else if input.last_frame_dt > 0.022 {
                    self.auto_spp = (self.auto_spp / 2).max(1);
                }
            }
            self.auto_spp
        }
        .min(remaining)
        .max(1)
    }

    fn encode_trace(
        &mut self,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        rt: &SharedRtAccel,
        input: &PathTraceFrameInput<'_>,
        trace: &TraceParams,
        timer: &mut crate::renderer::gpu_timer::FramePassRecorder<'_>,
    ) {
        let spp = self.samples_this_frame(input, trace.target_samples);
        let uniform_bytes = pack_pt_uniform(
            input.camera,
            trace.prev_camera,
            trace.camera_has_motion,
            input.aspect,
            input.view_proj,
            input.inv_view_proj,
            trace.size,
            self.accumulated,
            spp,
            input.options,
            trace.adaptive_threshold,
            trace.lens_radius,
            trace.focus_dist,
            trace.motion_span,
            &input.frame.environment,
            input.frame.directional_light,
            &self.light_accel,
            trace.has_volume_mats,
            rt.scene_data.env_has_cdf,
            trace.tlas_bvh_root,
            input.debug_flags,
            &input.frame.clip_planes,
        );
        queue.write_buffer(&self.uniform_buf, 0, &uniform_bytes);

        let pipeline = &self.compute_pipelines[&trace.features];

        if let (Some(frame_bgs), Some(scene_bg), Some(tex_bg)) =
            (&self.frame_bgs, &self.scene_bg, &rt.scene_data.tex_bind_group)
        {
            let ts = timer.compute_pass_writes("路径追踪");
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some("scene3d.pt_compute_pass"),
                timestamp_writes: ts,
            });
            pass.set_pipeline(pipeline);
            pass.set_bind_group(0, &frame_bgs[self.accum_ping][self.tile_ping], &[]);
            pass.set_bind_group(1, scene_bg, &[]);
            pass.set_bind_group(2, tex_bg, &[]);
            pass.dispatch_workgroups(trace.size[0].div_ceil(8), trace.size[1].div_ceil(8), 1);
        }

        // 写入了 accum[1 - ping]，翻转后 accum_ping 即指向最新累积结果
        self.accum_ping = 1 - self.accum_ping;
        self.accumulated = self.accumulated.saturating_add(spp);
    }

    /// 按块统计误差、标出收敛的块，结果排进回读
    fn encode_adaptive_check(
        &mut self,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        trace: &TraceParams,
        timer: &mut crate::renderer::gpu_timer::FramePassRecorder<'_>,
    ) {
        let Some(targets) = &self.targets else { return };
        let tiles = targets.tiles;
        let total_tiles = tiles[0] * tiles[1];
        let min_bg = (ADAPTIVE_CHECK_INTERVAL.min(trace.target_samples)) as f32;
        let min_fg = ((ADAPTIVE_CHECK_INTERVAL * 2).min(trace.target_samples)) as f32;
        let mut ap_bytes = [0u8; ADAPTIVE_PARAM_SIZE as usize];
        for (i, u) in [trace.size[0], trace.size[1], tiles[0], tiles[1]].into_iter().enumerate() {
            ap_bytes[i * 4..(i + 1) * 4].copy_from_slice(&u.to_ne_bytes());
        }
        let fog_f = if trace.fog_active { 1.0_f32 } else { 0.0_f32 };
        for (i, f) in [trace.adaptive_threshold, min_bg, min_fg, fog_f].into_iter().enumerate() {
            ap_bytes[16 + i * 4..16 + (i + 1) * 4].copy_from_slice(&f.to_ne_bytes());
        }
        queue.write_buffer(&self.adaptive_param_buf, 0, &ap_bytes);
        encoder.clear_buffer(&self.adaptive_stats_buf, 0, None);
        {
            let ts = timer.compute_pass_writes("路径追踪");
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some("scene3d.pt_adaptive_check_pass"),
                timestamp_writes: ts,
            });
            pass.set_pipeline(&self.adaptive_pipeline);
            pass.set_bind_group(0, &targets.adaptive_bgs[self.accum_ping][self.tile_ping], &[]);
            pass.dispatch_workgroups(tiles[0], tiles[1], 1);
        }
        self.tile_ping = 1 - self.tile_ping;
        if let Some(slot) = self.adaptive_readback.iter_mut().find(|s| s.phase == ReadbackPhase::Idle) {
            encoder.copy_buffer_to_buffer(&self.adaptive_stats_buf, 0, &slot.buf, 0, ADAPTIVE_STATS_SIZE);
            slot.phase = ReadbackPhase::CopiedPendingMap;
            slot.accum_gen = self.accum_gen;
            slot.total_tiles = total_tiles;
        }
    }

    fn encode_denoise(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        options: &PathTraceOptions,
        size: [u32; 2],
        did_trace: bool,
    ) {
        let custom_ptr = options.custom_denoiser.as_ref().map_or(0usize, |d| Arc::as_ptr(d) as *const () as usize);
        let denoise_thr = if options.denoise_threshold.is_finite() {
            options.denoise_threshold.max(0.0)
        } else {
            0.015
        };
        let sig = (self.accumulated, size, custom_ptr, denoise_thr.to_bits());
        if (did_trace || self.last_denoise_sig != Some(sig))
            && let Some(targets) = &self.targets
        {
            let mut dcx = DenoiseContext {
                device,
                queue,
                encoder,
                color_view: &targets.color_view,
                normal_view: &targets.normal_view,
                depth_view: &targets.depth_view,
                albedo_view: &targets.albedo_view,
                output_view: &targets.denoised_view,
                size,
                samples: self.accumulated,
                moments_view: &targets.accum_moments_views[self.accum_ping],
                denoise_threshold: denoise_thr,
            };
            if let Some(custom) = &options.custom_denoiser {
                crate::lock(custom).denoise(&mut dcx);
            } else {
                self.default_denoiser.denoise(&mut dcx);
            }
            self.last_denoise_sig = Some(sig);
        }
    }

    pub(crate) fn is_adaptive_enabled(&self) -> bool {
        self.adaptive_enabled
    }

    pub(crate) fn accumulated_samples(&self) -> u32 {
        self.accumulated
    }

    /// 在主 HDR 渲染通道开头画全屏三角形，把路径追踪的显示 HDR 颜色（必要时双线性放大）与反向深度写进主目标
    pub(crate) fn draw_blit<'a>(&'a self, pass: &mut wgpu::RenderPass<'a>) {
        let Some(targets) = &self.targets else { return };
        pass.set_pipeline(&self.blit_pipeline);
        let bg = if self.show_denoised { &targets.blit_bg_denoised } else { &targets.blit_bg_raw };
        pass.set_bind_group(0, bg, &[]);
        pass.draw(0..3, 0..1);
    }

    fn ensure_targets(&mut self, device: &wgpu::Device, size: [u32; 2]) -> bool {
        if self.targets.as_ref().is_some_and(|t| t.size == size) {
            return false;
        }
        let make_accum = |label| {
            let tex = device.create_texture(&wgpu::TextureDescriptor {
                label: Some(label),
                size: wgpu::Extent3d { width: size[0], height: size[1], depth_or_array_layers: 4 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Rgba32Float,
                usage: wgpu::TextureUsages::STORAGE_BINDING | wgpu::TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
            });
            let array_view = tex.create_view(&wgpu::TextureViewDescriptor {
                dimension: Some(wgpu::TextureViewDimension::D2Array),
                base_array_layer: 0,
                array_layer_count: Some(4),
                ..Default::default()
            });
            let moments_view = tex.create_view(&wgpu::TextureViewDescriptor {
                dimension: Some(wgpu::TextureViewDimension::D2),
                base_array_layer: 1,
                array_layer_count: Some(1),
                ..Default::default()
            });
            (tex, array_view, moments_view)
        };
        let (a0, av0, mv0) = make_accum("scene3d.pt_accum_0");
        let (a1, av1, mv1) = make_accum("scene3d.pt_accum_1");

        // 3 层 Rgba16Float 数组（层 0 = 原始 HDR 颜色，层 1 = 世界法线，层 2 = 反照率），
        // 计算着色器里只占 1 个存储纹理槽位，对外分别暴露标准 2D TextureView
        let gbuf_rgba16 = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("scene3d.pt_gbuf_rgba16"),
            size: wgpu::Extent3d { width: size[0], height: size[1], depth_or_array_layers: 3 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: HDR_FORMAT,
            usage: wgpu::TextureUsages::STORAGE_BINDING | wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let gbuf_array_view = gbuf_rgba16.create_view(&wgpu::TextureViewDescriptor {
            dimension: Some(wgpu::TextureViewDimension::D2Array),
            base_array_layer: 0,
            array_layer_count: Some(3),
            ..Default::default()
        });
        let make_layer_2d = |layer: u32| {
            gbuf_rgba16.create_view(&wgpu::TextureViewDescriptor {
                dimension: Some(wgpu::TextureViewDimension::D2),
                base_array_layer: layer,
                array_layer_count: Some(1),
                ..Default::default()
            })
        };
        let color_view = make_layer_2d(0);
        let normal_view = make_layer_2d(1);
        let albedo_view = make_layer_2d(2);

        let depth = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("scene3d.pt_linear_depth"),
            size: wgpu::Extent3d { width: size[0], height: size[1], depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::R32Float,
            usage: wgpu::TextureUsages::STORAGE_BINDING | wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let depth_view = depth.create_view(&wgpu::TextureViewDescriptor::default());

        let denoised_hdr = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("scene3d.pt_denoised_hdr"),
            size: wgpu::Extent3d { width: size[0], height: size[1], depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: HDR_FORMAT,
            usage: wgpu::TextureUsages::STORAGE_BINDING
                | wgpu::TextureUsages::TEXTURE_BINDING
                | wgpu::TextureUsages::COPY_DST
                | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let denoised_view = denoised_hdr.create_view(&wgpu::TextureViewDescriptor::default());

        let make_blit_bg = |label, hdr_v: &wgpu::TextureView| {
            device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some(label),
                layout: &self.blit_bgl,
                entries: &[
                    wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(hdr_v) },
                    wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(&depth_view) },
                    wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::Sampler(&self.blit_sampler) },
                    wgpu::BindGroupEntry { binding: 3, resource: self.blit_uniform_buf.as_entire_binding() },
                ],
            })
        };
        let blit_bg_raw = make_blit_bg("scene3d.pt_blit_bg_raw", &color_view);
        let blit_bg_denoised = make_blit_bg("scene3d.pt_blit_bg_denoised", &denoised_view);

        let tiles = [size[0].div_ceil(8).max(1), size[1].div_ceil(8).max(1)];
        let make_tile_tex = |label| {
            let tex = device.create_texture(&wgpu::TextureDescriptor {
                label: Some(label),
                size: wgpu::Extent3d { width: tiles[0], height: tiles[1], depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::R32Uint,
                usage: wgpu::TextureUsages::STORAGE_BINDING | wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                view_formats: &[],
            });
            let view = tex.create_view(&wgpu::TextureViewDescriptor::default());
            (tex, view)
        };
        let (ts0, tsv0) = make_tile_tex("scene3d.pt_tile_state_0");
        let (ts1, tsv1) = make_tile_tex("scene3d.pt_tile_state_1");
        let tile_state_views = [tsv0, tsv1];
        let moments_views_ref = [&mv0, &mv1];
        let adaptive_bgs: [[wgpu::BindGroup; 2]; 2] = std::array::from_fn(|acc_p| {
            std::array::from_fn(|tile_p| {
                device.create_bind_group(&wgpu::BindGroupDescriptor {
                    label: Some("scene3d.pt_adaptive_bg"),
                    layout: &self.adaptive_bgl,
                    entries: &[
                        wgpu::BindGroupEntry { binding: 0, resource: self.adaptive_param_buf.as_entire_binding() },
                        wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(moments_views_ref[acc_p]) },
                        wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::TextureView(&normal_view) },
                        wgpu::BindGroupEntry { binding: 3, resource: wgpu::BindingResource::TextureView(&tile_state_views[tile_p]) },
                        wgpu::BindGroupEntry { binding: 4, resource: wgpu::BindingResource::TextureView(&tile_state_views[1 - tile_p]) },
                        wgpu::BindGroupEntry { binding: 5, resource: self.adaptive_stats_buf.as_entire_binding() },
                    ],
                })
            })
        });

        self.targets = Some(PtTargets {
            size,
            tiles,
            _accum: [a0, a1],
            accum_array_views: [av0, av1],
            accum_moments_views: [mv0, mv1],
            _gbuf_rgba16: gbuf_rgba16,
            gbuf_array_view,
            color_view,
            normal_view,
            albedo_view,
            _depth: depth,
            depth_view,
            _denoised_hdr: denoised_hdr,
            denoised_view,
            tile_state_tex: [ts0, ts1],
            tile_state_views,
            adaptive_bgs,
            blit_bg_raw,
            blit_bg_denoised,
        });
        true
    }
}
