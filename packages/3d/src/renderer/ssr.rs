//! 按需懒分配的物理粗糙度感知屏幕空间反射（SSR）：
//! - 默认关闭时仅持有一张 `1×1` 黑色占位纹理（**0 MB 显存、0 渲染开销**）；
//! - 开启后懒分配反射 G-Buffer（1600px 以内 1:1 原生分辨率，超高分屏按比例封顶保 120Hz）、
//!   确定性零噪点屏幕空间超密步进（最高 256 步 + 全 MSAA 最前景深度解析 + 连续曲面亚像素精化与厚度平滑羽化）与粗糙度自适应保边柔化；
//! - 粗糙度高于 `SsrOptions::max_roughness` 的哑光表面自动跳过，镜面级低粗糙度保持玻璃般锐利倒影，磨砂金属按粗糙度渐进柔和。

use std::collections::HashMap;

use aureole::gpu::wgpu;

use crate::light::SsrOptions;
use crate::math::{Mat4, Vec3};
use crate::renderer::grid::HDR_FORMAT;
use crate::renderer::shaders::ssr_gbuffer_shader_source;
use crate::renderer::{DrawBatch, GpuMaterial, GpuMesh, NodeMorphCache, instance_layout, skin_layout, vertex_layout};
use crate::scene::{MaterialId, MeshId, NodeId};

fn ssr_raymarch_wgsl(multisampled: bool) -> String {
    let (depth_decl, load_fn) = if multisampled {
        (
            "@group(0) @binding(2) var depth_tex: texture_depth_multisampled_2d;",
            "fn load_depth_full(p: vec2<i32>, dims: vec2<i32>) -> f32 {\n    let c = clamp(p, vec2<i32>(0), dims - vec2<i32>(1));\n    let d0 = textureLoad(depth_tex, c, 0);\n    let d1 = textureLoad(depth_tex, c, 1);\n    let d2 = textureLoad(depth_tex, c, 2);\n    let d3 = textureLoad(depth_tex, c, 3);\n    return max(max(d0, d1), max(d2, d3));\n}",
        )
    } else {
        (
            "@group(0) @binding(2) var depth_tex: texture_depth_2d;",
            "fn load_depth_full(p: vec2<i32>, dims: vec2<i32>) -> f32 {\n    let c = clamp(p, vec2<i32>(0), dims - vec2<i32>(1));\n    return textureLoad(depth_tex, c, 0);\n}",
        )
    };
    format!(
        r#"
struct SsrUniform {{
    view_proj: mat4x4<f32>,
    inv_view_proj: mat4x4<f32>,
    camera_pos: vec4<f32>,
    params: vec4<f32>,     // x = max_distance, y = thickness, z = max_roughness, w = intensity
    full_size: vec4<f32>,  // x = full_w, y = full_h, z = 1/full_w, w = 1/full_h
}};

@group(0) @binding(0) var<uniform> u: SsrUniform;
@group(0) @binding(1) var gbuf_tex: texture_2d<f32>;
{depth_decl}
@group(0) @binding(3) var hdr_tex: texture_2d<f32>;
@group(0) @binding(4) var linear_sampler: sampler;

struct VsOut {{
    @builtin(position) pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
}};

@vertex
fn vs_main(@builtin(vertex_index) vid: u32) -> VsOut {{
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
}}

{load_fn}

fn reconstruct_world(uv: vec2<f32>, depth: f32) -> vec3<f32> {{
    let ndc = vec2<f32>(uv.x * 2.0 - 1.0, 1.0 - uv.y * 2.0);
    let h = u.inv_view_proj * vec4<f32>(ndc, depth, 1.0);
    return h.xyz / max(h.w, 1e-6);
}}

@fragment
fn fs_main(in: VsOut) -> @location(0) vec4<f32> {{
    let gbuf = textureSampleLevel(gbuf_tex, linear_sampler, in.uv, 0.0);
    let smoothness = gbuf.w;
    let rough = 1.0 - smoothness;
    if (smoothness <= 0.001 || rough > u.params.z) {{
        return vec4<f32>(0.0, 0.0, 0.0, 0.0);
    }}

    let full_dims = vec2<i32>(i32(u.full_size.x), i32(u.full_size.y));
    let full_xy = vec2<i32>(in.uv * u.full_size.xy);
    let d0 = load_depth_full(full_xy, full_dims);
    if (d0 <= 1e-5) {{
        return vec4<f32>(0.0, 0.0, 0.0, 0.0);
    }}

    let n_len = length(gbuf.xyz);
    if (n_len < 0.01) {{
        return vec4<f32>(0.0, 0.0, 0.0, 0.0);
    }}
    let n = gbuf.xyz / n_len;
    let world_pos = reconstruct_world(in.uv, d0);
    let cam_vec = u.camera_pos.xyz - world_pos;
    let cam_dist = length(cam_vec);
    let v = cam_vec / max(cam_dist, 1e-5);
    let r = reflect(-v, n);

    // 跳过直接射向相机后方的反射光线
    if (dot(r, -v) < -0.78) {{
        return vec4<f32>(0.0, 0.0, 0.0, 0.0);
    }}

    let max_dist = max(u.params.x, 1.0);
    let thickness = clamp(u.params.y, 0.06, 0.35);
    let origin = world_pos + n * (0.035 + cam_dist * 0.004);

    let c0 = u.view_proj * vec4<f32>(origin, 1.0);
    if (c0.w <= 1e-4) {{
        return vec4<f32>(0.0, 0.0, 0.0, 0.0);
    }}
    var p1 = origin + r * max_dist;
    var c1 = u.view_proj * vec4<f32>(p1, 1.0);
    if (c1.w < 0.06) {{
        let t_near = clamp((c0.w - 0.06) / max(c0.w - c1.w, 1e-5), 0.0, 1.0);
        p1 = mix(origin, p1, t_near);
        c1 = mix(c0, c1, t_near);
    }}

    let iw0 = 1.0 / c0.w;
    let iw1_raw = 1.0 / c1.w;
    let uv0 = vec2<f32>(c0.x * iw0 * 0.5 + 0.5, 0.5 - c0.y * iw0 * 0.5);
    let uv1_raw = vec2<f32>(c1.x * iw1_raw * 0.5 + 0.5, 0.5 - c1.y * iw1_raw * 0.5);
    let z0 = c0.z * iw0;
    let z1_raw = c1.z * iw1_raw;

    // 裁剪光线到可视屏幕矩形内，确保全部步进采样集中在屏幕内不浪费
    let duv = uv1_raw - uv0;
    var s_max = 1.0;
    if (duv.x > 1e-6) {{
        s_max = min(s_max, (0.999 - uv0.x) / duv.x);
    }} else if (duv.x < -1e-6) {{
        s_max = min(s_max, (0.001 - uv0.x) / duv.x);
    }}
    if (duv.y > 1e-6) {{
        s_max = min(s_max, (0.999 - uv0.y) / duv.y);
    }} else if (duv.y < -1e-6) {{
        s_max = min(s_max, (0.001 - uv0.y) / duv.y);
    }}
    if (s_max <= 0.001) {{
        return vec4<f32>(0.0, 0.0, 0.0, 0.0);
    }}

    let uv1 = uv0 + duv * s_max;
    let z1 = mix(z0, z1_raw, s_max);
    let px_len = length((uv1 - uv0) * u.full_size.xy);
    if (px_len < 3.0) {{
        return vec4<f32>(0.0, 0.0, 0.0, 0.0);
    }}

    // 确定性零噪点屏幕空间超密步进 + 连续/剪影平滑厚度羽化（杜绝曲线物体边缘硬截断锯齿与阶层断层）
    let start_s = min(3.0 / px_len, 0.15);
    let steps = i32(clamp(ceil(px_len * 0.75), 32.0, 256.0));
    let span_s = 1.0 - start_s;
    let inv_steps = span_s / f32(steps);
    let is_persp = abs(iw0 - iw1_raw) > 1e-6 || abs(c0.w - 1.0) > 1e-3;
    let near_val = max(c0.z, 1e-4);

    var hit = false;
    var hit_uv = vec2<f32>(0.0);
    var hit_dist = 0.0;
    var hit_conf = 0.0;
    var prev_s = start_s;
    var prev_z = mix(z0, z1, start_s);
    let start_uv = mix(uv0, uv1, start_s);
    var prev_sd = load_depth_full(vec2<i32>(start_uv * u.full_size.xy), full_dims);
    var prev_behind = prev_sd > 1e-5 && prev_sd > prev_z;
    var prev_delta = 1e6;

    for (var i = 0; i < 256; i = i + 1) {{
        if (i >= steps) {{
            break;
        }}
        let s = start_s + f32(i + 1) * inv_steps;
        let suv = mix(uv0, uv1, s);
        let ray_z = mix(z0, z1, s);
        let sxy = vec2<i32>(suv * u.full_size.xy);
        let sd = load_depth_full(sxy, full_dims);
        let cur_behind = sd > 1e-5 && sd > ray_z;

        var cur_delta = 1e6;
        if (cur_behind) {{
            let ray_vz = select(ray_z, near_val / max(ray_z, 1e-5), is_persp);
            let scene_vz = select(sd, near_val / max(sd, 1e-5), is_persp);
            let prev_ray_vz = select(prev_z, near_val / max(prev_z, 1e-5), is_persp);
            let step_dz = abs(ray_vz - prev_ray_vz);
            let delta = select(sd - ray_z, ray_vz - scene_vz, is_persp);
            cur_delta = delta;
            let prev_scene_vz = select(prev_sd, near_val / max(prev_sd, 1e-5), is_persp);
            let continuous_surface = prev_sd > 1e-5
                && select(abs(prev_scene_vz - scene_vz) < 0.02, abs(prev_scene_vz - scene_vz) < 0.35, is_persp);

            if (!prev_behind) {{
                let coarse_limit = select(0.14, max(thickness * (1.4 + ray_vz * 0.03), step_dz * 1.7 + 0.22), is_persp);
                if (delta >= -0.02 && delta <= coarse_limit) {{
                    if (continuous_surface) {{
                        // 连续表面穿越：6 步屏幕空间二分精确锁定交点（< 0.03px）
                        var lo = prev_s;
                        var hi = s;
                        var best_uv = suv;
                        var best_z = ray_z;
                        var best_sd = sd;
                        for (var b = 0; b < 6; b = b + 1) {{
                            let mid = 0.5 * (lo + hi);
                            let muv = mix(uv0, uv1, mid);
                            let mz = mix(z0, z1, mid);
                            let msd = load_depth_full(vec2<i32>(muv * u.full_size.xy), full_dims);
                            if (msd > 1e-5 && msd > mz) {{
                                hi = mid;
                                best_uv = muv;
                                best_z = mz;
                                best_sd = msd;
                            }} else {{
                                lo = mid;
                            }}
                        }}
                        let f_ray_vz = select(best_z, near_val / max(best_z, 1e-5), is_persp);
                        let f_scene_vz = select(best_sd, near_val / max(best_sd, 1e-5), is_persp);
                        let f_delta = select(best_sd - best_z, f_ray_vz - f_scene_vz, is_persp);
                        let max_lim = select(0.08, clamp(thickness * 1.55 + f_ray_vz * 0.012, 0.20, 0.34), is_persp);
                        let soft_lim = max_lim * 0.62;
                        if (f_delta >= -0.03 && f_delta <= max_lim) {{
                            hit = true;
                            hit_uv = best_uv;
                            hit_dist = length(reconstruct_world(best_uv, best_sd) - world_pos);
                            hit_conf = 1.0 - smoothstep(soft_lim, max_lim, max(f_delta, 0.0));
                            break;
                        }}
                    }} else {{
                        // 剪影初次进入：在 [prev_s, s] 间做 7 档亚像素细步扫描，找出同物体内贴合度最高的真交点，
                        // 并按平滑厚度曲线软羽化，既补全弯曲球体/旋转细环，又避免任何硬截断锯齿与阶层
                        var best_uv = suv;
                        var best_sd = sd;
                        var best_delta = delta;
                        for (var k = 1; k <= 7; k = k + 1) {{
                            let ms = mix(prev_s, s, f32(k) * 0.125);
                            let muv = mix(uv0, uv1, ms);
                            let mz = mix(z0, z1, ms);
                            let msd = load_depth_full(vec2<i32>(muv * u.full_size.xy), full_dims);
                            if (msd > 1e-5 && msd > mz) {{
                                let mvz = select(msd, near_val / max(msd, 1e-5), is_persp);
                                if (select(abs(mvz - scene_vz) < 0.02, abs(mvz - scene_vz) < 0.35, is_persp)) {{
                                    let mray = select(mz, near_val / max(mz, 1e-5), is_persp);
                                    let md = select(msd - mz, mray - mvz, is_persp);
                                    if (md >= -0.02 && md < best_delta) {{
                                        best_delta = md;
                                        best_uv = muv;
                                        best_sd = msd;
                                    }}
                                }}
                            }}
                        }}
                        let max_edge = select(0.02, clamp(thickness * 0.22, 0.028, 0.048), is_persp);
                        let soft_edge = max_edge * 0.35;
                        if (best_delta >= -0.02 && best_delta <= max_edge) {{
                            hit = true;
                            hit_uv = best_uv;
                            hit_dist = length(reconstruct_world(best_uv, best_sd) - world_pos);
                            hit_conf = 1.0 - smoothstep(soft_edge, max_edge, max(best_delta, 0.0));
                            break;
                        }}
                    }}
                }}
            }} else if (continuous_surface && delta < prev_delta) {{
                // 沿同一连续曲面（球体/旋转圆环）向后弯曲迎向光线时，亚像素细插值补全曲面反射，无阶层无啃边
                let max_curve = select(0.03, clamp(thickness * 0.45, 0.06, 0.095), is_persp);
                let soft_curve = max_curve * 0.45;
                if (delta >= -0.02 && delta <= max_curve) {{
                    let denom = max(prev_delta - delta, 1e-4);
                    let t_sub = clamp(prev_delta / denom, 0.0, 1.0);
                    let refined_uv = mix(mix(uv0, uv1, prev_s), suv, t_sub);
                    hit = true;
                    hit_uv = refined_uv;
                    hit_dist = length(reconstruct_world(suv, sd) - world_pos);
                    hit_conf = 1.0 - smoothstep(soft_curve, max_curve, max(delta, 0.0));
                    break;
                }}
            }}
        }}
        prev_s = s;
        prev_z = ray_z;
        prev_sd = sd;
        prev_behind = cur_behind;
        prev_delta = cur_delta;
    }}

    if (!hit || hit_conf <= 0.002) {{
        return vec4<f32>(0.0, 0.0, 0.0, 0.0);
    }}

    // 按命中深度对应的精确纹素中心采样 HDR，杜绝跨深度断层双线性渗出前景 1px 亮边
    let hit_px = clamp(vec2<i32>(hit_uv * u.full_size.xy), vec2<i32>(0), full_dims - vec2<i32>(1));
    let snap_uv = (vec2<f32>(hit_px) + vec2<f32>(0.5)) * u.full_size.zw;
    let refl = textureSampleLevel(hdr_tex, linear_sampler, clamp(snap_uv, vec2<f32>(0.001), vec2<f32>(0.999)), 0.0);
    let refl_rgb = select(vec3<f32>(0.0), max(refl.rgb / max(refl.a, 1e-4), vec3<f32>(0.0)), refl.a > 0.01);

    // 屏幕边缘平滑淡出 + 距离淡出 + 厚度置信度羽化 + 粗糙度淡出 + Schlick 菲涅尔增强
    let edge = min(min(hit_uv.x, 1.0 - hit_uv.x), min(hit_uv.y, 1.0 - hit_uv.y));
    let edge_fade = smoothstep(0.0, 0.06, edge);
    let dist_fade = 1.0 - smoothstep(max_dist * 0.72, max_dist, hit_dist);
    let rough_fade = smoothstep(u.params.z, 0.04, rough);
    let ndv = max(dot(n, v), 0.0);
    let fresnel = mix(0.28, 1.0, pow(clamp(1.0 - ndv, 0.0, 1.0), 3.0));
    let weight = clamp(edge_fade * dist_fade * hit_conf * rough_fade * fresnel * u.params.w, 0.0, 1.0);

    return vec4<f32>(min(refl_rgb, vec3<f32>(16.0)), weight);
}}
"#
    )
}

const SSR_BLUR_WGSL: &str = r#"
struct BlurUniform {
    texel: vec4<f32>, // xy = inv half size
};

@group(0) @binding(0) var<uniform> u: BlurUniform;
@group(0) @binding(1) var src_tex: texture_2d<f32>;
@group(0) @binding(2) var gbuf_tex: texture_2d<f32>;
@group(0) @binding(3) var lin_sampler: sampler;

struct VsOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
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
fn fs_main(in: VsOut) -> @location(0) vec4<f32> {
    let center_g = textureSampleLevel(gbuf_tex, lin_sampler, in.uv, 0.0);
    let center = textureSampleLevel(src_tex, lin_sampler, in.uv, 0.0);
    if (center_g.w <= 0.001) {
        return vec4<f32>(0.0, 0.0, 0.0, 0.0);
    }
    let rough = 1.0 - center_g.w;
    // 镜面级极低粗糙度表面（rough <= 0.09）直接输出锐利原像素倒影，粗糙面按粗糙度渐进柔化
    let spread = smoothstep(0.08, 0.42, rough) * 2.4;
    if (spread < 0.08) {
        return center;
    }
    let t = u.texel.xy * spread;

    let offsets = array<vec2<f32>, 8>(
        vec2<f32>( 1.0,  0.0),
        vec2<f32>(-1.0,  0.0),
        vec2<f32>( 0.0,  1.0),
        vec2<f32>( 0.0, -1.0),
        vec2<f32>( 0.72,  0.72),
        vec2<f32>(-0.72,  0.72),
        vec2<f32>( 0.72, -0.72),
        vec2<f32>(-0.72, -0.72),
    );

    var sum_rgb = center.rgb * center.a * 2.0;
    var sum_a = center.a * 2.0;
    var w_total = 2.0;

    for (var i = 0; i < 8; i = i + 1) {
        let suv = clamp(in.uv + offsets[i] * t, vec2<f32>(0.002), vec2<f32>(0.998));
        let sg = textureSampleLevel(gbuf_tex, lin_sampler, suv, 0.0);
        if (sg.w > 0.001 && dot(sg.xyz, center_g.xyz) > 0.88) {
            let sc = textureSampleLevel(src_tex, lin_sampler, suv, 0.0);
            sum_rgb += sc.rgb * sc.a;
            sum_a += sc.a;
            w_total += 1.0;
        }
    }

    let out_a = sum_a / max(w_total, 1e-4);
    let out_rgb = select(vec3<f32>(0.0), sum_rgb / max(sum_a, 1e-4), sum_a > 1e-4);
    return vec4<f32>(out_rgb, out_a);
}
"#;

struct SsrTargets {
    full_size: [u32; 2],
    half_size: [u32; 2],
    _gbuf_tex: wgpu::Texture,
    gbuf_view: wgpu::TextureView,
    _gbuf_depth: wgpu::Texture,
    gbuf_depth_view: wgpu::TextureView,
    _ssr_raw: wgpu::Texture,
    ssr_raw_view: wgpu::TextureView,
    _ssr_final: wgpu::Texture,
    ssr_final_view: wgpu::TextureView,
    raymarch_bg: wgpu::BindGroup,
    blur_bg: wgpu::BindGroup,
}

/// 懒分配屏幕空间反射管线与资源管理器
pub(crate) struct SsrResources {
    gbuf_pipe_cull: wgpu::RenderPipeline,
    gbuf_pipe_double: wgpu::RenderPipeline,
    gbuf_skinned_cull: wgpu::RenderPipeline,
    gbuf_skinned_double: wgpu::RenderPipeline,
    raymarch_bgl: wgpu::BindGroupLayout,
    raymarch_pipe: wgpu::RenderPipeline,
    raymarch_uniform: wgpu::Buffer,
    blur_bgl: wgpu::BindGroupLayout,
    blur_pipe: wgpu::RenderPipeline,
    blur_uniform: wgpu::Buffer,
    sampler: wgpu::Sampler,
    _dummy_tex: wgpu::Texture,
    dummy_view: wgpu::TextureView,
    targets: Option<SsrTargets>,
}

impl SsrResources {
    pub(crate) fn new(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        frame_bgl: &wgpu::BindGroupLayout,
        mat_bgl: &wgpu::BindGroupLayout,
        sample_count: u32,
    ) -> Self {
        let gbuf_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("scene3d.ssr_gbuf_shader"),
            source: wgpu::ShaderSource::Wgsl(ssr_gbuffer_shader_source().into()),
        });
        let gbuf_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("scene3d.ssr_gbuf_layout"),
            bind_group_layouts: &[Some(frame_bgl), Some(mat_bgl)],
            immediate_size: 0,
        });
        let make_gbuf = |cull: Option<wgpu::Face>, skinned: bool| {
            let static_bufs = [Some(vertex_layout()), Some(instance_layout())];
            let skinned_bufs = [Some(vertex_layout()), Some(instance_layout()), Some(skin_layout())];
            let buffers: &[Option<wgpu::VertexBufferLayout<'_>>] = if skinned { &skinned_bufs } else { &static_bufs };
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some("scene3d.ssr_gbuf_pipe"),
                layout: Some(&gbuf_layout),
                vertex: wgpu::VertexState {
                    module: &gbuf_shader,
                    entry_point: Some(if skinned { "vs_skinned" } else { "vs_main" }),
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                    buffers,
                },
                primitive: wgpu::PrimitiveState {
                    topology: wgpu::PrimitiveTopology::TriangleList,
                    front_face: wgpu::FrontFace::Ccw,
                    cull_mode: cull,
                    ..Default::default()
                },
                depth_stencil: Some(wgpu::DepthStencilState {
                    format: wgpu::TextureFormat::Depth32Float,
                    depth_write_enabled: Some(true),
                    depth_compare: Some(wgpu::CompareFunction::GreaterEqual),
                    stencil: wgpu::StencilState::default(),
                    bias: wgpu::DepthBiasState::default(),
                }),
                multisample: wgpu::MultisampleState::default(),
                fragment: Some(wgpu::FragmentState {
                    module: &gbuf_shader,
                    entry_point: Some("fs_main"),
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                    targets: &[Some(wgpu::ColorTargetState {
                        format: HDR_FORMAT,
                        blend: Some(wgpu::BlendState::REPLACE),
                        write_mask: wgpu::ColorWrites::ALL,
                    })],
                }),
                multiview_mask: None,
                cache: None,
            })
        };

        let gbuf_pipe_cull = make_gbuf(Some(wgpu::Face::Back), false);
        let gbuf_pipe_double = make_gbuf(None, false);
        let gbuf_skinned_cull = make_gbuf(Some(wgpu::Face::Back), true);
        let gbuf_skinned_double = make_gbuf(None, true);

        let multisampled = sample_count > 1;
        let raymarch_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("scene3d.ssr_raymarch_bgl"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: std::num::NonZeroU64::new(176),
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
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
                wgpu::BindGroupLayoutEntry {
                    binding: 3,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 4,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });

        let raymarch_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("scene3d.ssr_raymarch_shader"),
            source: wgpu::ShaderSource::Wgsl(ssr_raymarch_wgsl(multisampled).into()),
        });
        let raymarch_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("scene3d.ssr_raymarch_layout"),
            bind_group_layouts: &[Some(&raymarch_bgl)],
            immediate_size: 0,
        });
        let raymarch_pipe = make_fs_pipe(device, &raymarch_layout, &raymarch_shader, "scene3d.ssr_raymarch_pipe");
        let raymarch_uniform = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("scene3d.ssr_raymarch_ub"),
            size: 176,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        let blur_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("scene3d.ssr_blur_bgl"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: std::num::NonZeroU64::new(16),
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 3,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });
        let blur_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("scene3d.ssr_blur_shader"),
            source: wgpu::ShaderSource::Wgsl(SSR_BLUR_WGSL.into()),
        });
        let blur_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("scene3d.ssr_blur_layout"),
            bind_group_layouts: &[Some(&blur_bgl)],
            immediate_size: 0,
        });
        let blur_pipe = make_fs_pipe(device, &blur_layout, &blur_shader, "scene3d.ssr_blur_pipe");
        let blur_uniform = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("scene3d.ssr_blur_ub"),
            size: 16,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("scene3d.ssr_sampler"),
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });

        let dummy_tex = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("scene3d.ssr_dummy_black"),
            size: wgpu::Extent3d { width: 1, height: 1, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        queue.write_texture(
            dummy_tex.as_image_copy(),
            &[0u8, 0, 0, 0],
            wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(4), rows_per_image: Some(1) },
            wgpu::Extent3d { width: 1, height: 1, depth_or_array_layers: 1 },
        );
        let dummy_view = dummy_tex.create_view(&wgpu::TextureViewDescriptor::default());

        Self {
            gbuf_pipe_cull,
            gbuf_pipe_double,
            gbuf_skinned_cull,
            gbuf_skinned_double,
            raymarch_bgl,
            raymarch_pipe,
            raymarch_uniform,
            blur_bgl,
            blur_pipe,
            blur_uniform,
            sampler,
            _dummy_tex: dummy_tex,
            dummy_view,
            targets: None,
        }
    }

    pub(crate) fn final_view(&self) -> &wgpu::TextureView {
        match &self.targets {
            Some(t) => &t.ssr_final_view,
            None => &self.dummy_view,
        }
    }

    /// 懒分配或按窗口尺寸重建 SSR 半分辨率目标；若视图变化返回 `true` 提示重建 `tonemap_bg`
    pub(crate) fn ensure_targets(
        &mut self,
        device: &wgpu::Device,
        full_size: [u32; 2],
        hdr_view: &wgpu::TextureView,
        depth_view: &wgpu::TextureView,
        need_ssr: bool,
        force_rebind: bool,
    ) -> bool {
        if !need_ssr {
            return false;
        }
        let full_size = [full_size[0].max(1), full_size[1].max(1)];
        if !force_rebind && self.targets.as_ref().is_some_and(|t| t.full_size == full_size) {
            return false;
        }
        // 1600px 以内采用 1:1 原生分辨率输出镜面级清晰倒影，超高分屏按比例封顶保 120Hz
        let max_dim = full_size[0].max(full_size[1]);
        let half_size = if max_dim <= 1600 {
            full_size
        } else {
            let scale = 1600.0 / max_dim as f32;
            [
                ((full_size[0] as f32 * scale).round() as u32).max(1),
                ((full_size[1] as f32 * scale).round() as u32).max(1),
            ]
        };
        let make_hdr = |label| {
            let tex = device.create_texture(&wgpu::TextureDescriptor {
                label: Some(label),
                size: wgpu::Extent3d { width: half_size[0], height: half_size[1], depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: HDR_FORMAT,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
            });
            let view = tex.create_view(&wgpu::TextureViewDescriptor::default());
            (tex, view)
        };
        let (gbuf_tex, gbuf_view) = make_hdr("scene3d.ssr_gbuf");
        let (ssr_raw, ssr_raw_view) = make_hdr("scene3d.ssr_raw");
        let (ssr_final, ssr_final_view) = make_hdr("scene3d.ssr_final");
        let gbuf_depth = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("scene3d.ssr_gbuf_depth"),
            size: wgpu::Extent3d { width: half_size[0], height: half_size[1], depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Depth32Float,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
        });
        let gbuf_depth_view = gbuf_depth.create_view(&wgpu::TextureViewDescriptor::default());

        let raymarch_bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("scene3d.ssr_raymarch_bg"),
            layout: &self.raymarch_bgl,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: self.raymarch_uniform.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(&gbuf_view) },
                wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::TextureView(depth_view) },
                wgpu::BindGroupEntry { binding: 3, resource: wgpu::BindingResource::TextureView(hdr_view) },
                wgpu::BindGroupEntry { binding: 4, resource: wgpu::BindingResource::Sampler(&self.sampler) },
            ],
        });
        let blur_bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("scene3d.ssr_blur_bg"),
            layout: &self.blur_bgl,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: self.blur_uniform.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(&ssr_raw_view) },
                wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::TextureView(&gbuf_view) },
                wgpu::BindGroupEntry { binding: 3, resource: wgpu::BindingResource::Sampler(&self.sampler) },
            ],
        });

        self.targets = Some(SsrTargets {
            full_size,
            half_size,
            _gbuf_tex: gbuf_tex,
            gbuf_view,
            _gbuf_depth: gbuf_depth,
            gbuf_depth_view,
            _ssr_raw: ssr_raw,
            ssr_raw_view,
            _ssr_final: ssr_final,
            ssr_final_view,
            raymarch_bg,
            blur_bg,
        });
        true
    }

    pub(crate) fn encode(
        &self,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        frame_bg: &wgpu::BindGroup,
        instance_buf: &wgpu::Buffer,
        meshes: &HashMap<MeshId, GpuMesh>,
        materials: &HashMap<MaterialId, GpuMaterial>,
        node_morphs: &HashMap<NodeId, NodeMorphCache>,
        opaque_batches: &[DrawBatch],
        camera_pos: Vec3,
        view_proj: Mat4,
        inv_view_proj: Mat4,
        settings: SsrOptions,
        timer: &mut crate::renderer::gpu_timer::FramePassRecorder<'_>,
    ) {
        let Some(t) = &self.targets else { return };

        // Pass A: 半分辨率反射 G-Buffer（输出世界法线 + 表面光滑度，供粗糙度阈值过滤）
        {
            let ts = timer.render_pass_writes("后处理");
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("scene3d.ssr_gbuf_pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &t.gbuf_view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT), store: wgpu::StoreOp::Store },
                })],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: &t.gbuf_depth_view,
                    depth_ops: Some(wgpu::Operations { load: wgpu::LoadOp::Clear(0.0), store: wgpu::StoreOp::Store }),
                    stencil_ops: None,
                }),
                timestamp_writes: ts,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            if !opaque_batches.is_empty() {
                pass.set_bind_group(0, frame_bg, &[]);
                pass.set_vertex_buffer(1, instance_buf.slice(..));
                for b in opaque_batches {
                    let (Some(gm), Some(gmat)) = (meshes.get(&b.mesh), materials.get(&b.mat)) else { continue };
                    let vb = if b.has_morph {
                        node_morphs.get(&b.node).map_or(&gm.vertex_buf, |c| &c.vertex_buf)
                    } else {
                        &gm.vertex_buf
                    };
                    if b.skinned
                        && let Some(sbuf) = &gm.skin_buf
                    {
                        pass.set_pipeline(if b.double_sided { &self.gbuf_skinned_double } else { &self.gbuf_skinned_cull });
                        pass.set_bind_group(1, &gmat.bind_group, &[]);
                        pass.set_vertex_buffer(0, gm.vertices(vb));
                        pass.set_vertex_buffer(2, sbuf.slice(..));
                    } else {
                        pass.set_pipeline(if b.double_sided { &self.gbuf_pipe_double } else { &self.gbuf_pipe_cull });
                        pass.set_bind_group(1, &gmat.bind_group, &[]);
                        pass.set_vertex_buffer(0, gm.vertices(vb));
                    }
                    pass.set_index_buffer(gm.indices(), wgpu::IndexFormat::Uint32);
                    pass.draw_indexed(0..gm.index_count, 0, b.first_instance..(b.first_instance + b.instance_count));
                }
            }
        }

        // Pass B: 半分辨率 32 步 + 4 步二分精化屏幕空间光线步进
        let mut rm_bytes = Vec::with_capacity(176);
        view_proj.write_bytes(&mut rm_bytes);
        inv_view_proj.write_bytes(&mut rm_bytes);
        let fw = t.full_size[0] as f32;
        let fh = t.full_size[1] as f32;
        for f in [
            camera_pos.x,
            camera_pos.y,
            camera_pos.z,
            0.0,
            settings.max_distance,
            settings.thickness,
            settings.max_roughness,
            settings.intensity,
            fw,
            fh,
            1.0 / fw,
            1.0 / fh,
        ] {
            rm_bytes.extend_from_slice(&f.to_ne_bytes());
        }
        queue.write_buffer(&self.raymarch_uniform, 0, &rm_bytes);
        run_fs(encoder, &t.ssr_raw_view, &self.raymarch_pipe, &t.raymarch_bg, "scene3d.ssr_raymarch_pass", timer.render_pass_writes("后处理"));

        // Pass C: 9-tap 法线保边柔化滤波
        let mut blur_bytes = [0u8; 16];
        let ihw = 1.0 / t.half_size[0] as f32;
        let ihh = 1.0 / t.half_size[1] as f32;
        blur_bytes[0..4].copy_from_slice(&ihw.to_ne_bytes());
        blur_bytes[4..8].copy_from_slice(&ihh.to_ne_bytes());
        queue.write_buffer(&self.blur_uniform, 0, &blur_bytes);
        run_fs(encoder, &t.ssr_final_view, &self.blur_pipe, &t.blur_bg, "scene3d.ssr_blur_pass", timer.render_pass_writes("后处理"));
    }
}

fn make_fs_pipe(
    device: &wgpu::Device,
    layout: &wgpu::PipelineLayout,
    shader: &wgpu::ShaderModule,
    label: &str,
) -> wgpu::RenderPipeline {
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some(label),
        layout: Some(layout),
        vertex: wgpu::VertexState {
            module: shader,
            entry_point: Some("vs_main"),
            compilation_options: wgpu::PipelineCompilationOptions::default(),
            buffers: &[],
        },
        primitive: wgpu::PrimitiveState::default(),
        depth_stencil: None,
        multisample: wgpu::MultisampleState::default(),
        fragment: Some(wgpu::FragmentState {
            module: shader,
            entry_point: Some("fs_main"),
            compilation_options: wgpu::PipelineCompilationOptions::default(),
            targets: &[Some(wgpu::ColorTargetState {
                format: HDR_FORMAT,
                blend: Some(wgpu::BlendState::REPLACE),
                write_mask: wgpu::ColorWrites::ALL,
            })],
        }),
        multiview_mask: None,
        cache: None,
    })
}

fn run_fs(
    encoder: &mut wgpu::CommandEncoder,
    target: &wgpu::TextureView,
    pipe: &wgpu::RenderPipeline,
    bg: &wgpu::BindGroup,
    label: &str,
    timestamp_writes: Option<wgpu::RenderPassTimestampWrites<'_>>,
) {
    let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
        label: Some(label),
        color_attachments: &[Some(wgpu::RenderPassColorAttachment {
            view: target,
            depth_slice: None,
            resolve_target: None,
            ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT), store: wgpu::StoreOp::Store },
        })],
        depth_stencil_attachment: None,
        timestamp_writes,
        occlusion_query_set: None,
        multiview_mask: None,
    });
    pass.set_pipeline(pipe);
    pass.set_bind_group(0, bg, &[]);
    pass.draw(0..3, 0..1);
}
