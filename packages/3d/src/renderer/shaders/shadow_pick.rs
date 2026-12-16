//! 阴影深度通道、GPU 拾取通道与路径追踪顶点变形通道的 WGSL 着色器与自定义顶点变体拼接。

use super::VERTEX_TYPES_WGSL;

/// 阴影深度通道的自定义顶点着色器变体（与主通道、拾取、路径追踪共用同一段 `vertex(input, v)`）
pub(crate) fn custom_shadow_shader_source(user: &str) -> (String, usize) {
    let prefix = format!("{VERTEX_TYPES_WGSL}\n{CUSTOM_SHADOW_PREFIX_WGSL}\n");
    let first_line = prefix.lines().count() + 1;
    let stripped = crate::shader::strip_surface_function(user);
    (format!("{prefix}{stripped}\n"), first_line)
}

/// GPU 整数 ID 拾取通道的自定义顶点着色器变体
pub(crate) fn custom_pick_shader_source(user: &str) -> (String, usize) {
    let prefix = format!("{VERTEX_TYPES_WGSL}\n{CUSTOM_PICK_PREFIX_WGSL}\n");
    let first_line = prefix.lines().count() + 1;
    let stripped = crate::shader::strip_surface_function(user);
    (format!("{prefix}{stripped}\n"), first_line)
}

/// 路径追踪计算着色器变形通道的自定义顶点着色器变体（与光栅一致先混合变形目标、再调 `vertex(input, v)`、再骨骼蒙皮）
pub(crate) fn custom_deform_shader_source(user: &str) -> (String, usize) {
    let prefix = format!("{VERTEX_TYPES_WGSL}\n{}\n{CUSTOM_DEFORM_PREFIX_WGSL}\n", crate::geometry::GEOMETRY_VERTEX_WGSL);
    let first_line = prefix.lines().count() + 1;
    let stripped = crate::shader::strip_surface_function(user);
    (format!("{prefix}{stripped}\n"), first_line)
}

/// 级联阴影深度通道着色器（支持静态批量实例化、GPU 骨骼蒙皮实时阴影变形与剖切面裁切）
pub const SHADOW_WGSL: &str = r#"
struct ShadowCascade {
    light_vp: mat4x4<f32>,
    time_pad: vec4<f32>,
};

struct ShadowClipUniform {
    info: vec4<u32>,
    planes: array<vec4<f32>, 12>,
};

@group(0) @binding(0) var<uniform> cascade: ShadowCascade;
@group(0) @binding(1) var<storage, read> skin_matrices: array<mat4x4<f32>>;
@group(0) @binding(2) var<uniform> shadow_clip: ShadowClipUniform;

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

struct ShadowClipVsOut {
    @builtin(position) clip_pos: vec4<f32>,
    @location(0) world_pos: vec3<f32>,
    @location(1) @interpolate(flat) clippable: u32,
};

fn shadow_skin_model(in_model: mat4x4<f32>, skin_info: vec4<u32>, joints: vec4<u32>, weights: vec4<f32>) -> mat4x4<f32> {
    if (skin_info.x == 0u) {
        return in_model;
    }
    let base = skin_info.x - 1u;
    let m0 = skin_matrices[base + joints.x];
    let m1 = skin_matrices[base + joints.y];
    let m2 = skin_matrices[base + joints.z];
    let m3 = skin_matrices[base + joints.w];
    let skin = mat4x4<f32>(
        m0[0] * weights.x + m1[0] * weights.y + m2[0] * weights.z + m3[0] * weights.w,
        m0[1] * weights.x + m1[1] * weights.y + m2[1] * weights.z + m3[1] * weights.w,
        m0[2] * weights.x + m1[2] * weights.y + m2[2] * weights.z + m3[2] * weights.w,
        m0[3] * weights.x + m1[3] * weights.y + m2[3] * weights.z + m3[3] * weights.w,
    );
    return in_model * skin;
}

@vertex
fn vs_main(in: ShadowVsIn) -> @builtin(position) vec4<f32> {
    let model = mat4x4<f32>(in.model_c0, in.model_c1, in.model_c2, in.model_c3);
    return cascade.light_vp * (model * vec4<f32>(in.position, 1.0));
}

@vertex
fn vs_skinned(in: ShadowSkinnedVsIn) -> @builtin(position) vec4<f32> {
    let base_model = mat4x4<f32>(in.model_c0, in.model_c1, in.model_c2, in.model_c3);
    let model = shadow_skin_model(base_model, in.skin_info, in.joints, in.weights);
    return cascade.light_vp * (model * vec4<f32>(in.position, 1.0));
}

@vertex
fn vs_main_clip(in: ShadowVsIn) -> ShadowClipVsOut {
    let model = mat4x4<f32>(in.model_c0, in.model_c1, in.model_c2, in.model_c3);
    let world_p = model * vec4<f32>(in.position, 1.0);
    var out: ShadowClipVsOut;
    out.clip_pos = cascade.light_vp * world_p;
    out.world_pos = world_p.xyz;
    out.clippable = in.skin_info.w & 1u;
    return out;
}

@vertex
fn vs_skinned_clip(in: ShadowSkinnedVsIn) -> ShadowClipVsOut {
    let base_model = mat4x4<f32>(in.model_c0, in.model_c1, in.model_c2, in.model_c3);
    let model = shadow_skin_model(base_model, in.skin_info, in.joints, in.weights);
    let world_p = model * vec4<f32>(in.position, 1.0);
    var out: ShadowClipVsOut;
    out.clip_pos = cascade.light_vp * world_p;
    out.world_pos = world_p.xyz;
    out.clippable = in.skin_info.w & 1u;
    return out;
}

@fragment
fn fs_clip(in: ShadowClipVsOut) {
    if (in.clippable != 0u) {
        let count = shadow_clip.info.x;
        for (var i = 0u; i < count; i = i + 1u) {
            let pl = shadow_clip.planes[i];
            if (dot(pl.xyz, in.world_pos) > pl.w) {
                discard;
            }
        }
    }
}
"#;

const CUSTOM_SHADOW_PREFIX_WGSL: &str = r#"
struct ShadowCascade {
    light_vp: mat4x4<f32>,
    time_pad: vec4<f32>,
};

struct ShadowClipUniform {
    info: vec4<u32>,
    planes: array<vec4<f32>, 12>,
};

struct MaterialUniform {
    base_color: vec4<f32>,
    emissive_alpha: vec4<f32>,
    pbr_params: vec4<f32>,
    extra_params: vec4<f32>,
    trans_params: vec4<f32>,
    attenuation_color: vec4<f32>,
    uv_xform: vec4<f32>,
    uv_rot_flags: vec4<f32>,
    params: array<vec4<f32>, 4>,
};

@group(0) @binding(0) var<uniform> cascade: ShadowCascade;
@group(0) @binding(1) var<storage, read> skin_matrices: array<mat4x4<f32>>;
@group(0) @binding(2) var<uniform> shadow_clip: ShadowClipUniform;
@group(1) @binding(0) var<uniform> mat: MaterialUniform;

struct ShadowCustomVsIn {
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
    @location(13) custom: vec4<f32>,
};

struct ShadowCustomSkinnedVsIn {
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
    @location(13) custom: vec4<f32>,
};

struct ShadowClipVsOut {
    @builtin(position) clip_pos: vec4<f32>,
    @location(0) world_pos: vec3<f32>,
    @location(1) @interpolate(flat) clippable: u32,
};

fn shadow_skin_model(in_model: mat4x4<f32>, skin_info: vec4<u32>, joints: vec4<u32>, weights: vec4<f32>) -> mat4x4<f32> {
    if (skin_info.x == 0u) {
        return in_model;
    }
    let base = skin_info.x - 1u;
    let m0 = skin_matrices[base + joints.x];
    let m1 = skin_matrices[base + joints.y];
    let m2 = skin_matrices[base + joints.z];
    let m3 = skin_matrices[base + joints.w];
    let skin = mat4x4<f32>(
        m0[0] * weights.x + m1[0] * weights.y + m2[0] * weights.z + m3[0] * weights.w,
        m0[1] * weights.x + m1[1] * weights.y + m2[1] * weights.z + m3[1] * weights.w,
        m0[2] * weights.x + m1[2] * weights.y + m2[2] * weights.z + m3[2] * weights.w,
        m0[3] * weights.x + m1[3] * weights.y + m2[3] * weights.z + m3[3] * weights.w,
    );
    return in_model * skin;
}

@vertex
fn vs_main(in: ShadowCustomVsIn) -> @builtin(position) vec4<f32> {
    let model = mat4x4<f32>(in.model_c0, in.model_c1, in.model_c2, in.model_c3);
    let v_in = VertexInput(in.position, in.normal, in.uv, in.color, in.custom, mat.params, cascade.time_pad.x, in.skin_info.z);
    let v_out = vertex(v_in, Vertex(in.position, in.normal));
    return cascade.light_vp * (model * vec4<f32>(v_out.position, 1.0));
}

@vertex
fn vs_skinned(in: ShadowCustomSkinnedVsIn) -> @builtin(position) vec4<f32> {
    let base_model = mat4x4<f32>(in.model_c0, in.model_c1, in.model_c2, in.model_c3);
    let model = shadow_skin_model(base_model, in.skin_info, in.joints, in.weights);
    let v_in = VertexInput(in.position, in.normal, in.uv, in.color, in.custom, mat.params, cascade.time_pad.x, in.skin_info.z);
    let v_out = vertex(v_in, Vertex(in.position, in.normal));
    return cascade.light_vp * (model * vec4<f32>(v_out.position, 1.0));
}

@vertex
fn vs_main_clip(in: ShadowCustomVsIn) -> ShadowClipVsOut {
    let model = mat4x4<f32>(in.model_c0, in.model_c1, in.model_c2, in.model_c3);
    let v_in = VertexInput(in.position, in.normal, in.uv, in.color, in.custom, mat.params, cascade.time_pad.x, in.skin_info.z);
    let v_out = vertex(v_in, Vertex(in.position, in.normal));
    let world_p = model * vec4<f32>(v_out.position, 1.0);
    var out: ShadowClipVsOut;
    out.clip_pos = cascade.light_vp * world_p;
    out.world_pos = world_p.xyz;
    out.clippable = in.skin_info.w & 1u;
    return out;
}

@vertex
fn vs_skinned_clip(in: ShadowCustomSkinnedVsIn) -> ShadowClipVsOut {
    let base_model = mat4x4<f32>(in.model_c0, in.model_c1, in.model_c2, in.model_c3);
    let model = shadow_skin_model(base_model, in.skin_info, in.joints, in.weights);
    let v_in = VertexInput(in.position, in.normal, in.uv, in.color, in.custom, mat.params, cascade.time_pad.x, in.skin_info.z);
    let v_out = vertex(v_in, Vertex(in.position, in.normal));
    let world_p = model * vec4<f32>(v_out.position, 1.0);
    var out: ShadowClipVsOut;
    out.clip_pos = cascade.light_vp * world_p;
    out.world_pos = world_p.xyz;
    out.clippable = in.skin_info.w & 1u;
    return out;
}

@fragment
fn fs_clip(in: ShadowClipVsOut) {
    if (in.clippable != 0u) {
        let count = shadow_clip.info.x;
        for (var i = 0u; i < count; i = i + 1u) {
            let pl = shadow_clip.planes[i];
            if (dot(pl.xyz, in.world_pos) > pl.w) {
                discard;
            }
        }
    }
}
"#;

const CUSTOM_PICK_PREFIX_WGSL: &str = r#"
struct PickUniform {
    view_proj: mat4x4<f32>,
    time_pad: vec4<f32>,
    clip_info: vec4<u32>,
    clip_planes: array<vec4<f32>, 12>,
};

struct MaterialUniform {
    base_color: vec4<f32>,
    emissive_alpha: vec4<f32>,
    pbr_params: vec4<f32>,
    extra_params: vec4<f32>,
    trans_params: vec4<f32>,
    attenuation_color: vec4<f32>,
    uv_xform: vec4<f32>,
    uv_rot_flags: vec4<f32>,
    params: array<vec4<f32>, 4>,
};

@group(0) @binding(0) var<uniform> u: PickUniform;
@group(0) @binding(1) var<storage, read> skin_mats: array<mat4x4<f32>>;
@group(1) @binding(0) var<uniform> mat: MaterialUniform;

struct VsOut {
    @builtin(position) clip: vec4<f32>,
    @location(0) @interpolate(flat) id_pair: vec2<u32>,
    @location(1) world_pos: vec3<f32>,
    @location(2) @interpolate(flat) clippable: u32,
};

@vertex
fn vs_static(
    @location(0) position: vec3<f32>,
    @location(1) normal: vec3<f32>,
    @location(3) uv: vec2<f32>,
    @location(4) color: vec4<f32>,
    @location(5) m0: vec4<f32>,
    @location(6) m1: vec4<f32>,
    @location(7) m2: vec4<f32>,
    @location(8) m3: vec4<f32>,
    @location(10) inst_info: vec4<u32>,
    @location(13) custom: vec4<f32>,
) -> VsOut {
    let model = mat4x4<f32>(m0, m1, m2, m3);
    let v_in = VertexInput(position, normal, uv, color, custom, mat.params, u.time_pad.x, inst_info.z);
    let v_out = vertex(v_in, Vertex(position, normal));
    let world_p = model * vec4<f32>(v_out.position, 1.0);
    var out: VsOut;
    out.clip = u.view_proj * world_p;
    out.id_pair = vec2<u32>(inst_info.y, inst_info.z);
    out.world_pos = world_p.xyz;
    out.clippable = inst_info.w & 1u;
    return out;
}

@vertex
fn vs_skinned(
    @location(0) position: vec3<f32>,
    @location(1) normal: vec3<f32>,
    @location(3) uv: vec2<f32>,
    @location(4) color: vec4<f32>,
    @location(5) m0: vec4<f32>,
    @location(6) m1: vec4<f32>,
    @location(7) m2: vec4<f32>,
    @location(8) m3: vec4<f32>,
    @location(10) inst_info: vec4<u32>,
    @location(11) joints: vec4<u32>,
    @location(12) weights: vec4<f32>,
    @location(13) custom: vec4<f32>,
) -> VsOut {
    let model = mat4x4<f32>(m0, m1, m2, m3);
    let v_in = VertexInput(position, normal, uv, color, custom, mat.params, u.time_pad.x, inst_info.z);
    let v_out = vertex(v_in, Vertex(position, normal));
    var p = vec4<f32>(v_out.position, 1.0);
    if (inst_info.x > 0u) {
        let base = inst_info.x - 1u;
        let sm = skin_mats[base + joints.x] * weights.x
               + skin_mats[base + joints.y] * weights.y
               + skin_mats[base + joints.z] * weights.z
               + skin_mats[base + joints.w] * weights.w;
        p = sm * p;
    }
    let world_p = model * p;
    var out: VsOut;
    out.clip = u.view_proj * world_p;
    out.id_pair = vec2<u32>(inst_info.y, inst_info.z);
    out.world_pos = world_p.xyz;
    out.clippable = inst_info.w & 1u;
    return out;
}

@fragment
fn fs_main(in: VsOut) -> @location(0) vec2<u32> {
    if (in.clippable != 0u) {
        let count = u.clip_info.x;
        for (var i = 0u; i < count; i = i + 1u) {
            let pl = u.clip_planes[i];
            if (dot(pl.xyz, in.world_pos) > pl.w) {
                discard;
            }
        }
    }
    return in.id_pair;
}
"#;

const CUSTOM_DEFORM_PREFIX_WGSL: &str = r#"
struct DeformParams {
    base_vertex_offset: u32,
    dst_vertex_offset: u32,
    vertex_count: u32,
    morph_target_count: u32,
    skin_offset: u32,
    skin_count: u32,
    morph_weight_offset: u32,
    // bit 0 = 启用变形目标, bit 1 = 启用骨骼蒙皮, bit 2 = 有自定义顶点数据缓冲
    flags: u32,
    time: f32,
    instance_index: u32,
    _pad0: u32,
    _pad1: u32,
    mat_params: array<vec4<f32>, 4>,
};

struct GpuSkinVertex {
    joints: vec4<u32>,
    weights: vec4<f32>,
};

struct GpuMorphDelta {
    pos_delta: vec4<f32>,
    norm_delta: vec4<f32>,
};

@group(0) @binding(0) var<uniform> params: DeformParams;
@group(0) @binding(1) var<storage, read_write> pool_vertices: array<PoolVertex>;
@group(0) @binding(2) var<storage, read> skin_matrices: array<mat4x4<f32>>;
@group(0) @binding(3) var<storage, read> morph_weights: array<f32>;

@group(1) @binding(0) var<storage, read> skin_verts: array<GpuSkinVertex>;
@group(1) @binding(1) var<storage, read> morph_deltas: array<GpuMorphDelta>;
@group(1) @binding(2) var<storage, read> custom_verts: array<vec4<f32>>;

fn cofactor_mat3(m: mat3x3<f32>) -> mat3x3<f32> {
    let c0 = cross(m[1], m[2]);
    let c1 = cross(m[2], m[0]);
    let c2 = cross(m[0], m[1]);
    return mat3x3<f32>(c0, c1, c2);
}

@compute @workgroup_size(64, 1, 1)
fn main(@builtin(global_invocation_id) gid: vec3<u32>) {
    let vi = gid.x;
    if (vi >= params.vertex_count) {
        return;
    }

    let base = pool_vertices[params.base_vertex_offset + vi];
    var pos = base.position;
    var nrm = pool_normal(base);
    var tan = pool_tangent(base);
    let uv = base.uv;

    // 1. 变形目标混合
    if ((params.flags & 1u) != 0u) {
        for (var t = 0u; t < params.morph_target_count; t = t + 1u) {
            let w = morph_weights[params.morph_weight_offset + t];
            if (abs(w) > 1e-5) {
                let d = morph_deltas[t * params.vertex_count + vi];
                pos += d.pos_delta.xyz * w;
                nrm += d.norm_delta.xyz * w;
            }
        }
        nrm = safe_normalize_v(nrm, pool_normal(base));
    }

    // 2. 自定义顶点阶段（与光栅主通道/阴影/拾取执行同一段 vertex 代码）
    var custom_v = vec4<f32>(0.0);
    if ((params.flags & 4u) != 0u) {
        custom_v = custom_verts[vi];
    }
    let v_in = VertexInput(pos, nrm, uv, base.color, custom_v, params.mat_params, params.time, params.instance_index);
    let v_out = vertex(v_in, Vertex(pos, nrm));
    pos = v_out.position;
    nrm = safe_normalize_v(v_out.normal, nrm);

    // 3. 骨骼蒙皮线性混合
    if ((params.flags & 2u) != 0u && params.skin_count > 0u) {
        let sv = skin_verts[vi];
        let max_j = params.skin_count - 1u;
        let m0 = skin_matrices[params.skin_offset + min(sv.joints.x, max_j)];
        let m1 = skin_matrices[params.skin_offset + min(sv.joints.y, max_j)];
        let m2 = skin_matrices[params.skin_offset + min(sv.joints.z, max_j)];
        let m3 = skin_matrices[params.skin_offset + min(sv.joints.w, max_j)];
        let w = sv.weights;
        let skin = mat4x4<f32>(
            m0[0] * w.x + m1[0] * w.y + m2[0] * w.z + m3[0] * w.w,
            m0[1] * w.x + m1[1] * w.y + m2[1] * w.z + m3[1] * w.w,
            m0[2] * w.x + m1[2] * w.y + m2[2] * w.z + m3[2] * w.w,
            m0[3] * w.x + m1[3] * w.y + m2[3] * w.z + m3[3] * w.w,
        );
        pos = (skin * vec4<f32>(pos, 1.0)).xyz;
        let s3 = mat3x3<f32>(skin[0].xyz, skin[1].xyz, skin[2].xyz);
        let nm = cofactor_mat3(s3);
        nrm = safe_normalize_v(nm * nrm, nrm);
        let st = s3 * tan.xyz;
        let stl2 = dot(st, st);
        if (stl2 > 1e-10) {
            tan = vec4<f32>(st * inverseSqrt(stl2), tan.w);
        }
    }

    pool_vertices[params.dst_vertex_offset + vi] = pool_vertex(pos,nrm,tan,base.uv,base.color);
}
"#;
