//! 内置纯 WGSL 渲染着色器集合（Cook-Torrance PBR + Clearcoat + 物理透射玻璃折射 + GPU 骨骼蒙皮 +
//! IBL + 3 级 CSM 软阴影 + 3D Clustered Forward 256 盏多光源与局部光软阴影图集 + 解析距离/高度大气雾 +
//! 建模检视模式 + 无限抗锯齿参考网格/阴影地板 + 拓扑线框叠加 + Bloom/SSAO + AgX/ACES 色调映射）。

mod overlay;
pub use overlay::*;
mod shadow_pick;
pub use shadow_pick::SHADOW_WGSL;
pub(crate) use shadow_pick::{custom_deform_shader_source, custom_pick_shader_source, custom_shadow_shader_source};

/// 贴图平分成几块（[`crate::Material3D::tile_grid`]）时，把块里的 UV 换到整张贴图上。`grid` 是列数、行数，`texels` 是贴图大小；
/// 往里夹半个纹素，平滑过滤不带进旁边的图块。光栅化、混合光追、路径追踪的着色器都拼上它
pub(crate) const TILE_UV_WGSL: &str = r#"
fn tile_uv(uv: vec2<f32>, tile: u32, grid: vec2<u32>, texels: vec2<u32>) -> vec2<f32> {
    if (grid.x * grid.y <= 1u) {
        return uv;
    }
    let cells = vec2<f32>(grid);
    let inset = min(0.5 * cells / max(vec2<f32>(texels), vec2<f32>(1.0)), vec2<f32>(0.5));
    let cell = vec2<f32>(f32(tile % grid.x), f32((tile / grid.x) % grid.y));
    return (cell + clamp(uv, inset, vec2<f32>(1.0) - inset)) / cells;
}

// 材质参数里的格子：列数 × 4096 + 行数
fn tile_grid(packed: f32) -> vec2<u32> {
    let n = u32(packed + 0.5);
    return vec2<u32>(n >> 12u, n & 0xfffu);
}
"#;

/// 光线命中以后的贴图坐标：落到实例用的那一块里，像素画再取到像素中心（光线的着色器只有一个平滑的采样器）。
/// 拼在 [`TILE_UV_WGSL`] 和 `mat_tex_size` 之后
#[cfg(feature = "raytracing")]
pub(crate) const RAY_TEXEL_WGSL: &str = r#"
// base_tex 是基础色贴图（没有时是 -1），flags 是材质的 tex1：x 自发光贴图，z 第 2 位是像素画，w 是列数 << 12 | 行数
fn pick_texel(uv: vec2<f32>, base_tex: i32, flags: vec4<i32>, tile: u32) -> vec2<f32> {
    let grid = vec2<u32>(u32(flags.w) >> 12u, u32(flags.w) & 0xfffu);
    let pixelated = (flags.z & 4) != 0;
    let tex = select(flags.x, base_tex, base_tex >= 0);
    if (tex < 0 || (grid.x * grid.y <= 1u && !pixelated)) {
        return uv;
    }
    let size = mat_tex_size(tex);
    var out = tile_uv(uv, tile, grid, size);
    if (pixelated) {
        out = (floor(out * vec2<f32>(size)) + 0.5) / vec2<f32>(size);
    }
    return out;
}
"#;

/// 帧级全局 Uniform 与共用贴图/分簇光照/阴影/蒙皮矩阵绑定声明（供 PBR / Skybox / Grid / Wireframe 共享）
pub(super) const FRAME_BINDINGS_WGSL: &str = r#"
struct LocalLightGpu {
    pos_range: vec4<f32>,
    dir_kind: vec4<f32>,
    color_inner: vec4<f32>,
    params: vec4<f32>,
};

struct LocalShadowVps {
    vps: array<mat4x4<f32>, 12>,
};

struct FrameUniform {
    view_proj: mat4x4<f32>,
    inv_view_proj: mat4x4<f32>,
    view: mat4x4<f32>,
    camera_pos: vec4<f32>,
    dir_light_dir: vec4<f32>,
    dir_light_color: vec4<f32>,
    env_params: vec4<f32>,
    backdrop_color: vec4<f32>,
    backdrop_extra: vec4<f32>,
    grid_params: vec4<f32>,
    cascade_vp: array<mat4x4<f32>, 3>,
    cascade_splits: vec4<f32>,
    light_counts: vec4<u32>,
    fog_color: vec4<f32>,
    fog_params: vec4<f32>,
    fog_sun: vec4<f32>,
    cluster_params: vec4<f32>,
    viewport_size: vec4<f32>,
    // xy：场景原点除以最粗一级格子（一万个小格）的余数，原点挪了以后各级网格线还在世界里原来的位置；
    // zw：世界坐标轴（x = 0、z = 0）在场景里的位置
    origin_params: vec4<f32>,
    // x：生效的剖切平面总数（0..=12，含剖切盒六面），yzw 预留
    clip_info: vec4<u32>,
    // 归一化剖切平面：xyz = 法线（指向被剖掉的一侧），w = 平面方程常数 d（保留 dot(n, p) < d）
    clip_planes: array<vec4<f32>, 12>,
};

@group(0) @binding(0) var<uniform> frame: FrameUniform;
@group(0) @binding(1) var env_tex: texture_2d<f32>;
@group(0) @binding(2) var env_sampler: sampler;
@group(0) @binding(3) var brdf_lut: texture_2d<f32>;
@group(0) @binding(4) var brdf_sampler: sampler;
@group(0) @binding(5) var shadow_map: texture_depth_2d_array;
@group(0) @binding(6) var shadow_sampler: sampler_comparison;
@group(0) @binding(7) var<storage, read> skin_matrices: array<mat4x4<f32>>;
@group(0) @binding(8) var scene_color_tex: texture_2d<f32>;
@group(0) @binding(9) var<storage, read> local_lights: array<LocalLightGpu>;
@group(0) @binding(10) var<storage, read> cluster_data: array<u32>;
@group(0) @binding(11) var local_shadow_map: texture_depth_2d_array;
@group(0) @binding(12) var<uniform> local_shadow_vp: LocalShadowVps;

const PI: f32 = 3.14159265359;
const INV_PI: f32 = 0.31830988618;
const INV_TAU: f32 = 0.15915494309;

fn rotate_y(v: vec3<f32>, angle: f32) -> vec3<f32> {
    let s = sin(angle);
    let c = cos(angle);
    return vec3<f32>(v.x * c + v.z * s, v.y, -v.x * s + v.z * c);
}

fn dir_to_equirect_uv(dir: vec3<f32>, rotation: f32) -> vec2<f32> {
    let d = normalize(rotate_y(dir, rotation));
    let u = fract(atan2(d.z, d.x) * INV_TAU + 0.5);
    let v = acos(clamp(d.y, -1.0, 1.0)) * INV_PI;
    return vec2<f32>(u, clamp(v, 0.002, 0.998));
}

fn sample_env(dir: vec3<f32>, mip: f32) -> vec3<f32> {
    let uv = dir_to_equirect_uv(dir, frame.env_params.y);
    return textureSampleLevel(env_tex, env_sampler, uv, mip).rgb;
}

fn eval_skin_matrix(skin_offset_plus_one: u32, joints: vec4<u32>, weights: vec4<f32>) -> mat4x4<f32> {
    let base = skin_offset_plus_one - 1u;
    let m0 = skin_matrices[base + joints.x];
    let m1 = skin_matrices[base + joints.y];
    let m2 = skin_matrices[base + joints.z];
    let m3 = skin_matrices[base + joints.w];
    return mat4x4<f32>(
        m0[0] * weights.x + m1[0] * weights.y + m2[0] * weights.z + m3[0] * weights.w,
        m0[1] * weights.x + m1[1] * weights.y + m2[1] * weights.z + m3[1] * weights.w,
        m0[2] * weights.x + m1[2] * weights.y + m2[2] * weights.z + m3[2] * weights.w,
        m0[3] * weights.x + m1[3] * weights.y + m2[3] * weights.z + m3[3] * weights.w,
    );
}

fn sample_cascade(world_pos: vec3<f32>, normal: vec3<f32>, cascade: i32) -> f32 {
    let n_dot_l = max(dot(normal, frame.dir_light_dir.xyz), 0.0);
    let cascade_scale = select(select(1.0, 2.2, cascade == 1), 4.5, cascade == 2);
    let normal_bias = (0.014 + 0.024 * (1.0 - n_dot_l)) * cascade_scale;
    let biased_pos = world_pos + normal * normal_bias;

    let light_clip = frame.cascade_vp[cascade] * vec4<f32>(biased_pos, 1.0);
    let ndc = light_clip.xyz / max(light_clip.w, 1e-6);
    let uv = vec2<f32>(ndc.x * 0.5 + 0.5, 0.5 - ndc.y * 0.5);
    if (uv.x < 0.002 || uv.x > 0.998 || uv.y < 0.002 || uv.y > 0.998 || ndc.z <= 0.0 || ndc.z >= 1.0) {
        return 1.0;
    }

    let depth_ref = ndc.z - 0.0006 * cascade_scale;
    let texel = frame.cascade_splits.w * 1.45;
    let offsets = array<vec2<f32>, 9>(
        vec2<f32>( 0.0,  0.0),
        vec2<f32>( 1.0,  0.0),
        vec2<f32>(-1.0,  0.0),
        vec2<f32>( 0.0,  1.0),
        vec2<f32>( 0.0, -1.0),
        vec2<f32>( 0.72,  0.72),
        vec2<f32>(-0.72,  0.72),
        vec2<f32>( 0.72, -0.72),
        vec2<f32>(-0.72, -0.72),
    );

    var vis = 0.0;
    for (var i = 0; i < 9; i = i + 1) {
        vis += textureSampleCompareLevel(shadow_map, shadow_sampler, uv + offsets[i] * texel, cascade, depth_ref);
    }
    return vis / 9.0;
}

fn sample_csm_shadow(world_pos: vec3<f32>, normal: vec3<f32>) -> f32 {
    if (frame.dir_light_color.w < 0.5 || frame.dir_light_dir.w <= 0.0001) {
        return 1.0;
    }
    let view_pos = frame.view * vec4<f32>(world_pos, 1.0);
    let view_depth = max(-view_pos.z, 0.0);

    var cascade: i32 = 2;
    if (view_depth < frame.cascade_splits.x) {
        cascade = 0;
    } else if (view_depth < frame.cascade_splits.y) {
        cascade = 1;
    }
    if (view_depth > frame.cascade_splits.z) {
        return 1.0;
    }

    var vis = sample_cascade(world_pos, normal, cascade);
    let split = frame.cascade_splits[cascade];
    if (cascade < 2 && view_depth > split * 0.92) {
        let next = sample_cascade(world_pos, normal, cascade + 1);
        vis = mix(vis, next, smoothstep(split * 0.92, split, view_depth));
    }

    let fade = smoothstep(frame.cascade_splits.z * 0.85, frame.cascade_splits.z, view_depth);
    return mix(vis, 1.0, fade);
}

fn sample_local_shadow_layer(
    layer: i32,
    world_pos: vec3<f32>,
    normal: vec3<f32>,
    light_dir: vec3<f32>,
    dist: f32,
    inv_res: f32,
    world_texel_per_unit: f32,
) -> f32 {
    let n_dot_l = max(dot(normal, light_dir), 0.0);
    let texel_world = max(dist, 0.35) * world_texel_per_unit;
    let normal_bias = texel_world * (1.8 + 2.6 * (1.0 - n_dot_l));
    let biased_pos = world_pos + normal * normal_bias;

    let light_clip = local_shadow_vp.vps[layer] * vec4<f32>(biased_pos, 1.0);
    if (light_clip.w <= 1e-5) {
        return 1.0;
    }
    let ndc = light_clip.xyz / light_clip.w;
    let uv = vec2<f32>(ndc.x * 0.5 + 0.5, 0.5 - ndc.y * 0.5);
    if (uv.x < 0.002 || uv.x > 0.998 || uv.y < 0.002 || uv.y > 0.998 || ndc.z <= 0.0 || ndc.z >= 1.0) {
        return 1.0;
    }

    let depth_ref = ndc.z - 0.00035;
    let texel = inv_res * 1.65;
    let offsets = array<vec2<f32>, 9>(
        vec2<f32>( 0.0,  0.0),
        vec2<f32>( 1.0,  0.0),
        vec2<f32>(-1.0,  0.0),
        vec2<f32>( 0.0,  1.0),
        vec2<f32>( 0.0, -1.0),
        vec2<f32>( 0.72,  0.72),
        vec2<f32>(-0.72,  0.72),
        vec2<f32>( 0.72, -0.72),
        vec2<f32>(-0.72, -0.72),
    );

    var vis = 0.0;
    for (var i = 0; i < 9; i = i + 1) {
        let suv = clamp(uv + offsets[i] * texel, vec2<f32>(0.001), vec2<f32>(0.999));
        vis += textureSampleCompareLevel(local_shadow_map, shadow_sampler, suv, layer, depth_ref);
    }
    return vis / 9.0;
}

fn sample_point_shadow(
    base_layer: i32,
    light_pos: vec3<f32>,
    world_pos: vec3<f32>,
    normal: vec3<f32>,
    light_dir: vec3<f32>,
    dist: f32,
    inv_res: f32,
    world_texel_per_unit: f32,
) -> f32 {
    let n_dot_l = max(dot(normal, light_dir), 0.0);
    let texel_world = max(dist, 0.35) * world_texel_per_unit;
    let normal_bias = texel_world * (1.8 + 2.6 * (1.0 - n_dot_l));
    let d = (world_pos + normal * normal_bias) - light_pos;
    let ad = abs(d);
    var face: i32 = 0;
    if (ad.x >= ad.y && ad.x >= ad.z) {
        face = select(1, 0, d.x >= 0.0);
    } else if (ad.y >= ad.x && ad.y >= ad.z) {
        face = select(3, 2, d.y >= 0.0);
    } else {
        face = select(5, 4, d.z >= 0.0);
    }
    return sample_local_shadow_layer(base_layer + face, world_pos, normal, light_dir, dist, inv_res, world_texel_per_unit);
}

fn compute_cluster_index(frag_xy: vec2<f32>, world_pos: vec3<f32>) -> u32 {
    let uv = clamp(frag_xy * frame.viewport_size.zw, vec2<f32>(0.0), vec2<f32>(0.99999));
    let cx = min(u32(uv.x * 16.0), 15u);
    let cy = min(u32(uv.y * 9.0), 8u);
    let view_pos = frame.view * vec4<f32>(world_pos, 1.0);
    let view_depth = -view_pos.z;
    var z_norm = 0.0;
    if (frame.light_counts.w > 0u) {
        z_norm = clamp((view_depth - frame.cluster_params.x) * frame.cluster_params.z, 0.0, 0.99999);
    } else {
        let d = clamp(view_depth, frame.cluster_params.x, frame.cluster_params.y);
        z_norm = clamp(log(d / frame.cluster_params.x) * frame.cluster_params.z, 0.0, 0.99999);
    }
    let cz = min(u32(z_norm * 24.0), 23u);
    return (cz * 9u + cy) * 16u + cx;
}

fn compute_fog_factor_and_color(world_pos: vec3<f32>) -> vec4<f32> {
    let density = frame.fog_color.w;
    if (density <= 1e-6) {
        return vec4<f32>(0.0, 0.0, 0.0, 0.0);
    }
    let ray = world_pos - frame.camera_pos.xyz;
    let dist = length(ray);
    let fog_start = frame.fog_params.x;
    let eff_dist = max(dist - fog_start, 0.0);
    if (eff_dist <= 1e-5) {
        return vec4<f32>(frame.fog_color.rgb, 0.0);
    }
    let ray_dir = ray / max(dist, 1e-5);
    let height_base = frame.fog_params.y;
    let height_falloff = frame.fog_params.z;
    let max_opacity = clamp(frame.fog_params.w, 0.0, 1.0);

    var optical_depth = density * eff_dist;
    if (height_falloff > 1e-4) {
        let start_pos = frame.camera_pos.xyz + ray_dir * min(fog_start, dist);
        let a = clamp(height_falloff * (start_pos.y - height_base), -1.5, 40.0);
        let c = clamp(height_falloff * (world_pos.y - height_base), -1.5, 40.0);
        let diff = c - a;
        var avg_density = exp(-0.5 * (a + c));
        if (abs(diff) > 1e-3) {
            avg_density = (exp(-a) - exp(-c)) / diff;
        }
        optical_depth = density * eff_dist * avg_density;
    }

    let fog_factor = min(1.0 - exp(-max(optical_depth, 0.0)), max_opacity);
    var fog_col = frame.fog_color.rgb;
    if (frame.dir_light_dir.w > 0.0001 && frame.fog_sun.w > 1e-4) {
        let sun_cos = max(dot(ray_dir, frame.dir_light_dir.xyz), 0.0);
        let sun_phase = pow(sun_cos, 6.0);
        fog_col += frame.fog_sun.rgb * (frame.fog_sun.w * sun_phase);
    }
    return vec4<f32>(fog_col, fog_factor);
}

fn apply_atmospheric_fog(rgb: vec3<f32>, world_pos: vec3<f32>) -> vec3<f32> {
    let fg = compute_fog_factor_and_color(world_pos);
    return mix(rgb, fg.rgb, fg.w);
}

fn apply_sky_fog(rgb: vec3<f32>, dir: vec3<f32>) -> vec3<f32> {
    let density = frame.fog_color.w;
    if (density <= 1e-6) {
        return rgb;
    }
    let height_base = frame.fog_params.y;
    let height_falloff = frame.fog_params.z;
    let max_opacity = clamp(frame.fog_params.w, 0.0, 1.0);
    var fog_factor = max_opacity;
    if (height_falloff > 1e-4) {
        let a = clamp(height_falloff * (frame.camera_pos.y - height_base), -1.5, 40.0);
        if (dir.y > 0.001) {
            let tau = (density * exp(-a)) / (height_falloff * dir.y);
            fog_factor = min(1.0 - exp(-max(tau, 0.0)), max_opacity);
        }
    }
    var fog_col = frame.fog_color.rgb;
    if (frame.dir_light_dir.w > 0.0001 && frame.fog_sun.w > 1e-4) {
        let sun_cos = max(dot(dir, frame.dir_light_dir.xyz), 0.0);
        let sun_phase = pow(sun_cos, 6.0);
        fog_col += frame.fog_sun.rgb * (frame.fog_sun.w * sun_phase);
    }
    return mix(rgb, fog_col, fog_factor);
}

fn is_clipped(world_pos: vec3<f32>) -> bool {
    let count = frame.clip_info.x;
    for (var i = 0u; i < count; i = i + 1u) {
        let pl = frame.clip_planes[i];
        if (dot(pl.xyz, world_pos) > pl.w) {
            return true;
        }
    }
    return false;
}
"#;

/// 扩展帧绑定（`@group(2)` 或辅助通道的 `@group(1)`）：
/// 承载运动矢量所需的上一帧视图投影/实例变换/蒙皮矩阵，以及混合光追输出的屏幕空间阴影/AO/反射纹理。
/// 仅在开启 TAA 或混合光追的管线变体中拼入，默认模式零开销。
pub(crate) fn ext_frame_bindings_wgsl(group: u32) -> String {
    format!(
        r#"
struct PrevInstanceGpu {{
    prev_model: mat4x4<f32>,
    prev_skin_info: vec4<u32>,
}};

struct ExtFrameUniform {{
    unjittered_view_proj: mat4x4<f32>,
    prev_view_proj: mat4x4<f32>,
    prev_camera_pos: vec4<f32>,
    rt_flags: vec4<u32>,
    rt_params: vec4<f32>,
    rt_local_shadow_idx: vec4<i32>,
}};

@group({group}) @binding(0) var<uniform> ext: ExtFrameUniform;
@group({group}) @binding(1) var<storage, read> ext_prev_instances: array<PrevInstanceGpu>;
@group({group}) @binding(2) var<storage, read> ext_prev_skin_matrices: array<mat4x4<f32>>;
@group({group}) @binding(3) var rt_shadow_tex: texture_2d<f32>;
@group({group}) @binding(4) var rt_ao_tex: texture_2d<f32>;
@group({group}) @binding(5) var rt_refl_tex: texture_2d<f32>;
@group({group}) @binding(6) var rt_sampler: sampler;

fn eval_prev_skin_matrix(skin_offset_plus_one: u32, joints: vec4<u32>, weights: vec4<f32>) -> mat4x4<f32> {{
    let base = skin_offset_plus_one - 1u;
    let m0 = ext_prev_skin_matrices[base + joints.x];
    let m1 = ext_prev_skin_matrices[base + joints.y];
    let m2 = ext_prev_skin_matrices[base + joints.z];
    let m3 = ext_prev_skin_matrices[base + joints.w];
    return mat4x4<f32>(
        m0[0] * weights.x + m1[0] * weights.y + m2[0] * weights.z + m3[0] * weights.w,
        m0[1] * weights.x + m1[1] * weights.y + m2[1] * weights.z + m3[1] * weights.w,
        m0[2] * weights.x + m1[2] * weights.y + m2[2] * weights.z + m3[2] * weights.w,
        m0[3] * weights.x + m1[3] * weights.y + m2[3] * weights.z + m3[3] * weights.w,
    );
}}

fn clip_to_motion(curr_clip: vec4<f32>, prev_clip: vec4<f32>) -> vec2<f32> {{
    if (abs(curr_clip.w) < 1e-5 || abs(prev_clip.w) < 1e-5) {{
        return vec2<f32>(0.0, 0.0);
    }}
    let curr_ndc = curr_clip.xy / curr_clip.w;
    let prev_ndc = prev_clip.xy / prev_clip.w;
    let curr_uv = vec2<f32>(curr_ndc.x * 0.5 + 0.5, 0.5 - curr_ndc.y * 0.5);
    let prev_uv = vec2<f32>(prev_ndc.x * 0.5 + 0.5, 0.5 - prev_ndc.y * 0.5);
    return curr_uv - prev_uv;
}}
"#
    )
}

/// PBR 管线的片元输出形态
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum PbrOutputMode {
    /// 常规单输出（HDR 颜色）
    Standard,
    /// HDR 颜色 + 屏幕空间运动矢量（开启 TAA 时使用）
    Motion,
    /// 次序无关加权透明双输出（accum + reveal）
    Wboit,
    /// 有界逐像素存储，同时生成加权溢出结果。参数为采样数。
    Layers(u32),
    /// 相交玻璃采样点深度捕获与逐层着色。
    Glass { samples: u32, motion: bool },
}

impl PbrOutputMode {
    pub(crate) fn motion(self) -> bool {
        matches!(self, Self::Motion | Self::Glass { motion: true, .. })
    }
}

/// 主几何体 PBR + Clearcoat + 物理玻璃透射折射 + GPU 骨骼蒙皮 + IBL + CSM 阴影 + 多着色模式着色器（没有自定义着色器时）
pub fn pbr_shader_source() -> String {
    build_pbr_shader_source(None, false, PbrOutputMode::Standard).0
}

/// 带自定义着色器的材质着色器：模板里接上自定义顶点数据（第 13 号顶点属性，插值后给 `input.custom`），末尾接上用户写的 `surface`。
/// 返回着色器源码和用户代码从第几行开始（报错时换算成用户代码里的行号）
pub(crate) fn custom_pbr_shader_source(user: &str) -> (String, usize) {
    build_pbr_shader_source(Some(user), false, PbrOutputMode::Standard)
}

/// 按需构造扩展 PBR 着色器变体（支持标准/自定义表面与顶点着色器、运动矢量输出、WBOIT 双输出与混合光追采样）
pub(crate) fn build_pbr_shader_source(
    user: Option<&str>,
    ext_group: bool,
    output_mode: PbrOutputMode,
) -> (String, usize) {
    let mut body = PBR_BODY_WGSL.to_owned();
    let (has_vertex, has_surface) = match user {
        Some(src) => crate::shader::shader_entry_points(src),
        None => (false, false),
    };
    if user.is_some() {
        body = body
            .replace("/*custom_in*/", "@location(13) custom: vec4<f32>,")
            .replace("/*custom_out*/", "@location(5) custom: vec4<f32>,")
            .replace("/*custom_pass*/", "out.custom = in.custom;")
            .replace("vec4<f32>(0.0); /*custom_value*/", "in.custom;");
    }

    if has_vertex {
        body = body
            .replace(
                "/*vertex_apply*/",
                r#"let _v_in = VertexInput(in.position, in.normal, in.uv, in.color, in.custom, mat.params, frame.camera_pos.w, in.skin_info.z);
    let _v_out = vertex(_v_in, Vertex(in.position, in.normal));
    let _v_pos = _v_out.position;
    let _v_nrm = safe_normalize_v(_v_out.normal, in.normal);"#,
            );
    } else {
        body = body.replace(
            "/*vertex_apply*/",
            "let _v_pos = in.position;\n    let _v_nrm = in.normal;",
        );
    }

    let want_motion = output_mode.motion();
    let need_ext = ext_group || want_motion;

    if want_motion {
        let prev_pos_expr = if has_vertex {
            r#"let _pv_in = VertexInput(in.prev_position, in.normal, in.uv, in.color, in.custom, mat.params, ext.prev_camera_pos.w, in.skin_info.z);
    let _prev_obj_pos = vertex(_pv_in, Vertex(in.prev_position, in.normal)).position;"#
        } else {
            "let _prev_obj_pos = in.prev_position;"
        };
        body = body
            .replace(
                "/*motion_vs_in*/",
                "@builtin(instance_index) inst_idx: u32,\n    @location(14) prev_position: vec3<f32>,",
            )
            .replace(
                "/*motion_vs_out*/",
                "@location(7) curr_unjit_clip: vec4<f32>,\n    @location(8) prev_clip: vec4<f32>,",
            )
            .replace(
                "/*motion_vs_static*/",
                &format!(
                    r#"let prev_inst = ext_prev_instances[in.inst_idx];
    {prev_pos_expr}
    let prev_world_p = prev_inst.prev_model * vec4<f32>(_prev_obj_pos, 1.0);
    out.curr_unjit_clip = ext.unjittered_view_proj * vec4<f32>(out.world_pos, 1.0);
    out.prev_clip = ext.prev_view_proj * prev_world_p;"#
                ),
            )
            .replace(
                "/*motion_vs_skinned*/",
                &format!(
                    r#"let prev_inst = ext_prev_instances[in.inst_idx];
    var prev_m = prev_inst.prev_model;
    if (prev_inst.prev_skin_info.x > 0u) {{
        let p_skin = eval_prev_skin_matrix(prev_inst.prev_skin_info.x, in.joints, in.weights);
        prev_m = prev_m * p_skin;
    }}
    {prev_pos_expr}
    let prev_world_p = prev_m * vec4<f32>(_prev_obj_pos, 1.0);
    out.curr_unjit_clip = ext.unjittered_view_proj * vec4<f32>(out.world_pos, 1.0);
    out.prev_clip = ext.prev_view_proj * prev_world_p;"#
                ),
            );
    }

    if need_ext {
        body = body
            .replace(
                "/*rt_dir_shadow*/",
                r#"let rt_uv = clamp(in.clip_pos.xy * frame.viewport_size.zw, vec2<f32>(0.0), vec2<f32>(1.0));
        let shadow = select(
            sample_csm_shadow(in.world_pos, geom_n),
            textureSampleLevel(rt_shadow_tex, rt_sampler, rt_uv, 0.0).r,
            (ext.rt_flags.x & 1u) != 0u,
        );"#,
            )
            .replace(
                "let shadow = sample_csm_shadow(in.world_pos, geom_n); /*rt_dir_default*/",
                "",
            )
            .replace(
                "/*rt_local_shadow*/",
                r#"if ((ext.rt_flags.x & 1u) != 0u) {
                        let rt_uv_l = clamp(in.clip_pos.xy * frame.viewport_size.zw, vec2<f32>(0.0), vec2<f32>(1.0));
                        let rt_s = textureSampleLevel(rt_shadow_tex, rt_sampler, rt_uv_l, 0.0);
                        let li_i = i32(l_idx);
                        if (li_i == ext.rt_local_shadow_idx.x) {
                            shadow = rt_s.g;
                        } else if (li_i == ext.rt_local_shadow_idx.y) {
                            shadow = rt_s.b;
                        } else if (li_i == ext.rt_local_shadow_idx.z) {
                            shadow = rt_s.a;
                        }
                    } else "#,
            )
            .replace(
                "/*rt_ibl_refl*/",
                r#"if ((ext.rt_flags.x & 4u) != 0u) {
            let rt_uv_r = clamp(in.clip_pos.xy * frame.viewport_size.zw, vec2<f32>(0.0), vec2<f32>(1.0));
            let rt_r = textureSampleLevel(rt_refl_tex, rt_sampler, rt_uv_r, 0.0);
            let rt_rw = clamp(rt_r.a * ext.rt_params.y, 0.0, 1.0);
            prefiltered = mix(prefiltered, rt_r.rgb, rt_rw);
        }"#,
            )
            .replace(
                "/*rt_ibl_ao*/",
                r#"if ((ext.rt_flags.x & 2u) != 0u) {
            let rt_uv_a = clamp(in.clip_pos.xy * frame.viewport_size.zw, vec2<f32>(0.0), vec2<f32>(1.0));
            let rt_ao_v = clamp(textureSampleLevel(rt_ao_tex, rt_sampler, rt_uv_a, 0.0).r, 0.0, 1.0);
            ibl_total = ibl_total * pow(rt_ao_v, max(ext.rt_params.x, 0.0));
        }"#,
            );
    }

    let wrapper = match output_mode {
        PbrOutputMode::Standard | PbrOutputMode::Glass { motion: false, .. } => r#"
@fragment
fn fs_main(in: VsOut, @builtin(front_facing) front_facing: bool) -> @location(0) vec4<f32> {
    return shade_pbr(in, front_facing);
}
"#,
        PbrOutputMode::Motion | PbrOutputMode::Glass { motion: true, .. } => r#"
struct PbrMotionOut {
    @location(0) color: vec4<f32>,
    @location(1) motion: vec2<f32>,
};

@fragment
fn fs_main(in: VsOut, @builtin(front_facing) front_facing: bool) -> PbrMotionOut {
    var out: PbrMotionOut;
    out.color = shade_pbr(in, front_facing);
    out.motion = clip_to_motion(in.curr_unjit_clip, in.prev_clip);
    return out;
}
"#,
        PbrOutputMode::Wboit | PbrOutputMode::Layers(_) => r#"
struct PbrWboitOut {
    @location(0) accum: vec4<f32>,
    @location(1) reveal: vec4<f32>,
};

@fragment
fn fs_main(in: VsOut, @builtin(front_facing) front_facing: bool /*mask*/) -> PbrWboitOut {
    let res = shade_pbr(in, front_facing);
    /*capture*/
    let a = clamp(res.a, 0.0, 1.0);
    let view_p = frame.view * vec4<f32>(in.world_pos, 1.0);
    let z = max(-view_p.z, 0.01);
    let d1 = z / 5.0;
    let d2 = z / 200.0;
    let d2_2 = d2 * d2;
    let w = clamp(a * max(1e-2, min(3e3, 10.0 / (1e-5 + d1 * d1 + d2_2 * d2_2 * d2_2))), 1e-2, 3e3);
    var out: PbrWboitOut;
    out.accum = vec4<f32>(res.rgb * w, a * w);
    out.reveal = vec4<f32>(a, a, a, a);
    return out;
}
"#,
    };

    let layered;
    let wrapper = if let PbrOutputMode::Glass { samples, .. } = output_mode {
        let storage = include_str!("../refraction/depths.wgsl").replace("GROUP", if need_ext { "3" } else { "2" });
        let (input, sample) = if samples > 1 { (", @builtin(sample_index) sample_id: u32", "sample_id") } else { ("", "0u") };
        let entry = wrapper
            .replace("front_facing: bool)", &format!("front_facing: bool{input})"))
            .replace("shade_pbr(in, front_facing)", &format!("shade_pbr(in, front_facing, {sample})"));
        body = body.replace("/*glass_sample*/", ", glass_sample: u32")
            .replace("/*glass_select*/", "select_glass(in.clip_pos, glass_sample);");
        layered = format!("{storage}\n{entry}");
        &layered
    } else if let PbrOutputMode::Layers(samples) = output_mode {
        let storage = include_str!("../oit/capture.wgsl")
            .replace("GROUP", if need_ext { "3" } else { "2" })
            .replace("DEPTH_TYPE", if samples > 1 { "texture_depth_multisampled_2d" } else { "texture_depth_2d" })
            .replace("SAMPLES", &format!("{samples}u"));
        let (input, sample) = if samples > 1 { (", @builtin(sample_index) sample_id: u32", "sample_id") } else { ("", "0u") };
        let body = wrapper.replace("/*mask*/", input)
            .replace("/*capture*/", &format!("capture_layer(in.clip_pos, res, {sample});"));
        layered = format!("{storage}\n{body}");
        &layered
    } else {
        wrapper
    };
    let ext_src = if need_ext { ext_frame_bindings_wgsl(2) } else { String::new() };
    let brdf = crate::pbr::BRDF_WGSL;
    let prefix = format!("{FRAME_BINDINGS_WGSL}\n{TILE_UV_WGSL}\n{ext_src}\n{VERTEX_TYPES_WGSL}\n{brdf}\n{body}\n{wrapper}\n");
    let first_line = prefix.lines().count() + 1;
    let mut tail = String::new();
    match user {
        Some(src) => {
            tail.push_str(src);
            tail.push('\n');
            if !has_surface {
                tail.push_str(DEFAULT_SURFACE_WGSL);
            }
            if !has_vertex {
                tail.push_str(DEFAULT_VERTEX_WGSL);
            }
        }
        None => {
            tail.push_str(DEFAULT_SURFACE_WGSL);
            tail.push_str(DEFAULT_VERTEX_WGSL);
        }
    }
    (format!("{prefix}{tail}\n"), first_line)
}

/// 自定义顶点阶段接口类型（光栅主通道、阴影、拾取、路径追踪计算着色器共享同一份定义）
pub(super) const VERTEX_TYPES_WGSL: &str = r#"
struct VertexInput {
    // 物体空间的原始位置
    position: vec3<f32>,
    // 物体空间的原始法线
    normal: vec3<f32>,
    // 顶点 UV 坐标
    uv: vec2<f32>,
    // 顶点颜色
    color: vec4<f32>,
    // 网格的自定义顶点数据（MeshData::custom；没有时为 0）
    custom: vec4<f32>,
    // 材质的四组参数（Material3D::params）
    params: array<vec4<f32>, 4>,
    // 视口时间（秒；运动矢量计算上一帧位置时为上一帧时间）
    time: f32,
    // 实例编号（单实例节点为 0，实例化批次内为 0..N-1）
    instance_index: u32,
};

struct Vertex {
    // 物体空间的位置
    position: vec3<f32>,
    // 物体空间的法线
    normal: vec3<f32>,
};

fn safe_normalize_v(n: vec3<f32>, fallback: vec3<f32>) -> vec3<f32> {
    let l2 = dot(n, n);
    if (l2 > 1e-10) {
        return n * inverseSqrt(l2);
    }
    return fallback;
}
"#;

/// 没有自定义表面着色器时的 `surface`：原样返回
const DEFAULT_SURFACE_WGSL: &str = r#"
fn surface(input: SurfaceInput, s: Surface) -> Surface {
    return s;
}
"#;

/// 没有自定义顶点着色器时的 `vertex`：原样返回
const DEFAULT_VERTEX_WGSL: &str = r#"
fn vertex(input: VertexInput, v: Vertex) -> Vertex {
    return v;
}
"#;

/// 材质着色器的模板。`/*custom_*/` 几处是留给自定义着色器换成自定义顶点数据的写法（没有时是注释或零）
const PBR_BODY_WGSL: &str = r#"
struct MaterialUniform {
    base_color: vec4<f32>,
    emissive_alpha: vec4<f32>,
    pbr_params: vec4<f32>,
    extra_params: vec4<f32>,
    trans_params: vec4<f32>,
    attenuation_color: vec4<f32>,
    uv_xform: vec4<f32>,
    uv_rot_flags: vec4<f32>,
    // 自定义着色器的参数（Material3D::params）
    params: array<vec4<f32>, 4>,
};

@group(1) @binding(0) var<uniform> mat: MaterialUniform;
@group(1) @binding(1) var base_color_tex: texture_2d<f32>;
@group(1) @binding(2) var mr_tex: texture_2d<f32>;
@group(1) @binding(3) var normal_tex: texture_2d<f32>;
@group(1) @binding(4) var mat_sampler: sampler;
@group(1) @binding(5) var occlusion_tex: texture_2d<f32>;
@group(1) @binding(6) var emissive_tex: texture_2d<f32>;
// 自定义着色器自己采样的两张贴图（Material3D::shader_textures；没绑时是白图）
@group(1) @binding(7) var shader_tex0: texture_2d<f32>;
@group(1) @binding(8) var shader_tex1: texture_2d<f32>;
@group(1) @binding(9) var shader_sampler: sampler;

fn transform_uv(uv: vec2<f32>) -> vec2<f32> {
    let s = uv * mat.uv_xform.xy;
    let c = mat.uv_rot_flags.x;
    let sn = mat.uv_rot_flags.y;
    let r = vec2<f32>(s.x * c + s.y * sn, -s.x * sn + s.y * c);
    return r + mat.uv_xform.zw;
}

struct VsIn {
    @location(0) position: vec3<f32>,
    @location(1) normal: vec3<f32>,
    @location(2) tangent: vec4<f32>,
    @location(3) uv: vec2<f32>,
    @location(4) color: vec4<f32>,
    @location(5) model_c0: vec4<f32>,
    @location(6) model_c1: vec4<f32>,
    @location(7) model_c2: vec4<f32>,
    @location(8) model_c3: vec4<f32>,
    @location(9) inst_color: vec4<f32>,
    @location(10) skin_info: vec4<u32>,
    /*custom_in*/
    /*motion_vs_in*/
};

struct SkinnedVsIn {
    @location(0) position: vec3<f32>,
    @location(1) normal: vec3<f32>,
    @location(2) tangent: vec4<f32>,
    @location(3) uv: vec2<f32>,
    @location(4) color: vec4<f32>,
    @location(5) model_c0: vec4<f32>,
    @location(6) model_c1: vec4<f32>,
    @location(7) model_c2: vec4<f32>,
    @location(8) model_c3: vec4<f32>,
    @location(9) inst_color: vec4<f32>,
    @location(10) skin_info: vec4<u32>,
    @location(11) joints: vec4<u32>,
    @location(12) weights: vec4<f32>,
    /*custom_in*/
    /*motion_vs_in*/
};

struct VsOut {
    @builtin(position) clip_pos: vec4<f32>,
    @location(0) world_pos: vec3<f32>,
    @location(1) world_normal: vec3<f32>,
    @location(2) world_tangent: vec4<f32>,
    @location(3) uv: vec2<f32>,
    @location(4) vertex_color: vec4<f32>,
    // 实例的标记（VsIn::skin_info.w）：bit0 受剖切影响，bit3..15 用贴图里的第几块
    @location(6) @interpolate(flat) inst_flags: u32,
    /*custom_out*/
    /*motion_vs_out*/
};

fn cofactor_mat3(m: mat3x3<f32>) -> mat3x3<f32> {
    let c0 = cross(m[1], m[2]);
    let c1 = cross(m[2], m[0]);
    let c2 = cross(m[0], m[1]);
    return mat3x3<f32>(c0, c1, c2);
}

fn finish_vertex(
    model: mat4x4<f32>,
    position: vec3<f32>,
    normal: vec3<f32>,
    tangent: vec4<f32>,
    uv: vec2<f32>,
    color: vec4<f32>,
) -> VsOut {
    let world_p = model * vec4<f32>(position, 1.0);
    let m3 = mat3x3<f32>(model[0].xyz, model[1].xyz, model[2].xyz);
    let norm_m = cofactor_mat3(m3);
    let wn = normalize(norm_m * normal);
    let wt = normalize(m3 * tangent.xyz);

    var out: VsOut;
    out.clip_pos = frame.view_proj * world_p;
    out.world_pos = world_p.xyz;
    out.world_normal = wn;
    out.world_tangent = vec4<f32>(wt, tangent.w);
    out.uv = uv;
    out.vertex_color = color;
    return out;
}

@vertex
fn vs_main(in: VsIn) -> VsOut {
    let model = mat4x4<f32>(in.model_c0, in.model_c1, in.model_c2, in.model_c3);
    /*vertex_apply*/
    var out = finish_vertex(model, _v_pos, _v_nrm, in.tangent, in.uv, in.color * in.inst_color);
    out.inst_flags = in.skin_info.w;
    /*custom_pass*/
    /*motion_vs_static*/
    return out;
}

@vertex
fn vs_skinned(in: SkinnedVsIn) -> VsOut {
    var model = mat4x4<f32>(in.model_c0, in.model_c1, in.model_c2, in.model_c3);
    if (in.skin_info.x > 0u) {
        let skin = eval_skin_matrix(in.skin_info.x, in.joints, in.weights);
        model = model * skin;
    }
    /*vertex_apply*/
    var out = finish_vertex(model, _v_pos, _v_nrm, in.tangent, in.uv, in.color * in.inst_color);
    out.inst_flags = in.skin_info.w;
    /*custom_pass*/
    /*motion_vs_skinned*/
    return out;
}

// 自定义着色器的接口：打光之前调一次 `surface(input, s)`，可以改表面的颜色、法线、金属度、粗糙度、自发光、遮蔽，
// 或者不打光、直接输出自己算的颜色（unlit）；也可以 discard 掉这一点
struct SurfaceInput {
    // 这一点的位置（相对场景原点）
    world_position: vec3<f32>,
    // 几何法线（朝着看到的那一面，没套法线贴图）
    normal: vec3<f32>,
    // 从这一点指向相机的单位向量
    view_direction: vec3<f32>,
    // 套过材质 UV 缩放、偏移、旋转以后的 UV
    uv: vec2<f32>,
    // 顶点色乘实例色
    color: vec4<f32>,
    // 网格的自定义顶点数据（插值过；网格没有时是 0）
    custom: vec4<f32>,
    // 材质的四组参数（Material3D::params）
    params: array<vec4<f32>, 4>,
    // 视口的时间（秒）
    time: f32,
    // 看到的是不是正面
    front_facing: bool,
};

struct Surface {
    // 基础色（线性，乘过材质色、贴图、顶点色），a 是不透明度
    base_color: vec4<f32>,
    // 着色法线（单位向量，套过法线贴图）
    normal: vec3<f32>,
    metallic: f32,
    roughness: f32,
    // 自发光（线性，可以大于 1）
    emissive: vec3<f32>,
    // 环境光遮蔽（1 是不遮）
    occlusion: f32,
    // 不打光：直接输出 base_color.rgb + emissive
    unlit: bool,
};

fn f_schlick_roughness(n_dot_v: f32, f0: vec3<f32>, roughness: f32) -> vec3<f32> {
    let f = pow(clamp(1.0 - n_dot_v, 0.0, 1.0), 5.0);
    return f0 + (max(vec3<f32>(1.0 - roughness), f0) - f0) * f;
}

fn eval_direct_light(
    n: vec3<f32>,
    v: vec3<f32>,
    l: vec3<f32>,
    radiance: vec3<f32>,
    albedo: vec3<f32>,
    metallic: f32,
    alpha: f32,
    f0: vec3<f32>,
    clearcoat: f32,
    cc_alpha: f32,
    transmission: f32,
) -> vec3<f32> {
    let n_dot_l = max(dot(n, l), 0.0);
    if (n_dot_l <= 0.0) {
        return vec3<f32>(0.0);
    }
    let n_dot_v = max(dot(n, v), 1e-4);
    let half_sum = v + l;
    let h2 = dot(half_sum, half_sum);
    if (h2 < 1e-8) {
        return vec3<f32>(0.0);
    }
    let h = half_sum * inverseSqrt(h2);
    let n_dot_h = max(dot(n, h), 0.0);
    let v_dot_h = max(dot(v, h), 0.0);

    let d = d_ggx(n_dot_h, alpha);
    let vis = v_smith_ggx(n_dot_v, n_dot_l, alpha);
    let f = f_schlick(v_dot_h, f0);
    let spec = d * vis * f;
    let kd = (vec3<f32>(1.0) - f) * (1.0 - metallic) * (1.0 - transmission);
    let diff = kd * albedo * INV_PI;

    var base_lobe = diff + spec;

    if (clearcoat > 0.001) {
        let dc = d_ggx(n_dot_h, cc_alpha);
        let vc = v_smith_ggx(n_dot_v, n_dot_l, cc_alpha);
        let fc = f_schlick(v_dot_h, vec3<f32>(0.04)).x * clearcoat;
        base_lobe = base_lobe * (1.0 - fc) + vec3<f32>(dc * vc * fc);
    }

    return base_lobe * radiance * n_dot_l;
}

// 屏幕空间物理玻璃折射采样（按粗糙度自适应磨砂扩散，严格能量守恒）
fn sample_refraction_bg(uv: vec2<f32>, roughness: f32) -> vec3<f32> {
    let dims = vec2<f32>(textureDimensions(scene_color_tex));
    let radius = roughness * roughness * 0.022;
    let blur = radius * min(dims.x, dims.y) / dims;
    let c0 = textureSampleLevel(scene_color_tex, brdf_sampler, clamp(uv, vec2<f32>(0.002), vec2<f32>(0.998)), 0.0);
    if (radius < 0.0005) {
        return c0.rgb / max(c0.a, 1e-4);
    }
    let c1 = textureSampleLevel(scene_color_tex, brdf_sampler, clamp(uv + blur * vec2<f32>( 1.0,  0.0), vec2<f32>(0.002), vec2<f32>(0.998)), 0.0);
    let c2 = textureSampleLevel(scene_color_tex, brdf_sampler, clamp(uv + blur * vec2<f32>(-1.0,  0.0), vec2<f32>(0.002), vec2<f32>(0.998)), 0.0);
    let c3 = textureSampleLevel(scene_color_tex, brdf_sampler, clamp(uv + blur * vec2<f32>( 0.0,  1.0), vec2<f32>(0.002), vec2<f32>(0.998)), 0.0);
    let c4 = textureSampleLevel(scene_color_tex, brdf_sampler, clamp(uv + blur * vec2<f32>( 0.0, -1.0), vec2<f32>(0.002), vec2<f32>(0.998)), 0.0);
    let c5 = textureSampleLevel(scene_color_tex, brdf_sampler, clamp(uv + blur * vec2<f32>( 0.7,  0.7), vec2<f32>(0.002), vec2<f32>(0.998)), 0.0);
    let c6 = textureSampleLevel(scene_color_tex, brdf_sampler, clamp(uv + blur * vec2<f32>(-0.7,  0.7), vec2<f32>(0.002), vec2<f32>(0.998)), 0.0);
    let c7 = textureSampleLevel(scene_color_tex, brdf_sampler, clamp(uv + blur * vec2<f32>( 0.7, -0.7), vec2<f32>(0.002), vec2<f32>(0.998)), 0.0);
    let c8 = textureSampleLevel(scene_color_tex, brdf_sampler, clamp(uv + blur * vec2<f32>(-0.7, -0.7), vec2<f32>(0.002), vec2<f32>(0.998)), 0.0);
    let sum = c0 * 0.24 + (c1 + c2 + c3 + c4) * 0.11 + (c5 + c6 + c7 + c8) * 0.08;
    return sum.rgb / max(sum.a, 1e-4);
}

fn shade_pbr(in: VsOut, front_facing: bool /*glass_sample*/) -> vec4<f32> {
    // 按材质统一分支，只采样有绑定的贴图。缺省值与绑定组的中性贴图一致。
    let uv = tile_uv(transform_uv(in.uv), (in.inst_flags >> 3u) & 0x1fffu, tile_grid(mat.attenuation_color.w), textureDimensions(base_color_tex));
    let maps = u32(mat.uv_rot_flags.z);
    var tex_base = vec4f(1.);
    var tex_mr = vec4f(1.);
    var tex_ao = vec4f(1.);
    var tex_emissive = vec4f(1.);
    if ((maps & 1u) != 0u) { tex_emissive = textureSample(emissive_tex, mat_sampler, uv); }
    if ((maps & 2u) != 0u) { tex_base = textureSample(base_color_tex, mat_sampler, uv); }
    if ((maps & 4u) != 0u) { tex_mr = textureSample(mr_tex, mat_sampler, uv); }
    if ((maps & 8u) != 0u) { tex_ao = textureSample(occlusion_tex, mat_sampler, uv); }

    let dndx = dpdx(in.world_normal);
    let dndy = dpdy(in.world_normal);
    let geom_n_var = min(2.0 * max(dot(dndx, dndx), dot(dndy, dndy)), 0.18);

    var n = normalize(in.world_normal);
    if (!front_facing) {
        n = -n;
    }
    let geom_n = n;

    if (mat.extra_params.w > 0.5) {
        let t = normalize(in.world_tangent.xyz - n * dot(in.world_tangent.xyz, n));
        let b = cross(n, t) * in.world_tangent.w;
        let tex_nrm = textureSample(normal_tex, mat_sampler, uv);
        var map_n = tex_nrm.xyz * 2.0 - vec3<f32>(1.0);
        map_n = vec3<f32>(map_n.xy * mat.extra_params.y, map_n.z);
        n = normalize(t * map_n.x + b * map_n.y + n * map_n.z);
    }

    let v = normalize(frame.camera_pos.xyz - in.world_pos);

    // 表面：材质参数和贴图给的，再交给自定义着色器改（没有自定义着色器时原样返回）。
    // 在任何 discard 和分支之前调，自定义着色器里也能采样贴图
    var input: SurfaceInput;
    input.world_position = in.world_pos;
    input.normal = geom_n;
    input.view_direction = v;
    input.uv = uv;
    input.color = in.vertex_color;
    input.custom = vec4<f32>(0.0); /*custom_value*/
    input.params = mat.params;
    input.time = frame.camera_pos.w;
    input.front_facing = front_facing;
    var s: Surface;
    s.base_color = mat.base_color * in.vertex_color * tex_base;
    s.normal = n;
    s.metallic = mat.pbr_params.x * tex_mr.b;
    s.roughness = mat.pbr_params.y * tex_mr.g;
    s.emissive = mat.emissive_alpha.xyz * tex_emissive.rgb;
    s.occlusion = mix(1.0, tex_ao.r, clamp(mat.trans_params.w, 0.0, 1.0));
    s.unlit = mat.extra_params.z > 0.5;
    s = surface(input, s);

    if ((in.inst_flags & 1u) != 0u && is_clipped(in.world_pos)) {
        discard;
    }
    if (mat.emissive_alpha.w >= 0.0 && s.base_color.a < mat.emissive_alpha.w) {
        discard;
    }
    /*glass_select*/
    // 通过裁切的像素为全覆盖，只有混合模式保留透明度。
    let base_rgba = vec4<f32>(s.base_color.rgb, select(1.0, clamp(s.base_color.a, 0.0, 1.0), mat.uv_rot_flags.w > 0.5));
    if (dot(s.normal, s.normal) > 1e-12) {
        n = normalize(s.normal);
    }
    let shading_mode = frame.light_counts.z;

    if (shading_mode == 3u) {
        let c = clamp(n * 0.5 + vec3<f32>(0.5), vec3<f32>(0.0), vec3<f32>(1.0));
        return vec4<f32>(c, 1.0);
    }

    if (shading_mode == 1u) {
        let vn = normalize((frame.view * vec4<f32>(n, 0.0)).xyz);
        let key_dir = normalize(vec3<f32>(-0.42, 0.58, 0.70));
        let fill_dir = normalize(vec3<f32>(0.65, -0.25, 0.45));
        let ndl = max(dot(vn, key_dir), 0.0);
        let fill = max(dot(vn, fill_dir), 0.0);
        let half_v = normalize(key_dir + vec3<f32>(0.0, 0.0, 1.0));
        let spec = pow(max(dot(vn, half_v), 0.0), 42.0) * 0.42;
        let rim = pow(clamp(1.0 - max(vn.z, 0.0), 0.0, 1.0), 2.6) * 0.24;
        let clay = vec3<f32>(0.72, 0.58, 0.50);
        let shadow_tint = vec3<f32>(0.16, 0.14, 0.14);
        let col = mix(shadow_tint, clay, 0.22 + ndl * 0.78) + vec3<f32>(0.18, 0.20, 0.22) * fill * 0.35 + vec3<f32>(1.0, 0.96, 0.92) * spec + vec3<f32>(0.85, 0.88, 0.92) * rim;
        return vec4<f32>(col, 1.0);
    }

    if (shading_mode == 4u) {
        let ndv = abs(dot(n, v));
        let fresnel = pow(clamp(1.0 - ndv, 0.0, 1.0), 2.1);
        let tint = vec3<f32>(0.34, 0.72, 1.0);
        let alpha = clamp(0.14 + fresnel * 0.74, 0.0, 0.92);
        let rgb = tint * (0.35 + fresnel * 1.45);
        return vec4<f32>(rgb * alpha, alpha);
    }

    let emissive_rgb = s.emissive;

    if (s.unlit) {
        let col = apply_atmospheric_fog(base_rgba.rgb + emissive_rgb, in.world_pos);
        return vec4<f32>(clamp(col, vec3<f32>(0.0), vec3<f32>(65504.0)) * base_rgba.a, base_rgba.a);
    }

    let metallic = clamp(s.metallic, 0.0, 1.0);
    let perceptual_roughness = clamp(s.roughness, 0.04, 1.0);
    // 几何曲率高光抗锯齿（Specular AA）：按法线屏幕方差平滑高曲率细边的高光闪烁
    let alpha_raw = perceptual_roughness * perceptual_roughness;
    let alpha = sqrt(clamp(alpha_raw * alpha_raw + geom_n_var, 0.00000256, 1.0));
    let clearcoat = mat.pbr_params.w;
    let cc_rough = clamp(mat.extra_params.x, 0.04, 1.0);
    let cc_alpha_raw = cc_rough * cc_rough;
    let cc_alpha = sqrt(clamp(cc_alpha_raw * cc_alpha_raw + geom_n_var * 0.5, 0.00000256, 1.0));
    let transmission = clamp(mat.trans_params.x, 0.0, 1.0);
    let ior = max(mat.trans_params.y, 1.0);
    let thickness = max(mat.trans_params.z, 0.0);
    let ao = clamp(s.occlusion, 0.0, 1.0);

    let dielectric_f0 = dielectric_reflection(ior, mat.pbr_params.z, transmission);
    let f0 = mix(dielectric_f0, base_rgba.rgb, metallic);

    var color = vec3<f32>(0.0);

    // 1. 主方向光 + 3 级 CSM 软阴影（或混合光追软阴影）
    if (frame.dir_light_dir.w > 0.0001) {
        /*rt_dir_shadow*/
        let shadow = sample_csm_shadow(in.world_pos, geom_n); /*rt_dir_default*/
        let radiance = frame.dir_light_color.rgb * frame.dir_light_dir.w * shadow;
        color += eval_direct_light(n, v, frame.dir_light_dir.xyz, radiance, base_rgba.rgb, metallic, alpha, f0, clearcoat, cc_alpha, transmission);
    }

    // 2. 3D Clustered Forward 动态局部光源（最多 256 盏点光源与聚光灯 + 局部软阴影图集）
    if (frame.light_counts.x > 0u) {
        let cluster_idx = compute_cluster_index(in.clip_pos.xy, in.world_pos);
        let c_offset = cluster_data[cluster_idx * 2u];
        let c_count = cluster_data[cluster_idx * 2u + 1u];
        for (var ci = 0u; ci < c_count; ci = ci + 1u) {
            let l_idx = cluster_data[c_offset + ci];
            let ll = local_lights[l_idx];
            let to_l = ll.pos_range.xyz - in.world_pos;
            let dist2 = dot(to_l, to_l);
            let range = ll.pos_range.w;
            if (dist2 < range * range) {
                let dist = sqrt(max(dist2, 1e-5));
                let l = to_l / dist;
                let is_spot = ll.dir_kind.w > 0.5;
                var cone = 1.0;
                if (is_spot) {
                    let cos_theta = dot(-l, ll.dir_kind.xyz);
                    let cos_inner = ll.color_inner.w;
                    let cos_outer = ll.params.x;
                    cone = smoothstep(cos_outer, max(cos_inner, cos_outer + 0.001), cos_theta);
                }
                if (cone > 0.0001) {
                    let ratio = dist / range;
                    let smooth_falloff = clamp(1.0 - ratio * ratio * ratio * ratio, 0.0, 1.0);
                    let atten = (smooth_falloff * smooth_falloff) / (dist2 + 0.15);
                    var shadow = 1.0;
                    /*rt_local_shadow*/if (ll.params.y >= 0.0) {
                        let base_layer = i32(ll.params.y + 0.5);
                        if (is_spot) {
                            shadow = sample_local_shadow_layer(
                                base_layer,
                                in.world_pos,
                                geom_n,
                                l,
                                dist,
                                ll.params.z,
                                ll.params.w,
                            );
                        } else {
                            shadow = sample_point_shadow(
                                base_layer,
                                ll.pos_range.xyz,
                                in.world_pos,
                                geom_n,
                                l,
                                dist,
                                ll.params.z,
                                ll.params.w,
                            );
                        }
                    }
                    let radiance = ll.color_inner.rgb * (atten * cone * shadow);
                    color += eval_direct_light(n, v, l, radiance, base_rgba.rgb, metallic, alpha, f0, clearcoat, cc_alpha, transmission);
                }
            }
        }
    }

    // 4. 基于图像的物理环境光照（Split-Sum IBL）
    let n_dot_v = max(dot(n, v), 0.001);
    let f_ibl = f_schlick_roughness(n_dot_v, f0, perceptual_roughness);
    let ibl_strength = frame.env_params.x;
    if (ibl_strength > 0.0001) {
        let r_dir = reflect(-v, n);
        let max_mip = frame.env_params.z;

        let kd_ibl = (vec3<f32>(1.0) - f_ibl) * (1.0 - metallic) * (1.0 - transmission);
        let irradiance = sample_env(n, max_mip);
        let diffuse_ibl = irradiance * base_rgba.rgb * kd_ibl;

        let spec_mip = perceptual_roughness * perceptual_roughness * max_mip;
        var prefiltered = sample_env(r_dir, spec_mip);
        /*rt_ibl_refl*/
        let brdf = textureSampleLevel(brdf_lut, brdf_sampler, vec2<f32>(n_dot_v, perceptual_roughness), 0.0).rg;
        let energy_comp = 1.0 + f0 * (1.0 / max(brdf.x + brdf.y, 0.05) - 1.0);
        let specular_ibl = prefiltered * (f0 * brdf.x + vec3<f32>(brdf.y)) * energy_comp;

        var ibl_total = (diffuse_ibl + specular_ibl) * ao;
        /*rt_ibl_ao*/

        if (clearcoat > 0.001) {
            let fc_ibl = f_schlick_roughness(n_dot_v, vec3<f32>(0.04), cc_rough).x * clearcoat;
            let cc_pref = sample_env(r_dir, cc_rough * cc_rough * max_mip);
            let cc_brdf = textureSampleLevel(brdf_lut, brdf_sampler, vec2<f32>(n_dot_v, cc_rough), 0.0).rg;
            let cc_spec = cc_pref * (0.04 * cc_brdf.x + cc_brdf.y) * clearcoat;
            ibl_total = ibl_total * (1.0 - fc_ibl) + cc_spec;
        }

        color += ibl_total * ibl_strength;
    }

    // 5. 物理玻璃折射透射（KHR_materials_transmission + IOR + 体积吸收）
    if (transmission > 0.001) {
        let refr_dir = refract(-v, n, 1.0 / ior);
        let travel = thickness / max(abs(dot(n, refr_dir)), 0.15);
        let exit_world = in.world_pos + refr_dir * travel;
        let exit_clip = frame.view_proj * vec4<f32>(exit_world, 1.0);
        let exit_ndc = exit_clip.xyz / max(exit_clip.w, 1e-5);
        let refr_uv = vec2<f32>(exit_ndc.x * 0.5 + 0.5, 0.5 - exit_ndc.y * 0.5);
        // 近似平板折射，出屏时平滑过渡到环境贴图，避免拉伸屏幕边缘。
        let edge = min(refr_uv, vec2<f32>(1.0) - refr_uv);
        let weight = smoothstep(0.0, 0.035, min(edge.x, edge.y)) * step(1e-5, exit_clip.w);
        var bg_lin = sample_refraction_bg(refr_uv, perceptual_roughness);
        if (weight < 1.0 && ibl_strength > 0.0) {
            let env = sample_env(refr_dir, alpha_raw * frame.env_params.z) * ibl_strength;
            bg_lin = mix(env, bg_lin, weight);
        }
        let tint = base_rgba.rgb * medium_transmittance(mat.attenuation_color.rgb, travel, thickness);
        let transmitted = bg_lin * tint * (vec3<f32>(1.0) - f_ibl) * (1.0 - metallic) * transmission;
        color += transmitted;
    }

    // 6. 自发光（含自发光贴图；HDR 亮度 > 1.0 时自动进入物理 Bloom）与解析距离/高度大气雾
    color += emissive_rgb;
    color = apply_atmospheric_fog(color, in.world_pos);

    color = clamp(color, vec3<f32>(0.0), vec3<f32>(65504.0));
    let out_alpha = select(base_rgba.a, 1.0, transmission > 0.001);
    return vec4<f32>(color * out_alpha, out_alpha);
}
"#;
