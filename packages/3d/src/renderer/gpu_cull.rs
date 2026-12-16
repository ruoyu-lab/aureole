//! GPU 驱动的视锥与两遍层级深度（Hi-Z）遮挡剔除及多重间接绘制管线。
//!
//! 工作流：
//! 1. **持久化源实例缓冲**：普通静态节点与独立实例批次（[`crate::InstancesId`]）的世界矩阵、世界包围球、
//!    LOD 距离区间、主通道分组号与阴影分组号存放在 GPU 存储缓冲中；场景不动时零上传，局部改动时按槽位增量写回；
//! 2. **两遍遮挡剔除（Two-Pass Occlusion Culling）**：
//!    - Pass 1 仅绘制上一帧可见且通过本帧视锥（与上一帧 Hi-Z 粗筛）的物体；
//!    - 用 Pass 1 写出的深度缓冲构建本帧保守最小深度金字塔（Reversed-Z 取最小值，兼容 1× 与 4× MSAA 及非 2 的幂尺寸）；
//!    - Pass 2 用本帧新深度金字塔复核所有 Pass 1 未绘制的物体，新露出来的物体当帧立即可见、绝不晚一帧闪烁；
//!    - 帧末用完整深度刷新深度金字塔供下一帧使用；
//! 3. **阴影通道剔除**：方向光 3 级 CSM 与局部光阴影图集按各自光源视锥在 GPU 上剔除并间接绘制；
//! 4. **分级硬件退路**：优先 `multi_draw_indexed_indirect` → 退回逐个 `draw_indexed_indirect` → 不支持间接执行时退回 CPU 剔除。

mod encode;
mod pages;
mod shaders;

use encode::*;
use shaders::*;

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};

use aureole::gpu::wgpu;

use crate::camera::{Camera3D, Projection3D};
use crate::math::{BoundingSphere, Frustum, Mat4, Vec3};
use crate::pbr::{AlphaMode, ShadingMode};
use crate::renderer::demand::pbr_key;
use crate::renderer::frame::{FrameData, FrameInstanceBatch, FrameNode};
use crate::renderer::shaders::PbrOutputMode;
use crate::renderer::{DrawBatch, GpuState};
use crate::scene::{INSTANCE_BATCH_ID_BIT, InstancesId, LodLevel, MaterialId, MeshId, NodeId, ShaderId};

/// 单个源实例在 GPU 存储缓冲中的字节步长（128 字节 = 8 个 `vec4`）
const SRC_INSTANCE_STRIDE: u64 = 128;
/// 单个紧缩后的渲染实例在顶点缓冲中的字节步长（与 `renderer::INSTANCE_STRIDE` 一致 = 96 字节）
const COMPACTED_INSTANCE_STRIDE: u64 = 96;
/// 单条 `DrawIndexedIndirectArgs` 字节数（5 个 `u32` = 20 字节）
const INDIRECT_ARGS_STRIDE: u64 = 20;
/// 单个分组元数据字节数（4 个 `u32` = 16 字节：`index_count, output_base, tri_count, first_instance_val`）
const GROUP_META_STRIDE: u64 = 16;
/// 剔除统一参数字节数（6 个视锥平面 + 投影 + 观察 + 相机位置 + 开关参数 = 304 字节，向上对齐 320 字节）
const CULL_UNIFORM_SIZE: u64 = 320;
/// 统计计数缓冲大小（8 个 `u32` = 32 字节）
const STATS_BUF_SIZE: u64 = 32;
/// 深度金字塔各级尺寸参数的动态偏移对齐。
const HIZ_DIMS_STRIDE: u64 = 256;
/// 最多同时支持的单帧阴影视锥数（3 级 CSM + 最多 12 个局部光阴影层）
const MAX_SHADOW_FRUSTUMS: usize = 16;

/// GPU 剔除回读统计快照
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct GpuCullStats {
    pub(crate) drawn_instances: u32,
    pub(crate) drawn_triangles: u32,
    pub(crate) frustum_culled: u32,
    pub(crate) occlusion_culled: u32,
    pub(crate) skipped_pages: u32,
    pub(crate) dense_pages: u32,
}

/// GPU 剔除提交策略（按设备能力自动降级）
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum IndirectDrawStrategy {
    /// 使用 `multi_draw_indexed_indirect` 分组提交
    MultiDrawIndirect,
    /// 退回逐个 `draw_indexed_indirect` 提交
    SingleDrawIndirect,
}

/// 主通道的一个（网格、材质、管线）间接绘制分组
#[derive(Clone)]
pub(crate) struct GpuDrawGroup {
    pub(crate) mesh: MeshId,
    pub(crate) mat: MaterialId,
    pub(crate) shader: Option<ShaderId>,
    pub(crate) double_sided: bool,
    pub(crate) index_count: u32,
    pub(crate) tri_count: u32,
    pub(crate) output_base: u32,
    pub(crate) max_instances: u32,
}

/// 阴影通道的一个网格间接绘制分组
#[derive(Clone)]
pub(crate) struct GpuShadowGroup {
    pub(crate) mesh: MeshId,
    pub(crate) index_count: u32,
    pub(crate) output_base: u32,
    pub(crate) max_instances: u32,
}

/// 实例批次在源实例缓冲中的槽位信息（供 `set_instance` 增量写回）
struct BatchSlotInfo {
    version: u64,
    edit_seq: u64,
    count: usize,
    /// 每个 LOD 档位对应的 `(起始槽位, 网格, 局部包围球, main_group, shadow_group, lod_min, lod_max, clippable, frustum_cull, cast_shadows)`
    lod_slices: Vec<BatchLodSlice>,
}

struct BatchLodSlice {
    slot_start: u32,
    local_sphere: BoundingSphere,
    main_group: u32,
    shadow_group: u32,
    lod_min: f32,
    lod_max: f32,
    clippable: bool,
    frustum_cull: bool,
    cast_shadows: bool,
}

/// 单实例普通节点在源实例缓冲中的槽位信息（供 `set_transform` / `set_transforms` 增量写回）
struct NodeSlotInfo {
    /// 每个 LOD 档位对应的槽位和静态元数据
    lod_slots: Vec<NodeLodSlot>,
}

struct NodeLodSlot {
    slot: u32,
    local_sphere: BoundingSphere,
    main_group: u32,
    shadow_group: u32,
    lod_min: f32,
    lod_max: f32,
    clippable: bool,
    frustum_cull: bool,
    cast_shadows: bool,
    outline_tag: u16,
}

const RB_IDLE: u8 = 0;
const RB_PENDING: u8 = 1;
const RB_READY: u8 = 2;
const RB_FAILED: u8 = 3;

struct StatsReadbackSlot {
    buf: wgpu::Buffer,
    state: Arc<AtomicU8>,
}

/// 保守最小深度金字塔纹理与视图（Reversed-Z 取最小值，确保遮挡剔除零误剔）
struct HiZPyramid {
    size: [u32; 2],
    mip_count: u32,
    _tex: wgpu::Texture,
    full_view: wgpu::TextureView,
    mip_views: Vec<wgpu::TextureView>,
    valid: bool,
}

/// 持久化 GPU 驱动剔除与间接绘制子系统
pub(crate) struct GpuCuller {
    pub(crate) strategy: IndirectDrawStrategy,
    pub(crate) has_first_instance: bool,

    // 计算管线：Hi-Z 生成（1× / 4× MSAA mip0 + 降采样）与剔除（主通道 Pass1 / Pass2 + 阴影通道）
    hiz_mip0_1x_bgl: wgpu::BindGroupLayout,
    hiz_mip0_4x_bgl: wgpu::BindGroupLayout,
    hiz_down_bgl: wgpu::BindGroupLayout,
    hiz_mip0_1x_pipe: wgpu::ComputePipeline,
    hiz_mip0_4x_pipe: wgpu::ComputePipeline,
    hiz_down_pipe: wgpu::ComputePipeline,
    hiz_dims_buf: wgpu::Buffer,
    hiz: Option<HiZPyramid>,

    cull_bgl: wgpu::BindGroupLayout,
    reset_pipe: wgpu::ComputePipeline,
    cull_p1_pipe: wgpu::ComputePipeline,
    cull_p2_pipe: wgpu::ComputePipeline,
    cull_shadow_pipe: wgpu::ComputePipeline,
    cull_uniform_buf: wgpu::Buffer,
    shadow_cull_uniform_buf: wgpu::Buffer,

    // 持久化源实例缓冲与可见性/分组元数据缓冲
    src_instances_buf: wgpu::Buffer,
    src_capacity: u64,
    src_count: u32,
    pages: Option<pages::Pages>,
    spill_batches: std::collections::HashSet<InstancesId>,

    visibility_buf: wgpu::Buffer,
    drawn_p1_buf: wgpu::Buffer,
    vis_capacity: u64,

    main_group_meta_buf: wgpu::Buffer,
    main_group_cap: u64,
    pub(crate) main_groups: Vec<GpuDrawGroup>,

    shadow_group_meta_buf: wgpu::Buffer,
    shadow_group_cap: u64,
    pub(crate) shadow_groups: Vec<GpuShadowGroup>,

    // 输出的紧缩可见实例缓冲（VERTEX | STORAGE）与间接绘制命令缓冲（INDIRECT | STORAGE）
    pub(crate) compacted_instances_buf: wgpu::Buffer,
    compacted_capacity: u64,
    pub(crate) main_indirect_buf: wgpu::Buffer,
    main_indirect_cap: u64,
    pub(crate) shadow_indirect_buf: wgpu::Buffer,
    shadow_indirect_cap: u64,

    // 统计计数缓冲与双槽异步/同步回读
    stats_buf: wgpu::Buffer,
    readbacks: [StatsReadbackSlot; 2],
    next_rb: usize,
    pub(crate) last_stats: GpuCullStats,
    pub(crate) has_readback: bool,
    pub(crate) total_src_triangles: u32,

    // 增量同步状态追踪
    last_scene_rev: u64,
    last_structure_ver: u64,
    last_morph_layout: u64,
    last_bindings: u64,
    // 少量频繁换材质的单体独立提交，避免拖着静态实例整表重排。
    direct_nodes: std::collections::HashSet<NodeId>,
    last_node_tf_seq: u64,
    last_gpu_mesh_gen: u64,
    last_shading: ShadingMode,
    mesh_versions: HashMap<MeshId, (u64, u64)>,
    mat_sigs: HashMap<MaterialId, (bool, bool, bool, Option<ShaderId>)>,
    batch_slots: HashMap<InstancesId, BatchSlotInfo>,
    node_slots: HashMap<NodeId, NodeSlotInfo>,
    /// 本帧是否发生了增量实例更新（供诊断/单元测试核查）
    pub(crate) uploads: super::InstanceUploadStats,
    pending: super::instance_upload::InstanceUpload,
    /// 记录被 GPU 剔除接管的节点编号集合，供 CPU `build_batches` 跳过避免重复绘制
    pub(crate) managed_nodes: std::collections::HashSet<NodeId>,
    pub(crate) managed_batches: std::collections::HashSet<InstancesId>,

    /// 1×1 占位 Hi-Z 纹理（首帧无深度图时安全绑定）
    _dummy_hiz: wgpu::Texture,
    dummy_hiz_view: wgpu::TextureView,
}

impl GpuCuller {
    pub(super) fn prepare_scatter(&mut self, device: &wgpu::Device) {
        self.pending.prepare(device);
    }

    /// 检测当前设备是否支持间接绘制，支持则初始化 GPU 驱动剔除器
    pub(crate) fn try_new(device: &wgpu::Device, adapter: &wgpu::Adapter) -> Option<Self> {
        let downlevel = adapter.get_downlevel_capabilities().flags;
        if !downlevel.contains(wgpu::DownlevelFlags::INDIRECT_EXECUTION)
            || !downlevel.contains(wgpu::DownlevelFlags::COMPUTE_SHADERS)
            || device.limits().max_storage_buffers_per_shader_stage < 8
            || device.limits().max_compute_invocations_per_workgroup < 128
            || device.limits().max_compute_workgroup_size_x < 128
        {
            return None;
        }
        let has_first_instance = device.features().contains(wgpu::Features::INDIRECT_FIRST_INSTANCE);

        let hiz_mip0_1x_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("scene3d.hiz_mip0_1x_shader"),
            source: wgpu::ShaderSource::Wgsl(HIZ_MIP0_1X_WGSL.into()),
        });
        let hiz_mip0_4x_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("scene3d.hiz_mip0_4x_shader"),
            source: wgpu::ShaderSource::Wgsl(HIZ_MIP0_4X_WGSL.into()),
        });
        let hiz_down_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("scene3d.hiz_down_shader"),
            source: wgpu::ShaderSource::Wgsl(HIZ_DOWN_WGSL.into()),
        });
        let cull_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("scene3d.gpu_cull_shader"),
            source: wgpu::ShaderSource::Wgsl(GPU_CULL_WGSL.into()),
        });

        let hiz_mip0_1x_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("scene3d.hiz_mip0_1x_bgl"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Depth,
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::StorageTexture {
                        access: wgpu::StorageTextureAccess::WriteOnly,
                        format: wgpu::TextureFormat::R32Float,
                        view_dimension: wgpu::TextureViewDimension::D2,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: true,
                        min_binding_size: wgpu::BufferSize::new(16),
                    },
                    count: None,
                },
            ],
        });

        let hiz_mip0_4x_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("scene3d.hiz_mip0_4x_bgl"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Depth,
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: true,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::StorageTexture {
                        access: wgpu::StorageTextureAccess::WriteOnly,
                        format: wgpu::TextureFormat::R32Float,
                        view_dimension: wgpu::TextureViewDimension::D2,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: true,
                        min_binding_size: wgpu::BufferSize::new(16),
                    },
                    count: None,
                },
            ],
        });

        let hiz_down_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("scene3d.hiz_down_bgl"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: false },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::StorageTexture {
                        access: wgpu::StorageTextureAccess::WriteOnly,
                        format: wgpu::TextureFormat::R32Float,
                        view_dimension: wgpu::TextureViewDimension::D2,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: true,
                        min_binding_size: wgpu::BufferSize::new(16),
                    },
                    count: None,
                },
            ],
        });

        let make_comp = |label: &str, bgl: &wgpu::BindGroupLayout, module: &wgpu::ShaderModule, entry: &str| {
            let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some(label),
                bind_group_layouts: &[Some(bgl)],
                immediate_size: 0,
            });
            device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                label: Some(label),
                layout: Some(&layout),
                module,
                entry_point: Some(entry),
                compilation_options: Default::default(),
                cache: None,
            })
        };

        let hiz_mip0_1x_pipe = make_comp("scene3d.hiz_mip0_1x", &hiz_mip0_1x_bgl, &hiz_mip0_1x_shader, "build_mip0_1x");
        let hiz_mip0_4x_pipe = make_comp("scene3d.hiz_mip0_4x", &hiz_mip0_4x_bgl, &hiz_mip0_4x_shader, "build_mip0_4x");
        let hiz_down_pipe = make_comp("scene3d.hiz_down", &hiz_down_bgl, &hiz_down_shader, "downsample");

        let cull_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("scene3d.gpu_cull_bgl"),
            entries: &[
                // 0: CullUniform (带动态偏移，支持一次上传多个阴影视锥)
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: true,
                        min_binding_size: wgpu::BufferSize::new(CULL_UNIFORM_SIZE),
                    },
                    count: None,
                },
                // 1: src_instances (read)
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Storage { read_only: true },
                        has_dynamic_offset: false,
                        min_binding_size: wgpu::BufferSize::new(SRC_INSTANCE_STRIDE),
                    },
                    count: None,
                },
                // 2: group_metas (read)
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Storage { read_only: true },
                        has_dynamic_offset: false,
                        min_binding_size: wgpu::BufferSize::new(GROUP_META_STRIDE),
                    },
                    count: None,
                },
                // 3: visibility (read_write)
                wgpu::BindGroupLayoutEntry {
                    binding: 3,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Storage { read_only: false },
                        has_dynamic_offset: false,
                        min_binding_size: wgpu::BufferSize::new(4),
                    },
                    count: None,
                },
                // 4: drawn_p1 (read_write)
                wgpu::BindGroupLayoutEntry {
                    binding: 4,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Storage { read_only: false },
                        has_dynamic_offset: false,
                        min_binding_size: wgpu::BufferSize::new(4),
                    },
                    count: None,
                },
                // 5: indirect_args (read_write)
                wgpu::BindGroupLayoutEntry {
                    binding: 5,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Storage { read_only: false },
                        has_dynamic_offset: false,
                        min_binding_size: wgpu::BufferSize::new(INDIRECT_ARGS_STRIDE),
                    },
                    count: None,
                },
                // 6: compacted_instances (read_write)
                wgpu::BindGroupLayoutEntry {
                    binding: 6,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Storage { read_only: false },
                        has_dynamic_offset: false,
                        min_binding_size: wgpu::BufferSize::new(COMPACTED_INSTANCE_STRIDE),
                    },
                    count: None,
                },
                // 7: cull_stats (read_write)
                wgpu::BindGroupLayoutEntry {
                    binding: 7,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Storage { read_only: false },
                        has_dynamic_offset: false,
                        min_binding_size: wgpu::BufferSize::new(STATS_BUF_SIZE),
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 9,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Storage { read_only: true },
                        has_dynamic_offset: false,
                        min_binding_size: wgpu::BufferSize::new(4),
                    },
                    count: None,
                },
                // 8: hiz_tex (unfilterable R32Float)
                wgpu::BindGroupLayoutEntry {
                    binding: 8,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: false },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
            ],
        });

        let reset_pipe = make_comp("scene3d.cull_reset", &cull_bgl, &cull_shader, "reset_indirect");
        let cull_p1_pipe = make_comp("scene3d.cull_pass1", &cull_bgl, &cull_shader, "cull_pass1");
        let cull_p2_pipe = make_comp("scene3d.cull_pass2", &cull_bgl, &cull_shader, "cull_pass2");
        let cull_shadow_pipe = make_comp("scene3d.cull_shadow", &cull_bgl, &cull_shader, "cull_shadow");

        // 2 个主通道 uniform 槽（Pass1 / Pass2，每槽 512 字节对齐）
        let cull_uniform_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("scene3d.cull_uniform"),
            size: 512 * 2,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let shadow_cull_uniform_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("scene3d.shadow_cull_uniform"),
            size: 512 * MAX_SHADOW_FRUSTUMS as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        // 最多 16 级 mip 的维度 uniform（每级 256 字节对齐）
        let hiz_dims_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("scene3d.hiz_dims"),
            size: HIZ_DIMS_STRIDE * 16,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        let mk_buf = |label: &str, size: u64, usage: wgpu::BufferUsages| {
            device.create_buffer(&wgpu::BufferDescriptor { label: Some(label), size, usage, mapped_at_creation: false })
        };

        let src_capacity = SRC_INSTANCE_STRIDE * 64;
        let vis_capacity = 4 * 64;
        let main_group_cap = GROUP_META_STRIDE * 16;
        let shadow_group_cap = GROUP_META_STRIDE * 16;
        let compacted_capacity = COMPACTED_INSTANCE_STRIDE * 64;
        let main_indirect_cap = INDIRECT_ARGS_STRIDE * 16;
        let shadow_indirect_cap = INDIRECT_ARGS_STRIDE * 16;

        let src_instances_buf = mk_buf("scene3d.cull_src_instances", src_capacity, wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST);
        let visibility_buf = mk_buf("scene3d.cull_visibility", vis_capacity, wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST);
        let drawn_p1_buf = mk_buf("scene3d.cull_drawn_p1", vis_capacity, wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST);
        let main_group_meta_buf = mk_buf("scene3d.cull_main_groups", main_group_cap, wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST);
        let shadow_group_meta_buf =
            mk_buf("scene3d.cull_shadow_groups", shadow_group_cap, wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST);
        let compacted_instances_buf = mk_buf(
            "scene3d.cull_compacted_instances",
            compacted_capacity,
            wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
        );
        let main_indirect_buf = mk_buf(
            "scene3d.cull_main_indirect",
            main_indirect_cap,
            wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::INDIRECT | wgpu::BufferUsages::COPY_DST,
        );
        let shadow_indirect_buf = mk_buf(
            "scene3d.cull_shadow_indirect",
            shadow_indirect_cap,
            wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::INDIRECT | wgpu::BufferUsages::COPY_DST,
        );
        let stats_buf = mk_buf(
            "scene3d.cull_stats",
            STATS_BUF_SIZE,
            wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC | wgpu::BufferUsages::COPY_DST,
        );
        let readbacks = std::array::from_fn(|_| StatsReadbackSlot {
            buf: mk_buf("scene3d.cull_stats_rb", STATS_BUF_SIZE, wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ),
            state: Arc::new(AtomicU8::new(RB_IDLE)),
        });

        let dummy_hiz = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("scene3d.dummy_hiz"),
            size: wgpu::Extent3d { width: 1, height: 1, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::R32Float,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::STORAGE_BINDING,
            view_formats: &[],
        });
        let dummy_hiz_view = dummy_hiz.create_view(&wgpu::TextureViewDescriptor::default());

        Some(Self {
            strategy: IndirectDrawStrategy::MultiDrawIndirect,
            has_first_instance,
            hiz_mip0_1x_bgl,
            hiz_mip0_4x_bgl,
            hiz_down_bgl,
            hiz_mip0_1x_pipe,
            hiz_mip0_4x_pipe,
            hiz_down_pipe,
            hiz_dims_buf,
            hiz: None,
            cull_bgl,
            reset_pipe,
            cull_p1_pipe,
            cull_p2_pipe,
            cull_shadow_pipe,
            cull_uniform_buf,
            shadow_cull_uniform_buf,
            src_instances_buf,
            src_capacity,
            src_count: 0,
            pages: None,
            spill_batches: Default::default(),
            visibility_buf,
            drawn_p1_buf,
            vis_capacity,
            main_group_meta_buf,
            main_group_cap,
            main_groups: Vec::new(),
            shadow_group_meta_buf,
            shadow_group_cap,
            shadow_groups: Vec::new(),
            compacted_instances_buf,
            compacted_capacity,
            main_indirect_buf,
            main_indirect_cap,
            shadow_indirect_buf,
            shadow_indirect_cap,
            stats_buf,
            readbacks,
            next_rb: 0,
            last_stats: GpuCullStats::default(),
            has_readback: false,
            total_src_triangles: 0,
            last_scene_rev: 0,
            last_structure_ver: 0,
            last_morph_layout: 0,
            last_bindings: 0,
            direct_nodes: Default::default(),
            last_node_tf_seq: 0,
            last_gpu_mesh_gen: 0,
            last_shading: ShadingMode::Pbr,
            mesh_versions: HashMap::new(),
            mat_sigs: HashMap::new(),
            batch_slots: HashMap::new(),
            node_slots: HashMap::new(),
            uploads: Default::default(),
            pending: Default::default(),
            managed_nodes: std::collections::HashSet::new(),
            managed_batches: std::collections::HashSet::new(),
            _dummy_hiz: dummy_hiz,
            dummy_hiz_view,
        })
    }

    /// 清空 Hi-Z 有效标记（窗口尺寸、抗锯齿或渲染模式变化时调用，防止误用旧深度）
    pub(crate) fn invalidate_hiz(&mut self) {
        if let Some(hiz) = self.hiz.as_mut() {
            hiz.valid = false;
        }
    }

    /// 源实例总数
    pub(crate) fn instance_count(&self) -> u32 {
        self.src_count
    }

    /// 判断一个普通节点是否可以进入 GPU 驱动剔除（非蒙皮、非变形、非透明、非透射、且资源已就绪）
    fn is_node_eligible(gpu: &GpuState, frame: &FrameData, node: &FrameNode) -> bool {
        if node.mesh.is_some_and(|m|frame.virtual_meshes.contains_key(&m) || frame.hierarchies.contains_key(&m)) {return false;}
        if frame.shading == ShadingMode::XRay || node.morph.is_some() || !node.skin_palette.is_empty() {
            return false;
        }
        let Some(gmat) = gpu.materials.get(&node.mat) else { return false };
        let is_transmission =
            matches!(frame.shading, ShadingMode::Pbr | ShadingMode::WireframeOverlay) && gmat.cached.transmission > 0.001;
        let is_blend = matches!(gmat.cached.alpha_mode, AlphaMode::Blend);
        if is_transmission || is_blend || gpu.pbr.has_vertex_shader(gmat.cached.shader) {
            return false;
        }
        let primary_ready = node.mesh.is_some_and(|mid| gpu.meshes.get(&mid).is_some_and(|gm| gm.index_count > 0 && gm.skin_buf.is_none()));
        let any_lod_ready = node
            .lods
            .iter()
            .any(|l| gpu.meshes.get(&l.mesh).is_some_and(|gm| gm.index_count > 0 && gm.skin_buf.is_none()));
        primary_ready || any_lod_ready
    }

    /// 判断一个独立实例批次是否可以进入 GPU 驱动剔除
    fn is_batch_eligible(gpu: &GpuState, frame: &FrameData, batch: &FrameInstanceBatch) -> bool {
        #[cfg(feature="animation")]
        if batch.animation.is_some(){return false;}
        if frame.virtual_meshes.contains_key(&batch.mesh) || frame.hierarchies.contains_key(&batch.mesh) {return false;}
        if frame.shading == ShadingMode::XRay || batch.transforms.is_empty() {
            return false;
        }
        let Some(gmat) = gpu.materials.get(&batch.mat) else { return false };
        let is_transmission =
            matches!(frame.shading, ShadingMode::Pbr | ShadingMode::WireframeOverlay) && gmat.cached.transmission > 0.001;
        let is_blend = matches!(gmat.cached.alpha_mode, AlphaMode::Blend);
        if is_transmission || is_blend || gpu.pbr.has_vertex_shader(gmat.cached.shader) {
            return false;
        }
        gpu.meshes.get(&batch.mesh).is_some_and(|gm| gm.index_count > 0)
            || batch.lods.iter().any(|l| gpu.meshes.get(&l.mesh).is_some_and(|gm| gm.index_count > 0))
    }

    fn regroup_bindings(&mut self, gpu: &GpuState, frame: &FrameData) -> bool {
        if self.last_structure_ver != frame.versions.structure {
            self.direct_nodes.clear();
            return true;
        }
        let since = self.last_bindings;
        if since == frame.versions.bindings {
            return false;
        }
        self.last_bindings = frame.versions.bindings;
        if frame.dirty_bindings.first().is_none_or(|&(prev, _)| prev > since) {
            self.direct_nodes.clear();
            return true;
        }
        let mut regroup = false;
        for &(_, id) in frame.dirty_bindings.iter().rev().take_while(|&&(prev, _)| prev >= since) {
            if self.direct_nodes.contains(&id) {
                continue;
            }
            if !self.managed_nodes.contains(&id) {
                // 原先半透明、现在可间接绘制的批量节点及时回到 GPU。
                if let Ok(i) = frame.nodes.binary_search_by_key(&id, |n| n.id) {
                    regroup |= Self::is_node_eligible(gpu, frame, &frame.nodes[i]);
                }
                continue;
            }
            regroup = true;
            if self.src_count >= super::AUTO_GPU_CULL_THRESHOLD as u32 && self.node_slots.contains_key(&id) {
                self.direct_nodes.insert(id);
                // 大批换装继续使用间接分组，限制额外直接绘制数。
                if self.direct_nodes.len() > 16 {
                    self.direct_nodes.clear();
                    break;
                }
            }
        }
        regroup
    }

    // 新到的小批普通节点在上传期间由直接绘制路径立即显示。队列清空再统一并入间接分组。
    // 已引用的网格换版、驱逐、LOD 回退和大实例批次仍立即重建，避免复用过期的包围盒或索引数。
    fn defer_regroup(&self, gpu: &GpuState, frame: &FrameData) -> bool {
        if !gpu.uploading_meshes || self.src_count < super::AUTO_GPU_CULL_THRESHOLD as u32
            || self.last_structure_ver != frame.versions.structure
            || frame.instance_batches.iter().any(|b| !b.lods.is_empty() || !self.managed_batches.contains(&b.id))
        {
            return false;
        }
        let mut count = 0;
        for node in &frame.nodes {
            if !node.lods.is_empty() {
                return false;
            }
            if !self.managed_nodes.contains(&node.id) && Self::is_node_eligible(gpu, frame, node) {
                count += node.instances.len().max(1);
                if count > super::AUTO_GPU_CULL_THRESHOLD {
                    return false;
                }
            }
        }
        true
    }

    /// 同步场景实例到 GPU 持久化缓冲：
    /// - 场景未变时零工作量、零上传；
    /// - 仅调用了 `set_instance` 或根节点 `set_transform`/`set_transforms` 时仅增量写回改动的 128 字节槽位；
    /// - 结构或网格/材质变化时重建分组与源实例表。
    pub(crate) fn sync_scene(
        &mut self,
        cx: &mut aureole::gpu::GpuFrameContext<'_>,
        gpu: &GpuState,
        frame: &FrameData,
    ) {
        self.uploads = super::InstanceUploadStats { rebuilds: self.uploads.rebuilds, ..Default::default() };

        // 检查引用过的网格或材质是否发生变更（含流式网格完成上传/被驱逐）
        let meshes_stale = (self.last_gpu_mesh_gen != gpu.mesh_sync_gen && !self.defer_regroup(gpu, frame))
            || self
                .mesh_versions
                .iter()
                .any(|(id, &ver)| gpu.meshes.get(id).is_none_or(|gm| (gm.version, gm.write_seq) != ver));
        let mats_stale = self.mat_sigs.iter().any(|(id, &sig)| {
            gpu.materials.get(id).is_none_or(|gm| {
                let is_trans =
                    matches!(frame.shading, ShadingMode::Pbr | ShadingMode::WireframeOverlay) && gm.cached.transmission > 0.001;
                let is_blend = matches!(gm.cached.alpha_mode, AlphaMode::Blend);
                (is_trans, is_blend, gm.cached.double_sided, gm.cached.shader) != sig
            })
        });

        if self.last_scene_rev == frame.revision
            && self.last_shading == frame.shading
            && !meshes_stale
            && !mats_stale
        {
            return;
        }

        // 判断是否满足纯增量更新条件
        let structure_same = !self.regroup_bindings(gpu, frame)
            && self.last_morph_layout == frame.morph_layout
            && self.last_scene_rev != 0
            && self.last_shading == frame.shading
            && !meshes_stale
            && !mats_stale;

        let eligible = |b: &&FrameInstanceBatch| !self.spill_batches.contains(&b.id) && Self::is_batch_eligible(gpu, frame, b);
        let batches_incrementally_updatable = structure_same
            && frame.instance_batches.iter().filter(eligible).count() == self.batch_slots.len()
            && frame.instance_batches.iter().filter(eligible).all(|b| {
                self.batch_slots
                    .get(&b.id)
                    .is_some_and(|info| info.version == b.version && info.count == b.transforms.len())
            });

        let nodes_incrementally_updatable = structure_same && {
            if frame.node_transform_seq == self.last_node_tf_seq {
                true
            } else {
                let oldest = frame.dirty_node_transforms.first().map_or(u64::MAX, |&(s, _)| s);
                self.last_node_tf_seq + 1 >= oldest
                    && frame
                        .dirty_node_transforms
                        .iter()
                        .filter(|&&(s, _)| s > self.last_node_tf_seq)
                        .all(|&(_, nid)| !self.managed_nodes.contains(&nid) || self.node_slots.contains_key(&nid))
            }
        };

        if structure_same && batches_incrementally_updatable && nodes_incrementally_updatable {
            for batch in &frame.instance_batches {
                let Some(info) = self.batch_slots.get_mut(&batch.id) else { continue };
                if info.edit_seq == batch.edit_seq {
                    continue;
                }
                let encoded_id = batch.id.0 | INSTANCE_BATCH_ID_BIT;
                for slice in &info.lod_slices {
                    batch.transforms.changes_since(info.edit_seq, |range| {
                        for i in range {
                            let m = batch.transforms[i].to_mat4();
                            let bytes = pack_src_instance(
                                m, [1.0; 4], 0, encoded_id, i as u32 + 1, slice.clippable, slice.frustum_cull,
                                slice.cast_shadows, 0, slice.local_sphere.transform(m), slice.main_group,
                                slice.shadow_group, slice.lod_min, slice.lod_max,
                            );
                            let slot = slice.slot_start + i as u32;
                            self.pending.push(slot, &bytes);
                            if let Some(pages) = &mut self.pages { pages.mark(slot); }
                        }
                    });
                }
                info.edit_seq = batch.edit_seq;
            }

            // 2. 增量更新改动的普通节点变换
            if frame.node_transform_seq > self.last_node_tf_seq {
                let mut updated = std::collections::HashSet::new();
                for &(seq, nid) in &frame.dirty_node_transforms {
                    if seq <= self.last_node_tf_seq || !updated.insert(nid) {
                        continue;
                    }
                    let (Ok(index), Some(nslot)) = (frame.nodes.binary_search_by_key(&nid, |n| n.id), self.node_slots.get(&nid)) else {
                        continue;
                    };
                    let world = frame.nodes[index].world;
                    for ls in &nslot.lod_slots {
                        let bytes = pack_src_instance(
                            world,
                            [1.0; 4],
                            0,
                            nid.0,
                            0,
                            ls.clippable,
                            ls.frustum_cull,
                            ls.cast_shadows,
                            ls.outline_tag,
                            ls.local_sphere.transform(world),
                            ls.main_group,
                            ls.shadow_group,
                            ls.lod_min,
                            ls.lod_max,
                        );
                        self.pending.push(ls.slot, &bytes);
                        if let Some(pages) = &mut self.pages { pages.mark(ls.slot); }
                    }
                }
                self.last_node_tf_seq = frame.node_transform_seq;
            }

            self.pending.flush(cx, &self.src_instances_buf, &self.visibility_buf, &mut self.uploads);
            if let Some(pages) = &mut self.pages {
                pages.update(cx, &self.src_instances_buf);
            }
            self.last_scene_rev = frame.revision;
            return;
        }

        // 否则执行全量分组与源实例表重建
        self.rebuild_all(cx.device, cx.queue, gpu, frame);
        pages::Pages::reset(&mut self.pages, cx, self.src_count, &self.src_instances_buf);
    }

    fn rebuild_all(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, gpu: &GpuState, frame: &FrameData) {
        self.uploads.rebuilds += 1;
        self.main_groups.clear();
        self.shadow_groups.clear();
        self.mesh_versions.clear();
        self.mat_sigs.clear();
        self.batch_slots.clear();
        self.node_slots.clear();
        self.managed_nodes.clear();
        self.managed_batches.clear();
        self.spill_batches.clear();

        // 每批保持完整，超出单次存储绑定或调度限制的批次走常规分页绘制。
        let limits = device.limits();
        let binding = limits.max_storage_buffer_binding_size.min(limits.max_buffer_size);
        let mut available = ((1u64 << binding.ilog2()) / SRC_INSTANCE_STRIDE)
            .min(u64::from(limits.max_compute_workgroups_per_dimension) * 64);
        let mut fits = |instances: u32, levels: usize| {
            let Some(left) = available.checked_sub(u64::from(instances) * levels as u64) else { return false };
            available = left;
            true
        };

        // 按 (shader, double_sided, mat, mesh) 归组，保证同管线/同材质的绘制紧邻提交
        type MainGroupKey = (Option<ShaderId>, bool, MaterialId, MeshId);
        let mut main_group_counts: std::collections::BTreeMap<MainGroupKey, u32> = std::collections::BTreeMap::new();
        let mut shadow_group_counts: std::collections::BTreeMap<MeshId, u32> = std::collections::BTreeMap::new();

        // 1. 第一遍统计每个分组的最大实例容量
        for node in &frame.nodes {
            if self.direct_nodes.contains(&node.id) || !Self::is_node_eligible(gpu, frame, node) {
                continue;
            }
            let Some(gmat) = gpu.materials.get(&node.mat) else { continue };
            let count = node.instances.len().max(1) as u32;
            let lod_ranges = resolve_lod_ranges(node.mesh, &node.lods, gpu);
            if lod_ranges.is_empty() {
                continue;
            }
            if !fits(count, lod_ranges.len()) { continue; }
            self.managed_nodes.insert(node.id);
            let is_trans =
                matches!(frame.shading, ShadingMode::Pbr | ShadingMode::WireframeOverlay) && gmat.cached.transmission > 0.001;
            let is_blend = matches!(gmat.cached.alpha_mode, AlphaMode::Blend);
            self.mat_sigs
                .insert(node.mat, (is_trans, is_blend, gmat.cached.double_sided, gmat.cached.shader));
            let cast_shadow = node.cast_shadows && !is_blend && gmat.cached.transmission < 0.85;
            for (li, &(mid, _, _)) in lod_ranges.iter().enumerate() {
                if let Some(gm) = gpu.meshes.get(&mid) {
                    self.mesh_versions.insert(mid, (gm.version, gm.write_seq));
                }
                let key = (gmat.cached.shader, gmat.cached.double_sided, node.mat, mid);
                *main_group_counts.entry(key).or_insert(0) += count;
                if cast_shadow && li == 0 {
                    *shadow_group_counts.entry(mid).or_insert(0) += count;
                }
            }
        }

        for batch in &frame.instance_batches {
            if !Self::is_batch_eligible(gpu, frame, batch) {
                continue;
            }
            let Some(gmat) = gpu.materials.get(&batch.mat) else { continue };
            let count = batch.transforms.len() as u32;
            let lod_ranges = resolve_lod_ranges(Some(batch.mesh), &batch.lods, gpu);
            if lod_ranges.is_empty() {
                continue;
            }
            if !fits(count, lod_ranges.len()) {
                self.spill_batches.insert(batch.id);
                continue;
            }
            self.managed_batches.insert(batch.id);
            let is_trans =
                matches!(frame.shading, ShadingMode::Pbr | ShadingMode::WireframeOverlay) && gmat.cached.transmission > 0.001;
            let is_blend = matches!(gmat.cached.alpha_mode, AlphaMode::Blend);
            self.mat_sigs
                .insert(batch.mat, (is_trans, is_blend, gmat.cached.double_sided, gmat.cached.shader));
            let cast_shadow = batch.cast_shadows && !is_blend && gmat.cached.transmission < 0.85;
            for (li, &(mid, _, _)) in lod_ranges.iter().enumerate() {
                if let Some(gm) = gpu.meshes.get(&mid) {
                    self.mesh_versions.insert(mid, (gm.version, gm.write_seq));
                }
                let key = (gmat.cached.shader, gmat.cached.double_sided, batch.mat, mid);
                *main_group_counts.entry(key).or_insert(0) += count;
                if cast_shadow && li == 0 {
                    *shadow_group_counts.entry(mid).or_insert(0) += count;
                }
            }
        }

        // 2. 分配主通道与阴影通道的输出基址和组号
        let mut main_group_map: HashMap<MainGroupKey, u32> = HashMap::with_capacity(main_group_counts.len());
        let mut main_output_cursor = 0u32;
        for (key, max_inst) in main_group_counts {
            let (shader, double_sided, mat, mesh) = key;
            let Some(gm) = gpu.meshes.get(&mesh) else { continue };
            let gid = self.main_groups.len() as u32;
            main_group_map.insert(key, gid);
            self.main_groups.push(GpuDrawGroup {
                mesh,
                mat,
                shader,
                double_sided,
                index_count: gm.index_count,
                tri_count: gm.index_count / 3,
                output_base: main_output_cursor,
                max_instances: max_inst,
            });
            main_output_cursor += max_inst;
        }

        let mut shadow_group_map: HashMap<MeshId, u32> = HashMap::with_capacity(shadow_group_counts.len());
        let mut shadow_output_cursor = 0u32;
        for (mesh, max_inst) in shadow_group_counts {
            let Some(gm) = gpu.meshes.get(&mesh) else { continue };
            let gid = self.shadow_groups.len() as u32;
            shadow_group_map.insert(mesh, gid);
            self.shadow_groups.push(GpuShadowGroup {
                mesh,
                index_count: gm.index_count,
                output_base: shadow_output_cursor,
                max_instances: max_inst,
            });
            shadow_output_cursor += max_inst;
        }

        // 3. 打包所有源实例（128 字节/条）并记录增量更新映射表
        let total_src = main_output_cursor as usize;
        let mut src_bytes = Vec::with_capacity(total_src * SRC_INSTANCE_STRIDE as usize);
        let mut slot_cursor = 0u32;

        for node in &frame.nodes {
            if !self.managed_nodes.contains(&node.id) {
                continue;
            }
            let Some(gmat) = gpu.materials.get(&node.mat) else { continue };
            let lod_ranges = resolve_lod_ranges(node.mesh, &node.lods, gpu);
            let cast_shadow = node.cast_shadows && !matches!(gmat.cached.alpha_mode, AlphaMode::Blend) && gmat.cached.transmission < 0.85;
            let single = node.instances.is_empty();
            let mut recorded_slots = if single { Vec::with_capacity(lod_ranges.len()) } else { Vec::new() };

            for (li, &(mid, lod_min, lod_max)) in lod_ranges.iter().enumerate() {
                let Some(gm) = gpu.meshes.get(&mid) else { continue };
                let local_sphere = gm.bounds.bounding_sphere();
                let key = (gmat.cached.shader, gmat.cached.double_sided, node.mat, mid);
                let main_g = main_group_map.get(&key).copied().unwrap_or(u32::MAX);
                let shadow_g = if cast_shadow && li == 0 {
                    shadow_group_map.get(&mid).copied().unwrap_or(u32::MAX)
                } else {
                    u32::MAX
                };
                if single {
                    let slot = slot_cursor;
                    slot_cursor += 1;
                    src_bytes.extend_from_slice(&pack_src_instance(
                        node.world,
                        [1.0; 4],
                        0,
                        node.id.0,
                        0,
                        node.clippable,
                        node.frustum_cull,
                        cast_shadow && li == 0,
                        node.outline_tag,
                        local_sphere.transform(node.world),
                        main_g,
                        shadow_g,
                        lod_min,
                        lod_max,
                    ));
                    recorded_slots.push(NodeLodSlot {
                        slot,
                        local_sphere,
                        main_group: main_g,
                        shadow_group: shadow_g,
                        lod_min,
                        lod_max,
                        clippable: node.clippable,
                        frustum_cull: node.frustum_cull,
                        cast_shadows: cast_shadow && li == 0,
                        outline_tag: node.outline_tag,
                    });
                } else {
                    for (inst_idx, inst) in node.instances.iter().enumerate() {
                        let m = node.world * inst.transform.to_mat4();
                        slot_cursor += 1;
                        src_bytes.extend_from_slice(&pack_src_instance(
                            m,
                            inst.color,
                            inst.tile,
                            node.id.0,
                            inst_idx as u32 + 1,
                            node.clippable,
                            node.frustum_cull,
                            cast_shadow && li == 0,
                            node.outline_tag,
                            local_sphere.transform(m),
                            main_g,
                            shadow_g,
                            lod_min,
                            lod_max,
                        ));
                    }
                }
            }
            if single && !recorded_slots.is_empty() {
                self.node_slots.insert(node.id, NodeSlotInfo { lod_slots: recorded_slots });
            }
        }

        for batch in &frame.instance_batches {
            if !self.managed_batches.contains(&batch.id) {
                continue;
            }
            let Some(gmat) = gpu.materials.get(&batch.mat) else { continue };
            let lod_ranges = resolve_lod_ranges(Some(batch.mesh), &batch.lods, gpu);
            let cast_shadow = batch.cast_shadows && !matches!(gmat.cached.alpha_mode, AlphaMode::Blend) && gmat.cached.transmission < 0.85;
            let encoded_id = batch.id.0 | INSTANCE_BATCH_ID_BIT;
            let mut lod_slices = Vec::with_capacity(lod_ranges.len());

            for (li, &(mid, lod_min, lod_max)) in lod_ranges.iter().enumerate() {
                let Some(gm) = gpu.meshes.get(&mid) else { continue };
                let local_sphere = gm.bounds.bounding_sphere();
                let key = (gmat.cached.shader, gmat.cached.double_sided, batch.mat, mid);
                let main_g = main_group_map.get(&key).copied().unwrap_or(u32::MAX);
                let shadow_g = if cast_shadow && li == 0 {
                    shadow_group_map.get(&mid).copied().unwrap_or(u32::MAX)
                } else {
                    u32::MAX
                };
                let start = slot_cursor;
                for (inst_idx, tf) in batch.transforms.iter().enumerate() {
                    let m = tf.to_mat4();
                    slot_cursor += 1;
                    src_bytes.extend_from_slice(&pack_src_instance(
                        m,
                        [1.0; 4],
                        0,
                        encoded_id,
                        inst_idx as u32 + 1,
                        batch.clippable,
                        batch.frustum_cull,
                        cast_shadow && li == 0,
                        0,
                        local_sphere.transform(m),
                        main_g,
                        shadow_g,
                        lod_min,
                        lod_max,
                    ));
                }
                lod_slices.push(BatchLodSlice {
                    slot_start: start,
                    local_sphere,
                    main_group: main_g,
                    shadow_group: shadow_g,
                    lod_min,
                    lod_max,
                    clippable: batch.clippable,
                    frustum_cull: batch.frustum_cull,
                    cast_shadows: cast_shadow && li == 0,
                });
            }
            self.batch_slots.insert(
                batch.id,
                BatchSlotInfo { version: batch.version, edit_seq: batch.edit_seq, count: batch.transforms.len(), lod_slices },
            );
        }

        self.src_count = slot_cursor;
        self.total_src_triangles = self
            .main_groups
            .iter()
            .fold(0u32, |acc, g| acc.saturating_add(g.tri_count.saturating_mul(g.max_instances)));

        // 4. 扩容并上传 GPU 缓冲
        if !src_bytes.is_empty() {
            let needed = src_bytes.len() as u64;
            if needed > self.src_capacity {
                self.src_capacity = needed.next_power_of_two().max(SRC_INSTANCE_STRIDE * 64);
                self.src_instances_buf = device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("scene3d.cull_src_instances"),
                    size: self.src_capacity,
                    usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                });
            }
            queue.write_buffer(&self.src_instances_buf, 0, &src_bytes);
            self.uploads.source_bytes += needed;
            self.uploads.queue_writes = 2;

            let vis_needed = u64::from(self.src_count) * 4;
            if vis_needed > self.vis_capacity {
                self.vis_capacity = vis_needed.next_power_of_two().max(256);
                self.visibility_buf = device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("scene3d.cull_visibility"),
                    size: self.vis_capacity,
                    usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                });
                self.drawn_p1_buf = device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("scene3d.cull_drawn_p1"),
                    size: self.vis_capacity,
                    usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                });
            }
            let init_vis = vec![1u32; self.src_count as usize];
            queue.write_buffer(&self.visibility_buf, 0, &u32_slice_to_bytes(&init_vis));

            let max_out_slots = u64::from(main_output_cursor.max(shadow_output_cursor).max(1));
            let comp_needed = max_out_slots * COMPACTED_INSTANCE_STRIDE;
            if comp_needed > self.compacted_capacity {
                self.compacted_capacity = comp_needed.next_power_of_two().max(COMPACTED_INSTANCE_STRIDE * 64);
                self.compacted_instances_buf = device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("scene3d.cull_compacted_instances"),
                    size: self.compacted_capacity,
                    usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                });
            }
        }

        // 上传主通道分组元数据并确保间接缓冲容量
        if !self.main_groups.is_empty() {
            let mut meta_bytes = Vec::with_capacity(self.main_groups.len() * GROUP_META_STRIDE as usize);
            for g in &self.main_groups {
                let first_inst = if self.has_first_instance { g.output_base } else { 0 };
                for u in [g.index_count, g.output_base, g.tri_count, first_inst] {
                    meta_bytes.extend_from_slice(&u.to_ne_bytes());
                }
            }
            let meta_needed = meta_bytes.len() as u64;
            if meta_needed > self.main_group_cap {
                self.main_group_cap = meta_needed.next_power_of_two().max(GROUP_META_STRIDE * 16);
                self.main_group_meta_buf = device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("scene3d.cull_main_groups"),
                    size: self.main_group_cap,
                    usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                });
            }
            queue.write_buffer(&self.main_group_meta_buf, 0, &meta_bytes);

            let ind_needed = (self.main_groups.len() as u64) * INDIRECT_ARGS_STRIDE;
            if ind_needed > self.main_indirect_cap {
                self.main_indirect_cap = ind_needed.next_power_of_two().max(INDIRECT_ARGS_STRIDE * 16);
                self.main_indirect_buf = device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("scene3d.cull_main_indirect"),
                    size: self.main_indirect_cap,
                    usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::INDIRECT | wgpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                });
            }
        }

        // 上传阴影通道分组元数据并确保间接缓冲容量
        if !self.shadow_groups.is_empty() {
            let mut meta_bytes = Vec::with_capacity(self.shadow_groups.len() * GROUP_META_STRIDE as usize);
            for g in &self.shadow_groups {
                let first_inst = if self.has_first_instance { g.output_base } else { 0 };
                for u in [g.index_count, g.output_base, g.index_count / 3, first_inst] {
                    meta_bytes.extend_from_slice(&u.to_ne_bytes());
                }
            }
            let meta_needed = meta_bytes.len() as u64;
            if meta_needed > self.shadow_group_cap {
                self.shadow_group_cap = meta_needed.next_power_of_two().max(GROUP_META_STRIDE * 16);
                self.shadow_group_meta_buf = device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("scene3d.cull_shadow_groups"),
                    size: self.shadow_group_cap,
                    usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                });
            }
            queue.write_buffer(&self.shadow_group_meta_buf, 0, &meta_bytes);

            let ind_needed = (self.shadow_groups.len() as u64) * INDIRECT_ARGS_STRIDE;
            if ind_needed > self.shadow_indirect_cap {
                self.shadow_indirect_cap = ind_needed.next_power_of_two().max(INDIRECT_ARGS_STRIDE * 16);
                self.shadow_indirect_buf = device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("scene3d.cull_shadow_indirect"),
                    size: self.shadow_indirect_cap,
                    usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::INDIRECT | wgpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                });
            }
        }

        self.last_scene_rev = frame.revision;
        self.last_structure_ver = frame.versions.structure;
        self.last_morph_layout = frame.morph_layout;
        self.last_bindings = frame.versions.bindings;
        self.last_node_tf_seq = frame.node_transform_seq;
        self.last_gpu_mesh_gen = gpu.mesh_sync_gen;
        self.last_shading = frame.shading;
    }

}
