//! 混合光追的 WGSL 着色器源码：G-Buffer 预通道、光线查询计算通道与时空双边降噪通道。

use crate::renderer::shaders::{FRAME_BINDINGS_WGSL, RAY_TEXEL_WGSL, TILE_UV_WGSL};

/// 混合光追 G-Buffer 预通道着色器（同时输出着色法线+粗糙度、几何法线+命中标记与 Reversed-Z 深度）
pub(super) fn hybrid_gbuf_shader_source() -> String {
    format!(
        "{FRAME_BINDINGS_WGSL}\n{TILE_UV_WGSL}\n{}",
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
    @location(3) world_pos: vec3<f32>,
    @location(4) @interpolate(flat) inst_flags: u32,
};

struct GbufOut {
    @location(0) nrm_rough: vec4<f32>,
    @location(1) geom_hit: vec4<f32>,
};

fn cofactor_mat3(m: mat3x3<f32>) -> mat3x3<f32> {
    return mat3x3<f32>(cross(m[1], m[2]), cross(m[2], m[0]), cross(m[0], m[1]));
}

fn finish_v(model: mat4x4<f32>, pos: vec3<f32>, normal: vec3<f32>, tangent: vec4<f32>, uv: vec2<f32>, inst_flags: u32) -> VsOut {
    let m3 = mat3x3<f32>(model[0].xyz, model[1].xyz, model[2].xyz);
    let world_p = model * vec4<f32>(pos, 1.0);
    var out: VsOut;
    out.clip_pos = frame.view_proj * world_p;
    out.world_normal = normalize(cofactor_mat3(m3) * normal);
    out.world_tangent = vec4<f32>(normalize(m3 * tangent.xyz), tangent.w);
    out.uv = uv;
    out.world_pos = world_p.xyz;
    out.inst_flags = inst_flags;
    return out;
}

@vertex
fn vs_main(in: VsIn) -> VsOut {
    let model = mat4x4<f32>(in.model_c0, in.model_c1, in.model_c2, in.model_c3);
    return finish_v(model, in.position, in.normal, in.tangent, in.uv, in.skin_info.w);
}

@vertex
fn vs_skinned(in: SkinnedVsIn) -> VsOut {
    var model = mat4x4<f32>(in.model_c0, in.model_c1, in.model_c2, in.model_c3);
    if (in.skin_info.x > 0u) {
        model = model * eval_skin_matrix(in.skin_info.x, in.joints, in.weights);
    }
    return finish_v(model, in.position, in.normal, in.tangent, in.uv, in.skin_info.w);
}

@fragment
fn fs_main(in: VsOut, @builtin(front_facing) front_facing: bool) -> GbufOut {
    let s = in.uv * mat.uv_xform.xy;
    let in_tile = vec2<f32>(s.x * mat.uv_rot_flags.x + s.y * mat.uv_rot_flags.y, -s.x * mat.uv_rot_flags.y + s.y * mat.uv_rot_flags.x) + mat.uv_xform.zw;
    let uv = tile_uv(in_tile, (in.inst_flags >> 3u) & 0x1fffu, tile_grid(mat.attenuation_color.w), textureDimensions(base_color_tex));
    let tex_base = textureSample(base_color_tex, mat_sampler, uv);
    let tex_mr = textureSample(mr_tex, mat_sampler, uv);
    let tex_nrm = textureSample(normal_tex, mat_sampler, uv);
    let _occ = textureSample(occlusion_tex, mat_sampler, uv);
    let _em = textureSample(emissive_tex, mat_sampler, uv);

    if ((in.inst_flags & 1u) != 0u && is_clipped(in.world_pos)) {
        discard;
    }
    if (mat.emissive_alpha.w >= 0.0 && (mat.base_color.a * tex_base.a) < mat.emissive_alpha.w) {
        discard;
    }

    var geom_n = normalize(in.world_normal);
    if (!front_facing) {
        geom_n = -geom_n;
    }
    var n = geom_n;
    if (mat.extra_params.w > 0.5) {
        let t = normalize(in.world_tangent.xyz - n * dot(in.world_tangent.xyz, n));
        let b = cross(n, t) * in.world_tangent.w;
        var map_n = tex_nrm.xyz * 2.0 - vec3<f32>(1.0);
        map_n = vec3<f32>(map_n.xy * mat.extra_params.y, map_n.z);
        n = normalize(t * map_n.x + b * map_n.y + n * map_n.z);
    }
    let rough = clamp(mat.pbr_params.y * tex_mr.g, 0.04, 1.0);
    let is_unlit = select(0.0, 1.0, mat.extra_params.z > 0.5);
    var out: GbufOut;
    out.nrm_rough = vec4<f32>(n, rough);
    out.geom_hit = vec4<f32>(geom_n, 1.0 + is_unlit);
    return out;
}
"#
    )
}

/// 构造硬件光线查询混合光追计算着色器（含软阴影、短光线环境光遮蔽与 GGX 镜面反射三个入口）
pub(super) fn hybrid_rt_compute_wgsl(supports_binding_array: bool) -> String {
    let vertex_layout = crate::geometry::GEOMETRY_VERTEX_WGSL;
    let tex_decl = if supports_binding_array {
        r#"
@group(2) @binding(0) var mat_textures: binding_array<texture_2d<f32>>;
@group(2) @binding(1) var mat_tex_sampler: sampler;

fn sample_mat_tex(idx: i32, uv: vec2<f32>) -> vec4<f32> {
    if (idx < 0) {
        return vec4<f32>(1.0);
    }
    return textureSampleLevel(mat_textures[u32(idx)], mat_tex_sampler, uv, 0.0);
}

fn mat_tex_size(idx: i32) -> vec2<u32> {
    return textureDimensions(mat_textures[u32(idx)]);
}
"#
    } else {
        r#"
@group(2) @binding(0) var mat_tex_fallback: texture_2d<f32>;
@group(2) @binding(1) var mat_tex_sampler: sampler;

fn sample_mat_tex(idx: i32, uv: vec2<f32>) -> vec4<f32> {
    let _unused = textureSampleLevel(mat_tex_fallback, mat_tex_sampler, uv, 0.0);
    return vec4<f32>(1.0);
}

fn mat_tex_size(idx: i32) -> vec2<u32> {
    return textureDimensions(mat_tex_fallback);
}
"#
    };

    let tex_array_enable = if supports_binding_array { "enable wgpu_binding_array;\n" } else { "" };

    format!(
        r#"
enable wgpu_ray_query;
{tex_array_enable}
struct LocalLightGpu {{
    pos_range: vec4<f32>,
    dir_kind: vec4<f32>,
    color_inner: vec4<f32>,
    params: vec4<f32>,
}};

struct HybridUniform {{
    inv_view_proj: mat4x4<f32>,
    prev_view_proj: mat4x4<f32>,
    camera_pos: vec4<f32>,
    // xyz = 指向方向光的单位向量, w = 强度
    dir_light_dir: vec4<f32>,
    // rgb = 线性光色, w = cast_shadows (0/1)
    dir_light_color: vec4<f32>,
    // x = ibl_intensity, y = env_rotation, z = max_env_mip, w = local_light_total
    env_params: vec4<f32>,
    // x = tan(sun_angular_diameter * 0.5), y = local_light_radius, z = ao_radius, w = refl_max_roughness
    rt_params: vec4<f32>,
    // x = width, y = height, z = frame_index, w = local_shadow_count (0..=3)
    info: vec4<u32>,
    local_shadow_lights: array<LocalLightGpu, 3>,
    clip_info: vec4<u32>,
    clip_planes: array<vec4<f32>, 12>,
}};

{vertex_layout}

struct InstanceRecord {{
    geom_info: vec4<u32>,
    bvh_info: vec4<u32>,
    o2w_r0: vec4<f32>,
    o2w_r1: vec4<f32>,
    o2w_r2: vec4<f32>,
    w2o_r0: vec4<f32>,
    w2o_r1: vec4<f32>,
    w2o_r2: vec4<f32>,
    normal_c0: vec4<f32>,
    normal_c1: vec4<f32>,
    normal_c2: vec4<f32>,
    inst_color: vec4<f32>,
    prev_t: vec4<f32>,
    prev_q: vec4<f32>,
    prev_s: vec4<f32>,
    curr_t: vec4<f32>,
    curr_q: vec4<f32>,
    curr_s: vec4<f32>,
}};

struct PtMaterial {{
    base_color: vec4<f32>,
    emissive_cutoff: vec4<f32>,
    pbr: vec4<f32>,
    extra: vec4<f32>,
    trans: vec4<f32>,
    attenuation: vec4<f32>,
    uv_xform: vec4<f32>,
    volume: vec4<f32>,
    subsurface: vec4<f32>,
    tex0: vec4<i32>,
    tex1: vec4<i32>,
}};

@group(0) @binding(0) var<uniform> u: HybridUniform;
@group(0) @binding(1) var gbuf_depth: texture_depth_2d;
@group(0) @binding(2) var gbuf_nrm_rough: texture_2d<f32>;
@group(0) @binding(3) var gbuf_geom_hit: texture_2d<f32>;
@group(0) @binding(4) var env_tex: texture_2d<f32>;
@group(0) @binding(5) var env_sampler: sampler;
@group(0) @binding(6) var raw_out: texture_storage_2d<rgba16float, write>;

@group(1) @binding(0) var tlas: acceleration_structure;
@group(1) @binding(1) var<storage, read> pool_vertices: array<PoolVertex>;
@group(1) @binding(2) var<storage, read> pool_indices: array<u32>;
@group(1) @binding(3) var<storage, read> instances: array<InstanceRecord>;
@group(1) @binding(4) var<storage, read> materials: array<PtMaterial>;
@group(1) @binding(5) var<storage, read> local_lights: array<LocalLightGpu>;

{tex_decl}
{TILE_UV_WGSL}
{RAY_TEXEL_WGSL}

const PI: f32 = 3.14159265359;
const INV_PI: f32 = 0.31830988618;
const INV_TAU: f32 = 0.15915494309;

fn pcg_hash(v_in: u32) -> u32 {{
    let state = v_in * 747796405u + 2891336453u;
    let word = ((state >> ((state >> 28u) + 4u)) ^ state) * 277803737u;
    return (word >> 22u) ^ word;
}}

fn rand_f32(rng: ptr<function, u32>) -> f32 {{
    *rng = pcg_hash(*rng);
    return f32(*rng & 0x00ffffffu) * (1.0 / 16777216.0);
}}

// 低差异 R2 序列加空间哈希抖动：同像素跨帧均匀覆盖样本空间，收敛更快
fn sample_2d(px: vec2<u32>, frame_idx: u32, salt: u32, rng: ptr<function, u32>) -> vec2<f32> {{
    let h = pcg_hash(px.x * 1973u + px.y * 9277u + salt * 26699u);
    let ox = f32(h & 0xffffu) * (1.0 / 65536.0);
    let oy = f32((h >> 16u) & 0xffffu) * (1.0 / 65536.0);
    let f = f32(frame_idx + 1u);
    let u0 = fract(ox + f * 0.7548776662);
    let u1 = fract(oy + f * 0.5698402909);
    let _r = rand_f32(rng);
    return vec2<f32>(u0, u1);
}}

fn build_onb(n: vec3<f32>) -> mat3x3<f32> {{
    let up = select(vec3<f32>(0.0, 1.0, 0.0), vec3<f32>(1.0, 0.0, 0.0), abs(n.y) > 0.92);
    let t = normalize(cross(up, n));
    let b = cross(n, t);
    return mat3x3<f32>(t, b, n);
}}

fn sample_disk(u2: vec2<f32>) -> vec2<f32> {{
    let r = sqrt(clamp(u2.x, 0.0, 1.0));
    let phi = u2.y * 6.2831853;
    return vec2<f32>(r * cos(phi), r * sin(phi));
}}

fn sample_cosine_hemisphere(u2: vec2<f32>) -> vec3<f32> {{
    let d = sample_disk(u2);
    let z = sqrt(max(1.0 - dot(d, d), 0.0));
    return vec3<f32>(d.x, d.y, z);
}}

fn sample_ggx_vndf(v_local: vec3<f32>, alpha: f32, u2: vec2<f32>) -> vec3<f32> {{
    let vh = normalize(vec3<f32>(alpha * v_local.x, alpha * v_local.y, max(v_local.z, 1e-4)));
    let lensq = vh.x * vh.x + vh.y * vh.y;
    let t1 = select(vec3<f32>(1.0, 0.0, 0.0), vec3<f32>(-vh.y, vh.x, 0.0) * inverseSqrt(lensq), lensq > 1e-7);
    let t2 = cross(vh, t1);
    let r = sqrt(clamp(u2.x, 0.0, 0.99999));
    let phi = 6.2831853 * u2.y;
    let t_1 = r * cos(phi);
    var t_2 = r * sin(phi);
    let s = 0.5 * (1.0 + vh.z);
    t_2 = (1.0 - s) * sqrt(max(1.0 - t_1 * t_1, 0.0)) + s * t_2;
    let nh = t_1 * t1 + t_2 * t2 + sqrt(max(0.0, 1.0 - t_1 * t_1 - t_2 * t_2)) * vh;
    return normalize(vec3<f32>(alpha * nh.x, alpha * nh.y, max(nh.z, 0.0)));
}}

fn reconstruct_world(uv: vec2<f32>, depth: f32) -> vec3<f32> {{
    let ndc = vec2<f32>(uv.x * 2.0 - 1.0, 1.0 - uv.y * 2.0);
    let h = u.inv_view_proj * vec4<f32>(ndc, depth, 1.0);
    return h.xyz / max(h.w, 1e-6);
}}

fn rotate_y(v: vec3<f32>, angle: f32) -> vec3<f32> {{
    let s = sin(angle);
    let c = cos(angle);
    return vec3<f32>(v.x * c + v.z * s, v.y, -v.x * s + v.z * c);
}}

fn sample_env(dir: vec3<f32>, mip: f32) -> vec3<f32> {{
    let d = normalize(rotate_y(dir, u.env_params.y));
    let eu = fract(atan2(d.z, d.x) * INV_TAU + 0.5);
    let ev = clamp(acos(clamp(d.y, -1.0, 1.0)) * INV_PI, 0.002, 0.998);
    return textureSampleLevel(env_tex, env_sampler, vec2<f32>(eu, ev), mip).rgb;
}}

fn is_clipped(p: vec3<f32>) -> bool {{
    let count = u.clip_info.x;
    for (var i = 0u; i < count; i = i + 1u) {{
        let pl = u.clip_planes[i];
        if (dot(pl.xyz, p) > pl.w) {{
            return true;
        }}
    }}
    return false;
}}

fn xform_point(inst: InstanceRecord, p: vec3<f32>) -> vec3<f32> {{
    let h = vec4<f32>(p, 1.0);
    return vec3<f32>(dot(inst.o2w_r0, h), dot(inst.o2w_r1, h), dot(inst.o2w_r2, h));
}}

fn xform_normal(inst: InstanceRecord, n: vec3<f32>) -> vec3<f32> {{
    let m = mat3x3<f32>(inst.normal_c0.xyz, inst.normal_c1.xyz, inst.normal_c2.xyz);
    let wn = m * n;
    let l2 = dot(wn, wn);
    return select(vec3<f32>(0.0, 1.0, 0.0), wn * inverseSqrt(l2), l2 > 1e-10);
}}

fn transform_mat_uv(m: PtMaterial, inst: InstanceRecord, uv: vec2<f32>) -> vec2<f32> {{
    let s = uv * m.uv_xform.xy;
    let c = m.trans.z;
    let sn = m.trans.w;
    let t = vec2<f32>(s.x * c + s.y * sn, -s.x * sn + s.y * c) + m.uv_xform.zw;
    return pick_texel(t, m.tex0.x, m.tex1, inst.bvh_info.z >> 3u);
}}

fn candidate_accepted(inst_idx: u32, prim_idx: u32, bary: vec2<f32>, hit_pos: vec3<f32>) -> bool {{
    let inst = instances[inst_idx];
    if ((inst.bvh_info.z & 1u) != 0u && is_clipped(hit_pos)) {{
        return false;
    }}
    let m = materials[inst.geom_info.z];
    let alpha_mode = m.tex1.y;
    if (alpha_mode == 1) {{
        let v_off = inst.geom_info.x;
        let i_off = inst.geom_info.y + prim_idx * 3u;
        let v0 = pool_vertices[v_off + pool_indices[i_off]];
        let v1 = pool_vertices[v_off + pool_indices[i_off + 1u]];
        let v2 = pool_vertices[v_off + pool_indices[i_off + 2u]];
        let w0 = 1.0 - bary.x - bary.y;
        let uv0 = v0.uv;
        let uv1 = v1.uv;
        let uv2 = v2.uv;
        let uv = transform_mat_uv(m, inst, uv0 * w0 + uv1 * bary.x + uv2 * bary.y);
        let vc_a = v0.color.a * w0 + v1.color.a * bary.x + v2.color.a * bary.y;
        let tex_a = sample_mat_tex(m.tex0.x, uv).a;
        let alpha = m.base_color.a * inst.inst_color.a * vc_a * tex_a;
        if (alpha < m.emissive_cutoff.w) {{
            return false;
        }}
    }} else if (alpha_mode == 2 || m.extra.w > 0.85) {{
        return false;
    }}
    return true;
}}

// 阴影/遮蔽光线测试：命中任意遮挡体返回 true
fn trace_occluded(origin: vec3<f32>, dir: vec3<f32>, tmin: f32, tmax: f32, mask: u32) -> bool {{
    var rq: ray_query;
    rayQueryInitialize(&rq, tlas, RayDesc(RAY_FLAG_NONE, mask, tmin, tmax, origin, dir));
    while (rayQueryProceed(&rq)) {{
        let cand = rayQueryGetCandidateIntersection(&rq);
        if (cand.kind == RAY_QUERY_INTERSECTION_TRIANGLE) {{
            let hp = origin + dir * cand.t;
            if (candidate_accepted(cand.instance_custom_data, cand.primitive_index, cand.barycentrics, hp)) {{
                rayQueryConfirmIntersection(&rq);
            }}
        }}
    }}
    let hit = rayQueryGetCommittedIntersection(&rq);
    return hit.kind != RAY_QUERY_INTERSECTION_NONE;
}}

// 入口 1：混合光追软阴影（方向光按角直径圆盘采样 + 最多 3 盏投影局部光按球半径采样）
@compute @workgroup_size(8, 8, 1)
fn cs_rt_shadows(@builtin(global_invocation_id) gid: vec3<u32>) {{
    let w = u.info.x;
    let h = u.info.y;
    if (gid.x >= w || gid.y >= h) {{
        return;
    }}
    let px = vec2<i32>(i32(gid.x), i32(gid.y));
    let gh = textureLoad(gbuf_geom_hit, px, 0);
    if (gh.w < 0.5) {{
        textureStore(raw_out, gid.xy, vec4<f32>(1.0));
        return;
    }}
    let d = textureLoad(gbuf_depth, px, 0);
    if (d <= 1e-5) {{
        textureStore(raw_out, gid.xy, vec4<f32>(1.0));
        return;
    }}
    let uv = (vec2<f32>(gid.xy) + vec2<f32>(0.5)) / vec2<f32>(f32(w), f32(h));
    let world_pos = reconstruct_world(uv, d);
    let geom_n = normalize(gh.xyz);
    let cam_dist = length(u.camera_pos.xyz - world_pos);
    let eps = 0.002 + cam_dist * 0.0005;
    let origin = world_pos + geom_n * eps;

    var rng = pcg_hash(gid.x + gid.y * 65537u + u.info.z * 7919u);
    var vis = vec4<f32>(1.0);

    // 1. 方向光软阴影（按角直径在圆盘内抖动阴影方向）
    if (u.dir_light_dir.w > 1e-4 && u.dir_light_color.w > 0.5) {{
        let l_center = normalize(u.dir_light_dir.xyz);
        if (dot(geom_n, l_center) <= 0.0) {{
            vis.x = 0.0;
        }} else {{
            let tan_r = u.rt_params.x;
            var l_dir = l_center;
            if (tan_r > 1e-5) {{
                let onb = build_onb(l_center);
                let disk = sample_disk(sample_2d(gid.xy, u.info.z, 11u, &rng)) * tan_r;
                l_dir = normalize(l_center + onb[0] * disk.x + onb[1] * disk.y);
            }}
            if (dot(geom_n, l_dir) > 0.0 && trace_occluded(origin, l_dir, 0.001, 1e5, 0x02u)) {{
                vis.x = 0.0;
            }}
        }}
    }}

    // 2. 最多 3 盏投影局部光（点光 / 聚光，按光源球半径采样软阴影）
    let local_cnt = min(u.info.w, 3u);
    let l_radius = u.rt_params.y;
    for (var li = 0u; li < local_cnt; li = li + 1u) {{
        let ll = u.local_shadow_lights[li];
        let to_l = ll.pos_range.xyz - origin;
        let dist2 = dot(to_l, to_l);
        let range = ll.pos_range.w;
        var l_vis = 1.0;
        if (dist2 < range * range && dist2 > 1e-6) {{
            let dist = sqrt(dist2);
            let l_dir_c = to_l / dist;
            if (dot(geom_n, l_dir_c) <= 0.0) {{
                l_vis = 0.0;
            }} else {{
                var light_target = ll.pos_range.xyz;
                if (l_radius > 1e-4) {{
                    let onb = build_onb(l_dir_c);
                    let disk = sample_disk(sample_2d(gid.xy, u.info.z, 37u + li * 17u, &rng)) * min(l_radius, dist * 0.45);
                    light_target = light_target + onb[0] * disk.x + onb[1] * disk.y;
                }}
                let ray_v = light_target - origin;
                let ray_len = length(ray_v);
                if (ray_len > 0.003) {{
                    let ray_d = ray_v / ray_len;
                    if (dot(geom_n, ray_d) > 0.0 && trace_occluded(origin, ray_d, 0.001, ray_len - 0.002, 0x02u)) {{
                        l_vis = 0.0;
                    }}
                }}
            }}
        }}
        if (li == 0u) {{
            vis.y = l_vis;
        }} else if (li == 1u) {{
            vis.z = l_vis;
        }} else {{
            vis.w = l_vis;
        }}
    }}

    textureStore(raw_out, gid.xy, vis);
}}

// 入口 2：混合光追环境光遮蔽（每像素 2 条余弦加权短光线）
@compute @workgroup_size(8, 8, 1)
fn cs_rt_ao(@builtin(global_invocation_id) gid: vec3<u32>) {{
    let w = u.info.x;
    let h = u.info.y;
    if (gid.x >= w || gid.y >= h) {{
        return;
    }}
    let px = vec2<i32>(i32(gid.x), i32(gid.y));
    let gh = textureLoad(gbuf_geom_hit, px, 0);
    if (gh.w < 0.5) {{
        textureStore(raw_out, gid.xy, vec4<f32>(1.0));
        return;
    }}
    let d = textureLoad(gbuf_depth, px, 0);
    if (d <= 1e-5) {{
        textureStore(raw_out, gid.xy, vec4<f32>(1.0));
        return;
    }}
    let uv = (vec2<f32>(gid.xy) + vec2<f32>(0.5)) / vec2<f32>(f32(w), f32(h));
    let world_pos = reconstruct_world(uv, d);
    let geom_n = normalize(gh.xyz);
    let shade_n = normalize(textureLoad(gbuf_nrm_rough, px, 0).xyz);
    let cam_dist = length(u.camera_pos.xyz - world_pos);
    let eps = 0.002 + cam_dist * 0.0005;
    let origin = world_pos + geom_n * eps;
    let radius = max(u.rt_params.z, 0.05);

    var rng = pcg_hash(gid.x * 13u + gid.y * 49157u + u.info.z * 12289u);
    let onb = build_onb(shade_n);
    var occluded = 0.0;
    for (var s = 0u; s < 2u; s = s + 1u) {{
        let u2 = sample_2d(gid.xy, u.info.z * 2u + s, 73u + s * 31u, &rng);
        let local_d = sample_cosine_hemisphere(u2);
        var dir = normalize(onb[0] * local_d.x + onb[1] * local_d.y + onb[2] * local_d.z);
        if (dot(dir, geom_n) <= 0.02) {{
            let onb_g = build_onb(geom_n);
            dir = normalize(onb_g[0] * local_d.x + onb_g[1] * local_d.y + onb_g[2] * local_d.z);
        }}
        if (trace_occluded(origin, dir, 0.001, radius, 0xFFu)) {{
            occluded += 1.0;
        }}
    }}
    let ao = clamp(1.0 - occluded * 0.5, 0.0, 1.0);
    textureStore(raw_out, gid.xy, vec4<f32>(ao, ao, ao, 1.0));
}}

// 入口 3：混合光追反射（GGX 波瓣抖动 1 条光线 + 命中处直接光与环境光简化着色；超粗糙度阈值退回环境贴图）
@compute @workgroup_size(8, 8, 1)
fn cs_rt_reflections(@builtin(global_invocation_id) gid: vec3<u32>) {{
    let w = u.info.x;
    let h = u.info.y;
    if (gid.x >= w || gid.y >= h) {{
        return;
    }}
    let px = vec2<i32>(i32(gid.x), i32(gid.y));
    let gh = textureLoad(gbuf_geom_hit, px, 0);
    // 未命中几何体或 unlit 表面跳过反射
    if (gh.w < 0.5 || gh.w > 1.5) {{
        textureStore(raw_out, gid.xy, vec4<f32>(0.0));
        return;
    }}
    let nr = textureLoad(gbuf_nrm_rough, px, 0);
    let rough = nr.w;
    let max_rough = u.rt_params.w;
    if (rough > max_rough) {{
        textureStore(raw_out, gid.xy, vec4<f32>(0.0));
        return;
    }}
    let d = textureLoad(gbuf_depth, px, 0);
    if (d <= 1e-5) {{
        textureStore(raw_out, gid.xy, vec4<f32>(0.0));
        return;
    }}

    let uv = (vec2<f32>(gid.xy) + vec2<f32>(0.5)) / vec2<f32>(f32(w), f32(h));
    let world_pos = reconstruct_world(uv, d);
    let geom_n = normalize(gh.xyz);
    let shade_n = normalize(nr.xyz);
    let v = normalize(u.camera_pos.xyz - world_pos);
    let cam_dist = length(u.camera_pos.xyz - world_pos);
    let eps = 0.0025 + cam_dist * 0.0006;
    let origin = world_pos + geom_n * eps;

    var rng = pcg_hash(gid.x * 29u + gid.y * 98317u + u.info.z * 24593u);
    var refl_dir: vec3<f32>;
    if (rough < 0.05) {{
        refl_dir = reflect(-v, shade_n);
    }} else {{
        let onb = build_onb(shade_n);
        let v_local = vec3<f32>(dot(v, onb[0]), dot(v, onb[1]), max(dot(v, onb[2]), 1e-3));
        let u2 = sample_2d(gid.xy, u.info.z, 131u, &rng);
        let h_local = sample_ggx_vndf(v_local, rough * rough, u2);
        let half_w = normalize(onb[0] * h_local.x + onb[1] * h_local.y + onb[2] * h_local.z);
        refl_dir = reflect(-v, half_w);
    }}
    if (dot(refl_dir, geom_n) <= 0.005) {{
        refl_dir = reflect(-v, geom_n);
    }}
    if (dot(refl_dir, geom_n) <= 0.0) {{
        textureStore(raw_out, gid.xy, vec4<f32>(0.0));
        return;
    }}

    var rq: ray_query;
    rayQueryInitialize(&rq, tlas, RayDesc(RAY_FLAG_NONE, 0x01u, 0.001, 1e5, origin, refl_dir));
    while (rayQueryProceed(&rq)) {{
        let cand = rayQueryGetCandidateIntersection(&rq);
        if (cand.kind == RAY_QUERY_INTERSECTION_TRIANGLE) {{
            let hp = origin + refl_dir * cand.t;
            if (candidate_accepted(cand.instance_custom_data, cand.primitive_index, cand.barycentrics, hp)) {{
                rayQueryConfirmIntersection(&rq);
            }}
        }}
    }}
    let hit = rayQueryGetCommittedIntersection(&rq);
    if (hit.kind != RAY_QUERY_INTERSECTION_TRIANGLE) {{
        // 未命中场景物体：返回 weight = 0，主着色器无缝退回环境贴图
        textureStore(raw_out, gid.xy, vec4<f32>(0.0));
        return;
    }}

    // 从几何池与材质表还原命中点属性并执行简化着色（直接光 + 环境光 + 自发光，不再递归）
    let inst = instances[hit.instance_custom_data];
    let v_off = inst.geom_info.x;
    let i_off = inst.geom_info.y + hit.primitive_index * 3u;
    let v0 = pool_vertices[v_off + pool_indices[i_off]];
    let v1 = pool_vertices[v_off + pool_indices[i_off + 1u]];
    let v2 = pool_vertices[v_off + pool_indices[i_off + 2u]];
    let bary = hit.barycentrics;
    let w0 = 1.0 - bary.x - bary.y;

    let hit_pos = origin + refl_dir * hit.t;
    let n_obj = normalize(pool_normal(v0) * w0 + pool_normal(v1) * bary.x + pool_normal(v2) * bary.y);
    var hit_n = xform_normal(inst, n_obj);
    if (!hit.front_face) {{
        hit_n = -hit_n;
    }}
    let uv0 = v0.uv;
    let uv1 = v1.uv;
    let uv2 = v2.uv;
    let m = materials[inst.geom_info.z];
    let hit_uv = transform_mat_uv(m, inst, uv0 * w0 + uv1 * bary.x + uv2 * bary.y);
    let vc = v0.color * w0 + v1.color * bary.x + v2.color * bary.y;
    let tex_base = sample_mat_tex(m.tex0.x, hit_uv);
    let tex_mr = sample_mat_tex(m.tex0.y, hit_uv);
    let tex_em = sample_mat_tex(m.tex1.x, hit_uv);

    let albedo = m.base_color.rgb * inst.inst_color.rgb * vc.rgb * tex_base.rgb;
    let emissive = m.emissive_cutoff.xyz * select(vec3<f32>(1.0), tex_em.rgb, m.tex1.x >= 0);
    let is_unlit = (m.tex1.z & 2) != 0;

    var shaded = emissive;
    if (is_unlit) {{
        shaded += albedo;
    }} else {{
        let metallic = clamp(m.pbr.x * tex_mr.b, 0.0, 1.0);
        let hit_rough = clamp(m.pbr.y * tex_mr.g, 0.04, 1.0);
        let hit_v = -refl_dir;
        let hit_f0 = mix(vec3<f32>(0.04), albedo, metallic);
        let hit_kd = (vec3<f32>(1.0) - hit_f0) * (1.0 - metallic);
        let hit_origin = hit_pos + hit_n * (0.002 + hit.t * 0.0005);

        // 1. 方向光直接照明（带快速阴影查询）
        if (u.dir_light_dir.w > 1e-4) {{
            let l = normalize(u.dir_light_dir.xyz);
            let ndl = max(dot(hit_n, l), 0.0);
            if (ndl > 0.0) {{
                var sh = 1.0;
                if (u.dir_light_color.w > 0.5 && trace_occluded(hit_origin, l, 0.001, 1e5, 0x02u)) {{
                    sh = 0.0;
                }}
                let rad = u.dir_light_color.rgb * (u.dir_light_dir.w * sh);
                let h_vec = normalize(hit_v + l);
                let ndh = max(dot(hit_n, h_vec), 0.0);
                let a2 = max(hit_rough * hit_rough, 0.02);
                let spec_pow = max(2.0 / (a2 * a2) - 2.0, 2.0);
                let spec_norm = (spec_pow + 2.0) * (0.125 * INV_PI);
                let spec = hit_f0 * (pow(ndh, min(spec_pow, 256.0)) * spec_norm);
                shaded += (hit_kd * albedo * INV_PI + spec) * rad * ndl;
            }}
        }}

        // 2. 局部光源直接照明（最多前 8 盏）
        let num_local = min(u32(u.env_params.w + 0.5), 8u);
        for (var li = 0u; li < num_local; li = li + 1u) {{
            let ll = local_lights[li];
            let to_l = ll.pos_range.xyz - hit_pos;
            let dist2 = dot(to_l, to_l);
            let range = ll.pos_range.w;
            if (dist2 < range * range && dist2 > 1e-5) {{
                let dist = sqrt(dist2);
                let l = to_l / dist;
                let ndl = max(dot(hit_n, l), 0.0);
                if (ndl > 0.0) {{
                    var cone = 1.0;
                    if (ll.dir_kind.w > 0.5) {{
                        let cos_t = dot(-l, ll.dir_kind.xyz);
                        cone = smoothstep(ll.params.x, max(ll.color_inner.w, ll.params.x + 0.001), cos_t);
                    }}
                    if (cone > 1e-4) {{
                        let ratio = dist / range;
                        let falloff = clamp(1.0 - ratio * ratio * ratio * ratio, 0.0, 1.0);
                        let atten = (falloff * falloff) / (dist2 + 0.15);
                        shaded += (hit_kd * albedo * INV_PI) * ll.color_inner.rgb * (atten * cone * ndl);
                    }}
                }}
            }}
        }}

        // 3. 环境光照（IBL，不再递归光追）
        let ibl_s = u.env_params.x;
        if (ibl_s > 1e-4) {{
            let max_mip = u.env_params.z;
            let irr = sample_env(hit_n, max_mip);
            let spec_env = sample_env(reflect(-hit_v, hit_n), hit_rough * hit_rough * max_mip);
            shaded += (irr * albedo * hit_kd + spec_env * hit_f0) * ibl_s;
        }}
    }}

    let rough_fade = smoothstep(max_rough, max(max_rough * 0.65, 0.04), rough);
    textureStore(raw_out, gid.xy, vec4<f32>(min(max(shaded, vec3<f32>(0.0)), vec3<f32>(32.0)), rough_fade));
}}
"#
    )
}

/// 时间重投影累积 + 边缘感知 À-Trous 空间双边降噪计算着色器（阴影 / AO / 反射共用）
pub(super) const HYBRID_DENOISE_WGSL: &str = r#"
struct DenoiseParams {
    inv_view_proj: mat4x4<f32>,
    prev_view_proj: mat4x4<f32>,
    // x = width, y = height, z = step_size, w = mode (0=shadow, 1=ao, 2=refl)
    info: vec4<u32>,
    // x = history_valid (0/1), y = stationary (0/1), z = accum_count (>=1), w = 预留
    flags: vec4<f32>,
};

@group(0) @binding(0) var<uniform> dp: DenoiseParams;
@group(0) @binding(1) var curr_in: texture_2d<f32>;
@group(0) @binding(2) var hist_in: texture_2d<f32>;
@group(0) @binding(3) var gbuf_depth: texture_depth_2d;
@group(0) @binding(4) var gbuf_nrm_rough: texture_2d<f32>;
@group(0) @binding(5) var prev_gbuf_depth: texture_depth_2d;
@group(0) @binding(6) var prev_gbuf_nrm: texture_2d<f32>;
@group(0) @binding(7) var dst_out: texture_storage_2d<rgba16float, write>;

fn reconstruct_world(uv: vec2<f32>, depth: f32) -> vec3<f32> {
    let ndc = vec2<f32>(uv.x * 2.0 - 1.0, 1.0 - uv.y * 2.0);
    let h = dp.inv_view_proj * vec4<f32>(ndc, depth, 1.0);
    return h.xyz / max(h.w, 1e-6);
}

// 阶段 A：时间重投影累积
@compute @workgroup_size(8, 8, 1)
fn cs_temporal(@builtin(global_invocation_id) gid: vec3<u32>) {
    let w = dp.info.x;
    let h = dp.info.y;
    if (gid.x >= w || gid.y >= h) {
        return;
    }
    let px = vec2<i32>(i32(gid.x), i32(gid.y));
    let curr = textureLoad(curr_in, px, 0);
    if (dp.flags.x < 0.5) {
        textureStore(dst_out, gid.xy, curr);
        return;
    }
    let d = textureLoad(gbuf_depth, px, 0);
    if (d <= 1e-5) {
        textureStore(dst_out, gid.xy, curr);
        return;
    }

    let uv = (vec2<f32>(gid.xy) + vec2<f32>(0.5)) / vec2<f32>(f32(w), f32(h));
    let stationary = dp.flags.y > 0.5;
    var prev_px = px;
    if (!stationary) {
        let wp = reconstruct_world(uv, d);
        let prev_clip = dp.prev_view_proj * vec4<f32>(wp, 1.0);
        if (prev_clip.w <= 1e-5) {
            textureStore(dst_out, gid.xy, curr);
            return;
        }
        let prev_ndc = prev_clip.xy / prev_clip.w;
        let prev_uv = vec2<f32>(prev_ndc.x * 0.5 + 0.5, 0.5 - prev_ndc.y * 0.5);
        if (prev_uv.x < 0.0 || prev_uv.x > 1.0 || prev_uv.y < 0.0 || prev_uv.y > 1.0) {
            textureStore(dst_out, gid.xy, curr);
            return;
        }
        prev_px = clamp(vec2<i32>(prev_uv * vec2<f32>(f32(w), f32(h))), vec2<i32>(0), vec2<i32>(i32(w) - 1, i32(h) - 1));
        let prev_d = textureLoad(prev_gbuf_depth, prev_px, 0);
        let prev_n = textureLoad(prev_gbuf_nrm, prev_px, 0).xyz;
        let curr_n = textureLoad(gbuf_nrm_rough, px, 0).xyz;
        if (prev_d <= 1e-5 || dot(prev_n, curr_n) < 0.85 || abs(prev_d - d) > max(0.08 * max(d, prev_d), 0.004)) {
            textureStore(dst_out, gid.xy, curr);
            return;
        }
    }

    let hist = textureLoad(hist_in, prev_px, 0);
    let alpha = select(0.25, 1.0 / clamp(dp.flags.z, 1.0, 16.0), stationary);
    textureStore(dst_out, gid.xy, mix(hist, curr, alpha));
}

// 阶段 B：5×5 边缘感知 À-Trous 空间双边滤波
@compute @workgroup_size(8, 8, 1)
fn cs_atrous(@builtin(global_invocation_id) gid: vec3<u32>) {
    let w = i32(dp.info.x);
    let h = i32(dp.info.y);
    if (i32(gid.x) >= w || i32(gid.y) >= h) {
        return;
    }
    let px = vec2<i32>(i32(gid.x), i32(gid.y));
    let center = textureLoad(curr_in, px, 0);
    let d_p = textureLoad(gbuf_depth, px, 0);
    if (d_p <= 1e-5) {
        textureStore(dst_out, gid.xy, center);
        return;
    }
    let nr_p = textureLoad(gbuf_nrm_rough, px, 0);
    // 光追反射在近纯镜面（极低粗糙度）表面跳过空间滤波，保持镜面倒影锐利
    if (dp.info.w == 2u && nr_p.w < 0.025) {
        textureStore(dst_out, gid.xy, center);
        return;
    }

    let n_p = nr_p.xyz;
    let step_size = i32(max(dp.info.z, 1u));
    let k5 = array<f32, 5>(0.0625, 0.25, 0.375, 0.25, 0.0625);
    let w_center = k5[2] * k5[2];
    var sum = center * w_center;
    var w_sum = w_center;
    let depth_tol = max(d_p * 0.06, 0.002);
    let conv_t = clamp((dp.flags.z - 1.0) / 8.0, 0.0, 1.0);
    let sigma_v = select(mix(0.60, 0.22, conv_t), mix(0.50, 0.22, conv_t), dp.info.w == 1u);
    let center_luma = dot(center.rgb, vec3<f32>(0.2126, 0.7152, 0.0722));

    for (var dy = -2; dy <= 2; dy = dy + 1) {
        for (var dx = -2; dx <= 2; dx = dx + 1) {
            if (dx == 0 && dy == 0) {
                continue;
            }
            let q = px + vec2<i32>(dx * step_size, dy * step_size);
            if (q.x < 0 || q.y < 0 || q.x >= w || q.y >= h) {
                continue;
            }
            let d_q = textureLoad(gbuf_depth, q, 0);
            if (d_q <= 1e-5) {
                continue;
            }
            let nr_q = textureLoad(gbuf_nrm_rough, q, 0);
            let w_n = pow(max(dot(n_p, nr_q.xyz), 0.0), 32.0);
            let dz = abs(d_p - d_q) / depth_tol;
            let w_z = exp(-dz * dz);
            let q_val = textureLoad(curr_in, q, 0);
            var w_v = 1.0;
            if (dp.info.w == 2u) {
                let q_luma = dot(q_val.rgb, vec3<f32>(0.2126, 0.7152, 0.0722));
                let dl = abs(center_luma - q_luma) / max(0.35 * max(center_luma, q_luma) + 0.15, 0.15);
                w_v = exp(-dl * dl);
            } else {
                let dv = length(center - q_val) / sigma_v;
                w_v = exp(-dv * dv);
            }
            let kw = k5[dx + 2] * k5[dy + 2] * w_n * w_z * w_v;
            if (kw > 1e-5) {
                sum += q_val * kw;
                w_sum += kw;
            }
        }
    }

    textureStore(dst_out, gid.xy, sum / max(w_sum, 1e-5));
}
"#;
