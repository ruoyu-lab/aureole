//! 高阶后处理渲染管线：
//! - **5 级物理金字塔 HDR Bloom**（Karis 抗闪烁软膝盖阈值提取 → 4 级 13 抽头降采样 → 4 级 3×3 Tent 累加升采样）；
//! - **半分辨率边缘保持 SSAO**（直读 Reversed-Z 深度缓冲、自动适配 4× MSAA 与 1× 采样、12 样本旋转半球遮蔽 + 可分离双边保边模糊）。

use aureole::gpu::wgpu;

use crate::light::{BloomOptions, SsaoOptions};
use crate::math::Mat4;
use crate::renderer::grid::HDR_FORMAT;

const BLOOM_MIPS: usize = 5;

const BLOOM_WGSL: &str = r#"
struct BloomUniform {
    texel_size: vec2<f32>,
    threshold: f32,
    soft_knee: f32,
    radius: f32,
    _pad0: f32,
    _pad1: f32,
    _pad2: f32,
};

@group(0) @binding(0) var<uniform> u: BloomUniform;
@group(0) @binding(1) var src_tex: texture_2d<f32>;
@group(0) @binding(2) var src_sampler: sampler;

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

fn luma(c: vec3<f32>) -> f32 {
    return dot(c, vec3<f32>(0.2126, 0.7152, 0.0722));
}

fn karis_weight(c: vec3<f32>) -> f32 {
    return 1.0 / (1.0 + luma(c));
}

fn soft_threshold(c: vec3<f32>, threshold: f32, knee_factor: f32) -> vec3<f32> {
    let br = max(max(c.r, c.g), c.b);
    let knee = max(threshold * knee_factor, 1e-4);
    var soft = br - threshold + knee;
    soft = clamp(soft, 0.0, 2.0 * knee);
    soft = (soft * soft) / (4.0 * knee + 1e-5);
    let contrib = max(soft, br - threshold) / max(br, 1e-5);
    return c * max(contrib, 0.0);
}

@fragment
fn fs_prefilter(in: VsOut) -> @location(0) vec4<f32> {
    let d = u.texel_size * 0.5;
    let c0 = max(textureSampleLevel(src_tex, src_sampler, in.uv + vec2<f32>(-d.x, -d.y), 0.0).rgb, vec3<f32>(0.0));
    let c1 = max(textureSampleLevel(src_tex, src_sampler, in.uv + vec2<f32>( d.x, -d.y), 0.0).rgb, vec3<f32>(0.0));
    let c2 = max(textureSampleLevel(src_tex, src_sampler, in.uv + vec2<f32>(-d.x,  d.y), 0.0).rgb, vec3<f32>(0.0));
    let c3 = max(textureSampleLevel(src_tex, src_sampler, in.uv + vec2<f32>( d.x,  d.y), 0.0).rgb, vec3<f32>(0.0));

    let s0 = soft_threshold(c0, u.threshold, u.soft_knee);
    let s1 = soft_threshold(c1, u.threshold, u.soft_knee);
    let s2 = soft_threshold(c2, u.threshold, u.soft_knee);
    let s3 = soft_threshold(c3, u.threshold, u.soft_knee);

    let w0 = karis_weight(s0);
    let w1 = karis_weight(s1);
    let w2 = karis_weight(s2);
    let w3 = karis_weight(s3);
    let sum = (s0 * w0 + s1 * w1 + s2 * w2 + s3 * w3) / max(w0 + w1 + w2 + w3, 1e-5);
    return vec4<f32>(min(sum, vec3<f32>(32.0)), 1.0);
}

// 13 抽头高质量抗闪烁降采样
@fragment
fn fs_downsample(in: VsOut) -> @location(0) vec4<f32> {
    let t = u.texel_size;
    let a = textureSampleLevel(src_tex, src_sampler, in.uv + vec2<f32>(-2.0 * t.x,  2.0 * t.y), 0.0).rgb;
    let b = textureSampleLevel(src_tex, src_sampler, in.uv + vec2<f32>( 0.0,        2.0 * t.y), 0.0).rgb;
    let c = textureSampleLevel(src_tex, src_sampler, in.uv + vec2<f32>( 2.0 * t.x,  2.0 * t.y), 0.0).rgb;
    let d = textureSampleLevel(src_tex, src_sampler, in.uv + vec2<f32>(-2.0 * t.x,  0.0      ), 0.0).rgb;
    let e = textureSampleLevel(src_tex, src_sampler, in.uv,                                     0.0).rgb;
    let f = textureSampleLevel(src_tex, src_sampler, in.uv + vec2<f32>( 2.0 * t.x,  0.0      ), 0.0).rgb;
    let g = textureSampleLevel(src_tex, src_sampler, in.uv + vec2<f32>(-2.0 * t.x, -2.0 * t.y), 0.0).rgb;
    let h = textureSampleLevel(src_tex, src_sampler, in.uv + vec2<f32>( 0.0,       -2.0 * t.y), 0.0).rgb;
    let i = textureSampleLevel(src_tex, src_sampler, in.uv + vec2<f32>( 2.0 * t.x, -2.0 * t.y), 0.0).rgb;

    let j = textureSampleLevel(src_tex, src_sampler, in.uv + vec2<f32>(-t.x,  t.y), 0.0).rgb;
    let k = textureSampleLevel(src_tex, src_sampler, in.uv + vec2<f32>( t.x,  t.y), 0.0).rgb;
    let l = textureSampleLevel(src_tex, src_sampler, in.uv + vec2<f32>(-t.x, -t.y), 0.0).rgb;
    let m = textureSampleLevel(src_tex, src_sampler, in.uv + vec2<f32>( t.x, -t.y), 0.0).rgb;

    var res = e * 0.125;
    res += (a + c + g + i) * 0.03125;
    res += (b + d + f + h) * 0.0625;
    res += (j + k + l + m) * 0.125;
    return vec4<f32>(max(res, vec3<f32>(0.0)), 1.0);
}

// 3×3 Tent 柔化升采样（经硬件加法混合累加到上一级）
@fragment
fn fs_upsample(in: VsOut) -> @location(0) vec4<f32> {
    let t = u.texel_size * u.radius;
    let a = textureSampleLevel(src_tex, src_sampler, in.uv + vec2<f32>(-t.x,  t.y), 0.0).rgb;
    let b = textureSampleLevel(src_tex, src_sampler, in.uv + vec2<f32>( 0.0,  t.y), 0.0).rgb;
    let c = textureSampleLevel(src_tex, src_sampler, in.uv + vec2<f32>( t.x,  t.y), 0.0).rgb;
    let d = textureSampleLevel(src_tex, src_sampler, in.uv + vec2<f32>(-t.x,  0.0), 0.0).rgb;
    let e = textureSampleLevel(src_tex, src_sampler, in.uv,                         0.0).rgb;
    let f = textureSampleLevel(src_tex, src_sampler, in.uv + vec2<f32>( t.x,  0.0), 0.0).rgb;
    let g = textureSampleLevel(src_tex, src_sampler, in.uv + vec2<f32>(-t.x, -t.y), 0.0).rgb;
    let h = textureSampleLevel(src_tex, src_sampler, in.uv + vec2<f32>( 0.0, -t.y), 0.0).rgb;
    let i = textureSampleLevel(src_tex, src_sampler, in.uv + vec2<f32>( t.x, -t.y), 0.0).rgb;

    let res = (a + c + g + i) + (b + d + f + h) * 2.0 + e * 4.0;
    return vec4<f32>(res * (1.0 / 16.0), 1.0);
}
"#;

fn ssao_raw_wgsl(multisampled: bool) -> String {
    let (depth_decl, load_fn) = if multisampled {
        (
            "@group(0) @binding(1) var depth_tex: texture_depth_multisampled_2d;",
            "fn load_depth_full(p: vec2<i32>, dims: vec2<i32>) -> f32 {\n    let c = clamp(p, vec2<i32>(0), dims - vec2<i32>(1));\n    return textureLoad(depth_tex, c, 0);\n}",
        )
    } else {
        (
            "@group(0) @binding(1) var depth_tex: texture_depth_2d;",
            "fn load_depth_full(p: vec2<i32>, dims: vec2<i32>) -> f32 {\n    let c = clamp(p, vec2<i32>(0), dims - vec2<i32>(1));\n    return textureLoad(depth_tex, c, 0);\n}",
        )
    };
    format!(
        r#"
struct SsaoUniform {{
    view_proj: mat4x4<f32>,
    inv_view_proj: mat4x4<f32>,
    params: vec4<f32>, // x = radius, y = bias, z = full_w, w = full_h
}};

@group(0) @binding(0) var<uniform> u: SsaoUniform;
{depth_decl}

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

fn hash12(p: vec2<f32>) -> f32 {{
    var p3 = fract(vec3<f32>(p.xyx) * 0.1031);
    p3 += dot(p3, p3.yzx + 33.33);
    return fract((p3.x + p3.y) * p3.z);
}}

@fragment
fn fs_main(in: VsOut) -> @location(0) vec4<f32> {{
    let full_dims = vec2<i32>(i32(u.params.z), i32(u.params.w));
    let full_xy = vec2<i32>(in.uv * vec2<f32>(u.params.z, u.params.w));
    let d0 = load_depth_full(full_xy, full_dims);
    // 天空或无几何体区域（Reversed-Z 深度 0）直接返回完全无遮蔽
    if (d0 <= 1e-5) {{
        return vec4<f32>(1.0, 0.0, 0.0, 1.0);
    }}

    let p0 = reconstruct_world(in.uv, d0);
    let inv_full = vec2<f32>(1.0 / u.params.z, 1.0 / u.params.w);

    // 选深度梯度较小侧重建世界法线，消除轮廓边缘黑晕
    let dx_r = load_depth_full(full_xy + vec2<i32>(1, 0), full_dims);
    let dx_l = load_depth_full(full_xy + vec2<i32>(-1, 0), full_dims);
    let dy_d = load_depth_full(full_xy + vec2<i32>(0, 1), full_dims);
    let dy_u = load_depth_full(full_xy + vec2<i32>(0, -1), full_dims);

    let px = select(
        reconstruct_world(in.uv + vec2<f32>(inv_full.x, 0.0), dx_r) - p0,
        p0 - reconstruct_world(in.uv - vec2<f32>(inv_full.x, 0.0), dx_l),
        abs(dx_l - d0) < abs(dx_r - d0) && dx_l > 1e-5,
    );
    let py = select(
        p0 - reconstruct_world(in.uv + vec2<f32>(0.0, inv_full.y), dy_d),
        reconstruct_world(in.uv - vec2<f32>(0.0, inv_full.y), dy_u) - p0,
        abs(dy_u - d0) < abs(dy_d - d0) && dy_u > 1e-5,
    );

    let n_raw = cross(px, py);
    let n_len = length(n_raw);
    if (n_len < 1e-6) {{
        return vec4<f32>(1.0, d0, 0.0, 1.0);
    }}
    let n = n_raw / n_len;

    // 构造切线基底并按像素哈希随机旋转，消除带状伪影
    let angle = hash12(floor(in.pos.xy)) * 6.2831853;
    let helper = select(vec3<f32>(0.0, 1.0, 0.0), vec3<f32>(1.0, 0.0, 0.0), abs(n.y) > 0.92);
    let t0 = normalize(cross(helper, n));
    let b0 = cross(n, t0);
    let ca = cos(angle);
    let sa = sin(angle);
    let t = t0 * ca + b0 * sa;
    let b = -t0 * sa + b0 * ca;

    // 12 个分布均衡的余弦加权半球样本
    let kernel = array<vec3<f32>, 12>(
        vec3<f32>( 0.14,  0.09, 0.18),
        vec3<f32>(-0.22,  0.17, 0.24),
        vec3<f32>( 0.08, -0.30, 0.22),
        vec3<f32>(-0.34, -0.18, 0.30),
        vec3<f32>( 0.42,  0.22, 0.26),
        vec3<f32>(-0.14,  0.48, 0.34),
        vec3<f32>( 0.32, -0.45, 0.36),
        vec3<f32>(-0.56,  0.12, 0.42),
        vec3<f32>( 0.58, -0.22, 0.46),
        vec3<f32>(-0.28, -0.60, 0.50),
        vec3<f32>( 0.18,  0.72, 0.54),
        vec3<f32>(-0.46,  0.54, 0.62),
    );

    let radius = max(u.params.x, 0.05);
    let bias = max(u.params.y, 0.002);
    var occlusion = 0.0;

    for (var i = 0; i < 12; i = i + 1) {{
        let k = kernel[i];
        let sample_w = p0 + (t * k.x + b * k.y + n * k.z) * radius;
        let clip = u.view_proj * vec4<f32>(sample_w, 1.0);
        if (clip.w <= 1e-5) {{
            continue;
        }}
        let ndc = clip.xyz / clip.w;
        let suv = vec2<f32>(ndc.x * 0.5 + 0.5, 0.5 - ndc.y * 0.5);
        if (suv.x <= 0.002 || suv.x >= 0.998 || suv.y <= 0.002 || suv.y >= 0.998) {{
            continue;
        }}
        let sxy = vec2<i32>(suv * vec2<f32>(u.params.z, u.params.w));
        let sd = load_depth_full(sxy, full_dims);
        if (sd <= 1e-5) {{
            continue;
        }}
        // Reversed-Z 中深度更大表示更靠近相机（遮挡物在样本前方）
        if (sd > ndc.z) {{
            let occ_w = reconstruct_world(suv, sd);
            let dist = length(occ_w - p0);
            let plane_dist = dot(occ_w - p0, n);
            if (plane_dist > bias && dist < radius * 1.45) {{
                let range_check = smoothstep(radius * 1.45, radius * 0.25, dist);
                occlusion += range_check;
            }}
        }}
    }}

    let ao = clamp(1.0 - (occlusion / 12.0), 0.0, 1.0);
    // R 存原始 AO，G 存 Reversed-Z 深度供双边保边模糊校验边缘
    return vec4<f32>(ao, d0, 0.0, 1.0);
}}
"#
    )
}

const SSAO_BLUR_WGSL: &str = r#"
struct BlurUniform {
    dir_texel: vec2<f32>,
    _pad0: f32,
    _pad1: f32,
};

@group(0) @binding(0) var<uniform> u: BlurUniform;
@group(0) @binding(1) var src_tex: texture_2d<f32>;
@group(0) @binding(2) var src_sampler: sampler;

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
    let center = textureSampleLevel(src_tex, src_sampler, in.uv, 0.0);
    let c_depth = center.g;
    if (c_depth <= 1e-5) {
        return vec4<f32>(1.0, 0.0, 0.0, 1.0);
    }

    let weights = array<f32, 4>(0.2941, 0.2353, 0.1176, 0.0392);
    var sum = center.r * weights[0];
    var total_w = weights[0];

    for (var i = 1; i <= 3; i = i + 1) {
        let off = u.dir_texel * f32(i);
        let sp = textureSampleLevel(src_tex, src_sampler, in.uv + off, 0.0);
        let sm = textureSampleLevel(src_tex, src_sampler, in.uv - off, 0.0);

        let dp = abs(sp.g - c_depth) / max(c_depth, 1e-4);
        let dm = abs(sm.g - c_depth) / max(c_depth, 1e-4);
        let wp = weights[i] * exp(-dp * dp * 140.0) * select(0.0, 1.0, sp.g > 1e-5);
        let wm = weights[i] * exp(-dm * dm * 140.0) * select(0.0, 1.0, sm.g > 1e-5);

        sum += sp.r * wp + sm.r * wm;
        total_w += wp + wm;
    }

    return vec4<f32>(sum / max(total_w, 1e-4), c_depth, 0.0, 1.0);
}
"#;

struct BloomMip {
    size: [u32; 2],
    _tex: wgpu::Texture,
    view: wgpu::TextureView,
    down_uniform: wgpu::Buffer,
    down_bg: wgpu::BindGroup,
    up_uniform: wgpu::Buffer,
    up_bg: wgpu::BindGroup,
}

pub(crate) struct PostTargets {
    size: [u32; 2],
    bloom_mips: Vec<BloomMip>,
    prefilter_uniform: wgpu::Buffer,
    prefilter_bg: wgpu::BindGroup,
    _ssao_raw: wgpu::Texture,
    ssao_raw_view: wgpu::TextureView,
    _ssao_tmp: wgpu::Texture,
    ssao_tmp_view: wgpu::TextureView,
    _ssao_final: wgpu::Texture,
    ssao_final_view: wgpu::TextureView,
    ssao_raw_bg: wgpu::BindGroup,
    ssao_blur_h_bg: wgpu::BindGroup,
    ssao_blur_v_bg: wgpu::BindGroup,
}

impl PostTargets {
    pub(crate) fn bloom_view(&self) -> &wgpu::TextureView {
        &self.bloom_mips[0].view
    }

    pub(crate) fn ssao_view(&self) -> &wgpu::TextureView {
        &self.ssao_final_view
    }
}

/// 管理 Bloom 金字塔与半分辨率边缘保持 SSAO 的共享管线与缓冲
pub(crate) struct PostPipelines {
    bloom_bgl: wgpu::BindGroupLayout,
    bloom_sampler: wgpu::Sampler,
    prefilter_pipe: wgpu::RenderPipeline,
    downsample_pipe: wgpu::RenderPipeline,
    upsample_pipe: wgpu::RenderPipeline,
    ssao_raw_bgl: wgpu::BindGroupLayout,
    ssao_raw_pipe: wgpu::RenderPipeline,
    ssao_raw_uniform: wgpu::Buffer,
    ssao_blur_bgl: wgpu::BindGroupLayout,
    ssao_blur_pipe: wgpu::RenderPipeline,
    ssao_blur_h_uniform: wgpu::Buffer,
    ssao_blur_v_uniform: wgpu::Buffer,
}

impl PostPipelines {
    pub(crate) fn new(device: &wgpu::Device, sample_count: u32) -> Self {
        let bloom_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("scene3d.bloom_bgl"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: std::num::NonZeroU64::new(32),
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
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });

        let bloom_sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("scene3d.post_sampler"),
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });

        let bloom_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("scene3d.bloom_shader"),
            source: wgpu::ShaderSource::Wgsl(BLOOM_WGSL.into()),
        });
        let bloom_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("scene3d.bloom_layout"),
            bind_group_layouts: &[Some(&bloom_bgl)],
            immediate_size: 0,
        });

        let additive = wgpu::BlendState {
            color: wgpu::BlendComponent {
                src_factor: wgpu::BlendFactor::One,
                dst_factor: wgpu::BlendFactor::One,
                operation: wgpu::BlendOperation::Add,
            },
            alpha: wgpu::BlendComponent::REPLACE,
        };

        let prefilter_pipe = make_fullscreen_pipe(device, &bloom_layout, &bloom_shader, "fs_prefilter", HDR_FORMAT, wgpu::BlendState::REPLACE);
        let downsample_pipe = make_fullscreen_pipe(device, &bloom_layout, &bloom_shader, "fs_downsample", HDR_FORMAT, wgpu::BlendState::REPLACE);
        let upsample_pipe = make_fullscreen_pipe(device, &bloom_layout, &bloom_shader, "fs_upsample", HDR_FORMAT, additive);

        // SSAO 原始采样管线（自动适配 MSAA 深度与单采样深度）
        let multisampled = sample_count > 1;
        let ssao_raw_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("scene3d.ssao_raw_bgl"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: std::num::NonZeroU64::new(144),
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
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
        let ssao_raw_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("scene3d.ssao_raw_shader"),
            source: wgpu::ShaderSource::Wgsl(ssao_raw_wgsl(multisampled).into()),
        });
        let ssao_raw_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("scene3d.ssao_raw_layout"),
            bind_group_layouts: &[Some(&ssao_raw_bgl)],
            immediate_size: 0,
        });
        let ssao_raw_pipe = make_fullscreen_pipe(
            device,
            &ssao_raw_layout,
            &ssao_raw_shader,
            "fs_main",
            wgpu::TextureFormat::Rgba16Float,
            wgpu::BlendState::REPLACE,
        );
        let ssao_raw_uniform = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("scene3d.ssao_raw_ub"),
            size: 144,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        // SSAO 可分离双边保边模糊管线
        let ssao_blur_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("scene3d.ssao_blur_bgl"),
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
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });
        let ssao_blur_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("scene3d.ssao_blur_shader"),
            source: wgpu::ShaderSource::Wgsl(SSAO_BLUR_WGSL.into()),
        });
        let ssao_blur_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("scene3d.ssao_blur_layout"),
            bind_group_layouts: &[Some(&ssao_blur_bgl)],
            immediate_size: 0,
        });
        let ssao_blur_pipe = make_fullscreen_pipe(
            device,
            &ssao_blur_layout,
            &ssao_blur_shader,
            "fs_main",
            wgpu::TextureFormat::Rgba16Float,
            wgpu::BlendState::REPLACE,
        );
        let ssao_blur_h_uniform = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("scene3d.ssao_blur_h_ub"),
            size: 16,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let ssao_blur_v_uniform = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("scene3d.ssao_blur_v_ub"),
            size: 16,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        Self {
            bloom_bgl,
            bloom_sampler,
            prefilter_pipe,
            downsample_pipe,
            upsample_pipe,
            ssao_raw_bgl,
            ssao_raw_pipe,
            ssao_raw_uniform,
            ssao_blur_bgl,
            ssao_blur_pipe,
            ssao_blur_h_uniform,
            ssao_blur_v_uniform,
        }
    }

    pub(crate) fn create_targets(
        &self,
        device: &wgpu::Device,
        size: [u32; 2],
        hdr_resolved_view: &wgpu::TextureView,
        depth_view: &wgpu::TextureView,
    ) -> PostTargets {
        let mut mw = (size[0] / 2).max(1);
        let mut mh = (size[1] / 2).max(1);

        let mut raw_mips: Vec<([u32; 2], wgpu::Texture, wgpu::TextureView)> = Vec::with_capacity(BLOOM_MIPS);
        for _ in 0..BLOOM_MIPS {
            let tex = device.create_texture(&wgpu::TextureDescriptor {
                label: Some("scene3d.bloom_mip"),
                size: wgpu::Extent3d { width: mw, height: mh, depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: HDR_FORMAT,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
            });
            let view = tex.create_view(&wgpu::TextureViewDescriptor::default());
            raw_mips.push(([mw, mh], tex, view));
            mw = (mw / 2).max(1);
            mh = (mh / 2).max(1);
        }

        let prefilter_uniform = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("scene3d.bloom_prefilter_ub"),
            size: 32,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let prefilter_bg = self.make_bloom_bg(device, &prefilter_uniform, hdr_resolved_view);

        let mut bloom_mips = Vec::with_capacity(BLOOM_MIPS);
        for i in 0..BLOOM_MIPS {
            let down_uniform = device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("scene3d.bloom_down_ub"),
                size: 32,
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            let up_uniform = device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("scene3d.bloom_up_ub"),
                size: 32,
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            let src_down = if i == 0 { hdr_resolved_view } else { &raw_mips[i - 1].2 };
            let src_up = if i + 1 < BLOOM_MIPS { &raw_mips[i + 1].2 } else { &raw_mips[i].2 };
            let down_bg = self.make_bloom_bg(device, &down_uniform, src_down);
            let up_bg = self.make_bloom_bg(device, &up_uniform, src_up);
            bloom_mips.push((raw_mips[i].0, down_uniform, down_bg, up_uniform, up_bg));
        }
        let bloom_mips: Vec<BloomMip> = raw_mips
            .into_iter()
            .zip(bloom_mips)
            .map(|((sz, tex, view), (_, down_uniform, down_bg, up_uniform, up_bg))| BloomMip {
                size: sz,
                _tex: tex,
                view,
                down_uniform,
                down_bg,
                up_uniform,
                up_bg,
            })
            .collect();

        // 半分辨率 SSAO 缓冲（Rgba16Float 保留全精度 Reversed-Z 深度用于双边保边模糊）
        let half = [(size[0] / 2).max(1), (size[1] / 2).max(1)];
        let make_ssao_tex = |label| {
            let tex = device.create_texture(&wgpu::TextureDescriptor {
                label: Some(label),
                size: wgpu::Extent3d { width: half[0], height: half[1], depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Rgba16Float,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
            });
            let view = tex.create_view(&wgpu::TextureViewDescriptor::default());
            (tex, view)
        };
        let (ssao_raw, ssao_raw_view) = make_ssao_tex("scene3d.ssao_raw");
        let (ssao_tmp, ssao_tmp_view) = make_ssao_tex("scene3d.ssao_tmp");
        let (ssao_final, ssao_final_view) = make_ssao_tex("scene3d.ssao_final");

        let ssao_raw_bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("scene3d.ssao_raw_bg"),
            layout: &self.ssao_raw_bgl,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: self.ssao_raw_uniform.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(depth_view) },
            ],
        });
        let ssao_blur_h_bg = self.make_ssao_blur_bg(device, &self.ssao_blur_h_uniform, &ssao_raw_view);
        let ssao_blur_v_bg = self.make_ssao_blur_bg(device, &self.ssao_blur_v_uniform, &ssao_tmp_view);

        PostTargets {
            size,
            bloom_mips,
            prefilter_uniform,
            prefilter_bg,
            _ssao_raw: ssao_raw,
            ssao_raw_view,
            _ssao_tmp: ssao_tmp,
            ssao_tmp_view,
            _ssao_final: ssao_final,
            ssao_final_view,
            ssao_raw_bg,
            ssao_blur_h_bg,
            ssao_blur_v_bg,
        }
    }

    /// 编码 5 级物理金字塔 HDR Bloom 通道
    pub(crate) fn encode_bloom(
        &self,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        targets: &PostTargets,
        settings: BloomOptions,
        timer: &mut crate::renderer::gpu_timer::FramePassRecorder<'_>,
    ) {
        if !settings.enabled || settings.intensity <= 1e-4 {
            return;
        }
        // 1. Prefilter: hdr_resolved -> mip[0]
        write_bloom_uniform(
            queue,
            &targets.prefilter_uniform,
            [1.0 / targets.size[0].max(1) as f32, 1.0 / targets.size[1].max(1) as f32],
            settings.threshold.max(0.0),
            settings.soft_knee.clamp(0.0, 1.0),
            1.0,
        );
        run_fs_pass(
            encoder,
            &targets.bloom_mips[0].view,
            wgpu::LoadOp::Clear(wgpu::Color::BLACK),
            &self.prefilter_pipe,
            &targets.prefilter_bg,
            timer.render_pass_writes("后处理"),
        );

        // 2. Downsample: mip[i-1] -> mip[i]
        for i in 1..BLOOM_MIPS {
            let prev_sz = targets.bloom_mips[i - 1].size;
            write_bloom_uniform(
                queue,
                &targets.bloom_mips[i].down_uniform,
                [1.0 / prev_sz[0].max(1) as f32, 1.0 / prev_sz[1].max(1) as f32],
                0.0,
                0.0,
                1.0,
            );
            run_fs_pass(
                encoder,
                &targets.bloom_mips[i].view,
                wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                &self.downsample_pipe,
                &targets.bloom_mips[i].down_bg,
                timer.render_pass_writes("后处理"),
            );
        }

        // 3. Additive Upsample: mip[i+1] -> mip[i]
        for i in (0..BLOOM_MIPS - 1).rev() {
            let lower_sz = targets.bloom_mips[i + 1].size;
            write_bloom_uniform(
                queue,
                &targets.bloom_mips[i].up_uniform,
                [1.0 / lower_sz[0].max(1) as f32, 1.0 / lower_sz[1].max(1) as f32],
                0.0,
                0.0,
                1.0,
            );
            run_fs_pass(
                encoder,
                &targets.bloom_mips[i].view,
                wgpu::LoadOp::Load,
                &self.upsample_pipe,
                &targets.bloom_mips[i].up_bg,
                timer.render_pass_writes("后处理"),
            );
        }
    }

    /// 编码半分辨率边缘保持 SSAO 通道（原始半球采样 + 水平/垂直双边保边模糊）
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn encode_ssao(
        &self,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        targets: &PostTargets,
        view_proj: Mat4,
        inv_view_proj: Mat4,
        settings: SsaoOptions,
        timer: &mut crate::renderer::gpu_timer::FramePassRecorder<'_>,
    ) {
        if !settings.enabled || settings.intensity <= 1e-4 {
            return;
        }
        let mut raw_bytes = Vec::with_capacity(144);
        view_proj.write_bytes(&mut raw_bytes);
        inv_view_proj.write_bytes(&mut raw_bytes);
        for f in [settings.radius, settings.bias, targets.size[0].max(1) as f32, targets.size[1].max(1) as f32] {
            raw_bytes.extend_from_slice(&f.to_ne_bytes());
        }
        queue.write_buffer(&self.ssao_raw_uniform, 0, &raw_bytes);

        let hw = (targets.size[0] / 2).max(1) as f32;
        let hh = (targets.size[1] / 2).max(1) as f32;
        let mut h_bytes = [0u8; 16];
        h_bytes[0..4].copy_from_slice(&(1.0 / hw).to_ne_bytes());
        queue.write_buffer(&self.ssao_blur_h_uniform, 0, &h_bytes);

        let mut v_bytes = [0u8; 16];
        v_bytes[4..8].copy_from_slice(&(1.0 / hh).to_ne_bytes());
        queue.write_buffer(&self.ssao_blur_v_uniform, 0, &v_bytes);

        run_fs_pass(
            encoder,
            &targets.ssao_raw_view,
            wgpu::LoadOp::Clear(wgpu::Color::WHITE),
            &self.ssao_raw_pipe,
            &targets.ssao_raw_bg,
            timer.render_pass_writes("后处理"),
        );
        run_fs_pass(
            encoder,
            &targets.ssao_tmp_view,
            wgpu::LoadOp::Clear(wgpu::Color::WHITE),
            &self.ssao_blur_pipe,
            &targets.ssao_blur_h_bg,
            timer.render_pass_writes("后处理"),
        );
        run_fs_pass(
            encoder,
            &targets.ssao_final_view,
            wgpu::LoadOp::Clear(wgpu::Color::WHITE),
            &self.ssao_blur_pipe,
            &targets.ssao_blur_v_bg,
            timer.render_pass_writes("后处理"),
        );
    }

    fn make_bloom_bg(&self, device: &wgpu::Device, uniform: &wgpu::Buffer, src: &wgpu::TextureView) -> wgpu::BindGroup {
        device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("scene3d.bloom_bg"),
            layout: &self.bloom_bgl,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: uniform.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(src) },
                wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::Sampler(&self.bloom_sampler) },
            ],
        })
    }

    fn make_ssao_blur_bg(&self, device: &wgpu::Device, uniform: &wgpu::Buffer, src: &wgpu::TextureView) -> wgpu::BindGroup {
        device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("scene3d.ssao_blur_bg"),
            layout: &self.ssao_blur_bgl,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: uniform.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(src) },
                wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::Sampler(&self.bloom_sampler) },
            ],
        })
    }
}

fn write_bloom_uniform(queue: &wgpu::Queue, buf: &wgpu::Buffer, texel: [f32; 2], threshold: f32, soft_knee: f32, radius: f32) {
    let mut out = [0u8; 32];
    let vals = [texel[0], texel[1], threshold, soft_knee, radius, 0.0, 0.0, 0.0];
    for (i, f) in vals.into_iter().enumerate() {
        out[i * 4..(i + 1) * 4].copy_from_slice(&f.to_ne_bytes());
    }
    queue.write_buffer(buf, 0, &out);
}

fn run_fs_pass(
    encoder: &mut wgpu::CommandEncoder,
    target: &wgpu::TextureView,
    load: wgpu::LoadOp<wgpu::Color>,
    pipeline: &wgpu::RenderPipeline,
    bg: &wgpu::BindGroup,
    timestamp_writes: Option<wgpu::RenderPassTimestampWrites<'_>>,
) {
    let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
        label: Some("scene3d.post_pass"),
        color_attachments: &[Some(wgpu::RenderPassColorAttachment {
            view: target,
            depth_slice: None,
            resolve_target: None,
            ops: wgpu::Operations { load, store: wgpu::StoreOp::Store },
        })],
        depth_stencil_attachment: None,
        timestamp_writes,
        occlusion_query_set: None,
        multiview_mask: None,
    });
    pass.set_pipeline(pipeline);
    pass.set_bind_group(0, bg, &[]);
    pass.draw(0..3, 0..1);
}

fn make_fullscreen_pipe(
    device: &wgpu::Device,
    layout: &wgpu::PipelineLayout,
    shader: &wgpu::ShaderModule,
    fs_entry: &str,
    format: wgpu::TextureFormat,
    blend: wgpu::BlendState,
) -> wgpu::RenderPipeline {
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("scene3d.post_pipe"),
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
            entry_point: Some(fs_entry),
            compilation_options: wgpu::PipelineCompilationOptions::default(),
            targets: &[Some(wgpu::ColorTargetState { format, blend: Some(blend), write_mask: wgpu::ColorWrites::ALL })],
        }),
        multiview_mask: None,
        cache: None,
    })
}
