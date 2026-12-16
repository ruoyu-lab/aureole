//! 选中与悬停物体屏幕空间轮廓通道：
//! - 没有选中也没有悬停时完全跳过、不建任何管线与渲染目标，保证零开销；
//! - 将选中/悬停节点及其子树按组编号画进单采样 `R16Uint` 遮罩（一份无遮挡全量 `mask_all`，一份对照主场景深度
//!   `depth_sample_view` 过滤出的可见部分 `mask_vis`；同时遵守剖切面与骨骼/变形动画）；
//! - 宽度按物理像素（`逻辑宽度 × 缩放`）计算：常规宽度（`<= 10` 物理像素）单遍精确圆盘求距，超宽轮廓自动走
//!   `Rgba16Uint` 跳跃洪泛（JFA+1），边缘做 1 像素平滑抗锯齿，多重采样下边缘依然锐利不糊；
//! - 在色调映射之后、变换手柄（Gizmo）之前叠加到 `target_view`，光栅与路径追踪模式统一生效。

use aureole::gpu::wgpu;

use crate::math::Mat4;
use crate::renderer::batches::DrawBatch;
use crate::renderer::shadow::{CLIP_UNIFORM_SIZE, pack_clip_uniform};
use crate::renderer::{GpuMesh, NodeMorphCache, instance_layout, skin_layout, vertex_layout};
use crate::scene::{MeshId, NodeId, OccludedOutline, ResolvedClipPlane, SelectionStyle};

/// 遮罩通道统一缓冲单槽大小（`mat4(64) + vec4*2(32) + clip(208) = 304` 字节）与动态偏移对齐步长（512 字节）
const MASK_UNIFORM_SIZE: u64 = 64 + 32 + CLIP_UNIFORM_SIZE;
const MASK_UNIFORM_STRIDE: u64 = 512;
const COMPOSITE_UNIFORM_SIZE: u64 = 48;
const JFA_STEP_STRIDE: u64 = 256;
const JFA_MAX_STEPS: usize = 8;
/// 直接精确圆盘搜索的物理像素宽度阈值，超过该宽度自动切换跳跃洪泛（JFA）
const DIRECT_MAX_WIDTH_PX: f32 = 10.0;

fn outline_mask_wgsl(multisampled: bool) -> String {
    let (depth_decl, depth_load) = if multisampled {
        (
            "@group(0) @binding(2) var scene_depth: texture_depth_multisampled_2d;",
            "fn load_scene_depth_min(p: vec2<i32>) -> f32 {\n    let d0 = textureLoad(scene_depth, p, 0);\n    let d1 = textureLoad(scene_depth, p, 1);\n    let d2 = textureLoad(scene_depth, p, 2);\n    let d3 = textureLoad(scene_depth, p, 3);\n    return min(min(d0, d1), min(d2, d3));\n}",
        )
    } else {
        (
            "@group(0) @binding(2) var scene_depth: texture_depth_2d;",
            "fn load_scene_depth_min(p: vec2<i32>) -> f32 {\n    return textureLoad(scene_depth, p, 0);\n}",
        )
    };
    format!(
        r#"
struct MaskUniform {{
    view_proj: mat4x4<f32>,
    // x = check_scene_depth (> 0.5), y = depth_w, z = depth_h, w = target_w
    params0: vec4<f32>,
    // x = target_h, yzw = 预留
    params1: vec4<f32>,
    clip_info: vec4<u32>,
    clip_planes: array<vec4<f32>, 12>,
}};

@group(0) @binding(0) var<uniform> u: MaskUniform;
@group(0) @binding(1) var<storage, read> skin_mats: array<mat4x4<f32>>;
{depth_decl}

{depth_load}

struct VsOut {{
    @builtin(position) clip: vec4<f32>,
    @location(0) world_pos: vec3<f32>,
    @location(1) @interpolate(flat) tag: u32,
    @location(2) @interpolate(flat) clippable: u32,
}};

@vertex
fn vs_static(
    @location(0) position: vec3<f32>,
    @location(5) m0: vec4<f32>,
    @location(6) m1: vec4<f32>,
    @location(7) m2: vec4<f32>,
    @location(8) m3: vec4<f32>,
    @location(10) inst_info: vec4<u32>,
) -> VsOut {{
    let model = mat4x4<f32>(m0, m1, m2, m3);
    let world_p = model * vec4<f32>(position, 1.0);
    var out: VsOut;
    out.clip = u.view_proj * world_p;
    out.world_pos = world_p.xyz;
    out.tag = inst_info.w >> 16u;
    out.clippable = inst_info.w & 1u;
    return out;
}}

@vertex
fn vs_skinned(
    @location(0) position: vec3<f32>,
    @location(5) m0: vec4<f32>,
    @location(6) m1: vec4<f32>,
    @location(7) m2: vec4<f32>,
    @location(8) m3: vec4<f32>,
    @location(10) inst_info: vec4<u32>,
    @location(11) joints: vec4<u32>,
    @location(12) weights: vec4<f32>,
) -> VsOut {{
    let model = mat4x4<f32>(m0, m1, m2, m3);
    var p = vec4<f32>(position, 1.0);
    if (inst_info.x > 0u) {{
        let base = inst_info.x - 1u;
        let sm = skin_mats[base + joints.x] * weights.x
               + skin_mats[base + joints.y] * weights.y
               + skin_mats[base + joints.z] * weights.z
               + skin_mats[base + joints.w] * weights.w;
        p = sm * p;
    }}
    let world_p = model * p;
    var out: VsOut;
    out.clip = u.view_proj * world_p;
    out.world_pos = world_p.xyz;
    out.tag = inst_info.w >> 16u;
    out.clippable = inst_info.w & 1u;
    return out;
}}

@fragment
fn fs_mask(in: VsOut) -> @location(0) u32 {{
    if (in.tag == 0u) {{
        discard;
    }}
    if (in.clippable != 0u) {{
        let count = u.clip_info.x;
        for (var i = 0u; i < count; i = i + 1u) {{
            let pl = u.clip_planes[i];
            if (dot(pl.xyz, in.world_pos) > pl.w) {{
                discard;
            }}
        }}
    }}
    if (u.params0.x > 0.5) {{
        let depth_dims = vec2<i32>(i32(u.params0.y), i32(u.params0.z));
        let target_dims = max(vec2<f32>(u.params0.w, u.params1.x), vec2<f32>(1.0));
        let scaled = in.clip.xy * (vec2<f32>(depth_dims) / target_dims);
        let d_px = clamp(vec2<i32>(scaled), vec2<i32>(0), depth_dims - vec2<i32>(1));
        let scene_z = load_scene_depth_min(d_px);
        let tol = max(2e-4, in.clip.z * 0.015);
        if (scene_z > in.clip.z + tol) {{
            discard;
        }}
    }}
    return in.tag;
}}
"#
    )
}

const OUTLINE_COMPOSITE_WGSL: &str = r#"
struct CompositeUniform {
    select_color: vec4<f32>,
    hover_color: vec4<f32>,
    // x = width_px, y = occluded_mode (0=Draw, 1=Faded, 2=Hidden), z = width, w = height
    params: vec4<f32>,
};

@group(0) @binding(0) var<uniform> u: CompositeUniform;
@group(0) @binding(1) var mask_all: texture_2d<u32>;
@group(0) @binding(2) var mask_vis: texture_2d<u32>;
@group(0) @binding(3) var jfa_seeds: texture_2d<u32>;

@vertex
fn vs_main(@builtin(vertex_index) vid: u32) -> @builtin(position) vec4<f32> {
    let verts = array<vec2<f32>, 3>(
        vec2<f32>(-1.0, -1.0),
        vec2<f32>( 3.0, -1.0),
        vec2<f32>(-1.0,  3.0),
    );
    return vec4<f32>(verts[vid], 0.0, 1.0);
}

fn eval_occluded_cov(cov_all: f32, cov_vis: f32, occ_mode: u32) -> f32 {
    let cov_occ = max(cov_all - cov_vis, 0.0);
    if (occ_mode == 0u) {
        return cov_all;
    }
    if (occ_mode == 1u) {
        return cov_vis + cov_occ * 0.35;
    }
    return cov_vis;
}

@fragment
fn fs_direct(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    let dims = vec2<i32>(i32(u.params.z), i32(u.params.w));
    let p = clamp(vec2<i32>(pos.xy), vec2<i32>(0), dims - vec2<i32>(1));
    let my_all = textureLoad(mask_all, p, 0).r;
    let w = max(u.params.x, 0.5);
    let occ_mode = u32(u.params.y + 0.5);

    if (my_all == 0u) {
        let r_f = w + 1.0;
        let r_i = i32(ceil(w)) + 1;
        let max_d2 = r_f * r_f;
        var best_all_d2 = 1e20;
        var best_all_id = 0u;
        var best_vis_d2 = 1e20;
        var best_vis_id = 0u;
        for (var dy = -r_i; dy <= r_i; dy = dy + 1) {
            let py = p.y + dy;
            if (py < 0 || py >= dims.y) { continue; }
            for (var dx = -r_i; dx <= r_i; dx = dx + 1) {
                let d2 = f32(dx * dx + dy * dy);
                if (d2 > max_d2) { continue; }
                let px = p.x + dx;
                if (px < 0 || px >= dims.x) { continue; }
                let q = vec2<i32>(px, py);
                let id_a = textureLoad(mask_all, q, 0).r;
                if (id_a != 0u) {
                    let better = d2 < best_all_d2 - 1e-4
                        || (abs(d2 - best_all_d2) <= 1e-4 && (id_a & 0x8000u) == 0u && (best_all_id & 0x8000u) != 0u);
                    if (better) {
                        best_all_d2 = d2;
                        best_all_id = id_a;
                    }
                }
                let id_v = textureLoad(mask_vis, q, 0).r;
                if (id_v != 0u) {
                    let better_v = d2 < best_vis_d2 - 1e-4
                        || (abs(d2 - best_vis_d2) <= 1e-4 && (id_v & 0x8000u) == 0u && (best_vis_id & 0x8000u) != 0u);
                    if (better_v) {
                        best_vis_d2 = d2;
                        best_vis_id = id_v;
                    }
                }
            }
        }
        if (best_all_id == 0u) {
            discard;
        }
        let cov_all = clamp(r_f - sqrt(best_all_d2), 0.0, 1.0);
        let cov_vis = select(0.0, clamp(r_f - sqrt(best_vis_d2), 0.0, 1.0), best_vis_id != 0u);
        let cov = eval_occluded_cov(cov_all, cov_vis, occ_mode);
        if (cov <= 0.001) {
            discard;
        }
        let win_id = select(best_all_id, best_vis_id, occ_mode == 2u || (best_vis_id != 0u && cov_vis >= cov_all - 0.01));
        let col = select(u.select_color, u.hover_color, (win_id & 0x8000u) != 0u);
        let a = col.a * cov;
        return vec4<f32>(col.rgb * a, a);
    }

    // 两个不同独立选中/悬停物体接触处画出清晰分隔线（同一选中子树共享同 ID，内部不画线）
    let half_r_f = max(w * 0.5, 0.5) + 1.0;
    let half_r_i = i32(ceil(w * 0.5)) + 1;
    let half_max_d2 = half_r_f * half_r_f;
    var sep_all_d2 = 1e20;
    var sep_vis_d2 = 1e20;
    var sep_id = 0u;
    for (var dy = -half_r_i; dy <= half_r_i; dy = dy + 1) {
        let py = p.y + dy;
        if (py < 0 || py >= dims.y) { continue; }
        for (var dx = -half_r_i; dx <= half_r_i; dx = dx + 1) {
            let d2 = f32(dx * dx + dy * dy);
            if (d2 > half_max_d2 || d2 <= 0.0) { continue; }
            let px = p.x + dx;
            if (px < 0 || px >= dims.x) { continue; }
            let q = vec2<i32>(px, py);
            let id_a = textureLoad(mask_all, q, 0).r;
            if (id_a != 0u && id_a != my_all && d2 < sep_all_d2) {
                sep_all_d2 = d2;
                sep_id = id_a;
            }
            let id_v = textureLoad(mask_vis, q, 0).r;
            if (id_v != 0u && id_v != my_all && d2 < sep_vis_d2) {
                sep_vis_d2 = d2;
            }
        }
    }
    if (sep_id == 0u) {
        discard;
    }
    let cov_all = clamp(half_r_f - sqrt(sep_all_d2), 0.0, 1.0);
    let cov_vis = select(0.0, clamp(half_r_f - sqrt(sep_vis_d2), 0.0, 1.0), sep_vis_d2 < 1e19);
    let cov = eval_occluded_cov(cov_all, cov_vis, occ_mode);
    if (cov <= 0.001) {
        discard;
    }
    let col = select(u.select_color, u.hover_color, (my_all & 0x8000u) != 0u);
    let a = col.a * cov;
    return vec4<f32>(col.rgb * a, a);
}

@fragment
fn fs_jfa(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    let dims = vec2<i32>(i32(u.params.z), i32(u.params.w));
    let p = clamp(vec2<i32>(pos.xy), vec2<i32>(0), dims - vec2<i32>(1));
    if (textureLoad(mask_all, p, 0).r != 0u) {
        discard;
    }
    let seeds = textureLoad(jfa_seeds, p, 0);
    if (seeds.x == 0xFFFFu) {
        discard;
    }
    let w = max(u.params.x, 0.5);
    let r_f = w + 1.0;
    let occ_mode = u32(u.params.y + 0.5);
    let pf = vec2<f32>(p);

    let sa = vec2<i32>(i32(seeds.x), i32(seeds.y));
    let da = length(vec2<f32>(sa) - pf);
    let cov_all = clamp(r_f - da, 0.0, 1.0);
    if (cov_all <= 0.001) {
        discard;
    }

    var cov_vis = 0.0;
    var id_vis = 0u;
    if (seeds.z != 0xFFFFu) {
        let sv = vec2<i32>(i32(seeds.z), i32(seeds.w));
        let dv = length(vec2<f32>(sv) - pf);
        cov_vis = clamp(r_f - dv, 0.0, 1.0);
        id_vis = textureLoad(mask_vis, clamp(sv, vec2<i32>(0), dims - vec2<i32>(1)), 0).r;
    }
    let cov = eval_occluded_cov(cov_all, cov_vis, occ_mode);
    if (cov <= 0.001) {
        discard;
    }
    let id_all = textureLoad(mask_all, clamp(sa, vec2<i32>(0), dims - vec2<i32>(1)), 0).r;
    let win_id = select(id_all, id_vis, occ_mode == 2u || (id_vis != 0u && cov_vis >= cov_all - 0.01));
    let col = select(u.select_color, u.hover_color, (win_id & 0x8000u) != 0u);
    let a = col.a * cov;
    return vec4<f32>(col.rgb * a, a);
}
"#;

const JFA_WGSL: &str = r#"
struct JfaUniform {
    // x = step_px, y = width, z = height, w = 预留
    info: vec4<u32>,
};

@group(0) @binding(0) var<uniform> u: JfaUniform;
@group(0) @binding(1) var src_a: texture_2d<u32>;
@group(0) @binding(2) var src_b: texture_2d<u32>;

@vertex
fn vs_main(@builtin(vertex_index) vid: u32) -> @builtin(position) vec4<f32> {
    let verts = array<vec2<f32>, 3>(
        vec2<f32>(-1.0, -1.0),
        vec2<f32>( 3.0, -1.0),
        vec2<f32>(-1.0,  3.0),
    );
    return vec4<f32>(verts[vid], 0.0, 1.0);
}

@fragment
fn fs_init(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<u32> {
    let dims = vec2<i32>(i32(u.info.y), i32(u.info.z));
    let p = clamp(vec2<i32>(pos.xy), vec2<i32>(0), dims - vec2<i32>(1));
    let a = textureLoad(src_a, p, 0).r;
    let v = textureLoad(src_b, p, 0).r;
    let ux = u32(p.x);
    let uy = u32(p.y);
    return vec4<u32>(
        select(0xFFFFu, ux, a != 0u),
        select(0xFFFFu, uy, a != 0u),
        select(0xFFFFu, ux, v != 0u),
        select(0xFFFFu, uy, v != 0u),
    );
}

@fragment
fn fs_step(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<u32> {
    let dims = vec2<i32>(i32(u.info.y), i32(u.info.z));
    let p = clamp(vec2<i32>(pos.xy), vec2<i32>(0), dims - vec2<i32>(1));
    let pf = vec2<f32>(p);
    let step_i = i32(u.info.x);

    var best_a = vec2<u32>(0xFFFFu, 0xFFFFu);
    var best_a_d2 = 1e20;
    var best_v = vec2<u32>(0xFFFFu, 0xFFFFu);
    var best_v_d2 = 1e20;

    for (var dy = -1; dy <= 1; dy = dy + 1) {
        let qy = p.y + dy * step_i;
        if (qy < 0 || qy >= dims.y) { continue; }
        for (var dx = -1; dx <= 1; dx = dx + 1) {
            let qx = p.x + dx * step_i;
            if (qx < 0 || qx >= dims.x) { continue; }
            let s = textureLoad(src_a, vec2<i32>(qx, qy), 0);
            if (s.x != 0xFFFFu) {
                let d = vec2<f32>(f32(s.x), f32(s.y)) - pf;
                let d2 = dot(d, d);
                if (d2 < best_a_d2) {
                    best_a_d2 = d2;
                    best_a = s.xy;
                }
            }
            if (s.z != 0xFFFFu) {
                let d = vec2<f32>(f32(s.z), f32(s.w)) - pf;
                let d2 = dot(d, d);
                if (d2 < best_v_d2) {
                    best_v_d2 = d2;
                    best_v = s.zw;
                }
            }
        }
    }
    return vec4<u32>(best_a.x, best_a.y, best_v.x, best_v.y);
}
"#;

struct OutlineTargets {
    size: [u32; 2],
    _mask_all: wgpu::Texture,
    mask_all_view: wgpu::TextureView,
    _mask_vis: wgpu::Texture,
    mask_vis_view: wgpu::TextureView,
    _mask_depth: wgpu::Texture,
    mask_depth_view: wgpu::TextureView,
    composite_bg_direct: wgpu::BindGroup,
    jfa: Option<JfaTargets>,
}

struct JfaTargets {
    _tex: [wgpu::Texture; 2],
    views: [wgpu::TextureView; 2],
    init_bg: wgpu::BindGroup,
    step_bgs: [wgpu::BindGroup; 2],
    composite_bgs: [wgpu::BindGroup; 2],
}

pub(crate) struct OutlinePass {
    mask_bgl: wgpu::BindGroupLayout,
    mask_uniform_buf: wgpu::Buffer,
    static_cull: wgpu::RenderPipeline,
    static_double: wgpu::RenderPipeline,
    skinned_cull: wgpu::RenderPipeline,
    skinned_double: wgpu::RenderPipeline,
    composite_bgl: wgpu::BindGroupLayout,
    composite_shader: wgpu::ShaderModule,
    composite_uniform_buf: wgpu::Buffer,
    composite_direct: wgpu::RenderPipeline,
    composite_jfa: wgpu::RenderPipeline,
    target_format: wgpu::TextureFormat,
    jfa_bgl: wgpu::BindGroupLayout,
    jfa_uniform_buf: wgpu::Buffer,
    jfa_init_pipeline: wgpu::RenderPipeline,
    jfa_step_pipeline: wgpu::RenderPipeline,
    _dummy_jfa_tex: wgpu::Texture,
    dummy_jfa_view: wgpu::TextureView,
    targets: Option<OutlineTargets>,
}

impl OutlinePass {
    pub(crate) fn new(device: &wgpu::Device, target_format: wgpu::TextureFormat, sample_count: u32) -> Self {
        let multisampled = sample_count > 1;
        let mask_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("scene3d.outline_mask_shader"),
            source: wgpu::ShaderSource::Wgsl(outline_mask_wgsl(multisampled).into()),
        });
        let mask_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("scene3d.outline_mask_bgl"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: true,
                        min_binding_size: wgpu::BufferSize::new(MASK_UNIFORM_SIZE),
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::VERTEX,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Storage { read_only: true },
                        has_dynamic_offset: false,
                        min_binding_size: wgpu::BufferSize::new(64),
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Depth,
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled,
                    },
                    count: None,
                },
            ],
        });
        let mask_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("scene3d.outline_mask_layout"),
            bind_group_layouts: &[Some(&mask_bgl)],
            immediate_size: 0,
        });
        let mask_uniform_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("scene3d.outline_mask_uniform"),
            size: MASK_UNIFORM_STRIDE * 2,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        let make_mask_pipe = |entry: &str, skinned: bool, double_sided: bool| {
            let buffers_static = [Some(vertex_layout()), Some(instance_layout())];
            let buffers_skinned = [Some(vertex_layout()), Some(instance_layout()), Some(skin_layout())];
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some("scene3d.outline_mask_pipeline"),
                layout: Some(&mask_layout),
                vertex: wgpu::VertexState {
                    module: &mask_shader,
                    entry_point: Some(entry),
                    compilation_options: Default::default(),
                    buffers: if skinned { &buffers_skinned } else { &buffers_static },
                },
                fragment: Some(wgpu::FragmentState {
                    module: &mask_shader,
                    entry_point: Some("fs_mask"),
                    compilation_options: Default::default(),
                    targets: &[Some(wgpu::ColorTargetState {
                        format: wgpu::TextureFormat::R16Uint,
                        blend: None,
                        write_mask: wgpu::ColorWrites::ALL,
                    })],
                }),
                primitive: wgpu::PrimitiveState {
                    topology: wgpu::PrimitiveTopology::TriangleList,
                    front_face: wgpu::FrontFace::Ccw,
                    cull_mode: if double_sided { None } else { Some(wgpu::Face::Back) },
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
        };

        let uint_tex = |binding: u32| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Texture {
                sample_type: wgpu::TextureSampleType::Uint,
                view_dimension: wgpu::TextureViewDimension::D2,
                multisampled: false,
            },
            count: None,
        };
        let composite_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("scene3d.outline_composite_bgl"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: wgpu::BufferSize::new(COMPOSITE_UNIFORM_SIZE),
                    },
                    count: None,
                },
                uint_tex(1),
                uint_tex(2),
                uint_tex(3),
            ],
        });
        let composite_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("scene3d.outline_composite_shader"),
            source: wgpu::ShaderSource::Wgsl(OUTLINE_COMPOSITE_WGSL.into()),
        });
        let composite_uniform_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("scene3d.outline_composite_uniform"),
            size: COMPOSITE_UNIFORM_SIZE,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let composite_direct = create_composite_pipeline(device, &composite_shader, &composite_bgl, target_format, "fs_direct");
        let composite_jfa = create_composite_pipeline(device, &composite_shader, &composite_bgl, target_format, "fs_jfa");

        let jfa_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("scene3d.outline_jfa_bgl"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: true,
                        min_binding_size: wgpu::BufferSize::new(16),
                    },
                    count: None,
                },
                uint_tex(1),
                uint_tex(2),
            ],
        });
        let jfa_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("scene3d.outline_jfa_shader"),
            source: wgpu::ShaderSource::Wgsl(JFA_WGSL.into()),
        });
        let jfa_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("scene3d.outline_jfa_layout"),
            bind_group_layouts: &[Some(&jfa_bgl)],
            immediate_size: 0,
        });
        let make_jfa_pipe = |entry: &str| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some("scene3d.outline_jfa_pipeline"),
                layout: Some(&jfa_layout),
                vertex: wgpu::VertexState {
                    module: &jfa_shader,
                    entry_point: Some("vs_main"),
                    compilation_options: Default::default(),
                    buffers: &[],
                },
                fragment: Some(wgpu::FragmentState {
                    module: &jfa_shader,
                    entry_point: Some(entry),
                    compilation_options: Default::default(),
                    targets: &[Some(wgpu::ColorTargetState {
                        format: wgpu::TextureFormat::Rgba16Uint,
                        blend: None,
                        write_mask: wgpu::ColorWrites::ALL,
                    })],
                }),
                primitive: wgpu::PrimitiveState::default(),
                depth_stencil: None,
                multisample: wgpu::MultisampleState::default(),
                multiview_mask: None,
                cache: None,
            })
        };
        let jfa_init_pipeline = make_jfa_pipe("fs_init");
        let jfa_step_pipeline = make_jfa_pipe("fs_step");
        let jfa_uniform_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("scene3d.outline_jfa_uniform"),
            size: JFA_STEP_STRIDE * JFA_MAX_STEPS as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        let dummy_jfa_tex = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("scene3d.outline_dummy_jfa"),
            size: wgpu::Extent3d { width: 1, height: 1, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba16Uint,
            usage: wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        });
        let dummy_jfa_view = dummy_jfa_tex.create_view(&wgpu::TextureViewDescriptor::default());

        Self {
            mask_bgl,
            mask_uniform_buf,
            static_cull: make_mask_pipe("vs_static", false, false),
            static_double: make_mask_pipe("vs_static", false, true),
            skinned_cull: make_mask_pipe("vs_skinned", true, false),
            skinned_double: make_mask_pipe("vs_skinned", true, true),
            composite_bgl,
            composite_shader,
            composite_uniform_buf,
            composite_direct,
            composite_jfa,
            target_format,
            jfa_bgl,
            jfa_uniform_buf,
            jfa_init_pipeline,
            jfa_step_pipeline,
            _dummy_jfa_tex: dummy_jfa_tex,
            dummy_jfa_view,
            targets: None,
        }
    }

    pub(crate) fn ensure_target_format(&mut self, device: &wgpu::Device, target_format: wgpu::TextureFormat) {
        if self.target_format != target_format {
            self.composite_direct =
                create_composite_pipeline(device, &self.composite_shader, &self.composite_bgl, target_format, "fs_direct");
            self.composite_jfa =
                create_composite_pipeline(device, &self.composite_shader, &self.composite_bgl, target_format, "fs_jfa");
            self.target_format = target_format;
        }
    }

    fn ensure_targets(&mut self, device: &wgpu::Device, size: [u32; 2], need_jfa: bool) {
        let size = [size[0].max(1), size[1].max(1)];
        if !self.targets.as_ref().is_some_and(|t| t.size == size) {
            let extent = wgpu::Extent3d { width: size[0], height: size[1], depth_or_array_layers: 1 };
            let make_mask = |label| {
                let tex = device.create_texture(&wgpu::TextureDescriptor {
                    label: Some(label),
                    size: extent,
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format: wgpu::TextureFormat::R16Uint,
                    usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
                    view_formats: &[],
                });
                let view = tex.create_view(&wgpu::TextureViewDescriptor::default());
                (tex, view)
            };
            let (mask_all, mask_all_view) = make_mask("scene3d.outline_mask_all");
            let (mask_vis, mask_vis_view) = make_mask("scene3d.outline_mask_vis");
            let mask_depth = device.create_texture(&wgpu::TextureDescriptor {
                label: Some("scene3d.outline_mask_depth"),
                size: extent,
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Depth32Float,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
                view_formats: &[],
            });
            let mask_depth_view = mask_depth.create_view(&wgpu::TextureViewDescriptor::default());
            let composite_bg_direct = build_composite_bg(
                device,
                &self.composite_bgl,
                &self.composite_uniform_buf,
                &mask_all_view,
                &mask_vis_view,
                &self.dummy_jfa_view,
            );
            self.targets = Some(OutlineTargets {
                size,
                _mask_all: mask_all,
                mask_all_view,
                _mask_vis: mask_vis,
                mask_vis_view,
                _mask_depth: mask_depth,
                mask_depth_view,
                composite_bg_direct,
                jfa: None,
            });
        }
        if need_jfa
            && let Some(t) = self.targets.as_mut()
            && t.jfa.is_none()
        {
            let extent = wgpu::Extent3d { width: size[0], height: size[1], depth_or_array_layers: 1 };
            let make_jfa = |label| {
                let tex = device.create_texture(&wgpu::TextureDescriptor {
                    label: Some(label),
                    size: extent,
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format: wgpu::TextureFormat::Rgba16Uint,
                    usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
                    view_formats: &[],
                });
                let view = tex.create_view(&wgpu::TextureViewDescriptor::default());
                (tex, view)
            };
            let (t0, v0) = make_jfa("scene3d.outline_jfa_0");
            let (t1, v1) = make_jfa("scene3d.outline_jfa_1");
            let init_bg = build_jfa_bg(device, &self.jfa_bgl, &self.jfa_uniform_buf, &t.mask_all_view, &t.mask_vis_view);
            let step_bg0 = build_jfa_bg(device, &self.jfa_bgl, &self.jfa_uniform_buf, &v0, &v0);
            let step_bg1 = build_jfa_bg(device, &self.jfa_bgl, &self.jfa_uniform_buf, &v1, &v1);
            let comp0 = build_composite_bg(device, &self.composite_bgl, &self.composite_uniform_buf, &t.mask_all_view, &t.mask_vis_view, &v0);
            let comp1 = build_composite_bg(device, &self.composite_bgl, &self.composite_uniform_buf, &t.mask_all_view, &t.mask_vis_view, &v1);
            t.jfa = Some(JfaTargets {
                _tex: [t0, t1],
                views: [v0, v1],
                init_bg,
                step_bgs: [step_bg0, step_bg1],
                composite_bgs: [comp0, comp1],
            });
        }
    }

    /// 编码遮罩生成（全量 + 可见）及屏幕空间找边叠加通道（画在色调映射之后的 `target_view` 上）
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn encode(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        target_view: &wgpu::TextureView,
        target_size: [u32; 2],
        depth_sample_view: &wgpu::TextureView,
        depth_size: [u32; 2],
        scale_factor: f32,
        view_proj: Mat4,
        style: SelectionStyle,
        clip_planes: &[ResolvedClipPlane],
        instance_buf: &wgpu::Buffer,
        skin_buf: &wgpu::Buffer,
        meshes: &std::collections::HashMap<MeshId, GpuMesh>,
        node_morphs: &std::collections::HashMap<NodeId, NodeMorphCache>,
        batches: &[&[DrawBatch]],
        timer: &mut crate::renderer::gpu_timer::FramePassRecorder<'_>,
    ) {
        let scale = if scale_factor.is_finite() && scale_factor > 0.0 { scale_factor } else { 1.0 };
        let width_px = (style.width.max(0.0) * scale).clamp(0.0, 64.0);
        if width_px <= 0.05 || target_size[0] == 0 || target_size[1] == 0 {
            return;
        }
        let use_jfa = width_px > DIRECT_MAX_WIDTH_PX;
        self.ensure_targets(device, target_size, use_jfa);
        let Some(targets) = self.targets.as_ref() else { return };

        // 1. 写入遮罩统一缓冲（槽 0 = 全量无深度比较，槽 1 = 对照主场景深度过滤可见部分）
        let mut mask_buf = vec![0u8; (MASK_UNIFORM_STRIDE * 2) as usize];
        for (slot, check_depth) in [(0usize, 0.0_f32), (1usize, 1.0_f32)] {
            let mut slot_bytes = Vec::with_capacity(MASK_UNIFORM_SIZE as usize);
            view_proj.write_bytes(&mut slot_bytes);
            for f in [
                check_depth,
                depth_size[0].max(1) as f32,
                depth_size[1].max(1) as f32,
                target_size[0].max(1) as f32,
                target_size[1].max(1) as f32,
                0.0,
                0.0,
                0.0,
            ] {
                slot_bytes.extend_from_slice(&f.to_ne_bytes());
            }
            pack_clip_uniform(clip_planes, &mut slot_bytes);
            let start = slot * MASK_UNIFORM_STRIDE as usize;
            mask_buf[start..start + slot_bytes.len()].copy_from_slice(&slot_bytes);
        }
        queue.write_buffer(&self.mask_uniform_buf, 0, &mask_buf);

        let mask_bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("scene3d.outline_mask_bg"),
            layout: &self.mask_bgl,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                        buffer: &self.mask_uniform_buf,
                        offset: 0,
                        size: wgpu::BufferSize::new(MASK_UNIFORM_SIZE),
                    }),
                },
                wgpu::BindGroupEntry { binding: 1, resource: skin_buf.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::TextureView(depth_sample_view) },
            ],
        });

        // 2. 分别画 mask_all 与 mask_vis 两张单采样 R16Uint 遮罩
        let mask_passes = [
            ("scene3d.outline_mask_all_pass", &targets.mask_all_view, 0u32),
            ("scene3d.outline_mask_vis_pass", &targets.mask_vis_view, MASK_UNIFORM_STRIDE as u32),
        ];
        for (label, color_view, dyn_off) in mask_passes {
            let ts = timer.render_pass_writes("后处理");
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some(label),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: color_view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT), store: wgpu::StoreOp::Store },
                })],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: &targets.mask_depth_view,
                    depth_ops: Some(wgpu::Operations { load: wgpu::LoadOp::Clear(0.0), store: wgpu::StoreOp::Discard }),
                    stencil_ops: None,
                }),
                timestamp_writes: ts,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pass.set_bind_group(0, &mask_bg, &[dyn_off]);
            pass.set_vertex_buffer(1, instance_buf.slice(..));

            for list in batches {
                for b in *list {
                    if b.outline_tag == 0 {
                        continue;
                    }
                    let Some(gm) = meshes.get(&b.mesh) else { continue };
                    let pipe = match (b.skinned, b.double_sided) {
                        (true, true) => &self.skinned_double,
                        (true, false) => &self.skinned_cull,
                        (false, true) => &self.static_double,
                        (false, false) => &self.static_cull,
                    };
                    pass.set_pipeline(pipe);
                    let vbuf = if b.has_morph {
                        node_morphs.get(&b.node).map_or(&gm.vertex_buf, |c| &c.vertex_buf)
                    } else {
                        &gm.vertex_buf
                    };
                    pass.set_vertex_buffer(0, gm.vertices(vbuf));
                    if b.skinned {
                        let Some(sb) = &gm.skin_buf else { continue };
                        pass.set_vertex_buffer(2, sb.slice(..));
                    }
                    pass.set_index_buffer(gm.indices(), wgpu::IndexFormat::Uint32);
                    pass.draw_indexed(0..gm.index_count, 0, b.first_instance..(b.first_instance + b.instance_count));
                }
            }
        }

        // 3. 超宽轮廓走 JFA+1 跳跃洪泛，否则直接单遍精确圆盘求距
        let mut jfa_final_idx = 0usize;
        if use_jfa
            && let Some(jfa) = targets.jfa.as_ref()
        {
            let mut steps = Vec::new();
            let mut s = (width_px.ceil() as u32).next_power_of_two().min(64);
            while s >= 1 {
                steps.push(s);
                if s == 1 {
                    break;
                }
                s /= 2;
            }
            // JFA+1 额外补一遍 step=1 提高对角线精度
            if steps.len() + 1 < JFA_MAX_STEPS {
                steps.push(1);
            }
            let mut jfa_bytes = vec![0u8; JFA_STEP_STRIDE as usize * JFA_MAX_STEPS];
            let write_slot = |buf: &mut [u8], slot: usize, step_px: u32| {
                let off = slot * JFA_STEP_STRIDE as usize;
                for (i, u) in [step_px, target_size[0], target_size[1], 0u32].into_iter().enumerate() {
                    buf[off + i * 4..off + (i + 1) * 4].copy_from_slice(&u.to_ne_bytes());
                }
            };
            write_slot(&mut jfa_bytes, 0, 0);
            for (i, &step_px) in steps.iter().enumerate() {
                if i + 1 < JFA_MAX_STEPS {
                    write_slot(&mut jfa_bytes, i + 1, step_px);
                }
            }
            queue.write_buffer(&self.jfa_uniform_buf, 0, &jfa_bytes);

            // Init: mask_all & mask_vis -> jfa[0]
            {
                let ts = timer.render_pass_writes("后处理");
                let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("scene3d.outline_jfa_init"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: &jfa.views[0],
                        depth_slice: None,
                        resolve_target: None,
                        ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT), store: wgpu::StoreOp::Store },
                    })],
                    depth_stencil_attachment: None,
                    timestamp_writes: ts,
                    occlusion_query_set: None,
                    multiview_mask: None,
                });
                pass.set_pipeline(&self.jfa_init_pipeline);
                pass.set_bind_group(0, &jfa.init_bg, &[0]);
                pass.draw(0..3, 0..1);
            }
            let mut src_idx = 0usize;
            for i in 0..steps.len().min(JFA_MAX_STEPS - 1) {
                let dst_idx = 1 - src_idx;
                let ts = timer.render_pass_writes("后处理");
                let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("scene3d.outline_jfa_step"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: &jfa.views[dst_idx],
                        depth_slice: None,
                        resolve_target: None,
                        ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT), store: wgpu::StoreOp::Store },
                    })],
                    depth_stencil_attachment: None,
                    timestamp_writes: ts,
                    occlusion_query_set: None,
                    multiview_mask: None,
                });
                pass.set_pipeline(&self.jfa_step_pipeline);
                pass.set_bind_group(0, &jfa.step_bgs[src_idx], &[((i + 1) as u64 * JFA_STEP_STRIDE) as u32]);
                pass.draw(0..3, 0..1);
                src_idx = dst_idx;
            }
            jfa_final_idx = src_idx;
        }

        // 4. 写入合成参数并叠到色调映射后的 target_view 上
        let sel_lin = style.color.to_linear();
        let hov_lin = style.hover_color.to_linear();
        let occ_mode = match style.occluded {
            OccludedOutline::Draw => 0.0_f32,
            OccludedOutline::Faded => 1.0_f32,
            OccludedOutline::Hidden => 2.0_f32,
        };
        let mut comp_bytes = [0u8; COMPOSITE_UNIFORM_SIZE as usize];
        let vals = [
            sel_lin[0],
            sel_lin[1],
            sel_lin[2],
            sel_lin[3],
            hov_lin[0],
            hov_lin[1],
            hov_lin[2],
            hov_lin[3],
            width_px,
            occ_mode,
            target_size[0] as f32,
            target_size[1] as f32,
        ];
        for (i, f) in vals.into_iter().enumerate() {
            comp_bytes[i * 4..(i + 1) * 4].copy_from_slice(&f.to_ne_bytes());
        }
        queue.write_buffer(&self.composite_uniform_buf, 0, &comp_bytes);

        let ts = timer.render_pass_writes("后处理");
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("scene3d.outline_composite_pass"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: target_view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations { load: wgpu::LoadOp::Load, store: wgpu::StoreOp::Store },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: ts,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        if use_jfa
            && let Some(jfa) = targets.jfa.as_ref()
        {
            pass.set_pipeline(&self.composite_jfa);
            pass.set_bind_group(0, &jfa.composite_bgs[jfa_final_idx], &[]);
        } else {
            pass.set_pipeline(&self.composite_direct);
            pass.set_bind_group(0, &targets.composite_bg_direct, &[]);
        }
        pass.draw(0..3, 0..1);
    }
}

fn create_composite_pipeline(
    device: &wgpu::Device,
    shader: &wgpu::ShaderModule,
    bgl: &wgpu::BindGroupLayout,
    target_format: wgpu::TextureFormat,
    entry: &str,
) -> wgpu::RenderPipeline {
    let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some("scene3d.outline_composite_layout"),
        bind_group_layouts: &[Some(bgl)],
        immediate_size: 0,
    });
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("scene3d.outline_composite_pipeline"),
        layout: Some(&layout),
        vertex: wgpu::VertexState {
            module: shader,
            entry_point: Some("vs_main"),
            compilation_options: Default::default(),
            buffers: &[],
        },
        fragment: Some(wgpu::FragmentState {
            module: shader,
            entry_point: Some(entry),
            compilation_options: Default::default(),
            targets: &[Some(wgpu::ColorTargetState {
                format: target_format,
                blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                write_mask: wgpu::ColorWrites::ALL,
            })],
        }),
        primitive: wgpu::PrimitiveState::default(),
        depth_stencil: None,
        multisample: wgpu::MultisampleState::default(),
        multiview_mask: None,
        cache: None,
    })
}

fn build_composite_bg(
    device: &wgpu::Device,
    bgl: &wgpu::BindGroupLayout,
    uniform_buf: &wgpu::Buffer,
    mask_all: &wgpu::TextureView,
    mask_vis: &wgpu::TextureView,
    jfa_view: &wgpu::TextureView,
) -> wgpu::BindGroup {
    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("scene3d.outline_composite_bg"),
        layout: bgl,
        entries: &[
            wgpu::BindGroupEntry { binding: 0, resource: uniform_buf.as_entire_binding() },
            wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(mask_all) },
            wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::TextureView(mask_vis) },
            wgpu::BindGroupEntry { binding: 3, resource: wgpu::BindingResource::TextureView(jfa_view) },
        ],
    })
}

fn build_jfa_bg(
    device: &wgpu::Device,
    bgl: &wgpu::BindGroupLayout,
    uniform_buf: &wgpu::Buffer,
    src_a: &wgpu::TextureView,
    src_b: &wgpu::TextureView,
) -> wgpu::BindGroup {
    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("scene3d.outline_jfa_bg"),
        layout: bgl,
        entries: &[
            wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                    buffer: uniform_buf,
                    offset: 0,
                    size: wgpu::BufferSize::new(16),
                }),
            },
            wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(src_a) },
            wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::TextureView(src_b) },
        ],
    })
}
