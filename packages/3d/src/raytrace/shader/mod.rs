//! 路径追踪 WGSL 着色器源码与按特性拼接：
//! - [`build_path_trace_wgsl`]：同一份路径追踪着色主体，按后端能力（硬件光线查询 / 软件 BVH、
//!   贴图绑定数组 / 回退）以及重开销特性位 [`PtShaderFeatures`]（运动模糊 / 体积介质 / 随机游走次表面）
//!   做 WGSL 预处理拼接；轻量特性（景深薄透镜、大量光源 Light BVH、发光三角形直接采样、贴图光锥 LOD）
//!   则通过 uniform 条件门控，避免开关参数时频繁重编译管线，同时保证未启用特性时零运行时开销；
//! - [`PT_BLIT_WGSL`]：将路径追踪输出（全分辨率或降分辨率预览放大）的 HDR 颜色与线性深度转换后的反向深度写进主渲染通道。

mod bsdf;
mod integrator;
mod trace;

use self::{bsdf::*, integrator::*, trace::*};
/// 按需编译进 WGSL 着色器的重开销特性位（减少未启用时的寄存器压力与代码体积）
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub(crate) struct PtShaderFeatures {
    /// 快门开启且存在相机或实例运动
    pub(crate) motion: bool,
    /// 场景存在内部体积介质材质或开启全局大气雾
    pub(crate) volume: bool,
    /// 场景存在随机游走次表面散射材质
    pub(crate) sss: bool,
    /// 仅有玻璃时需要跟踪嵌套的折射介质
    pub(crate) glass: bool,
}

/// 按后端能力与特性位拼接路径追踪计算着色器源码（硬件光线查询与软件 BVH 共用同一份着色主体）
pub(crate) fn build_path_trace_wgsl(hardware_rt: bool, binding_array: bool, features: PtShaderFeatures) -> String {
    let mut src = String::with_capacity(64_000);
    if hardware_rt {
        src.push_str("enable wgpu_ray_query;\n");
    }
    if binding_array {
        src.push_str("enable wgpu_binding_array;\n");
    }
    src.push_str(if features.glass { "const HAS_GLASS = true;\n" } else { "const HAS_GLASS = false;\n" });
    src.push_str(crate::geometry::GEOMETRY_VERTEX_WGSL);
    src.push_str(COMMON_DECLS_WGSL);
    src.push_str(crate::pbr::BRDF_WGSL);
    if binding_array {
        src.push_str(TEX_BINDING_ARRAY_WGSL);
    } else {
        src.push_str(TEX_FALLBACK_WGSL);
    }
    src.push_str(crate::renderer::TILE_UV_WGSL);
    src.push_str(crate::renderer::RAY_TEXEL_WGSL);
    src.push_str(SURFACE_UV_WGSL);
    if features.motion {
        src.push_str(MOTION_ENABLED_WGSL);
    } else {
        src.push_str(MOTION_DISABLED_WGSL);
    }
    src.push_str(CANDIDATE_ALPHA_WGSL);

    if hardware_rt {
        if features.motion {
            src.push_str(HW_MOTION_BVH_BINDINGS_WGSL);
            src.push_str(BVH_TRAVERSAL_WGSL);
            src.push_str(HW_TRACE_MOTION_WGSL);
        } else {
            src.push_str(HW_TRACE_STATIC_WGSL);
        }
        if features.sss {
            if features.motion {
                src.push_str(HW_SAME_INST_MOTION_WGSL);
            } else {
                src.push_str(HW_SAME_INST_STATIC_WGSL);
            }
        }
    } else {
        src.push_str(SW_BVH_BINDINGS_WGSL);
        src.push_str(BVH_TRAVERSAL_WGSL);
        src.push_str(SW_TRACE_WGSL);
        if features.sss {
            src.push_str(SW_SAME_INST_WGSL);
        }
    }

    if features.volume {
        src.push_str(VOLUME_HELPERS_WGSL);
    } else {
        src.push_str(VOLUME_DISABLED_WGSL);
    }

    src.push_str(SHADING_AND_LIGHTS_WGSL);

    if features.volume {
        src.push_str(VOLUME_NEE_WGSL);
    }
    if features.sss {
        src.push_str(SSS_WALK_WGSL);
    }

    // 拼接主路径循环：按特性位插入对应分支，未启用时完全不进入着色器
    src.push_str(MAIN_HEADER_WGSL);
    if features.motion {
        src.push_str(MAIN_PRIMARY_RAY_MOTION_WGSL);
    } else {
        src.push_str(MAIN_PRIMARY_RAY_STATIC_WGSL);
    }
    src.push_str(MAIN_DOF_AND_CONE_WGSL);
    src.push_str(MAIN_LOOP_BEGIN_WGSL);
    if features.volume {
        src.push_str(MAIN_VOLUME_STEP_WGSL);
    }
    src.push_str(MAIN_MISS_WGSL);
    src.push_str(MAIN_SURFACE_SETUP_WGSL);
    if features.volume {
        src.push_str(MAIN_PURE_VOLUME_BOUNDARY_WGSL);
    }
    src.push_str(MAIN_SURFACE_SHADE_AND_TRANS_WGSL);
    if features.sss {
        src.push_str(MAIN_BSDF_AND_NEE_SSS_WGSL);
    } else {
        src.push_str(MAIN_BSDF_AND_NEE_STD_WGSL);
    }
    src.push_str(MAIN_LOOP_END_WGSL);
    src
}

const COMMON_DECLS_WGSL: &str = r#"
struct PtUniform {
    view_proj: mat4x4<f32>,
    inv_view_proj: mat4x4<f32>,
    // xyz = 相机位置（相对场景原点），w = 是否正交（> 0.5）
    camera_pos: vec4<f32>,
    // xyz = 相机单位前向向量，w = 近裁剪面距离
    camera_forward: vec4<f32>,
    // x = width, y = height, z = prev_samples, w = spp
    frame_info: vec4<u32>,
    // x = max_bounces, y = local_light_count, z = env_w, w = env_h
    config: vec4<u32>,
    // x = 软件 TLAS（或硬件运动实例 TLAS）根节点下标（空为 0xFFFFFFFF），y = 生效剖切平面数，z = 场景是否存在体积材质，w = 自适应 8×8 分块列数
    bvh_info: vec4<u32>,
    // x = clamp_indirect, y = env_intensity, z = env_rotation, w = env_has_cdf (> 0.5)
    env_params: vec4<f32>,
    // xyz = 指向方向光的单位向量, w = 方向光强度
    dir_light_dir: vec4<f32>,
    // xyz = 方向光线性 RGB, w = 预留
    dir_light_color: vec4<f32>,
    // xyz = 背景线性 RGB, w = 背景模式 (0=studio, 1=sky/grad, 2=solid, 3=transparent, 4=hdr)
    backdrop_color: vec4<f32>,
    // x = dark_backdrop, y = fog_density, z = fog_start, w = fog_height_base
    backdrop_fog0: vec4<f32>,
    // xyz = fog_color, w = fog_height_falloff
    fog_color: vec4<f32>,
    // xyz = fog_inscattering_color, w = fog_max_opacity
    fog_sun: vec4<f32>,
    // x = fog_inscattering_intensity, yzw = 预留
    extra: vec4<f32>,
    // xyz = 当前相机右向量, w = tan(fov_y/2) 或正交 half_height
    cam_right_fov: vec4<f32>,
    // xyz = 当前相机真上向量, w = 宽高比 aspect
    cam_up_aspect: vec4<f32>,
    // x = lens_radius (<= 0 关景深), y = focus_distance, z = pixel_cone_spread, w = motion_span (<= 0 关运动模糊)
    lens_params: vec4<f32>,
    // xyz = 上一帧相机位置, w = 上一帧 tan(fov_y/2) 或 half_height
    prev_cam_pos: vec4<f32>,
    // 上一帧相机朝向四元数
    prev_cam_quat: vec4<f32>,
    // 当前帧相机朝向四元数（已与 prev_cam_quat 同半球对齐）
    curr_cam_quat: vec4<f32>,
    // x = light_bvh_node_count, y = emissive_v4_offset, z = emissive_count,
    // w = flags (bit0=camera_has_motion, bit1=force_uniform_lights, bit2=disable_emissive_nee, bit3=force_mip0, bit4=disable_equiangular)
    light_accel_info: vec4<u32>,
    // x = emissive_total_power, y = inv_emissive_total_power, z = adaptive_noise_threshold (<= 0 关闭), w = 预留
    emissive_params: vec4<f32>,
    // 剖切平面：xyz = 归一化法线（指向被剖掉一侧），w = 平面方程常数 d
    clip_planes: array<vec4<f32>, 12>,
    // 剖切面盖色：rgb = 线性盖色，w > 0.5 表示启用盖
    clip_caps: array<vec4<f32>, 12>,
};

struct InstanceRecord {
    // x = vertex_offset, y = index_offset, z = mat_idx, w = 光线掩码（bit0 主光线，bit1 阴影光线）
    geom_info: vec4<u32>,
    // x = BVH 底层根节点下标, y = 三角形数量, z = bit0 受剖切影响、bit3 起是贴图块编号, w = motion_flag (bit0=本实例在快门内运动)
    bvh_info: vec4<u32>,
    // object_to_world 行主序 3×4（静止或当前帧）
    o2w_r0: vec4<f32>,
    o2w_r1: vec4<f32>,
    o2w_r2: vec4<f32>,
    // world_to_object 行主序 3×4（静止或当前帧）
    w2o_r0: vec4<f32>,
    w2o_r1: vec4<f32>,
    w2o_r2: vec4<f32>,
    // 法线矩阵列主序 3×3（静止或当前帧）
    normal_c0: vec4<f32>,
    normal_c1: vec4<f32>,
    normal_c2: vec4<f32>,
    inst_color: vec4<f32>,
    // 运动模糊上一帧 / 当前帧 TRS（仅 motion_flag != 0 时读取）
    prev_t: vec4<f32>,
    prev_q: vec4<f32>,
    prev_s: vec4<f32>,
    curr_t: vec4<f32>,
    curr_q: vec4<f32>,
    curr_s: vec4<f32>,
};

struct PtMaterial {
    base_color: vec4<f32>,
    // xyz = emissive, w = alpha_cutoff
    emissive_cutoff: vec4<f32>,
    // x = metallic, y = roughness, z = reflectance, w = clearcoat
    pbr: vec4<f32>,
    // x = clearcoat_roughness, y = normal_scale, z = occlusion_strength, w = transmission
    extra: vec4<f32>,
    // x = ior, y = thickness, z = cos_uv_rot, w = sin_uv_rot
    trans: vec4<f32>,
    // xyz = attenuation_color, w = volume_anisotropy (g)
    attenuation: vec4<f32>,
    // xy = uv_scale, zw = uv_offset
    uv_xform: vec4<f32>,
    // xyz = volume_scattering_color, w = volume_density (<= 0 表示无内部体积)
    volume: vec4<f32>,
    // xyz = subsurface_color, w = subsurface_radius (<= 0 表示无次表面散射)
    subsurface: vec4<f32>,
    // x = base_color_tex, y = mr_tex, z = normal_tex, w = occlusion_tex (-1 表示无)
    tex0: vec4<i32>,
    // x = emissive_tex, y = alpha_mode (0=Opaque, 1=Mask, 2=Blend), z = flags (bit0=double_sided, bit1=unlit, bit2=pixelated),
    // w = 贴图的列数 << 12 | 行数
    tex1: vec4<i32>,
};

struct PtLight {
    pos_range: vec4<f32>,
    dir_kind: vec4<f32>,
    color_inner: vec4<f32>,
    params: vec4<f32>,
};

// 硬件光线查询与软件 BVH 共用的统一命中信息结构
struct PtHit {
    hit: bool,
    t: f32,
    instance_idx: u32,
    primitive_idx: u32,
    barycentrics: vec2<f32>,
    front_face: bool,
};

struct RayObj {
    o: vec3<f32>,
    d: vec3<f32>,
};

@group(0) @binding(0) var<uniform> pt: PtUniform;
// 4 层累积数组：
//   层 0 = (sum_rgb, sum_alpha)
//   层 1 = (m2_luma, mean_luma, pixel_samples, sum_luma2)（Welford 在线亮度矩与像素实际样本数）
//   层 2 = (sum_albedo_rgb, sum_depth)
//   层 3 = (sum_normal_xyz, sum_hit_count)
@group(0) @binding(1) var accum_in: texture_2d_array<f32>;
@group(0) @binding(2) var accum_out: texture_storage_2d_array<rgba32float, write>;
// 3 层 Rgba16Float 输出数组：层 0 = HDR 颜色，层 1 = 世界法线（.a 命中占比），层 2 = 反照率
@group(0) @binding(3) var out_rgba16: texture_storage_2d_array<rgba16float, write>;
// 首次命中线性视图深度（世界单位，0.0 表示背景未命中）
@group(0) @binding(4) var depth_out: texture_storage_2d<r32float, write>;
@group(0) @binding(5) var env_tex: texture_2d<f32>;
@group(0) @binding(6) var env_sampler: sampler;
@group(0) @binding(7) var env_cdf_tex: texture_2d<f32>;
@group(0) @binding(8) var brdf_lut: texture_2d<f32>;
@group(0) @binding(9) var brdf_sampler: sampler;
// 8×8 块自适应采样收敛标记纹理（尺寸 [tiles_x, tiles_y]，R32Uint：0 = 活跃，1 = 已收敛跳过）
@group(0) @binding(10) var tile_state_tex: texture_2d<u32>;

@group(1) @binding(1) var<storage, read> vertices: array<PoolVertex>;
@group(1) @binding(2) var<storage, read> indices: array<u32>;
@group(1) @binding(4) var<storage, read> instances: array<InstanceRecord>;
@group(1) @binding(5) var<storage, read> materials: array<PtMaterial>;
@group(1) @binding(6) var<storage, read> local_lights: array<PtLight>;
@group(1) @binding(7) var<storage, read> light_accel: array<vec4<f32>>;

const PI: f32 = 3.14159265359;
const TAU: f32 = 6.28318530718;
const INV_PI: f32 = 0.31830988618;
const INV_TAU: f32 = 0.15915494309;
const INV_FOUR_PI: f32 = 0.07957747155;

fn pcg_hash(v: u32) -> u32 {
    let state = v * 747796405u + 2891336453u;
    let word = ((state >> ((state >> 28u) + 4u)) ^ state) * 277803737u;
    return (word >> 22u) ^ word;
}

fn pcg_next(state: ptr<function, u32>) -> u32 {
    let old = *state;
    *state = old * 747796405u + 2891336453u;
    let word = ((old >> ((old >> 28u) + 4u)) ^ old) * 277803737u;
    return (word >> 22u) ^ word;
}

fn rand_f32(state: ptr<function, u32>) -> f32 {
    return f32(pcg_next(state) >> 8u) * (1.0 / 16777216.0);
}

fn rgb_luma(c: vec3<f32>) -> f32 {
    return dot(max(c, vec3<f32>(0.0)), vec3<f32>(0.2126, 0.7152, 0.0722));
}

// Shirley-Chiu 同心圆盘映射：在单位圆盘上均匀采样薄透镜点
fn sample_concentric_disk(u1: f32, u2: f32) -> vec2<f32> {
    let a = 2.0 * u1 - 1.0;
    let b = 2.0 * u2 - 1.0;
    if (abs(a) < 1e-6 && abs(b) < 1e-6) {
        return vec2<f32>(0.0, 0.0);
    }
    var r = 0.0;
    var theta = 0.0;
    if (abs(a) > abs(b)) {
        r = a;
        theta = (PI * 0.25) * (b / a);
    } else {
        r = b;
        theta = (PI * 0.5) - (PI * 0.25) * (a / b);
    }
    return vec2<f32>(r * cos(theta), r * sin(theta));
}

fn transform_point_3x4(r0: vec4<f32>, r1: vec4<f32>, r2: vec4<f32>, p: vec3<f32>) -> vec3<f32> {
    let p4 = vec4<f32>(p, 1.0);
    return vec3<f32>(dot(r0, p4), dot(r1, p4), dot(r2, p4));
}

fn transform_dir_3x4(r0: vec4<f32>, r1: vec4<f32>, r2: vec4<f32>, d: vec3<f32>) -> vec3<f32> {
    return vec3<f32>(dot(r0.xyz, d), dot(r1.xyz, d), dot(r2.xyz, d));
}

fn transform_uv(uv: vec2<f32>, uv_xform: vec4<f32>, cos_r: f32, sin_r: f32) -> vec2<f32> {
    let s = uv * uv_xform.xy;
    let r = vec2<f32>(s.x * cos_r + s.y * sin_r, -s.x * sin_r + s.y * cos_r);
    return r + uv_xform.zw;
}
"#;

const SURFACE_UV_WGSL: &str = r#"
// 材质的 UV 变换，再落到实例用的那一块贴图里
fn surface_uv(uv: vec2<f32>, mat: PtMaterial, inst: InstanceRecord) -> vec2<f32> {
    let t = transform_uv(uv, mat.uv_xform, mat.trans.z, mat.trans.w);
    return pick_texel(t, mat.tex0.x, mat.tex1, inst.bvh_info.z >> 3u);
}
"#;

const TEX_BINDING_ARRAY_WGSL: &str = r#"
@group(2) @binding(0) var mat_textures: binding_array<texture_2d<f32>>;
@group(2) @binding(1) var mat_sampler: sampler;

fn mat_tex_size(tex_idx: i32) -> vec2<u32> {
    return textureDimensions(mat_textures[u32(tex_idx)]);
}

fn sample_mat_tex(tex_idx: i32, uv: vec2<f32>) -> vec4<f32> {
    return textureSampleLevel(mat_textures[u32(tex_idx)], mat_sampler, uv, 0.0);
}

fn sample_mat_tex_lod(tex_idx: i32, uv: vec2<f32>, lod_base: f32) -> vec4<f32> {
    let tex = mat_textures[u32(tex_idx)];
    if ((pt.light_accel_info.w & 8u) != 0u || lod_base < -50.0) {
        return textureSampleLevel(tex, mat_sampler, uv, 0.0);
    }
    let dims = vec2<f32>(textureDimensions(tex, 0));
    let lod = max(lod_base + 0.5 * log2(max(dims.x * dims.y, 1.0)), 0.0);
    return textureSampleLevel(tex, mat_sampler, uv, lod);
}
"#;

const TEX_FALLBACK_WGSL: &str = r#"
@group(2) @binding(0) var mat_fallback_tex: texture_2d<f32>;
@group(2) @binding(1) var mat_sampler: sampler;

fn mat_tex_size(tex_idx: i32) -> vec2<u32> {
    return textureDimensions(mat_fallback_tex);
}

fn sample_mat_tex(tex_idx: i32, uv: vec2<f32>) -> vec4<f32> {
    let _unused = tex_idx;
    return textureSampleLevel(mat_fallback_tex, mat_sampler, uv, 0.0);
}

fn sample_mat_tex_lod(tex_idx: i32, uv: vec2<f32>, lod_base: f32) -> vec4<f32> {
    let _u0 = tex_idx;
    let _u1 = lod_base;
    return textureSampleLevel(mat_fallback_tex, mat_sampler, uv, 0.0);
}
"#;

const MOTION_DISABLED_WGSL: &str = r#"
fn inst_w2o_ray(inst: InstanceRecord, origin: vec3<f32>, dir: vec3<f32>, ray_time: f32) -> RayObj {
    let _unused = ray_time;
    var r: RayObj;
    r.o = transform_point_3x4(inst.w2o_r0, inst.w2o_r1, inst.w2o_r2, origin);
    r.d = transform_dir_3x4(inst.w2o_r0, inst.w2o_r1, inst.w2o_r2, dir);
    return r;
}

fn inst_o2w_point(inst: InstanceRecord, p: vec3<f32>, ray_time: f32) -> vec3<f32> {
    let _unused = ray_time;
    return transform_point_3x4(inst.o2w_r0, inst.o2w_r1, inst.o2w_r2, p);
}

fn inst_o2w_dir(inst: InstanceRecord, d: vec3<f32>, ray_time: f32) -> vec3<f32> {
    let _unused = ray_time;
    return transform_dir_3x4(inst.o2w_r0, inst.o2w_r1, inst.o2w_r2, d);
}

fn inst_normal_dir(inst: InstanceRecord, n: vec3<f32>, ray_time: f32) -> vec3<f32> {
    let _unused = ray_time;
    return mat3x3<f32>(inst.normal_c0.xyz, inst.normal_c1.xyz, inst.normal_c2.xyz) * n;
}
"#;

const MOTION_ENABLED_WGSL: &str = r#"
fn quat_rot(q: vec4<f32>, v: vec3<f32>) -> vec3<f32> {
    let u = q.xyz;
    let t = 2.0 * cross(u, v);
    return v + t * q.w + cross(u, t);
}

fn quat_rot_inv(q: vec4<f32>, v: vec3<f32>) -> vec3<f32> {
    return quat_rot(vec4<f32>(-q.xyz, q.w), v);
}

fn quat_slerp(q0: vec4<f32>, q1_in: vec4<f32>, t: f32) -> vec4<f32> {
    var q1 = q1_in;
    var d = dot(q0, q1);
    if (d < 0.0) {
        d = -d;
        q1 = -q1;
    }
    if (d > 0.9995) {
        return normalize(mix(q0, q1, t));
    }
    let theta = acos(clamp(d, -1.0, 1.0));
    let inv_sin = 1.0 / max(sin(theta), 1e-6);
    let a = sin((1.0 - t) * theta) * inv_sin;
    let b = sin(t * theta) * inv_sin;
    return normalize(q0 * a + q1 * b);
}

fn safe_inv_scale(s: vec3<f32>) -> vec3<f32> {
    let eps = 1e-6;
    return vec3<f32>(
        1.0 / select(s.x, select(-eps, eps, s.x >= 0.0), abs(s.x) < eps),
        1.0 / select(s.y, select(-eps, eps, s.y >= 0.0), abs(s.y) < eps),
        1.0 / select(s.z, select(-eps, eps, s.z >= 0.0), abs(s.z) < eps),
    );
}

fn inst_w2o_ray(inst: InstanceRecord, origin: vec3<f32>, dir: vec3<f32>, ray_time: f32) -> RayObj {
    var r: RayObj;
    if ((inst.bvh_info.w & 1u) != 0u) {
        let tr = mix(inst.prev_t.xyz, inst.curr_t.xyz, ray_time);
        let q = quat_slerp(inst.prev_q, inst.curr_q, ray_time);
        let inv_s = safe_inv_scale(mix(inst.prev_s.xyz, inst.curr_s.xyz, ray_time));
        r.o = quat_rot_inv(q, origin - tr) * inv_s;
        r.d = quat_rot_inv(q, dir) * inv_s;
        return r;
    }
    r.o = transform_point_3x4(inst.w2o_r0, inst.w2o_r1, inst.w2o_r2, origin);
    r.d = transform_dir_3x4(inst.w2o_r0, inst.w2o_r1, inst.w2o_r2, dir);
    return r;
}

fn inst_o2w_point(inst: InstanceRecord, p: vec3<f32>, ray_time: f32) -> vec3<f32> {
    if ((inst.bvh_info.w & 1u) != 0u) {
        let tr = mix(inst.prev_t.xyz, inst.curr_t.xyz, ray_time);
        let q = quat_slerp(inst.prev_q, inst.curr_q, ray_time);
        let s = mix(inst.prev_s.xyz, inst.curr_s.xyz, ray_time);
        return quat_rot(q, p * s) + tr;
    }
    return transform_point_3x4(inst.o2w_r0, inst.o2w_r1, inst.o2w_r2, p);
}

fn inst_o2w_dir(inst: InstanceRecord, d: vec3<f32>, ray_time: f32) -> vec3<f32> {
    if ((inst.bvh_info.w & 1u) != 0u) {
        let q = quat_slerp(inst.prev_q, inst.curr_q, ray_time);
        let s = mix(inst.prev_s.xyz, inst.curr_s.xyz, ray_time);
        return quat_rot(q, d * s);
    }
    return transform_dir_3x4(inst.o2w_r0, inst.o2w_r1, inst.o2w_r2, d);
}

fn inst_normal_dir(inst: InstanceRecord, n: vec3<f32>, ray_time: f32) -> vec3<f32> {
    if ((inst.bvh_info.w & 1u) != 0u) {
        let q = quat_slerp(inst.prev_q, inst.curr_q, ray_time);
        let inv_s = safe_inv_scale(mix(inst.prev_s.xyz, inst.curr_s.xyz, ray_time));
        return quat_rot(q, n * inv_s);
    }
    return mat3x3<f32>(inst.normal_c0.xyz, inst.normal_c1.xyz, inst.normal_c2.xyz) * n;
}
"#;

/// 全屏合成通道：将路径追踪的显示 HDR 颜色（支持降分辨率预览时双线性放大）与首次命中线性深度转换后的反向深度写进主渲染通道，
/// 供后续的参考网格、线和点、自定义通道与变换手柄按深度叠加
pub(crate) const PT_BLIT_WGSL: &str = r#"
struct BlitUniform {
    // x = near, y = far, z = is_ortho (> 0.5), w = 预留
    proj_params: vec4<f32>,
};

@group(0) @binding(0) var pt_hdr: texture_2d<f32>;
@group(0) @binding(1) var pt_depth: texture_2d<f32>;
@group(0) @binding(2) var pt_sampler: sampler;
@group(0) @binding(3) var<uniform> blit: BlitUniform;

struct VsOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

struct FsOut {
    @location(0) color: vec4<f32>,
    @builtin(frag_depth) depth: f32,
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

@fragment
fn fs_main(in: VsOut) -> FsOut {
    let uv = clamp(in.uv, vec2<f32>(0.0), vec2<f32>(1.0));
    let d_dims = vec2<i32>(textureDimensions(pt_depth));
    let d_px = clamp(vec2<i32>(uv * vec2<f32>(d_dims)), vec2<i32>(0), d_dims - vec2<i32>(1));
    let lin_d = textureLoad(pt_depth, d_px, 0).r;

    var rev_z = 0.0;
    if (lin_d > 0.0) {
        if (blit.proj_params.z > 0.5) {
            let span = max(blit.proj_params.y - blit.proj_params.x, 1e-4);
            rev_z = clamp(1.0 - lin_d / span, 0.0, 1.0);
        } else {
            rev_z = clamp(blit.proj_params.x / lin_d, 0.0, 1.0);
        }
    }

    var out: FsOut;
    out.color = textureSampleLevel(pt_hdr, pt_sampler, uv, 0.0);
    out.depth = rev_z;
    return out;
}
"#;
