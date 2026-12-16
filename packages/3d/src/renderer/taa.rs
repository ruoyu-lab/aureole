//! 运动矢量与时间抗锯齿（TAA）：
//! - Halton(2, 3) 16 样本亚像素投影抖动（透视与正交投影通用）；
//! - 跨帧记录上一帧各实例世界变换、骨骼蒙皮矩阵与未抖动视图投影矩阵（仅在开启 TAA 时分配与更新，关闭时零开销）；
//! - 深度膨胀运动矢量重投影、5-tap Catmull-Rom 历史采样、深度解遮挡拒绝与色调压缩 YCoCg 方差夹取；
//! - 相机与场景静止时按 1/N 等权累积至 16 帧收敛，配合视口按需出帧在收敛后自动停帧。

use std::collections::HashMap;
use std::num::NonZeroU64;

use aureole::gpu::wgpu;

use crate::camera::Camera3D;
use crate::math::{Mat4, Vec3};
use crate::renderer::grid::HDR_FORMAT;
use crate::scene::{InstanceTransforms, InstancesId, NodeId};

/// 屏幕空间运动矢量纹理格式（R = du, G = dv，UV 空间位移 `curr_uv - prev_uv`）
pub(crate) const MOTION_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rg16Float;

/// 静止场景下时间抗锯齿收敛所需的累积帧数
pub(crate) const TAA_CONVERGE_FRAMES: u32 = 16;

/// `PrevInstanceGpu` 在 GPU 存储缓冲中的字节步长（`mat4x4<f32>` + `vec4<u32>` = 80 字节）
pub(crate) const PREV_INSTANCE_STRIDE: u64 = 80;

/// 扩展帧统一缓冲大小（`2 * mat4(128) + 4 * vec4(64) = 192` 字节）
pub(crate) const EXT_FRAME_UNIFORM_SIZE: u64 = 192;

const TAA_UNIFORM_SIZE: u64 = 32;

/// 计算 Halton 序列第 `index` 项（1-based），基为 `base`
fn halton(mut index: u32, base: u32) -> f32 {
    let mut f = 1.0_f32;
    let mut r = 0.0_f32;
    let b = base as f32;
    while index > 0 {
        f /= b;
        r += f * (index % base) as f32;
        index /= base;
    }
    r
}

/// 返回第 `frame_index` 帧的 Halton(2, 3) 亚像素偏移（范围 `[-0.5, 0.5]` 像素，周期 16）
pub(crate) fn halton_jitter(frame_index: u32) -> [f32; 2] {
    let idx = (frame_index % TAA_CONVERGE_FRAMES) + 1;
    [halton(idx, 2) - 0.5, halton(idx, 3) - 0.5]
}

/// 对投影矩阵施加亚像素屏幕抖动（左乘 NDC 平移矩阵，透视与正交投影均精确生效）。
/// 返回 `(抖动后的投影矩阵, 像素偏移 [jx, jy])`。
pub(crate) fn jitter_projection(proj: Mat4, size: [u32; 2], frame_index: u32) -> (Mat4, [f32; 2]) {
    let [jx, jy] = halton_jitter(frame_index);
    let w = size[0].max(1) as f32;
    let h = size[1].max(1) as f32;
    // 屏幕 X 向右、Y 向下；NDC X 向右、Y 向上
    let ndc_x = jx * 2.0 / w;
    let ndc_y = -jy * 2.0 / h;
    let shift = Mat4::from_translation(Vec3::new(ndc_x, ndc_y, 0.0));
    (shift * proj, [jx, jy])
}

/// 判断相机是否发生了视口切换或瞬移（需要清空 TAA 历史）
fn camera_teleported(prev: Camera3D, curr: Camera3D) -> bool {
    if std::mem::discriminant(&prev.projection) != std::mem::discriminant(&curr.projection) {
        return true;
    }
    let prev_fwd = (prev.target - prev.position).normalize_or_zero();
    let curr_fwd = (curr.target - curr.position).normalize_or_zero();
    if prev_fwd.dot(curr_fwd) < 0.75 {
        return true;
    }
    let ref_dist = (curr.target - curr.position).length().max(1.0);
    (curr.position - prev.position).length() > ref_dist * 0.75
}

/// 跨帧运动矢量与时间抗锯齿状态（仅在开启 TAA 时占用内存，关闭后清空释放）
#[derive(Default)]
pub(crate) struct MotionHistory {
    /// 上一帧每个 `(NodeId, sub_instance_index)` 的世界变换矩阵
    pub(crate) prev_transforms: HashMap<(NodeId, u32), Mat4>,
    /// 本帧正在写入的变换表（帧尾翻转为 `prev_transforms`）
    curr_transforms: HashMap<(NodeId, u32), Mat4>,
    // 独立实例批次只保留共享页表，移入视野的槽位也能取回上帧变换。
    prev_batches: HashMap<InstancesId, InstanceTransforms>,
    curr_batches: HashMap<InstancesId, InstanceTransforms>,
    /// 上一帧每个蒙皮节点的骨骼矩阵调色板
    pub(crate) prev_skins: HashMap<NodeId, Vec<Mat4>>,
    /// 本帧正在写入的蒙皮调色板（帧尾翻转为 `prev_skins`）
    curr_skins: HashMap<NodeId, Vec<Mat4>>,
    /// 上一帧未抖动的视图投影矩阵
    pub(crate) prev_view_proj: Option<Mat4>,
    /// 上一帧相机快照
    pub(crate) prev_camera: Option<Camera3D>,
    /// 上一帧时间（供自定义 `vertex(input, v)` 阶段计算上一帧物体空间位置与运动矢量）
    pub(crate) prev_time: Option<f32>,
    /// 当前 Halton 抖动帧号（单调递增）
    pub(crate) frame_index: u32,
    /// 相机与场景连续静止的帧数（`1..=TAA_CONVERGE_FRAMES`）
    pub(crate) stationary_frames: u32,
    last_scene_rev: u64,
    last_cam_rev: u64,
    last_size: [u32; 2],
    /// 历史颜色纹理是否有效（首帧、尺寸变化、模式切换或相机瞬移时为 `false`）
    pub(crate) history_valid: bool,
}

impl MotionHistory {
    /// 清空全部跨帧记录与历史标志（关闭 TAA 或切换抗锯齿模式时调用）
    pub(crate) fn clear(&mut self) {
        self.prev_transforms.clear();
        self.prev_batches.clear();
        self.curr_transforms.clear();
        self.curr_batches.clear();
        self.prev_skins.clear();
        self.curr_skins.clear();
        self.prev_view_proj = None;
        self.prev_camera = None;
        self.prev_time = None;
        self.frame_index = 0;
        self.stationary_frames = 0;
        self.last_scene_rev = 0;
        self.last_cam_rev = 0;
        self.last_size = [0, 0];
        self.history_valid = false;
    }

    /// 帧首更新历史有效性、静止累积计数与上一帧相机矩阵，返回 `(prev_view_proj, prev_camera_pos, prev_time, is_stationary)`
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn begin_frame(
        &mut self,
        camera: Camera3D,
        unjittered_view_proj: Mat4,
        size: [u32; 2],
        scene_rev: u64,
        cam_rev: u64,
        time: f32,
        force_reset: bool,
    ) -> (Mat4, Vec3, f32, bool) {
        let size_changed = self.last_size != size;
        let teleported = self.prev_camera.is_some_and(|p| camera_teleported(p, camera));
        if force_reset || size_changed || teleported || self.prev_view_proj.is_none() {
            self.history_valid = false;
            self.stationary_frames = 1;
            self.frame_index = 0;
            self.prev_transforms.clear();
            self.prev_batches.clear();
            self.prev_skins.clear();
            self.last_size = size;
            self.last_scene_rev = scene_rev;
            self.last_cam_rev = cam_rev;
            self.curr_transforms.clear();
            self.curr_batches.clear();
            self.curr_skins.clear();
            return (unjittered_view_proj, camera.position, time, false);
        }

        let stationary = scene_rev == self.last_scene_rev && cam_rev == self.last_cam_rev;
        if stationary {
            self.stationary_frames = self.stationary_frames.saturating_add(1).min(TAA_CONVERGE_FRAMES);
        } else {
            self.stationary_frames = 0;
        }
        self.last_size = size;
        self.last_scene_rev = scene_rev;
        self.last_cam_rev = cam_rev;
        self.curr_transforms.clear();
        self.curr_batches.clear();
        self.curr_skins.clear();

        let prev_vp = self.prev_view_proj.unwrap_or(unjittered_view_proj);
        let prev_pos = self.prev_camera.map_or(camera.position, |c| c.position);
        let prev_time = self.prev_time.unwrap_or(time);
        (prev_vp, prev_pos, prev_time, stationary)
    }

    pub(super) fn record_batch(&mut self, id: InstancesId, poses: &InstanceTransforms) -> Option<&InstanceTransforms> {
        self.curr_batches.insert(id, poses.clone());
        self.prev_batches.get(&id).filter(|prev| prev.len() == poses.len())
    }

    /// 记录本帧可见实例的世界矩阵（帧尾翻转为下一帧的 `prev_transforms`）
    #[inline]
    pub(crate) fn record_instance(&mut self, node: NodeId, sub_idx: u32, model: Mat4) {
        self.curr_transforms.insert((node, sub_idx), model);
    }

    /// 查询该实例上一帧的世界矩阵；新物体没有记录时返回本帧矩阵（当作静止）
    #[inline]
    pub(crate) fn prev_model(&self, node: NodeId, sub_idx: u32, curr_model: Mat4) -> Mat4 {
        self.prev_transforms.get(&(node, sub_idx)).copied().unwrap_or(curr_model)
    }

    /// 记录本帧蒙皮节点的骨骼调色板
    pub(crate) fn record_skin(&mut self, node: NodeId, palette: &[Mat4]) {
        self.curr_skins.insert(node, palette.to_vec());
    }

    /// 查询该蒙皮节点上一帧的骨骼调色板（长度不匹配或无记录时返回本帧调色板，当作静止）
    pub(crate) fn prev_skin<'a>(&'a self, node: NodeId, curr_palette: &'a [Mat4]) -> &'a [Mat4] {
        match self.prev_skins.get(&node) {
            Some(prev) if prev.len() == curr_palette.len() => prev.as_slice(),
            _ => curr_palette,
        }
    }

    /// 帧尾提交本帧数据，供下一帧重投影与运动矢量计算使用
    pub(crate) fn end_frame(&mut self, camera: Camera3D, unjittered_view_proj: Mat4, time: f32) {
        std::mem::swap(&mut self.prev_transforms, &mut self.curr_transforms);
        std::mem::swap(&mut self.prev_batches, &mut self.curr_batches);
        std::mem::swap(&mut self.prev_skins, &mut self.curr_skins);
        self.prev_view_proj = Some(unjittered_view_proj);
        self.prev_camera = Some(camera);
        self.prev_time = Some(time);
        self.history_valid = true;
        self.frame_index = self.frame_index.wrapping_add(1);
    }

    /// 静止收敛是否还需要继续出帧（未满 `TAA_CONVERGE_FRAMES` 时返回 `true`）
    pub(crate) fn needs_more_frames(&self) -> bool {
        self.stationary_frames > 0 && self.stationary_frames < TAA_CONVERGE_FRAMES
    }
}

/// 打包扩展帧统一缓冲（`ExtFrameUniform`，固定 192 字节）
#[allow(clippy::too_many_arguments)]
pub(crate) fn pack_ext_frame_uniform(
    unjittered_view_proj: Mat4,
    prev_view_proj: Mat4,
    prev_camera_pos: Vec3,
    prev_time: f32,
    rt_flags: [u32; 4],
    rt_params: [f32; 4],
    rt_local_shadow_idx: [i32; 4],
) -> [u8; EXT_FRAME_UNIFORM_SIZE as usize] {
    let mut out = Vec::with_capacity(EXT_FRAME_UNIFORM_SIZE as usize);
    unjittered_view_proj.write_bytes(&mut out);
    prev_view_proj.write_bytes(&mut out);
    for f in [prev_camera_pos.x, prev_camera_pos.y, prev_camera_pos.z, prev_time] {
        out.extend_from_slice(&f.to_ne_bytes());
    }
    for u in rt_flags {
        out.extend_from_slice(&u.to_ne_bytes());
    }
    for f in rt_params {
        out.extend_from_slice(&f.to_ne_bytes());
    }
    for i in rt_local_shadow_idx {
        out.extend_from_slice(&i.to_ne_bytes());
    }
    let mut arr = [0u8; EXT_FRAME_UNIFORM_SIZE as usize];
    arr.copy_from_slice(&out);
    arr
}

/// 写入单个 `PrevInstanceGpu`（80 字节：`prev_model` + `[prev_skin_offset_plus_one, 0, 0, 0]`）
pub(crate) fn write_prev_instance_bytes(out: &mut Vec<u8>, prev_model: Mat4, prev_skin_offset_plus_one: u32) {
    prev_model.write_bytes(out);
    for u in [prev_skin_offset_plus_one, 0u32, 0u32, 0u32] {
        out.extend_from_slice(&u.to_ne_bytes());
    }
}

/// `@group(2)` 扩展帧资源（统一承载运动矢量上一帧缓冲与混合光追屏幕纹理；仅在开启 TAA 或混合光追时按需创建）
pub(crate) struct ExtFrameResources {
    pub(crate) bgl: wgpu::BindGroupLayout,
    pub(crate) uniform_buf: wgpu::Buffer,
    pub(crate) prev_instance_buf: wgpu::Buffer,
    pub(crate) prev_instance_capacity: u64,
    pub(super) resident: super::resident::Stream<PREV_INSTANCE_STRIDE>,
    pub(crate) prev_skin_buf: wgpu::Buffer,
    pub(crate) prev_skin_capacity: u64,
    pub(crate) sampler: wgpu::Sampler,
    pub(crate) bind_group: wgpu::BindGroup,
}

impl ExtFrameResources {
    pub(crate) fn new(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        white_view: &wgpu::TextureView,
        black_view: &wgpu::TextureView,
    ) -> Self {
        let tex_ro = |binding| wgpu::BindGroupLayoutEntry {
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
            label: Some("scene3d.ext_frame_bgl"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: NonZeroU64::new(EXT_FRAME_UNIFORM_SIZE),
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::VERTEX,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Storage { read_only: true },
                        has_dynamic_offset: false,
                        min_binding_size: NonZeroU64::new(PREV_INSTANCE_STRIDE),
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::VERTEX,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Storage { read_only: true },
                        has_dynamic_offset: false,
                        min_binding_size: NonZeroU64::new(64),
                    },
                    count: None,
                },
                tex_ro(3),
                tex_ro(4),
                tex_ro(5),
                wgpu::BindGroupLayoutEntry {
                    binding: 6,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });

        let uniform_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("scene3d.ext_frame_uniform"),
            size: EXT_FRAME_UNIFORM_SIZE,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let prev_instance_capacity = 4096u64;
        let prev_instance_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("scene3d.prev_instances_buf"),
            size: prev_instance_capacity,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let mut init_inst = Vec::with_capacity(PREV_INSTANCE_STRIDE as usize);
        write_prev_instance_bytes(&mut init_inst, Mat4::IDENTITY, 0);
        queue.write_buffer(&prev_instance_buf, 0, &init_inst);

        let prev_skin_capacity = 4096u64;
        let prev_skin_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("scene3d.prev_skin_buf"),
            size: prev_skin_capacity,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let mut id_bytes = Vec::with_capacity(64);
        Mat4::IDENTITY.write_bytes(&mut id_bytes);
        queue.write_buffer(&prev_skin_buf, 0, &id_bytes);

        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("scene3d.ext_rt_sampler"),
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });

        let bind_group = build_ext_bind_group(
            device,
            &bgl,
            &uniform_buf,
            &prev_instance_buf,
            &prev_skin_buf,
            white_view,
            white_view,
            black_view,
            &sampler,
        );
        Self {
            bgl,
            uniform_buf,
            prev_instance_buf,
            prev_instance_capacity,
            resident: Default::default(),
            prev_skin_buf,
            prev_skin_capacity,
            sampler,
            bind_group,
        }
    }

    /// 上传上一帧实例变换和蒙皮矩阵；若缓冲扩容则返回 `true` 提示重建绑定组
    pub(crate) fn upload_prev_buffers(
        &mut self,
        cx: &mut aureole::gpu::GpuFrameContext<'_>,
        batches: &super::batches::FrameBatches,
    ) -> bool {
        let (device, queue) = (cx.device, cx.queue);
        let needed = batches.prev_instance_bytes.len() as u64 + batches.resident_slots() * PREV_INSTANCE_STRIDE;
        let mut rebind = needed > self.prev_instance_capacity;
        if rebind {
            let limits = device.limits();
            let size = needed.next_power_of_two().max(4096).min(limits.max_storage_buffer_binding_size).min(limits.max_buffer_size);
            self.prev_instance_buf = device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("scene3d.prev_instances_buf"), size,
                usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            self.prev_instance_capacity = size;
        }
        if !batches.prev_instance_bytes.is_empty() {
            queue.write_buffer(&self.prev_instance_buf, 0, &batches.prev_instance_bytes);
        }
        self.resident.upload(cx, &self.prev_instance_buf, batches, true, rebind);
        let prev_skin_bytes = &batches.prev_skin_bytes;
        if !prev_skin_bytes.is_empty() || batches.gpu_skin_bytes!=0 {
            let needed = prev_skin_bytes.len() as u64+batches.gpu_skin_bytes;
            if needed > self.prev_skin_capacity {
                let limits=device.limits();
                let next_cap = needed.next_power_of_two().max(4096).min(limits.max_storage_buffer_binding_size).min(limits.max_buffer_size);
                self.prev_skin_buf = device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("scene3d.prev_skin_buf"),
                    size: next_cap,
                    usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                });
                self.prev_skin_capacity = next_cap;
                rebind = true;
            }
            if !prev_skin_bytes.is_empty(){queue.write_buffer(&self.prev_skin_buf, 0, prev_skin_bytes);}
        }
        rebind
    }

    pub(crate) fn rebuild_bind_group(
        &mut self,
        device: &wgpu::Device,
        rt_shadow_view: &wgpu::TextureView,
        rt_ao_view: &wgpu::TextureView,
        rt_refl_view: &wgpu::TextureView,
    ) {
        self.bind_group = build_ext_bind_group(
            device,
            &self.bgl,
            &self.uniform_buf,
            &self.prev_instance_buf,
            &self.prev_skin_buf,
            rt_shadow_view,
            rt_ao_view,
            rt_refl_view,
            &self.sampler,
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn build_ext_bind_group(
    device: &wgpu::Device,
    bgl: &wgpu::BindGroupLayout,
    uniform_buf: &wgpu::Buffer,
    prev_instance_buf: &wgpu::Buffer,
    prev_skin_buf: &wgpu::Buffer,
    rt_shadow_view: &wgpu::TextureView,
    rt_ao_view: &wgpu::TextureView,
    rt_refl_view: &wgpu::TextureView,
    sampler: &wgpu::Sampler,
) -> wgpu::BindGroup {
    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("scene3d.ext_frame_bg"),
        layout: bgl,
        entries: &[
            wgpu::BindGroupEntry { binding: 0, resource: uniform_buf.as_entire_binding() },
            wgpu::BindGroupEntry { binding: 1, resource: prev_instance_buf.as_entire_binding() },
            wgpu::BindGroupEntry { binding: 2, resource: prev_skin_buf.as_entire_binding() },
            wgpu::BindGroupEntry { binding: 3, resource: wgpu::BindingResource::TextureView(rt_shadow_view) },
            wgpu::BindGroupEntry { binding: 4, resource: wgpu::BindingResource::TextureView(rt_ao_view) },
            wgpu::BindGroupEntry { binding: 5, resource: wgpu::BindingResource::TextureView(rt_refl_view) },
            wgpu::BindGroupEntry { binding: 6, resource: wgpu::BindingResource::Sampler(sampler) },
        ],
    })
}

const TAA_RESOLVE_WGSL: &str = r#"
struct TaaParams {
    // x = width, y = height, z = 1/width, w = 1/height
    size: vec4<f32>,
    // x = history_valid (0/1), y = stationary (0/1), z = accum_count (>=1), w = 预留
    flags: vec4<f32>,
};

@group(0) @binding(0) var<uniform> u: TaaParams;
@group(0) @binding(1) var curr_hdr: texture_2d<f32>;
@group(0) @binding(2) var hist_hdr: texture_2d<f32>;
@group(0) @binding(3) var motion_tex: texture_2d<f32>;
@group(0) @binding(4) var curr_depth: texture_depth_2d;
@group(0) @binding(5) var prev_depth: texture_2d<f32>;
@group(0) @binding(6) var lin_sampler: sampler;

struct VsOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

struct FsOut {
    @location(0) color: vec4<f32>,
    @location(1) depth_out: vec4<f32>,
};

@vertex
fn vs_main(@builtin(vertex_index) vid: u32) -> VsOut {
    let verts = array<vec2<f32>, 3>(
        vec2<f32>(-1.0, -1.0),
        vec2<f32>( 3.0, -1.0),
        vec2<f32>(-1.0,  3.0),
    );
    let ndc = verts[vid];
    var out: VsOut;
    out.pos = vec4<f32>(ndc, 0.0, 1.0);
    out.uv = vec2<f32>(ndc.x * 0.5 + 0.5, 0.5 - ndc.y * 0.5);
    return out;
}

fn luma(c: vec3<f32>) -> f32 {
    return dot(max(c, vec3<f32>(0.0)), vec3<f32>(0.2126, 0.7152, 0.0722));
}

fn tonemap_compress(c: vec3<f32>) -> vec3<f32> {
    let safe = max(c, vec3<f32>(0.0));
    return safe / (1.0 + luma(safe));
}

fn tonemap_decompress(c: vec3<f32>) -> vec3<f32> {
    let safe = max(c, vec3<f32>(0.0));
    return safe / max(1.0 - luma(safe), 1e-4);
}

fn rgb_to_ycocg(c: vec3<f32>) -> vec3<f32> {
    let y  =  0.25 * c.r + 0.50 * c.g + 0.25 * c.b;
    let co =  0.50 * c.r              - 0.50 * c.b;
    let cg = -0.25 * c.r + 0.50 * c.g - 0.25 * c.b;
    return vec3<f32>(y, co, cg);
}

fn ycocg_to_rgb(ycc: vec3<f32>) -> vec3<f32> {
    let tmp = ycc.x - ycc.z;
    let r = tmp + ycc.y;
    let g = ycc.x + ycc.z;
    let b = tmp - ycc.y;
    return max(vec3<f32>(r, g, b), vec3<f32>(0.0));
}

// 5-tap Catmull-Rom 锐化历史采样，避免平移时反复双线性模糊
fn sample_history_catmull_rom(uv: vec2<f32>) -> vec4<f32> {
    let tex_size = u.size.xy;
    let inv_size = u.size.zw;
    let sample_pos = uv * tex_size;
    let tc1 = floor(sample_pos - 0.5) + 0.5;
    let f = sample_pos - tc1;
    let f2 = f * f;
    let f3 = f2 * f;

    let w0 = f2 - 0.5 * (f3 + f);
    let w1 = 1.5 * f3 - 2.5 * f2 + 1.0;
    let w3 = 0.5 * (f3 - f2);
    let w2 = 1.0 - w0 - w1 - w3;

    let w12 = w1 + w2;
    let offset12 = w2 / max(w12, vec2<f32>(1e-5));

    let tc0 = clamp((tc1 - 1.0) * inv_size, vec2<f32>(0.0), vec2<f32>(1.0));
    let tc3 = clamp((tc1 + 2.0) * inv_size, vec2<f32>(0.0), vec2<f32>(1.0));
    let tc12 = clamp((tc1 + offset12) * inv_size, vec2<f32>(0.0), vec2<f32>(1.0));

    var sum = vec4<f32>(0.0);
    sum += textureSampleLevel(hist_hdr, lin_sampler, vec2<f32>(tc12.x, tc0.y), 0.0) * (w12.x * w0.y);
    sum += textureSampleLevel(hist_hdr, lin_sampler, vec2<f32>(tc0.x, tc12.y), 0.0) * (w0.x * w12.y);
    sum += textureSampleLevel(hist_hdr, lin_sampler, vec2<f32>(tc12.x, tc12.y), 0.0) * (w12.x * w12.y);
    sum += textureSampleLevel(hist_hdr, lin_sampler, vec2<f32>(tc3.x, tc12.y), 0.0) * (w3.x * w12.y);
    sum += textureSampleLevel(hist_hdr, lin_sampler, vec2<f32>(tc12.x, tc3.y), 0.0) * (w12.x * w3.y);

    let total_w = w12.x * w0.y + w0.x * w12.y + w12.x * w12.y + w3.x * w12.y + w12.x * w3.y;
    return max(sum / max(total_w, 1e-5), vec4<f32>(0.0));
}

// 沿历史颜色指向邻域均值的线段裁剪到包围盒（比直接 clamp 更少偏色）
fn clip_aabb(aabb_min: vec3<f32>, aabb_max: vec3<f32>, prev: vec3<f32>, avg: vec3<f32>) -> vec3<f32> {
    let p_clip = 0.5 * (aabb_max + aabb_min);
    let e_clip = 0.5 * (aabb_max - aabb_min) + vec3<f32>(1e-5);
    let v_clip = prev - p_clip;
    let v_unit = v_clip / e_clip;
    let a_unit = abs(v_unit);
    let ma_unit = max(a_unit.x, max(a_unit.y, a_unit.z));
    if (ma_unit > 1.0) {
        return p_clip + v_clip / ma_unit;
    }
    return prev;
}

@fragment
fn fs_main(in: VsOut) -> FsOut {
    let dims = vec2<i32>(i32(u.size.x), i32(u.size.y));
    let px = clamp(vec2<i32>(in.pos.xy), vec2<i32>(0), dims - vec2<i32>(1));
    let curr = textureLoad(curr_hdr, px, 0);
    let center_d = textureLoad(curr_depth, px, 0);

    var out: FsOut;
    out.depth_out = vec4<f32>(center_d, 0.0, 0.0, 1.0);

    if (u.flags.x < 0.5) {
        out.color = curr;
        return out;
    }

    // 1. 遍历 3×3 邻域：收集色调压缩 YCoCg 包围盒/方差，并寻找最靠近相机（Reversed-Z 最大深度）像素的运动矢量
    var best_d = -1.0;
    var best_px = px;
    var min_d = 2.0;
    var max_d = -1.0;

    var m1 = vec3<f32>(0.0);
    var m2 = vec3<f32>(0.0);
    var c_min = vec3<f32>(1e6);
    var c_max = vec3<f32>(-1e6);
    var a_min = 1.0;
    var a_max = 0.0;

    for (var dy = -1; dy <= 1; dy = dy + 1) {
        for (var dx = -1; dx <= 1; dx = dx + 1) {
            let q = clamp(px + vec2<i32>(dx, dy), vec2<i32>(0), dims - vec2<i32>(1));
            let d = textureLoad(curr_depth, q, 0);
            if (d > best_d) {
                best_d = d;
                best_px = q;
            }
            min_d = min(min_d, d);
            max_d = max(max_d, d);

            let tap = textureLoad(curr_hdr, q, 0);
            let ycc = rgb_to_ycocg(tonemap_compress(tap.rgb));
            m1 += ycc;
            m2 += ycc * ycc;
            c_min = min(c_min, ycc);
            c_max = max(c_max, ycc);
            a_min = min(a_min, tap.a);
            a_max = max(a_max, tap.a);
        }
    }

    // 跨越深度断层时，远处像素不能借用邻近前景的运动向量。
    let discontinuity = best_d > center_d * 1.1 + 1e-6;
    let vel = textureLoad(motion_tex, select(best_px, px, discontinuity), 0).xy;
    let prev_uv = in.uv - vel;
    if (prev_uv.x < 0.0 || prev_uv.x > 1.0 || prev_uv.y < 0.0 || prev_uv.y > 1.0) {
        out.color = curr;
        return out;
    }

    let stationary = u.flags.y > 0.5;
    let speed_px = length(vel * u.size.xy);

    // 2. 深度解遮挡检测：当物体移动或相机平移露出原先被遮挡的背景/远景时，直接拒绝陈旧历史，杜绝残影
    if (!stationary || speed_px > 0.05) {
        let prev_px = clamp(vec2<i32>(prev_uv * u.size.xy), vec2<i32>(0), dims - vec2<i32>(1));
        let prev_d = textureLoad(prev_depth, prev_px, 0).r;
        // 前景移走露出纯背景（Reversed-Z 深度 0）：精确拒绝历史
        if (center_d <= 1e-5 && prev_d > 1e-5) {
            out.color = curr;
            return out;
        }
        // 新前景覆盖旧背景，或深度相对突变超过容差
        if (center_d > 1e-5 && prev_d <= 1e-5 && min_d > 1e-5) {
            out.color = curr;
            return out;
        }
        if (center_d > 1e-5 && prev_d > 1e-5) {
            let tol = max(0.08 * max(center_d, prev_d), 1e-6);
            if (discontinuity && abs(prev_d - center_d) > tol) {
                out.color = curr;
                return out;
            }
            if (prev_d > max_d + tol || prev_d < min_d - tol) {
                out.color = curr;
                return out;
            }
        }
    }

    // 3. 采样历史并做邻域颜色夹取
    var hist_raw: vec4<f32>;
    if (stationary && speed_px < 0.01) {
        hist_raw = textureLoad(hist_hdr, px, 0);
    } else {
        hist_raw = max(sample_history_catmull_rom(prev_uv), vec4<f32>(0.0));
    }
    let curr_ycc = rgb_to_ycocg(tonemap_compress(curr.rgb));
    let hist_ycc = rgb_to_ycocg(tonemap_compress(hist_raw.rgb));

    m1 = m1 / 9.0;
    let variance = max(m2 / 9.0 - m1 * m1, vec3<f32>(0.0));
    let sigma = sqrt(variance);

    var clamped_ycc: vec3<f32>;
    var alpha: f32;
    if (stationary && speed_px < 0.01) {
        // 静止收敛阶段：3×3 邻域 AABB 保守夹取 + 1/N 精确等权累积平均
        clamped_ycc = clamp(hist_ycc, c_min, c_max);
        let n = clamp(u.flags.z, 1.0, 16.0);
        alpha = 1.0 / n;
    } else {
        // 运动阶段：方差夹取（gamma = 1.0）+ 速度自适应权重，杜绝拖影
        let gamma = select(1.0, 0.85, speed_px > 1.5);
        let box_min = max(c_min, m1 - sigma * gamma);
        let box_max = min(c_max, m1 + sigma * gamma);
        clamped_ycc = clip_aabb(box_min, box_max, hist_ycc, m1);
        let change = max(abs(curr.a - hist_raw.a), abs(curr_ycc.x - hist_ycc.x));
        let reactive = smoothstep(0.08, 0.45, change);
        alpha = mix(clamp(0.14 + speed_px * 0.025, 0.14, 0.45), 1.0, reactive);
    }

    let blended_ycc = mix(clamped_ycc, curr_ycc, alpha);
    let blended_rgb = tonemap_decompress(ycocg_to_rgb(blended_ycc));
    let clamped_a = clamp(hist_raw.a, a_min, a_max);
    let blended_a = mix(clamped_a, curr.a, alpha);

    out.color = vec4<f32>(blended_rgb, blended_a);
    return out;
}
"#;

struct TaaTargets {
    size: [u32; 2],
    history_tex: [wgpu::Texture; 2],
    history_views: [wgpu::TextureView; 2],
    _prev_depth_tex: [wgpu::Texture; 2],
    prev_depth_views: [wgpu::TextureView; 2],
    bind_groups: [wgpu::BindGroup; 2],
}

/// 时间抗锯齿后处理通道（按需在开启 `Antialiasing::Taa` 时创建）
pub(crate) struct TaaPass {
    bgl: wgpu::BindGroupLayout,
    pipeline: wgpu::RenderPipeline,
    uniform_buf: wgpu::Buffer,
    sampler: wgpu::Sampler,
    targets: Option<TaaTargets>,
    /// 指向本帧刚写入的结果槽位（`0` 或 `1`）；下一帧从 `read_idx` 读、写向 `1 - read_idx`
    current_slot: usize,
}

impl TaaPass {
    pub(crate) fn new(device: &wgpu::Device) -> Self {
        let tex_f = |binding| wgpu::BindGroupLayoutEntry {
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
            label: Some("scene3d.taa_bgl"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: NonZeroU64::new(TAA_UNIFORM_SIZE),
                    },
                    count: None,
                },
                tex_f(1),
                tex_f(2),
                tex_f(3),
                wgpu::BindGroupLayoutEntry {
                    binding: 4,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Depth,
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 5,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: false },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 6,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });

        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("scene3d.taa_shader"),
            source: wgpu::ShaderSource::Wgsl(TAA_RESOLVE_WGSL.into()),
        });
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("scene3d.taa_layout"),
            bind_group_layouts: &[Some(&bgl)],
            immediate_size: 0,
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("scene3d.taa_pipeline"),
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
                targets: &[
                    Some(wgpu::ColorTargetState {
                        format: HDR_FORMAT,
                        blend: Some(wgpu::BlendState::REPLACE),
                        write_mask: wgpu::ColorWrites::ALL,
                    }),
                    Some(wgpu::ColorTargetState {
                        format: wgpu::TextureFormat::R32Float,
                        blend: None,
                        write_mask: wgpu::ColorWrites::ALL,
                    }),
                ],
            }),
            multiview_mask: None,
            cache: None,
        });

        let uniform_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("scene3d.taa_uniform"),
            size: TAA_UNIFORM_SIZE,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("scene3d.taa_sampler"),
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });

        Self { bgl, pipeline, uniform_buf, sampler, targets: None, current_slot: 0 }
    }

    /// 确保历史纹理尺寸与当前帧目标匹配；若发生重建返回 `true`（需要清空历史并重建下游绑定组）
    pub(crate) fn ensure_targets(
        &mut self,
        device: &wgpu::Device,
        size: [u32; 2],
        curr_hdr_view: &wgpu::TextureView,
        motion_view: &wgpu::TextureView,
        curr_depth_view: &wgpu::TextureView,
        force_rebind: bool,
    ) -> bool {
        let size = [size[0].max(1), size[1].max(1)];
        if !force_rebind && self.targets.as_ref().is_some_and(|t| t.size == size) {
            return false;
        }
        let extent = wgpu::Extent3d { width: size[0], height: size[1], depth_or_array_layers: 1 };
        let make_hist = |label| {
            let tex = device.create_texture(&wgpu::TextureDescriptor {
                label: Some(label),
                size: extent,
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: HDR_FORMAT,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                    | wgpu::TextureUsages::TEXTURE_BINDING
                    | wgpu::TextureUsages::COPY_SRC
                    | wgpu::TextureUsages::COPY_DST,
                view_formats: &[],
            });
            let view = tex.create_view(&wgpu::TextureViewDescriptor::default());
            (tex, view)
        };
        let make_depth = |label| {
            let tex = device.create_texture(&wgpu::TextureDescriptor {
                label: Some(label),
                size: extent,
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::R32Float,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
            });
            let view = tex.create_view(&wgpu::TextureViewDescriptor::default());
            (tex, view)
        };
        let (h0, hv0) = make_hist("scene3d.taa_hist_0");
        let (h1, hv1) = make_hist("scene3d.taa_hist_1");
        let (d0, dv0) = make_depth("scene3d.taa_depth_0");
        let (d1, dv1) = make_depth("scene3d.taa_depth_1");

        // bind_groups[read_slot] 读 history[read_slot] 与 prev_depth[read_slot]
        let make_bg = |hv: &wgpu::TextureView, dv: &wgpu::TextureView| {
            device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("scene3d.taa_bg"),
                layout: &self.bgl,
                entries: &[
                    wgpu::BindGroupEntry { binding: 0, resource: self.uniform_buf.as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(curr_hdr_view) },
                    wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::TextureView(hv) },
                    wgpu::BindGroupEntry { binding: 3, resource: wgpu::BindingResource::TextureView(motion_view) },
                    wgpu::BindGroupEntry { binding: 4, resource: wgpu::BindingResource::TextureView(curr_depth_view) },
                    wgpu::BindGroupEntry { binding: 5, resource: wgpu::BindingResource::TextureView(dv) },
                    wgpu::BindGroupEntry { binding: 6, resource: wgpu::BindingResource::Sampler(&self.sampler) },
                ],
            })
        };
        let bg0 = make_bg(&hv0, &dv0);
        let bg1 = make_bg(&hv1, &dv1);

        self.targets = Some(TaaTargets {
            size,
            history_tex: [h0, h1],
            history_views: [hv0, hv1],
            _prev_depth_tex: [d0, d1],
            prev_depth_views: [dv0, dv1],
            bind_groups: [bg0, bg1],
        });
        self.current_slot = 0;
        true
    }

    /// 编码本帧 TAA 解析，并把结果拷回 `dst_hdr`（供后续线框/叠加层、Bloom 与色调映射复用原有绑定，不污染历史）
    pub(crate) fn encode(
        &mut self,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        dst_hdr: &wgpu::Texture,
        history_valid: bool,
        stationary: bool,
        accum_count: u32,
        timer: &mut crate::renderer::gpu_timer::FramePassRecorder<'_>,
    ) {
        let Some(t) = &self.targets else { return };
        let read_slot = self.current_slot;
        let write_slot = 1 - read_slot;
        let w = t.size[0].max(1) as f32;
        let h = t.size[1].max(1) as f32;
        let vals: [f32; 8] = [
            w,
            h,
            1.0 / w,
            1.0 / h,
            if history_valid { 1.0 } else { 0.0 },
            if stationary { 1.0 } else { 0.0 },
            accum_count.clamp(1, TAA_CONVERGE_FRAMES) as f32,
            0.0,
        ];
        let mut bytes = [0u8; TAA_UNIFORM_SIZE as usize];
        for (i, f) in vals.into_iter().enumerate() {
            bytes[i * 4..(i + 1) * 4].copy_from_slice(&f.to_ne_bytes());
        }
        queue.write_buffer(&self.uniform_buf, 0, &bytes);

        {
            let ts = timer.render_pass_writes("时间抗锯齿");
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("scene3d.taa_resolve_pass"),
                color_attachments: &[
                    Some(wgpu::RenderPassColorAttachment {
                        view: &t.history_views[write_slot],
                        depth_slice: None,
                        resolve_target: None,
                        ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT), store: wgpu::StoreOp::Store },
                    }),
                    Some(wgpu::RenderPassColorAttachment {
                        view: &t.prev_depth_views[write_slot],
                        depth_slice: None,
                        resolve_target: None,
                        ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT), store: wgpu::StoreOp::Store },
                    }),
                ],
                depth_stencil_attachment: None,
                timestamp_writes: ts,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pass.set_pipeline(&self.pipeline);
            pass.set_bind_group(0, &t.bind_groups[read_slot], &[]);
            pass.draw(0..3, 0..1);
        }

        // 将纯净 TAA 解析结果拷回 `hdr_resolved`：
        // 1) Bloom 和 Tonemap 直接复用既有 `hdr_resolved_view` 绑定，零重建绑定组开销；
        // 2) 随后的线框和最顶层线/点直接叠画在 `hdr_resolved` 上，完全不污染 `history_tex[write_slot]`！
        let extent = wgpu::Extent3d { width: t.size[0], height: t.size[1], depth_or_array_layers: 1 };
        encoder.copy_texture_to_texture(t.history_tex[write_slot].as_image_copy(), dst_hdr.as_image_copy(), extent);
        self.current_slot = write_slot;
    }
}
