//! 内置纯 WGSL 渲染着色器集合（Cook-Torrance PBR + Clearcoat + 物理透射玻璃折射 + GPU 骨骼蒙皮 +
//! IBL + 3 级 CSM 软阴影 + 3D Clustered Forward 256 盏多光源与局部光软阴影图集 + 解析距离/高度大气雾 +
//! 建模检视模式 + 无限抗锯齿参考网格/阴影地板 + 拓扑线框叠加 + Bloom/SSAO + AgX/ACES 色调映射）。

/// 帧级全局 Uniform 与共用贴图/分簇光照/阴影/蒙皮矩阵绑定声明（供 PBR / Skybox / Grid / Wireframe 共享）
const FRAME_BINDINGS_WGSL: &str = r#"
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
    // xy：场景原点除以大格（10 个小格）的余数，原点挪了以后网格线还在世界里原来的位置；
    // zw：世界坐标轴（x = 0、z = 0）在场景里的位置
    origin_params: vec4<f32>,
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
    vis = vis / 9.0;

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
"#;

/// 主几何体 PBR + Clearcoat + 物理玻璃透射折射 + GPU 骨骼蒙皮 + IBL + CSM 阴影 + 多着色模式着色器（没有自定义着色器时）
pub fn pbr_shader_source() -> String {
    format!("{FRAME_BINDINGS_WGSL}\n{PBR_BODY_WGSL}\n{DEFAULT_SURFACE_WGSL}")
}

/// 带自定义着色器的材质着色器：模板里接上自定义顶点数据（第 13 号顶点属性，插值后给 `input.custom`），末尾接上用户写的 `surface`。
/// 返回着色器源码和用户代码从第几行开始（报错时换算成用户代码里的行号）
pub(crate) fn custom_pbr_shader_source(user: &str) -> (String, usize) {
    let body = PBR_BODY_WGSL
        .replace("/*custom_in*/", "@location(13) custom: vec4<f32>,")
        .replace("/*custom_out*/", "@location(5) custom: vec4<f32>,")
        .replace("/*custom_pass*/", "out.custom = in.custom;")
        .replace("vec4<f32>(0.0); /*custom_value*/", "in.custom;");
    let prefix = format!("{FRAME_BINDINGS_WGSL}\n{body}\n");
    let first_line = prefix.lines().count() + 1;
    (format!("{prefix}{user}\n"), first_line)
}

/// 没有自定义着色器时的 `surface`：原样返回
const DEFAULT_SURFACE_WGSL: &str = r#"
fn surface(input: SurfaceInput, s: Surface) -> Surface {
    return s;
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
};

struct VsOut {
    @builtin(position) clip_pos: vec4<f32>,
    @location(0) world_pos: vec3<f32>,
    @location(1) world_normal: vec3<f32>,
    @location(2) world_tangent: vec4<f32>,
    @location(3) uv: vec2<f32>,
    @location(4) vertex_color: vec4<f32>,
    /*custom_out*/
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
    var out = finish_vertex(model, in.position, in.normal, in.tangent, in.uv, in.color * in.inst_color);
    /*custom_pass*/
    return out;
}

@vertex
fn vs_skinned(in: SkinnedVsIn) -> VsOut {
    var model = mat4x4<f32>(in.model_c0, in.model_c1, in.model_c2, in.model_c3);
    if (in.skin_info.x > 0u) {
        let skin = eval_skin_matrix(in.skin_info.x, in.joints, in.weights);
        model = model * skin;
    }
    var out = finish_vertex(model, in.position, in.normal, in.tangent, in.uv, in.color * in.inst_color);
    /*custom_pass*/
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

fn d_ggx(n_dot_h: f32, alpha: f32) -> f32 {
    let a2 = alpha * alpha;
    let d = (n_dot_h * n_dot_h) * (a2 - 1.0) + 1.0;
    return a2 / max(PI * d * d, 1e-6);
}

fn v_smith_ggx(n_dot_v: f32, n_dot_l: f32, alpha: f32) -> f32 {
    let a2 = alpha * alpha;
    let gv = n_dot_l * sqrt(n_dot_v * n_dot_v * (1.0 - a2) + a2);
    let gl = n_dot_v * sqrt(n_dot_l * n_dot_l * (1.0 - a2) + a2);
    return 0.5 / max(gv + gl, 1e-5);
}

fn f_schlick(v_dot_h: f32, f0: vec3<f32>) -> vec3<f32> {
    let f = pow(clamp(1.0 - v_dot_h, 0.0, 1.0), 5.0);
    return f0 + (vec3<f32>(1.0) - f0) * f;
}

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
    let h = normalize(v + l);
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
    let blur = roughness * roughness * 0.022;
    let c0 = textureSampleLevel(scene_color_tex, brdf_sampler, clamp(uv, vec2<f32>(0.002), vec2<f32>(0.998)), 0.0);
    if (blur < 0.0005) {
        return c0.rgb / max(c0.a, 1e-4);
    }
    let c1 = textureSampleLevel(scene_color_tex, brdf_sampler, clamp(uv + vec2<f32>( blur,  0.0), vec2<f32>(0.002), vec2<f32>(0.998)), 0.0);
    let c2 = textureSampleLevel(scene_color_tex, brdf_sampler, clamp(uv + vec2<f32>(-blur,  0.0), vec2<f32>(0.002), vec2<f32>(0.998)), 0.0);
    let c3 = textureSampleLevel(scene_color_tex, brdf_sampler, clamp(uv + vec2<f32>( 0.0,  blur), vec2<f32>(0.002), vec2<f32>(0.998)), 0.0);
    let c4 = textureSampleLevel(scene_color_tex, brdf_sampler, clamp(uv + vec2<f32>( 0.0, -blur), vec2<f32>(0.002), vec2<f32>(0.998)), 0.0);
    let c5 = textureSampleLevel(scene_color_tex, brdf_sampler, clamp(uv + vec2<f32>( blur * 0.7,  blur * 0.7), vec2<f32>(0.002), vec2<f32>(0.998)), 0.0);
    let c6 = textureSampleLevel(scene_color_tex, brdf_sampler, clamp(uv + vec2<f32>(-blur * 0.7,  blur * 0.7), vec2<f32>(0.002), vec2<f32>(0.998)), 0.0);
    let c7 = textureSampleLevel(scene_color_tex, brdf_sampler, clamp(uv + vec2<f32>( blur * 0.7, -blur * 0.7), vec2<f32>(0.002), vec2<f32>(0.998)), 0.0);
    let c8 = textureSampleLevel(scene_color_tex, brdf_sampler, clamp(uv + vec2<f32>(-blur * 0.7, -blur * 0.7), vec2<f32>(0.002), vec2<f32>(0.998)), 0.0);
    let sum = c0 * 0.24 + (c1 + c2 + c3 + c4) * 0.11 + (c5 + c6 + c7 + c8) * 0.08;
    return sum.rgb / max(sum.a, 1e-4);
}

@fragment
fn fs_main(in: VsOut, @builtin(front_facing) front_facing: bool) -> @location(0) vec4<f32> {
    // 顶层统一采样所有材质贴图与几何法线屏幕偏导（严格遵守一致控制流，供 Mipmap/各向异性过滤与 Specular AA 使用）
    let uv = transform_uv(in.uv);
    let tex_base = textureSample(base_color_tex, mat_sampler, uv);
    let tex_mr = textureSample(mr_tex, mat_sampler, uv);
    let tex_nrm = textureSample(normal_tex, mat_sampler, uv);
    let tex_ao = textureSample(occlusion_tex, mat_sampler, uv);
    let tex_emissive = textureSample(emissive_tex, mat_sampler, uv);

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
    s.emissive = mat.emissive_alpha.xyz * select(vec3<f32>(1.0), tex_emissive.rgb, mat.uv_rot_flags.z > 0.5);
    s.occlusion = mix(1.0, tex_ao.r, clamp(mat.trans_params.w, 0.0, 1.0));
    s.unlit = mat.extra_params.z > 0.5;
    s = surface(input, s);

    let base_rgba = s.base_color;
    if (mat.emissive_alpha.w >= 0.0 && base_rgba.a < mat.emissive_alpha.w) {
        discard;
    }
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
        return vec4<f32>(col * base_rgba.a, base_rgba.a);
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

    let ior_f0 = pow((ior - 1.0) / (ior + 1.0), 2.0);
    let dielectric_f0 = vec3<f32>(select(0.16 * mat.pbr_params.z * mat.pbr_params.z, ior_f0, abs(ior - 1.5) > 0.01 || transmission > 0.001));
    let f0 = mix(dielectric_f0, base_rgba.rgb, metallic);

    var color = vec3<f32>(0.0);

    // 1. 主方向光 + 3 级 CSM 软阴影
    if (frame.dir_light_dir.w > 0.0001) {
        let shadow = sample_csm_shadow(in.world_pos, geom_n);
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
                    if (ll.params.y >= 0.0) {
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
        let prefiltered = sample_env(r_dir, spec_mip);
        let brdf = textureSampleLevel(brdf_lut, brdf_sampler, vec2<f32>(n_dot_v, perceptual_roughness), 0.0).rg;
        let energy_comp = 1.0 + f0 * (1.0 / max(brdf.x + brdf.y, 0.05) - 1.0);
        let specular_ibl = prefiltered * (f0 * brdf.x + vec3<f32>(brdf.y)) * energy_comp;

        var ibl_total = (diffuse_ibl + specular_ibl) * ao;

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
        let travel = max(thickness, 0.15) * 0.48;
        let exit_world = in.world_pos + refr_dir * travel;
        let exit_clip = frame.view_proj * vec4<f32>(exit_world, 1.0);
        let exit_ndc = exit_clip.xyz / max(exit_clip.w, 1e-5);
        let refr_uv = vec2<f32>(exit_ndc.x * 0.5 + 0.5, 0.5 - exit_ndc.y * 0.5);
        let bg_lin = sample_refraction_bg(refr_uv, perceptual_roughness);
        // 边缘菲涅尔与体积光程吸收（边缘玻璃略显深邃光彩）
        let edge_factor = mix(0.65, 1.15, 1.0 - n_dot_v);
        let tint = mix(vec3<f32>(1.0), mat.attenuation_color.rgb * base_rgba.rgb, clamp(thickness * 0.65 * edge_factor, 0.0, 1.0));
        let transmitted = bg_lin * tint * (vec3<f32>(1.0) - f_ibl) * (1.0 - metallic) * transmission;
        color += transmitted;
    }

    // 6. 自发光（含自发光贴图；HDR 亮度 > 1.0 时自动进入物理 Bloom）与解析距离/高度大气雾
    color += emissive_rgb;
    color = apply_atmospheric_fog(color, in.world_pos);

    let out_alpha = select(base_rgba.a, 1.0, transmission > 0.001);
    return vec4<f32>(color * out_alpha, out_alpha);
}
"#;

/// 级联阴影深度通道着色器（支持静态批量实例化与 GPU 骨骼蒙皮实时阴影变形）
pub const SHADOW_WGSL: &str = r#"
struct ShadowCascade {
    light_vp: mat4x4<f32>,
};

@group(0) @binding(0) var<uniform> cascade: ShadowCascade;
@group(0) @binding(1) var<storage, read> skin_matrices: array<mat4x4<f32>>;

struct ShadowVsIn {
    @location(0) position: vec3<f32>,
    @location(5) model_c0: vec4<f32>,
    @location(6) model_c1: vec4<f32>,
    @location(7) model_c2: vec4<f32>,
    @location(8) model_c3: vec4<f32>,
    @location(10) skin_info: vec4<u32>,
};

struct ShadowSkinnedVsIn {
    @location(0) position: vec3<f32>,
    @location(5) model_c0: vec4<f32>,
    @location(6) model_c1: vec4<f32>,
    @location(7) model_c2: vec4<f32>,
    @location(8) model_c3: vec4<f32>,
    @location(10) skin_info: vec4<u32>,
    @location(11) joints: vec4<u32>,
    @location(12) weights: vec4<f32>,
};

@vertex
fn vs_main(in: ShadowVsIn) -> @builtin(position) vec4<f32> {
    let model = mat4x4<f32>(in.model_c0, in.model_c1, in.model_c2, in.model_c3);
    return cascade.light_vp * (model * vec4<f32>(in.position, 1.0));
}

@vertex
fn vs_skinned(in: ShadowSkinnedVsIn) -> @builtin(position) vec4<f32> {
    var model = mat4x4<f32>(in.model_c0, in.model_c1, in.model_c2, in.model_c3);
    if (in.skin_info.x > 0u) {
        let base = in.skin_info.x - 1u;
        let m0 = skin_matrices[base + in.joints.x];
        let m1 = skin_matrices[base + in.joints.y];
        let m2 = skin_matrices[base + in.joints.z];
        let m3 = skin_matrices[base + in.joints.w];
        let skin = mat4x4<f32>(
            m0[0] * in.weights.x + m1[0] * in.weights.y + m2[0] * in.weights.z + m3[0] * in.weights.w,
            m0[1] * in.weights.x + m1[1] * in.weights.y + m2[1] * in.weights.z + m3[1] * in.weights.w,
            m0[2] * in.weights.x + m1[2] * in.weights.y + m2[2] * in.weights.z + m3[2] * in.weights.w,
            m0[3] * in.weights.x + m1[3] * in.weights.y + m2[3] * in.weights.z + m3[3] * in.weights.w,
        );
        model = model * skin;
    }
    return cascade.light_vp * (model * vec4<f32>(in.position, 1.0));
}
"#;

/// 全屏背景着色器（支持 Studio 中性渐变 / 物理天空 / 纯色 / 自定义 .hdr）
pub fn skybox_shader_source() -> String {
    format!(
        "{FRAME_BINDINGS_WGSL}\n{}",
        r#"
struct SkyVsOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) ndc: vec2<f32>,
};

@vertex
fn vs_main(@builtin(vertex_index) vid: u32) -> SkyVsOut {
    let verts = array<vec2<f32>, 3>(
        vec2<f32>(-1.0, -1.0),
        vec2<f32>( 3.0, -1.0),
        vec2<f32>(-1.0,  3.0),
    );
    let ndc = verts[vid];
    var out: SkyVsOut;
    out.pos = vec4<f32>(ndc, 0.0, 1.0);
    out.ndc = ndc;
    return out;
}

@fragment
fn fs_main(in: SkyVsOut) -> @location(0) vec4<f32> {
    let mode = u32(frame.backdrop_color.w + 0.5);
    if (mode == 3u) {
        return vec4<f32>(0.0, 0.0, 0.0, 0.0);
    }

    let p_near = frame.inv_view_proj * vec4<f32>(in.ndc, 1.0, 1.0);
    let p_far = frame.inv_view_proj * vec4<f32>(in.ndc, 0.5, 1.0);
    let dir = normalize(p_far.xyz / p_far.w - p_near.xyz / p_near.w);

    if (mode == 4u) {
        let env = apply_sky_fog(sample_env(dir, 0.0) * frame.env_params.x, dir);
        return vec4<f32>(env, 1.0);
    }
    if (mode == 2u) {
        return vec4<f32>(apply_sky_fog(frame.backdrop_color.rgb, dir), 1.0);
    }
    if (mode == 1u) {
        let sky = apply_sky_fog(sample_env(dir, 0.0), dir);
        return vec4<f32>(sky, 1.0);
    }

    let base = frame.backdrop_color.rgb;
    let radial = clamp(length(in.ndc * vec2<f32>(0.62, 0.85)), 0.0, 1.4);
    let horiz = smoothstep(-0.35, 0.55, dir.y);
    let vignette = 1.0 - radial * radial * 0.22;
    let is_dark = frame.backdrop_extra.x > 0.5;
    if (is_dark) {
        let lift = mix(0.84, 1.24, horiz) * vignette;
        return vec4<f32>(apply_sky_fog(base * lift, dir), 1.0);
    } else {
        let lift = mix(0.92, 1.05, horiz) * (0.94 + 0.06 * vignette);
        return vec4<f32>(apply_sky_fog(base * lift, dir), 1.0);
    }
}
"#
    )
}

/// 无限抗锯齿参考网格 + 接触阴影平面（Shadow Catcher）着色器
pub fn grid_shader_source() -> String {
    format!(
        "{FRAME_BINDINGS_WGSL}\n{}",
        r#"
struct GridVsOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) ndc: vec2<f32>,
};

struct GridFsOut {
    @location(0) color: vec4<f32>,
    @builtin(frag_depth) depth: f32,
};

@vertex
fn vs_main(@builtin(vertex_index) vid: u32) -> GridVsOut {
    let verts = array<vec2<f32>, 3>(
        vec2<f32>(-1.0, -1.0),
        vec2<f32>( 3.0, -1.0),
        vec2<f32>(-1.0,  3.0),
    );
    let ndc = verts[vid];
    var out: GridVsOut;
    out.pos = vec4<f32>(ndc, 0.0, 1.0);
    out.ndc = ndc;
    return out;
}

@fragment
fn fs_main(in: GridVsOut) -> GridFsOut {
    let p_near_h = frame.inv_view_proj * vec4<f32>(in.ndc, 1.0, 1.0);
    let p_far_h = frame.inv_view_proj * vec4<f32>(in.ndc, 0.5, 1.0);
    let p_near = p_near_h.xyz / p_near_h.w;
    let p_far = p_far_h.xyz / p_far_h.w;
    let ray_dir = normalize(p_far - p_near);

    let grid_y = frame.backdrop_extra.z;
    let cell = max(frame.backdrop_extra.w, 0.01);
    let denom = ray_dir.y;
    let valid_denom = abs(denom) > 1e-5;
    let safe_denom = select(1.0, denom, valid_denom);
    let t = (grid_y - p_near.y) / safe_denom;
    let hit = valid_denom && t > 0.0;

    let hit_pos = select(vec3<f32>(0.0, grid_y, 0.0), p_near + ray_dir * t, hit);
    let coord = (hit_pos.xz + frame.origin_params.xy) / cell;
    let deriv = max(fwidth(coord), vec2<f32>(1e-5));
    let deriv_major = max(fwidth(coord * 0.1), vec2<f32>(1e-5));
    let world_deriv = max(fwidth(hit_pos.xz), vec2<f32>(1e-5));

    let clip = frame.view_proj * vec4<f32>(hit_pos, 1.0);
    let frag_depth = clamp(clip.z / max(clip.w, 1e-6), 0.0, 1.0);

    // 按离相机的距离渐隐（不按离原点：原点会挪，大世界里网格要跟着人走）
    let fade_dist = max(frame.grid_params.y, 1.0);
    let dist_cam = length(hit_pos - frame.camera_pos.xyz);
    let radial_fade = 1.0 - smoothstep(fade_dist * 0.45, fade_dist * 1.2, dist_cam);
    let grazing = smoothstep(0.015, 0.14, abs(ray_dir.y));

    var out_rgb = vec3<f32>(0.0);
    var out_a = 0.0;

    if (hit && frame.grid_params.z > 0.5 && radial_fade > 0.001) {
        let vis = sample_csm_shadow(hit_pos, vec3<f32>(0.0, 1.0, 0.0));
        let shadow_a = (1.0 - vis) * frame.grid_params.w * radial_fade;
        out_a = shadow_a;
    }

    if (hit && frame.grid_params.x > 0.5 && radial_fade * grazing > 0.001) {
        let g_minor = abs(fract(coord - 0.5) - 0.5) / deriv;
        let line_minor = 1.0 - min(min(g_minor.x, g_minor.y), 1.0);

        let g_major = abs(fract(coord * 0.1 - 0.5) - 0.5) / deriv_major;
        let line_major = 1.0 - min(min(g_major.x, g_major.y), 1.0);

        // 世界坐标轴（不是场景原点处）：原点挪了轴还在原地
        let axis_x = 1.0 - clamp(abs(hit_pos.z - frame.origin_params.w) / (world_deriv.y * 1.35), 0.0, 1.0);
        let axis_z = 1.0 - clamp(abs(hit_pos.x - frame.origin_params.z) / (world_deriv.x * 1.35), 0.0, 1.0);

        let is_dark = frame.backdrop_extra.x > 0.5;
        let minor_col = select(vec3<f32>(0.24, 0.24, 0.24), vec3<f32>(0.34, 0.34, 0.34), is_dark);
        let major_col = select(vec3<f32>(0.12, 0.12, 0.12), vec3<f32>(0.54, 0.54, 0.54), is_dark);
        let x_col = select(vec3<f32>(0.76, 0.16, 0.14), vec3<f32>(0.82, 0.24, 0.22), is_dark);
        let z_col = select(vec3<f32>(0.12, 0.36, 0.78), vec3<f32>(0.22, 0.48, 0.86), is_dark);

        let base_alpha_minor = select(0.14, 0.10, is_dark);
        let base_alpha_major = select(0.28, 0.23, is_dark);

        var line_col = minor_col;
        var line_a = line_minor * base_alpha_minor;

        if (line_major > 0.01) {
            let ma = line_major * base_alpha_major;
            if (ma >= line_a) {
                line_col = major_col;
                line_a = ma;
            }
        }
        if (axis_x > 0.01) {
            let xa = axis_x * 0.68;
            line_col = mix(line_col, x_col, axis_x);
            line_a = max(line_a, xa);
        }
        if (axis_z > 0.01) {
            let za = axis_z * 0.68;
            line_col = mix(line_col, z_col, axis_z);
            line_a = max(line_a, za);
        }

        line_a = line_a * radial_fade * grazing;
        let src_rgb = line_col * line_a;
        out_rgb = src_rgb + out_rgb * (1.0 - line_a);
        out_a = line_a + out_a * (1.0 - line_a);
    }

    if (hit && frame.fog_color.w > 1e-6 && out_a > 0.001) {
        let fg = compute_fog_factor_and_color(hit_pos);
        let vis_grid = 1.0 - fg.w;
        out_rgb = out_rgb * vis_grid;
        out_a = out_a * vis_grid;
    }

    if (!hit || out_a < 0.002 || frag_depth <= 0.0) {
        discard;
    }

    var res: GridFsOut;
    res.color = vec4<f32>(out_rgb, out_a);
    res.depth = frag_depth;
    return res;
}
"#
    )
}

/// 拓扑线框叠加着色器（支持静态网格与 GPU 骨骼蒙皮同步贴合）
pub fn wireframe_shader_source() -> String {
    format!(
        "{FRAME_BINDINGS_WGSL}\n{}",
        r#"
struct WireVsIn {
    @location(0) position: vec3<f32>,
    @location(5) model_c0: vec4<f32>,
    @location(6) model_c1: vec4<f32>,
    @location(7) model_c2: vec4<f32>,
    @location(8) model_c3: vec4<f32>,
    @location(10) skin_info: vec4<u32>,
};

struct WireSkinnedVsIn {
    @location(0) position: vec3<f32>,
    @location(5) model_c0: vec4<f32>,
    @location(6) model_c1: vec4<f32>,
    @location(7) model_c2: vec4<f32>,
    @location(8) model_c3: vec4<f32>,
    @location(10) skin_info: vec4<u32>,
    @location(11) joints: vec4<u32>,
    @location(12) weights: vec4<f32>,
};

@vertex
fn vs_main(in: WireVsIn) -> @builtin(position) vec4<f32> {
    let model = mat4x4<f32>(in.model_c0, in.model_c1, in.model_c2, in.model_c3);
    var clip = frame.view_proj * (model * vec4<f32>(in.position, 1.0));
    clip.z = min(clip.z + 0.00022 * clip.w, clip.w);
    return clip;
}

@vertex
fn vs_skinned(in: WireSkinnedVsIn) -> @builtin(position) vec4<f32> {
    var model = mat4x4<f32>(in.model_c0, in.model_c1, in.model_c2, in.model_c3);
    if (in.skin_info.x > 0u) {
        let skin = eval_skin_matrix(in.skin_info.x, in.joints, in.weights);
        model = model * skin;
    }
    var clip = frame.view_proj * (model * vec4<f32>(in.position, 1.0));
    clip.z = min(clip.z + 0.00022 * clip.w, clip.w);
    return clip;
}

@fragment
fn fs_main() -> @location(0) vec4<f32> {
    let is_dark = frame.backdrop_extra.x > 0.5;
    let rgb = select(vec3<f32>(0.05, 0.05, 0.05), vec3<f32>(0.92, 0.94, 0.98), is_dark);
    let a = select(0.30, 0.28, is_dark);
    return vec4<f32>(rgb * a, a);
}
"#
    )
}

/// 半分辨率屏幕空间反射（SSR）G-Buffer 着色器（输出世界法线 + 有效表面光滑度，支持静态与骨骼蒙皮）
#[cfg(feature = "reflections")]
pub fn ssr_gbuffer_shader_source() -> String {
    format!(
        "{FRAME_BINDINGS_WGSL}\n{}",
        r#"
struct MaterialUniform {
    base_color: vec4<f32>,
    emissive_alpha: vec4<f32>,
    pbr_params: vec4<f32>,
    extra_params: vec4<f32>,
    trans_params: vec4<f32>,
    attenuation_color: vec4<f32>,
    uv_xform: vec4<f32>,
    uv_rot_flags: vec4<f32>,
};

@group(1) @binding(0) var<uniform> mat: MaterialUniform;
@group(1) @binding(1) var base_color_tex: texture_2d<f32>;
@group(1) @binding(2) var mr_tex: texture_2d<f32>;
@group(1) @binding(3) var normal_tex: texture_2d<f32>;
@group(1) @binding(4) var mat_sampler: sampler;
@group(1) @binding(5) var occlusion_tex: texture_2d<f32>;
@group(1) @binding(6) var emissive_tex: texture_2d<f32>;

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
};

struct VsOut {
    @builtin(position) clip_pos: vec4<f32>,
    @location(0) world_normal: vec3<f32>,
    @location(1) world_tangent: vec4<f32>,
    @location(2) uv: vec2<f32>,
};

fn cofactor_mat3(m: mat3x3<f32>) -> mat3x3<f32> {
    return mat3x3<f32>(cross(m[1], m[2]), cross(m[2], m[0]), cross(m[0], m[1]));
}

fn finish_gbuf_v(model: mat4x4<f32>, pos: vec3<f32>, normal: vec3<f32>, tangent: vec4<f32>, uv: vec2<f32>) -> VsOut {
    let m3 = mat3x3<f32>(model[0].xyz, model[1].xyz, model[2].xyz);
    var out: VsOut;
    out.clip_pos = frame.view_proj * (model * vec4<f32>(pos, 1.0));
    out.world_normal = normalize(cofactor_mat3(m3) * normal);
    out.world_tangent = vec4<f32>(normalize(m3 * tangent.xyz), tangent.w);
    out.uv = uv;
    return out;
}

@vertex
fn vs_main(in: VsIn) -> VsOut {
    let model = mat4x4<f32>(in.model_c0, in.model_c1, in.model_c2, in.model_c3);
    return finish_gbuf_v(model, in.position, in.normal, in.tangent, in.uv);
}

@vertex
fn vs_skinned(in: SkinnedVsIn) -> VsOut {
    var model = mat4x4<f32>(in.model_c0, in.model_c1, in.model_c2, in.model_c3);
    if (in.skin_info.x > 0u) {
        model = model * eval_skin_matrix(in.skin_info.x, in.joints, in.weights);
    }
    return finish_gbuf_v(model, in.position, in.normal, in.tangent, in.uv);
}

@fragment
fn fs_main(in: VsOut, @builtin(front_facing) front_facing: bool) -> @location(0) vec4<f32> {
    let s = in.uv * mat.uv_xform.xy;
    let uv = vec2<f32>(s.x * mat.uv_rot_flags.x + s.y * mat.uv_rot_flags.y, -s.x * mat.uv_rot_flags.y + s.y * mat.uv_rot_flags.x) + mat.uv_xform.zw;
    let tex_base = textureSample(base_color_tex, mat_sampler, uv);
    let tex_mr = textureSample(mr_tex, mat_sampler, uv);
    let tex_nrm = textureSample(normal_tex, mat_sampler, uv);
    let _unused_occ = textureSample(occlusion_tex, mat_sampler, uv);
    let _unused_em = textureSample(emissive_tex, mat_sampler, uv);

    if (mat.emissive_alpha.w >= 0.0 && (mat.base_color.a * tex_base.a) < mat.emissive_alpha.w) {
        discard;
    }
    if (mat.extra_params.z > 0.5) {
        return vec4<f32>(0.0, 0.0, 0.0, 0.0);
    }
    var n = normalize(in.world_normal);
    if (!front_facing) {
        n = -n;
    }
    if (mat.extra_params.w > 0.5) {
        let t = normalize(in.world_tangent.xyz - n * dot(in.world_tangent.xyz, n));
        let b = cross(n, t) * in.world_tangent.w;
        var map_n = tex_nrm.xyz * 2.0 - vec3<f32>(1.0);
        map_n = vec3<f32>(map_n.xy * mat.extra_params.y, map_n.z);
        n = normalize(t * map_n.x + b * map_n.y + n * map_n.z);
    }
    let rough = clamp(mat.pbr_params.y * tex_mr.g, 0.04, 1.0);
    let clearcoat = mat.pbr_params.w;
    let cc_rough = clamp(mat.extra_params.x, 0.04, 1.0);
    let eff_rough = select(rough, min(rough, cc_rough), clearcoat > 0.12);
    return vec4<f32>(n, clamp(1.0 - eff_rough, 0.0, 1.0));
}
"#
    )
}

/// 后处理终极合成着色器（线性 HDR 物理散景景深 DOF + SSR 反射叠加 + 高光保护 SSAO + 物理 HDR Bloom + AgX/ACES 色调映射 + 色彩分级/暗角）
pub fn tonemap_shader_source(multisampled: bool) -> String {
    let (depth_decl, load_fn) = if multisampled {
        (
            "@group(0) @binding(6) var depth_tex: texture_depth_multisampled_2d;",
            "fn load_depth_px(p: vec2<i32>, dims: vec2<i32>) -> f32 {\n    let c = clamp(p, vec2<i32>(0), dims - vec2<i32>(1));\n    let d0 = textureLoad(depth_tex, c, 0);\n    let d1 = textureLoad(depth_tex, c, 1);\n    let d2 = textureLoad(depth_tex, c, 2);\n    let d3 = textureLoad(depth_tex, c, 3);\n    return max(max(d0, d1), max(d2, d3));\n}",
        )
    } else {
        (
            "@group(0) @binding(6) var depth_tex: texture_depth_2d;",
            "fn load_depth_px(p: vec2<i32>, dims: vec2<i32>) -> f32 {\n    let c = clamp(p, vec2<i32>(0), dims - vec2<i32>(1));\n    return textureLoad(depth_tex, c, 0);\n}",
        )
    };
    format!(
        r#"
struct TonemapUniform {{
    v0: vec4<f32>, // x = exposure, y = mode_f, z = bloom_intensity, w = ssao_intensity
    v1: vec4<f32>, // x = ssr_intensity, y = dof_focus, z = dof_aperture, w = dof_max_blur
    v2: vec4<f32>, // x = cam_near, y = is_ortho, z = inv_w, w = inv_h
    v3: vec4<f32>, // x = saturation, y = contrast, z = temperature, w = vignette
    v4: vec4<f32>, // x = ortho_near, y = ortho_far, z = full_w, w = full_h
}};

@group(0) @binding(0) var<uniform> params: TonemapUniform;
@group(0) @binding(1) var hdr_tex: texture_2d<f32>;
@group(0) @binding(2) var hdr_sampler: sampler;
@group(0) @binding(3) var bloom_tex: texture_2d<f32>;
@group(0) @binding(4) var ssao_tex: texture_2d<f32>;
@group(0) @binding(5) var ssr_tex: texture_2d<f32>;
{depth_decl}

struct TmVsOut {{
    @builtin(position) pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
}};

@vertex
fn vs_main(@builtin(vertex_index) vid: u32) -> TmVsOut {{
    let verts = array<vec2<f32>, 3>(
        vec2<f32>(-1.0, -1.0),
        vec2<f32>( 3.0, -1.0),
        vec2<f32>(-1.0,  3.0),
    );
    let ndc = verts[vid];
    var out: TmVsOut;
    out.pos = vec4<f32>(ndc, 0.0, 1.0);
    out.uv = vec2<f32>(ndc.x * 0.5 + 0.5, 0.5 - ndc.y * 0.5);
    return out;
}}

{load_fn}

fn linear_view_depth(d: f32) -> f32 {{
    if (d <= 1e-5) {{
        return 500.0;
    }}
    if (params.v2.y > 0.5) {{
        return mix(params.v4.y, params.v4.x, d);
    }}
    return params.v2.x / max(d, 1e-5);
}}

fn compute_coc(view_d: f32) -> f32 {{
    let focus = max(params.v1.y, 0.2);
    let aperture = params.v1.z;
    return clamp((abs(view_d - focus) / max(focus, 0.5)) * aperture, 0.0, 1.0) * params.v1.w;
}}

fn agx_default_contrast_approx(x: vec3<f32>) -> vec3<f32> {{
    let x2 = x * x;
    let x4 = x2 * x2;
    return 15.5 * x4 * x2
        - 40.14 * x4 * x
        + 31.96 * x4
        - 6.868 * x2 * x
        + 0.4298 * x2
        + 0.1191 * x
        - 0.00232;
}}

fn tonemap_agx(color_in: vec3<f32>) -> vec3<f32> {{
    let agx_mat = mat3x3<f32>(
        vec3<f32>(0.842479062253094, 0.0423282422610123, 0.0423756549057051),
        vec3<f32>(0.0784335999999992, 0.878468636469772, 0.0784336),
        vec3<f32>(0.0792237451477643, 0.0791661274605434, 0.879142973793104),
    );
    let agx_mat_inv = mat3x3<f32>(
        vec3<f32>( 1.19687900512017, -0.0528968517574562, -0.0529716355144438),
        vec3<f32>(-0.0980208811401368, 1.15190312990417, -0.0980434501171241),
        vec3<f32>(-0.0990297440797205, -0.0989611768448433, 1.15107367264116),
    );
    var c = max(color_in, vec3<f32>(1e-6));
    c = agx_mat * c;
    c = clamp(log2(c), vec3<f32>(-12.47393), vec3<f32>(4.026069));
    c = (c - vec3<f32>(-12.47393)) / (4.026069 - (-12.47393));
    c = agx_default_contrast_approx(c);
    c = agx_mat_inv * c;
    return pow(max(c, vec3<f32>(0.0)), vec3<f32>(2.2));
}}

fn tonemap_aces(x: vec3<f32>) -> vec3<f32> {{
    let a = 2.51;
    let b = 0.03;
    let c = 2.43;
    let d = 0.59;
    let e = 0.14;
    return clamp((x * (a * x + b)) / (x * (c * x + d) + e), vec3<f32>(0.0), vec3<f32>(1.0));
}}

@fragment
fn fs_main(in: TmVsOut) -> @location(0) vec4<f32> {{
    var raw = textureSampleLevel(hdr_tex, hdr_sampler, in.uv, 0.0);
    let bloom = textureSampleLevel(bloom_tex, hdr_sampler, in.uv, 0.0).rgb * params.v0.z;
    let ssr = textureSampleLevel(ssr_tex, hdr_sampler, in.uv, 0.0);
    let ssao_sample = textureSampleLevel(ssao_tex, hdr_sampler, in.uv, 0.0).r;

    // 0. 线性 HDR 24-tap 黄金角旋转圆盘散景景深（DOF）：全 MSAA 前景深度解析 + 交错梯度旋转去环 + 防渗色加权
    let max_blur = params.v1.w;
    if (max_blur > 0.05) {{
        let dims = vec2<i32>(i32(params.v4.z), i32(params.v4.w));
        let center_px = vec2<i32>(in.uv * params.v4.zw);
        let center_d = linear_view_depth(load_depth_px(center_px, dims));
        let center_coc = compute_coc(center_d);
        let texel = params.v2.zw;
        let inv_max = 1.0 / max(max_blur, 0.1);

        var acc = raw;
        var w_sum = 1.0;
        let golden = 2.3999632;
        let ign = fract(52.9829189 * fract(dot(in.pos.xy, vec2<f32>(0.06711056, 0.00583715))));
        let rot = ign * 6.2831853;
        let disk_r = max(center_coc, max_blur * 0.55);
        for (var i = 0; i < 24; i = i + 1) {{
            let r = sqrt((f32(i) + 0.5) / 24.0) * disk_r;
            let ang = f32(i) * golden + rot;
            let off_px = vec2<f32>(cos(ang), sin(ang)) * r;
            let suv = clamp(in.uv + off_px * texel, vec2<f32>(0.001), vec2<f32>(0.999));
            let s_px = vec2<i32>(suv * params.v4.zw);
            let tap_d = linear_view_depth(load_depth_px(s_px, dims));
            let tap_coc = compute_coc(tap_d);
            // 前景仅在自身明显失焦时柔和扩散到背景；焦内锐利前景永不向背景渗出鬼影边缘
            let is_fg = tap_d < center_d - 0.12;
            let eff_coc = select(min(center_coc, tap_coc), tap_coc, is_fg);
            if (eff_coc < 0.35) {{
                continue;
            }}
            let w = smoothstep(r - 0.85, r + 0.35, eff_coc) * clamp(eff_coc * inv_max + 0.15, 0.0, 1.0);
            if (w > 0.001) {{
                let snap_uv = (vec2<f32>(s_px) + vec2<f32>(0.5)) * texel;
                acc += textureSampleLevel(hdr_tex, hdr_sampler, snap_uv, 0.0) * w;
                w_sum += w;
            }}
        }}
        raw = acc / w_sum;
    }}

    let a = clamp(raw.a, 0.0, 1.0);
    let bloom_luma = dot(bloom, vec3<f32>(0.2126, 0.7152, 0.0722));
    if (a <= 0.0001 && bloom_luma <= 0.0005) {{
        return vec4<f32>(0.0, 0.0, 0.0, 0.0);
    }}

    var linear_rgb = select(vec3<f32>(0.0), max(raw.rgb / max(a, 1e-4), vec3<f32>(0.0)), a > 0.0001);

    // 1. 高光保护型 SSAO
    if (params.v0.w > 0.001 && a > 0.5) {{
        let ao_raw = clamp(ssao_sample, 0.0, 1.0);
        let ao_pow = pow(ao_raw, params.v0.w);
        let lum = dot(linear_rgb, vec3<f32>(0.2126, 0.7152, 0.0722));
        let protect = smoothstep(0.60, 2.20, lum);
        linear_rgb = linear_rgb * mix(ao_pow, 1.0, protect);
    }}

    // 2. 物理粗糙度感知屏幕空间反射（SSR）叠加（在色调映射前于线性 HDR 空间混合，避免暗墙反射把地板压出前景遮挡黑影）
    if (params.v1.x > 0.001 && ssr.a > 0.001 && a > 0.5) {{
        let refl_w = clamp(ssr.a, 0.0, 0.92);
        linear_rgb = mix(linear_rgb, max(ssr.rgb, linear_rgb * 0.86), refl_w * 0.55) + ssr.rgb * (refl_w * 0.45);
    }}

    // 3. 叠加物理 HDR Bloom 并应用曝光
    linear_rgb = (linear_rgb + bloom) * params.v0.x;

    // 4. AgX / ACES 色调映射
    let mode = u32(params.v0.y + 0.5);
    var mapped: vec3<f32>;
    if (mode == 0u) {{
        mapped = tonemap_agx(linear_rgb);
    }} else if (mode == 1u) {{
        mapped = tonemap_aces(linear_rgb);
    }} else {{
        mapped = linear_rgb;
    }}

    // 5. 色彩分级（色温 / 饱和度 / 对比度）与镜头暗角（全部为中性值时无损直通）
    let temp = params.v3.z;
    if (abs(temp) > 0.001) {{
        mapped = mapped * vec3<f32>(1.0 + temp * 0.14, 1.0 + temp * 0.02, 1.0 - temp * 0.14);
    }}
    let sat = params.v3.x;
    if (abs(sat - 1.0) > 0.001) {{
        let l = dot(mapped, vec3<f32>(0.2126, 0.7152, 0.0722));
        mapped = mix(vec3<f32>(l), mapped, sat);
    }}
    let contrast = params.v3.y;
    if (abs(contrast - 1.0) > 0.001) {{
        mapped = (mapped - vec3<f32>(0.5)) * contrast + vec3<f32>(0.5);
    }}
    let vig = params.v3.w;
    if (vig > 0.001) {{
        let d = length((in.uv - vec2<f32>(0.5)) * vec2<f32>(1.45, 1.15));
        let v_mask = 1.0 - smoothstep(0.32, 1.18, d) * clamp(vig, 0.0, 1.0) * 0.75;
        mapped = mapped * v_mask;
    }}
    mapped = max(mapped, vec3<f32>(0.0));

    let final_a = clamp(max(a, clamp(bloom_luma * 2.0, 0.0, 1.0)), 0.0, 1.0);
    return vec4<f32>(mapped * final_a, final_a);
}}
"#
    )
}

/// 线和点：每段（每点）一个实例，在顶点着色器里按屏幕像素展开成四边形；宽度、大小、虚线都按物理像素算
pub fn shape_shader_source() -> String {
    format!(
        "{FRAME_BINDINGS_WGSL}\n{}",
        r#"
struct ShapeDraw {
    model: mat4x4<f32>,
    color: vec4<f32>,
    // 线宽或点径（物理像素）、虚线实长、虚线空长（物理像素）、往相机挪的深度偏移
    params: vec4<f32>,
    // 圆点、节点编号
    flags: vec4<u32>,
};

@group(1) @binding(0) var<uniform> draw: ShapeDraw;

struct ShapeOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) color: vec4<f32>,
    // 线：离中线多少像素（带正负）；点：离中心的像素偏移
    @location(1) offset: vec2<f32>,
    // 线：沿线走了多少像素（算虚线）
    @location(2) along: f32,
};

// 一个四边形的六个角：x 是沿线 0 / 1，y 是两侧 -1 / 1
fn corner(vi: u32) -> vec2<f32> {
    let corners = array<vec2<f32>, 6>(
        vec2<f32>(0.0, -1.0), vec2<f32>(1.0, -1.0), vec2<f32>(0.0, 1.0),
        vec2<f32>(0.0, 1.0), vec2<f32>(1.0, -1.0), vec2<f32>(1.0, 1.0),
    );
    return corners[vi];
}

fn to_screen(c: vec4<f32>) -> vec2<f32> {
    return c.xy / c.w * 0.5 * frame.viewport_size.xy;
}

// 往相机挪一点（反向深度：深度越大越近）
fn biased(c: vec4<f32>) -> vec4<f32> {
    return vec4<f32>(c.xy, c.z + draw.params.w * c.w, c.w);
}

@vertex
fn vs_line(
    @builtin(vertex_index) vi: u32,
    @location(0) p0: vec3<f32>,
    @location(1) p1: vec3<f32>,
    @location(2) c0: vec4<f32>,
    @location(3) c1: vec4<f32>,
) -> ShapeOut {
    var a = frame.view_proj * (draw.model * vec4<f32>(p0, 1.0));
    var b = frame.view_proj * (draw.model * vec4<f32>(p1, 1.0));
    // 一端在相机后面时把线段截到相机前面一点（不然投影翻过来，线会横穿屏幕）
    let near_w = 1e-4;
    if (a.w < near_w && b.w < near_w) {
        var out: ShapeOut;
        out.pos = vec4<f32>(0.0, 0.0, -1.0, 1.0);
        return out;
    }
    if (a.w < near_w) {
        a = mix(a, b, (near_w - a.w) / (b.w - a.w));
    } else if (b.w < near_w) {
        b = mix(b, a, (near_w - b.w) / (a.w - b.w));
    }
    let sa = to_screen(a);
    let sb = to_screen(b);
    let seg = sb - sa;
    let len = length(seg);
    let dir = select(vec2<f32>(1.0, 0.0), seg / max(len, 1e-6), len > 1e-6);
    let normal = vec2<f32>(-dir.y, dir.x);
    // 多画一个像素给边缘抗锯齿；两端各伸出半个线宽，折线的拐角接得上
    let half_w = draw.params.x * 0.5 + 1.0;
    let k = corner(vi);
    let along_sign = k.x * 2.0 - 1.0;
    let base = mix(a, b, k.x);
    let pixel_offset = normal * (k.y * half_w) + dir * (along_sign * half_w);
    var out: ShapeOut;
    out.pos = biased(vec4<f32>(base.xy + pixel_offset / (0.5 * frame.viewport_size.xy) * base.w, base.zw));
    out.color = mix(c0, c1, k.x) * draw.color;
    out.offset = vec2<f32>(k.y * half_w, 0.0);
    out.along = k.x * len + along_sign * half_w;
    return out;
}

@fragment
fn fs_line(in: ShapeOut) -> @location(0) vec4<f32> {
    let dash_on = draw.params.y;
    let dash_off = draw.params.z;
    if (dash_on > 0.0) {
        let period = dash_on + dash_off;
        if (in.along - floor(in.along / period) * period > dash_on) {
            discard;
        }
    }
    // 中线两侧半个线宽内完全覆盖，往外一个像素渐隐
    let coverage = clamp(draw.params.x * 0.5 + 0.5 - abs(in.offset.x), 0.0, 1.0);
    let alpha = in.color.a * coverage;
    if (alpha <= 0.001) {
        discard;
    }
    return vec4<f32>(in.color.rgb * alpha, alpha);
}

@vertex
fn vs_point(
    @builtin(vertex_index) vi: u32,
    @location(0) p: vec3<f32>,
    @location(1) c: vec4<f32>,
) -> ShapeOut {
    let center = frame.view_proj * (draw.model * vec4<f32>(p, 1.0));
    var out: ShapeOut;
    if (center.w < 1e-4) {
        out.pos = vec4<f32>(0.0, 0.0, -1.0, 1.0);
        return out;
    }
    let half_s = draw.params.x * 0.5 + 1.0;
    let k = corner(vi);
    let pixel_offset = vec2<f32>(k.x * 2.0 - 1.0, k.y) * half_s;
    out.pos = biased(vec4<f32>(center.xy + pixel_offset / (0.5 * frame.viewport_size.xy) * center.w, center.zw));
    out.color = c * draw.color;
    out.offset = pixel_offset;
    out.along = 0.0;
    return out;
}

@fragment
fn fs_point(in: ShapeOut) -> @location(0) vec4<f32> {
    let half_s = draw.params.x * 0.5;
    var d = max(abs(in.offset.x), abs(in.offset.y));
    if (draw.flags.x != 0u) {
        d = length(in.offset);
    }
    let coverage = clamp(half_s + 0.5 - d, 0.0, 1.0);
    let alpha = in.color.a * coverage;
    if (alpha <= 0.001) {
        discard;
    }
    return vec4<f32>(in.color.rgb * alpha, alpha);
}
"#
    )
}
