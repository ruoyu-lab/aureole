//! 辅助、叠加与后处理着色器（天空背景、参考网格、拓扑线框、SSR G-Buffer、色调映射/景深、线和点、剖切封盖）。
//! 由 `renderer/shaders` 拆出，与主 PBR / 阴影着色器隔离，共享 `super::FRAME_BINDINGS_WGSL`。

#[cfg(feature = "reflections")]
use super::TILE_UV_WGSL;
use super::{FRAME_BINDINGS_WGSL, ext_frame_bindings_wgsl};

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

// 一组间距为 spacing 的网格线在这个像素上的覆盖度（线宽约一像素，抗锯齿）。
// 像素宽度用平面坐标的导数 dp 换算，不对 p / spacing 求导：分级边界两侧 spacing 不同，直接求导会在边界上冒出假线
fn grid_lines(p: vec2<f32>, dp: vec2<f32>, spacing: f32) -> f32 {
    let c = p / spacing;
    let d = max(dp / spacing, vec2<f32>(1e-7));
    let g = abs(fract(c - 0.5) - 0.5) / d;
    return 1.0 - min(min(g.x, g.y), 1.0);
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
    let plane = hit_pos.xz + frame.origin_params.xy;
    let world_deriv = max(fwidth(hit_pos.xz), vec2<f32>(1e-5));
    // 按屏幕密度分级：一级里细线间距从 50 像素缩到 5 像素的过程中慢慢淡出，同时粗线降为细线、
    // 再粗 10 倍的线淡入成粗线，换级无跳变；格子在屏幕上够大时和原来一样
    let px = max(world_deriv.x, world_deriv.y);
    // 最多分到细格的 100 倍（再粗一级是一万倍，正好是原点余数取模的格子）
    let lod = clamp(log(px * 50.0 / cell) / log(10.0), 0.0, 2.999);
    let lod_blend = fract(lod);
    let c0 = cell * pow(10.0, floor(lod));
    let l0 = grid_lines(plane, world_deriv, c0);
    let l1 = grid_lines(plane, world_deriv, c0 * 10.0);
    let l2 = grid_lines(plane, world_deriv, c0 * 100.0);

    let clip = frame.view_proj * vec4<f32>(hit_pos, 1.0);
    let frag_depth = clamp(clip.z / max(clip.w, 1e-6), 0.0, 1.0);

    // 按离相机的距离渐隐（不按离原点：原点会挪，大世界里网格要跟着人走）；
    // 相机升高时淡出距离跟着放远，拉远看全貌时网格不会整片消失
    let cam_height = abs(frame.camera_pos.y - grid_y);
    let fade_dist = max(max(frame.grid_params.y, 1.0), cam_height * 6.0);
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
        var line_a = l0 * base_alpha_minor * (1.0 - lod_blend);

        let a1 = l1 * mix(base_alpha_major, base_alpha_minor, lod_blend);
        if (a1 > 0.0 && a1 >= line_a) {
            line_col = mix(major_col, minor_col, lod_blend);
            line_a = a1;
        }
        let a2 = l2 * base_alpha_major * lod_blend;
        if (a2 > 0.0 && a2 >= line_a) {
            line_col = major_col;
            line_a = a2;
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

struct WireVsOut {
    @builtin(position) clip: vec4<f32>,
    @location(0) world_pos: vec3<f32>,
    @location(1) @interpolate(flat) clippable: u32,
};

@vertex
fn vs_main(in: WireVsIn) -> WireVsOut {
    let model = mat4x4<f32>(in.model_c0, in.model_c1, in.model_c2, in.model_c3);
    let world_p = model * vec4<f32>(in.position, 1.0);
    var clip = frame.view_proj * world_p;
    clip.z = min(clip.z + 0.00022 * clip.w, clip.w);
    var out: WireVsOut;
    out.clip = clip;
    out.world_pos = world_p.xyz;
    out.clippable = in.skin_info.w & 1u;
    return out;
}

@vertex
fn vs_skinned(in: WireSkinnedVsIn) -> WireVsOut {
    var model = mat4x4<f32>(in.model_c0, in.model_c1, in.model_c2, in.model_c3);
    if (in.skin_info.x > 0u) {
        let skin = eval_skin_matrix(in.skin_info.x, in.joints, in.weights);
        model = model * skin;
    }
    let world_p = model * vec4<f32>(in.position, 1.0);
    var clip = frame.view_proj * world_p;
    clip.z = min(clip.z + 0.00022 * clip.w, clip.w);
    var out: WireVsOut;
    out.clip = clip;
    out.world_pos = world_p.xyz;
    out.clippable = in.skin_info.w & 1u;
    return out;
}

@fragment
fn fs_main(in: WireVsOut) -> @location(0) vec4<f32> {
    if (in.clippable != 0u && is_clipped(in.world_pos)) {
        discard;
    }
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

fn cofactor_mat3(m: mat3x3<f32>) -> mat3x3<f32> {
    return mat3x3<f32>(cross(m[1], m[2]), cross(m[2], m[0]), cross(m[0], m[1]));
}

fn finish_gbuf_v(model: mat4x4<f32>, pos: vec3<f32>, normal: vec3<f32>, tangent: vec4<f32>, uv: vec2<f32>, inst_flags: u32) -> VsOut {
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
    return finish_gbuf_v(model, in.position, in.normal, in.tangent, in.uv, in.skin_info.w);
}

@vertex
fn vs_skinned(in: SkinnedVsIn) -> VsOut {
    var model = mat4x4<f32>(in.model_c0, in.model_c1, in.model_c2, in.model_c3);
    if (in.skin_info.x > 0u) {
        model = model * eval_skin_matrix(in.skin_info.x, in.joints, in.weights);
    }
    return finish_gbuf_v(model, in.position, in.normal, in.tangent, in.uv, in.skin_info.w);
}

@fragment
fn fs_main(in: VsOut, @builtin(front_facing) front_facing: bool) -> @location(0) vec4<f32> {
    let s = in.uv * mat.uv_xform.xy;
    let in_tile = vec2<f32>(s.x * mat.uv_rot_flags.x + s.y * mat.uv_rot_flags.y, -s.x * mat.uv_rot_flags.y + s.y * mat.uv_rot_flags.x) + mat.uv_xform.zw;
    let uv = tile_uv(in_tile, (in.inst_flags >> 3u) & 0x1fffu, tile_grid(mat.attenuation_color.w), textureDimensions(base_color_tex));
    let tex_base = textureSample(base_color_tex, mat_sampler, uv);
    let tex_mr = textureSample(mr_tex, mat_sampler, uv);
    let tex_nrm = textureSample(normal_tex, mat_sampler, uv);
    let _unused_occ = textureSample(occlusion_tex, mat_sampler, uv);
    let _unused_em = textureSample(emissive_tex, mat_sampler, uv);

    if ((in.inst_flags & 1u) != 0u && is_clipped(in.world_pos)) {
        discard;
    }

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
    var bloom = vec3f(0.);
    if (params.v0.z != 0.) {{
        bloom = textureSampleLevel(bloom_tex, hdr_sampler, in.uv, 0.0).rgb * params.v0.z;
    }}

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
        let ao_raw = clamp(textureSampleLevel(ssao_tex, hdr_sampler, in.uv, 0.0).r, 0.0, 1.0);
        let ao_pow = pow(ao_raw, params.v0.w);
        let lum = dot(linear_rgb, vec3<f32>(0.2126, 0.7152, 0.0722));
        let protect = smoothstep(0.60, 2.20, lum);
        linear_rgb = linear_rgb * mix(ao_pow, 1.0, protect);
    }}

    // 2. 物理粗糙度感知屏幕空间反射（SSR）叠加（在色调映射前于线性 HDR 空间混合，避免暗墙反射把地板压出前景遮挡黑影）
    if (params.v1.x > 0.001 && a > 0.5) {{
        let ssr = textureSampleLevel(ssr_tex, hdr_sampler, in.uv, 0.0);
        if (ssr.a > 0.001) {{
            let refl_w = clamp(ssr.a, 0.0, 0.92);
            linear_rgb = mix(linear_rgb, max(ssr.rgb, linear_rgb * 0.86), refl_w * 0.55) + ssr.rgb * (refl_w * 0.45);
        }}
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
    mapped = clamp(mapped, vec3<f32>(0.0), vec3<f32>(65504.0));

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
    // 圆点、节点编号、参与剖切、线太密时淡出（编辑笼子的边）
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
    // 世界坐标（相对场景原点，用于剖切判断）
    @location(3) world_pos: vec3<f32>,
};

// 用同一次绘制扩展轮廓，保留中线颜色、密度透明度与原有深度测试。
fn cage_border() -> f32 {
    return select(0.0, 0.9, (draw.flags.w & 8u) != 0u);
}

fn shape_rgb(in: ShapeOut) -> vec3<f32> {
    if ((draw.flags.w & 8u) == 0u) {
        return in.color.rgb;
    }
    let d = max(abs(in.offset.x), abs(in.offset.y)) - draw.params.x * 0.5;
    let luminance = dot(in.color.rgb, vec3<f32>(0.2126, 0.7152, 0.0722));
    let rim = select(vec3<f32>(0.012), vec3<f32>(0.88), luminance < 0.20);
    return mix(in.color.rgb, rim, smoothstep(-0.4, 0.4, d));
}

// 三角带的四个角，沿线 0 / 1，两侧 -1 / 1。
fn corner(vi: u32) -> vec2<f32> {
    return vec2<f32>(f32(vi & 1u), f32(vi & 2u) - 1.0);
}

fn to_screen(c: vec4<f32>) -> vec2<f32> {
    return c.xy / c.w * 0.5 * frame.viewport_size.xy;
}

// 往相机挪一点再测深度，免得和所在的面抢深度闪烁。挪的距离 = 到相机距离 × draw.params.w
// + 线宽（点的边长）一半再加一像素对应的世界长度的两倍：线、点是按屏幕像素撑开的四边形，撑出去的部分
// 落在斜着的面上时，面的深度会变；两倍余量在面和视线夹角不太小（约 27° 以上）时都盖得住。
// 只改深度，不改屏幕位置。不能直接在裁剪空间的 z 上加常数：反向无限远投影下那等于挪“距离² / 近平面”，
// 离远了会挪出十几厘米，被挡住的背面边线、顶点就透出来（离得越远透得越多）
fn biased(c: vec4<f32>, wp: vec3<f32>, half_px: f32) -> vec4<f32> {
    let to_cam = frame.camera_pos.xyz - wp;
    let dist = length(to_cam);
    if (dist < 1e-6) {
        return c;
    }
    // 同一深度下，屏幕横移的世界向量只取逆矩阵第一列，透视和正交通用。
    let pixel = length(frame.inv_view_proj[0].xyz) * (2.0 * c.w / frame.viewport_size.x);
    let pull = min(dist * draw.params.w + pixel * (half_px + 1.0) * 2.0, dist * 0.5);
    let pb = frame.view_proj * vec4<f32>(wp + to_cam / dist * pull, 1.0);
    return vec4<f32>(c.xy, pb.z / pb.w * c.w, c.w);
}

@vertex
fn vs_line(
    @builtin(vertex_index) vi: u32,
    @location(0) p0: vec3<f32>,
    @location(1) p1: vec3<f32>,
    @location(2) c0: vec4<f32>,
    @location(3) c1: vec4<f32>,
) -> ShapeOut {
    if (draw.flags.w != 0u && c0.a == 0.0) {
        var out: ShapeOut;
        out.pos = vec4<f32>(0.0, 0.0, -1.0, 1.0);
        return out;
    }
    var wp0 = (draw.model * vec4<f32>(p0, 1.0)).xyz;
    var wp1 = (draw.model * vec4<f32>(p1, 1.0)).xyz;
    var a = frame.view_proj * vec4<f32>(wp0, 1.0);
    var b = frame.view_proj * vec4<f32>(wp1, 1.0);
    // 一端在相机后面时把线段截到相机前面一点（不然投影翻过来，线会横穿屏幕）
    let near_w = 1e-4;
    if (a.w < near_w && b.w < near_w) {
        var out: ShapeOut;
        out.pos = vec4<f32>(0.0, 0.0, -1.0, 1.0);
        return out;
    }
    // 线太密时淡出：这条边要是横着摆，在屏幕上有多少像素（世界长度按中点深度换算，和边的朝向无关，
    // 正对镜头的边不会因为投影变短就消失）。只有线宽一两倍长时整片糊成线的颜色，看不出网格还要满屏着色；
    // 淡到看不见的直接不画
    var density_fade = 1.0;
    if ((draw.flags.w & 1u) != 0u) {
        let mid_w = (a.w + b.w) * 0.5;
        if (mid_w > near_w) {
            let spread = length(wp1 - wp0) * frame.viewport_size.x / (2.0 * mid_w * length(frame.inv_view_proj[0].xyz));
            density_fade = smoothstep(1.5 * draw.params.x, 3.0 * draw.params.x, spread);
            if (density_fade <= 0.001) {
                var out: ShapeOut;
                out.pos = vec4<f32>(0.0, 0.0, -1.0, 1.0);
                return out;
            }
        }
    }
    if (a.w < near_w) {
        let t = (near_w - a.w) / (b.w - a.w);
        a = mix(a, b, t);
        wp0 = mix(wp0, wp1, t);
    } else if (b.w < near_w) {
        let t = (near_w - b.w) / (a.w - b.w);
        b = mix(b, a, t);
        wp1 = mix(wp1, wp0, t);
    }
    let sa = to_screen(a);
    let sb = to_screen(b);
    let seg = sb - sa;
    let len = length(seg);
    let dir = select(vec2<f32>(1.0, 0.0), seg / max(len, 1e-6), len > 1e-6);
    let normal = vec2<f32>(-dir.y, dir.x);
    // 多画一个像素给边缘抗锯齿；两端各伸出半个线宽，折线的拐角接得上
    let half_w = draw.params.x * 0.5 + cage_border() + select(1.0, 0.0, (draw.flags.w & 4u) != 0u);
    let k = corner(vi);
    let along_sign = k.x * 2.0 - 1.0;
    let base = mix(a, b, k.x);
    let pixel_offset = normal * (k.y * half_w) + dir * (along_sign * half_w);
    var out: ShapeOut;
    let base_wp = mix(wp0, wp1, k.x);
    out.pos = biased(vec4<f32>(base.xy + pixel_offset / (0.5 * frame.viewport_size.xy) * base.w, base.zw), base_wp, half_w);
    out.color = mix(c0, c1, k.x) * draw.color;
    out.color.a *= density_fade;
    out.offset = vec2<f32>(k.y * half_w, 0.0);
    out.along = k.x * len + along_sign * half_w;
    out.world_pos = base_wp;
    return out;
}

// 多重采样、无剖切的实线笼子，片段覆盖率由硬件计算。
@fragment
fn fs_cage(in: ShapeOut) -> @location(0) vec4<f32> {
    return vec4<f32>(shape_rgb(in) * in.color.a, in.color.a);
}

@fragment
fn fs_line(in: ShapeOut) -> @location(0) vec4<f32> {
    if (draw.flags.z != 0u && is_clipped(in.world_pos)) {
        discard;
    }
    let dash_on = draw.params.y;
    let dash_off = draw.params.z;
    if (dash_on > 0.0) {
        let period = dash_on + dash_off;
        if (in.along - floor(in.along / period) * period > dash_on) {
            discard;
        }
    }
    // 中线两侧半个线宽内完全覆盖，往外一个像素渐隐
    let coverage = clamp(draw.params.x * 0.5 + cage_border() + 0.5 - abs(in.offset.x), 0.0, 1.0);
    let alpha = in.color.a * coverage;
    if (alpha <= 0.001) {
        discard;
    }
    return vec4<f32>(shape_rgb(in) * alpha, alpha);
}

@vertex
fn vs_point(
    @builtin(vertex_index) vi: u32,
    @location(0) p: vec3<f32>,
    @location(1) c: vec4<f32>,
) -> ShapeOut {
    let wp = (draw.model * vec4<f32>(p, 1.0)).xyz;
    let center = frame.view_proj * vec4<f32>(wp, 1.0);
    var out: ShapeOut;
    if (center.w < 1e-4 || (draw.flags.w != 0u && c.a == 0.0)) {
        out.pos = vec4<f32>(0.0, 0.0, -1.0, 1.0);
        return out;
    }
    // 顶点太密时淡出（编辑笼子没选中的顶点）：红色通道放的是最短邻边的长度，横着摆在屏幕上有多少像素；
    // 比点还短时小方块挤成一片，淡到看不见的直接不画
    var base_color = c;
    var density_fade = 1.0;
    if (draw.flags.w != 0u) {
        base_color = vec4<f32>(1.0);
        if ((draw.flags.w & 1u) != 0u && c.x > 0.0) {
            let spacing = c.x * length(draw.model[0].xyz);
            let spread = spacing * frame.viewport_size.x / (2.0 * center.w * length(frame.inv_view_proj[0].xyz));
            density_fade = smoothstep(0.75 * draw.params.x, 1.5 * draw.params.x, spread);
            if (density_fade <= 0.001) {
                out.pos = vec4<f32>(0.0, 0.0, -1.0, 1.0);
                return out;
            }
        }
    }
    let half_s = draw.params.x * 0.5 + cage_border() + select(1.0, 0.0, (draw.flags.w & 4u) != 0u);
    let k = corner(vi);
    let pixel_offset = vec2<f32>(k.x * 2.0 - 1.0, k.y) * half_s;
    out.pos = biased(vec4<f32>(center.xy + pixel_offset / (0.5 * frame.viewport_size.xy) * center.w, center.zw), wp, half_s);
    out.color = base_color * draw.color;
    out.color.a *= density_fade;
    out.offset = pixel_offset;
    out.along = 0.0;
    out.world_pos = wp;
    return out;
}

@fragment
fn fs_point(in: ShapeOut) -> @location(0) vec4<f32> {
    if (draw.flags.z != 0u && is_clipped(in.world_pos)) {
        discard;
    }
    let half_s = draw.params.x * 0.5 + cage_border();
    var d = max(abs(in.offset.x), abs(in.offset.y));
    if (draw.flags.x != 0u) {
        d = length(in.offset);
    }
    let coverage = clamp(half_s + 0.5 - d, 0.0, 1.0);
    let alpha = in.color.a * coverage;
    if (alpha <= 0.001) {
        discard;
    }
    return vec4<f32>(shape_rgb(in) * alpha, alpha);
}
"#
    )
}

/// 剖切面模板封盖着色器（模板计数阶段 + 平面求交填盖阶段）
pub fn clip_cap_shader_source() -> String {
    format!(
        "{FRAME_BINDINGS_WGSL}\n{}",
        r#"
struct CapPlaneUniform {
    plane: vec4<f32>,
    cap_color: vec4<f32>,
    info: vec4<u32>,
};

@group(1) @binding(0) var<uniform> cap: CapPlaneUniform;

struct StencilVsIn {
    @location(0) position: vec3<f32>,
    @location(5) model_c0: vec4<f32>,
    @location(6) model_c1: vec4<f32>,
    @location(7) model_c2: vec4<f32>,
    @location(8) model_c3: vec4<f32>,
    @location(10) skin_info: vec4<u32>,
};

struct StencilSkinnedVsIn {
    @location(0) position: vec3<f32>,
    @location(5) model_c0: vec4<f32>,
    @location(6) model_c1: vec4<f32>,
    @location(7) model_c2: vec4<f32>,
    @location(8) model_c3: vec4<f32>,
    @location(10) skin_info: vec4<u32>,
    @location(11) joints: vec4<u32>,
    @location(12) weights: vec4<f32>,
};

struct StencilVsOut {
    @builtin(position) clip: vec4<f32>,
    @location(0) world_pos: vec3<f32>,
};

@vertex
fn vs_stencil(in: StencilVsIn) -> StencilVsOut {
    let model = mat4x4<f32>(in.model_c0, in.model_c1, in.model_c2, in.model_c3);
    let world_p = model * vec4<f32>(in.position, 1.0);
    var out: StencilVsOut;
    out.clip = frame.view_proj * world_p;
    out.world_pos = world_p.xyz;
    return out;
}

@vertex
fn vs_stencil_skinned(in: StencilSkinnedVsIn) -> StencilVsOut {
    var model = mat4x4<f32>(in.model_c0, in.model_c1, in.model_c2, in.model_c3);
    if (in.skin_info.x > 0u) {
        let skin = eval_skin_matrix(in.skin_info.x, in.joints, in.weights);
        model = model * skin;
    }
    let world_p = model * vec4<f32>(in.position, 1.0);
    var out: StencilVsOut;
    out.clip = frame.view_proj * world_p;
    out.world_pos = world_p.xyz;
    return out;
}

@fragment
fn fs_stencil(in: StencilVsOut) -> @location(0) vec4<f32> {
    if (dot(cap.plane.xyz, in.world_pos) > cap.plane.w) {
        discard;
    }
    return vec4<f32>(0.0);
}

struct CapFillVsOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) ndc: vec2<f32>,
};

struct CapFillFsOut {
    @location(0) color: vec4<f32>,
    @builtin(frag_depth) depth: f32,
};

@vertex
fn vs_fill(@builtin(vertex_index) vid: u32) -> CapFillVsOut {
    let verts = array<vec2<f32>, 3>(
        vec2<f32>(-1.0, -1.0),
        vec2<f32>( 3.0, -1.0),
        vec2<f32>(-1.0,  3.0),
    );
    let ndc = verts[vid];
    var out: CapFillVsOut;
    out.pos = vec4<f32>(ndc, 0.0, 1.0);
    out.ndc = ndc;
    return out;
}

@fragment
fn fs_fill(in: CapFillVsOut) -> CapFillFsOut {
    let p_near_h = frame.inv_view_proj * vec4<f32>(in.ndc, 1.0, 1.0);
    let p_far_h = frame.inv_view_proj * vec4<f32>(in.ndc, 0.5, 1.0);
    let p_near = p_near_h.xyz / p_near_h.w;
    let p_far = p_far_h.xyz / p_far_h.w;
    let ray_dir = normalize(p_far - p_near);

    let denom = dot(cap.plane.xyz, ray_dir);
    if (denom >= -1e-5) {
        discard;
    }
    let t = (cap.plane.w - dot(cap.plane.xyz, p_near)) / denom;
    if (t <= 0.0) {
        discard;
    }
    let hit_pos = p_near + ray_dir * t;

    let self_idx = cap.info.x;
    let count = frame.clip_info.x;
    for (var i = 0u; i < count; i = i + 1u) {
        if (i != self_idx) {
            let pl = frame.clip_planes[i];
            if (dot(pl.xyz, hit_pos) > pl.w + 1e-4) {
                discard;
            }
        }
    }

    let clip = frame.view_proj * vec4<f32>(hit_pos, 1.0);
    let frag_depth = clamp(clip.z / max(clip.w, 1e-6), 0.0, 1.0);
    if (frag_depth <= 0.0) {
        discard;
    }

    let rgb = apply_atmospheric_fog(cap.cap_color.rgb, hit_pos);
    var out: CapFillFsOut;
    out.color = vec4<f32>(rgb, 1.0);
    out.depth = frag_depth;
    return out;
}
"#
    )
}

/// 带屏幕空间运动矢量输出的全屏背景着色器（仅在开启 TAA 时按需编译，绑定 `@group(1)` 扩展帧）
pub(crate) fn skybox_motion_shader_source() -> String {
    let ext = ext_frame_bindings_wgsl(1);
    format!(
        "{FRAME_BINDINGS_WGSL}\n{ext}\n{}",
        r#"
struct SkyVsOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) ndc: vec2<f32>,
};

struct SkyMotionOut {
    @location(0) color: vec4<f32>,
    @location(1) motion: vec2<f32>,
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
fn fs_main(in: SkyVsOut) -> SkyMotionOut {
    let p_near = frame.inv_view_proj * vec4<f32>(in.ndc, 1.0, 1.0);
    let p_far = frame.inv_view_proj * vec4<f32>(in.ndc, 0.5, 1.0);
    let dir = normalize(p_far.xyz / p_far.w - p_near.xyz / p_near.w);

    let curr_clip = ext.unjittered_view_proj * vec4<f32>(frame.camera_pos.xyz + dir * 1000.0, 1.0);
    let prev_clip = ext.prev_view_proj * vec4<f32>(ext.prev_camera_pos.xyz + dir * 1000.0, 1.0);
    let motion = clip_to_motion(curr_clip, prev_clip);

    var out: SkyMotionOut;
    out.motion = motion;

    let mode = u32(frame.backdrop_color.w + 0.5);
    if (mode == 3u) {
        out.color = vec4<f32>(0.0, 0.0, 0.0, 0.0);
        return out;
    }
    if (mode == 4u) {
        let env = apply_sky_fog(sample_env(dir, 0.0) * frame.env_params.x, dir);
        out.color = vec4<f32>(env, 1.0);
        return out;
    }
    if (mode == 2u) {
        out.color = vec4<f32>(apply_sky_fog(frame.backdrop_color.rgb, dir), 1.0);
        return out;
    }
    if (mode == 1u) {
        let sky = apply_sky_fog(sample_env(dir, 0.0), dir);
        out.color = vec4<f32>(sky, 1.0);
        return out;
    }

    let base = frame.backdrop_color.rgb;
    let radial = clamp(length(in.ndc * vec2<f32>(0.62, 0.85)), 0.0, 1.4);
    let horiz = smoothstep(-0.35, 0.55, dir.y);
    let vignette = 1.0 - radial * radial * 0.22;
    let is_dark = frame.backdrop_extra.x > 0.5;
    if (is_dark) {
        let lift = mix(0.84, 1.24, horiz) * vignette;
        out.color = vec4<f32>(apply_sky_fog(base * lift, dir), 1.0);
    } else {
        let lift = mix(0.92, 1.05, horiz) * (0.94 + 0.06 * vignette);
        out.color = vec4<f32>(apply_sky_fog(base * lift, dir), 1.0);
    }
    return out;
}
"#
    )
}

/// 带屏幕空间运动矢量输出的参考网格与接触阴影着色器（地面静止，按相机前后帧投影差写运动矢量）
pub(crate) fn grid_motion_shader_source() -> String {
    let ext = ext_frame_bindings_wgsl(1);
    let base = grid_shader_source();
    let patched = base
        .replace(
            "struct GridFsOut {\n    @location(0) color: vec4<f32>,\n    @builtin(frag_depth) depth: f32,\n};",
            "struct GridFsOut {\n    @location(0) color: vec4<f32>,\n    @location(1) motion: vec2<f32>,\n    @builtin(frag_depth) depth: f32,\n};",
        )
        .replace(
            "    var res: GridFsOut;\n    res.color = vec4<f32>(out_rgb, out_a);\n    res.depth = frag_depth;\n    return res;",
            "    var res: GridFsOut;\n    res.color = vec4<f32>(out_rgb, out_a);\n    res.motion = clip_to_motion(ext.unjittered_view_proj * vec4<f32>(hit_pos, 1.0), ext.prev_view_proj * vec4<f32>(hit_pos, 1.0));\n    res.depth = frag_depth;\n    return res;",
        );
    format!("{ext}\n{patched}")
}

/// 带屏幕空间运动矢量输出的线和点着色器（物体静止，按相机前后帧投影差写运动矢量，绑定 `@group(2)` 扩展帧）
pub(crate) fn shape_motion_shader_source() -> String {
    let ext = ext_frame_bindings_wgsl(2);
    let base = shape_shader_source();
    let patched = base
        .replace(
            "@fragment\nfn fs_line(in: ShapeOut) -> @location(0) vec4<f32> {",
            "struct ShapeMotionOut {\n    @location(0) color: vec4<f32>,\n    @location(1) motion: vec2<f32>,\n};\n\n@fragment\nfn fs_line(in: ShapeOut) -> ShapeMotionOut {",
        )
        .replace(
            "    return vec4<f32>(shape_rgb(in) * alpha, alpha);\n}\n\n@vertex\nfn vs_point(",
            "    var out: ShapeMotionOut;\n    out.color = vec4<f32>(shape_rgb(in) * alpha, alpha);\n    out.motion = clip_to_motion(ext.unjittered_view_proj * vec4<f32>(in.world_pos, 1.0), ext.prev_view_proj * vec4<f32>(in.world_pos, 1.0));\n    return out;\n}\n\n@vertex\nfn vs_point(",
        )
        .replace(
            "@fragment\nfn fs_point(in: ShapeOut) -> @location(0) vec4<f32> {",
            "@fragment\nfn fs_point(in: ShapeOut) -> ShapeMotionOut {",
        )
        .replace(
            "    return vec4<f32>(shape_rgb(in) * alpha, alpha);\n}\n",
            "    var out: ShapeMotionOut;\n    out.color = vec4<f32>(shape_rgb(in) * alpha, alpha);\n    out.motion = clip_to_motion(ext.unjittered_view_proj * vec4<f32>(in.world_pos, 1.0), ext.prev_view_proj * vec4<f32>(in.world_pos, 1.0));\n    return out;\n}\n",
        );
    format!("{ext}\n{patched}")
}

/// 带屏幕空间运动矢量输出的剖切面模板封盖着色器（绑定 `@group(2)` 扩展帧）
pub(crate) fn clip_cap_motion_shader_source() -> String {
    let ext = ext_frame_bindings_wgsl(2);
    let base = clip_cap_shader_source();
    let patched = base
        .replace(
            "@fragment\nfn fs_stencil(in: StencilVsOut) -> @location(0) vec4<f32> {\n    if (dot(cap.plane.xyz, in.world_pos) > cap.plane.w) {\n        discard;\n    }\n    return vec4<f32>(0.0);\n}",
            "struct StencilMotionOut {\n    @location(0) color: vec4<f32>,\n    @location(1) motion: vec2<f32>,\n};\n\n@fragment\nfn fs_stencil(in: StencilVsOut) -> StencilMotionOut {\n    if (dot(cap.plane.xyz, in.world_pos) > cap.plane.w) {\n        discard;\n    }\n    var o: StencilMotionOut;\n    o.color = vec4<f32>(0.0);\n    o.motion = vec2<f32>(0.0);\n    return o;\n}",
        )
        .replace(
            "struct CapFillFsOut {\n    @location(0) color: vec4<f32>,\n    @builtin(frag_depth) depth: f32,\n};",
            "struct CapFillFsOut {\n    @location(0) color: vec4<f32>,\n    @location(1) motion: vec2<f32>,\n    @builtin(frag_depth) depth: f32,\n};",
        )
        .replace(
            "    var out: CapFillFsOut;\n    out.color = vec4<f32>(rgb, 1.0);\n    out.depth = frag_depth;\n    return out;",
            "    var out: CapFillFsOut;\n    out.color = vec4<f32>(rgb, 1.0);\n    out.motion = clip_to_motion(ext.unjittered_view_proj * vec4<f32>(hit_pos, 1.0), ext.prev_view_proj * vec4<f32>(hit_pos, 1.0));\n    out.depth = frag_depth;\n    return out;",
        );
    format!("{ext}\n{patched}")
}
