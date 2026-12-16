//! 路径追踪显示前边缘感知降噪与可扩展 [`Denoiser`] 接口。
//!
//! - 内置默认降噪器 [`AtrousDenoiser`]：
//!   1. 按首次命中的反照率对累积平均颜色做去纹理（`color / max(albedo, 0.02)`；背景/全局雾像素直接保留原色），
//!      由累积的 Welford 亮度一阶/二阶矩与每像素实际样本数算出均值方差与相对标准误差
//!      `rse = sqrt(方差 / 样本数) / max(均值, 0.005)`（极低样本 `< 4` 时混入 3×3 空间邻域方差）；
//!   2. 执行 5 轮步长 `1, 2, 4, 8, 16` 的 5×5 B3 样条 À-Trous 小波滤波：命中几何体的像素综合世界法线、
//!      带深度梯度的线性深度与方差归一化亮度停边，存在散射噪点的背景/全局雾像素按同侧亮度停边过滤；
//!   3. 末轮将滤波结果乘回反照率后，对每像素相对标准误差做 5×5 同侧边缘感知空间平滑，再按阈值平滑映射为
//!      混合系数 `smoothstep(threshold, max(threshold * 4.0, 0.01), smooth_rse)` 与原始颜色混合写入 `output_view`：
//!      已经收敛的像素几乎不动，仍在收敛中的噪点区域无论样本数多少都保持降噪，且绝不改动累积缓冲。
//! - 应用可通过 [`crate::PathTraceOptions::denoiser`] 替换为自定义 [`Denoiser`] 实现（例如接入外部降噪库）。

use std::num::NonZeroU64;

use aureole::gpu::wgpu;

use crate::renderer::grid::HDR_FORMAT;

const DENOISE_PARAM_SIZE: u64 = 32;
const ATROUS_STEPS: [u32; 5] = [1, 2, 4, 8, 16];

/// 传给 [`Denoiser::denoise`] 的当帧降噪上下文。
///
/// 所有输入与输出纹理尺寸均为 `size`：
/// - `color_view`：`Rgba16Float`，当前累积平均后的线性 HDR 颜色（预乘 alpha），带 `COPY_SRC` 便于外部降噪库回读；
/// - `normal_view`：`Rgba16Float`，首次命中的世界空间单位法线（`rgb`），`a >= 0.5` 表示命中几何体；
/// - `depth_view`：`R32Float`，首次命中的线性视图深度（正值，世界单位；`0.0` 表示背景）；
/// - `albedo_view`：`Rgba16Float`，首次命中的线性反照率（漫反射按基础色乘贴图、金属按镜面色），`a = 1.0` 表示命中；
/// - `output_view`：`Rgba16Float`（带 `STORAGE_BINDING | TEXTURE_BINDING | COPY_DST`），降噪后写入供显示。
pub struct DenoiseContext<'a> {
    /// GPU 逻辑设备
    pub device: &'a wgpu::Device,
    /// GPU 命令队列
    pub queue: &'a wgpu::Queue,
    /// 当前帧命令编码器
    pub encoder: &'a mut wgpu::CommandEncoder,
    /// 当前累积平均后的原始线性 HDR 颜色视图（`Rgba16Float`，只读）
    pub color_view: &'a wgpu::TextureView,
    /// 首次命中世界空间法线视图（`Rgba16Float`，`a >= 0.5` 表示命中几何体）
    pub normal_view: &'a wgpu::TextureView,
    /// 首次命中线性深度视图（`R32Float`，`0.0` 表示背景）
    pub depth_view: &'a wgpu::TextureView,
    /// 首次命中反照率视图（`Rgba16Float`）
    pub albedo_view: &'a wgpu::TextureView,
    /// 降噪结果输出视图（`Rgba16Float`，写入显示结果，不得修改累积缓冲）
    pub output_view: &'a wgpu::TextureView,
    /// 当前路径追踪渲染分辨率 `[width, height]`
    pub size: [u32; 2],
    /// 当前已累积的每像素样本数（`>= 1`）
    pub samples: u32,
    /// 累积亮度矩视图（`Rgba32Float`：`(m2_luma, mean_luma, pixel_samples, sum_luma2)`，供内置降噪估计相对标准误差）
    pub(crate) moments_view: &'a wgpu::TextureView,
    /// 按剩余噪点决定降噪强度的相对标准误差下阈值（默认 `0.015`）
    pub(crate) denoise_threshold: f32,
}

/// 路径追踪显示前降噪器接口。
///
/// 默认实现为内置 5 轮边缘感知小波降噪 [`AtrousDenoiser`]；
/// 若应用希望接入更高质量的外部降噪库，可实现本 trait（必要时通过暂存缓冲从 `color_view` / `normal_view` / `albedo_view`
/// 读回像素再写回 `output_view`），并通过 [`crate::PathTraceOptions::denoiser`] 挂载。
pub trait Denoiser: Send + 'static {
    /// 对当帧路径追踪平均结果执行降噪，并将显示结果写入 `cx.output_view`
    fn denoise(&mut self, cx: &mut DenoiseContext<'_>);
}

const ATROUS_DENOISE_WGSL: &str = r#"
struct DenoiseParams {
    // x = width, y = height, z = samples, w = step_size
    info: vec4<u32>,
    // x = denoise_threshold, y = phi_luma, z = phi_normal, w = phi_depth
    weights: vec4<f32>,
};

@group(0) @binding(0) var<uniform> params: DenoiseParams;
@group(0) @binding(1) var color_tex: texture_2d<f32>;
@group(0) @binding(2) var normal_tex: texture_2d<f32>;
@group(0) @binding(3) var depth_tex: texture_2d<f32>;
@group(0) @binding(4) var albedo_tex: texture_2d<f32>;
@group(0) @binding(5) var moments_tex: texture_2d<f32>;
@group(0) @binding(6) var ping_out: texture_storage_2d<rgba32float, write>;

@group(1) @binding(0) var rse_out: texture_storage_2d<r32float, write>;

@group(2) @binding(0) var ping_in: texture_2d<f32>;
@group(2) @binding(1) var final_out: texture_storage_2d<rgba16float, write>;
@group(2) @binding(2) var rse_tex: texture_2d<f32>;

fn luma(c: vec3<f32>) -> f32 {
    return dot(max(c, vec3<f32>(0.0)), vec3<f32>(0.2126, 0.7152, 0.0722));
}

fn sanitize3(v: vec3<f32>) -> vec3<f32> {
    let ok = all(v == v) && all(v < vec3<f32>(1e12));
    return select(vec3<f32>(0.0), max(v, vec3<f32>(0.0)), ok);
}

// 阶段 0：按反照率去纹理 + 由累积亮度一阶/二阶矩计算样本均值方差与每像素相对标准误差
@compute @workgroup_size(8, 8, 1)
fn demod_main(@builtin(global_invocation_id) gid: vec3<u32>) {
    let w = params.info.x;
    let h = params.info.y;
    if (gid.x >= w || gid.y >= h) {
        return;
    }
    let px = vec2<i32>(i32(gid.x), i32(gid.y));
    let col = sanitize3(textureLoad(color_tex, px, 0).rgb);
    let nrm = textureLoad(normal_tex, px, 0);
    let is_hit = nrm.a >= 0.5;
    let dp = textureLoad(depth_tex, px, 0).r;
    let safe_alb = max(textureLoad(albedo_tex, px, 0).rgb, vec3<f32>(0.02));
    let demod = select(col, col / safe_alb, is_hit);

    let moments = textureLoad(moments_tex, px, 0);
    let m2_luma = max(moments.x, 0.0);
    let n_eff = max(select(f32(max(params.info.z, 1u)), moments.z, moments.z > 0.5), 1.0);
    let mean_luma = max(moments.y, luma(col));
    var var_mean_col = 0.0;
    if (n_eff >= 2.0) {
        let single_var = m2_luma / max(n_eff - 1.0, 1.0);
        var_mean_col = max(single_var / n_eff, 0.0);
    }

    let alb_l = max(luma(safe_alb), 0.05);
    var var_est = select(var_mean_col, var_mean_col / (alb_l * alb_l), is_hit);

    // 极低样本（例如相机移动 1 样本预览）下样本矩方差接近 0，混入 3×3 同侧空间邻域方差
    if (n_eff < 4.0) {
        var sum_d = 0.0;
        var sum_d2 = 0.0;
        var sum_c = 0.0;
        var sum_c2 = 0.0;
        var cnt = 0.0;
        for (var dy = -1; dy <= 1; dy = dy + 1) {
            for (var dx = -1; dx <= 1; dx = dx + 1) {
                let q = px + vec2<i32>(dx, dy);
                if (q.x >= 0 && q.y >= 0 && q.x < i32(w) && q.y < i32(h)) {
                    let nq = textureLoad(normal_tex, q, 0);
                    let q_hit = nq.a >= 0.5;
                    var ok = q_hit == is_hit;
                    if (ok && is_hit) {
                        let dq = textureLoad(depth_tex, q, 0).r;
                        ok = dot(nrm.xyz, nq.xyz) > 0.85 && abs(dp - dq) <= 0.15 * max(dp, 0.1);
                    }
                    if (ok) {
                        let cq = sanitize3(textureLoad(color_tex, q, 0).rgb);
                        let aq = max(textureLoad(albedo_tex, q, 0).rgb, vec3<f32>(0.02));
                        let lc = luma(cq);
                        let ld = select(lc, luma(cq / aq), is_hit);
                        sum_c += lc;
                        sum_c2 += lc * lc;
                        sum_d += ld;
                        sum_d2 += ld * ld;
                        cnt += 1.0;
                    }
                }
            }
        }
        if (cnt > 1.5) {
            let mc = sum_c / cnt;
            let spatial_var_c = max(sum_c2 / cnt - mc * mc, 0.0);
            let md = sum_d / cnt;
            let spatial_var_d = max(sum_d2 / cnt - md * md, 0.0);
            let t = clamp((4.0 - n_eff) / 3.0, 0.0, 1.0);
            var_mean_col = mix(var_mean_col, max(var_mean_col, spatial_var_c), t);
            var_est = mix(var_est, max(var_est, spatial_var_d), t);
        }
    }

    // 均值的相对标准误差 = sqrt(方差 / 样本数) / max(均值, ε)
    let rse = sqrt(max(var_mean_col, 0.0)) / max(mean_luma, 0.005);
    textureStore(rse_out, gid.xy, vec4<f32>(clamp(rse, 0.0, 100.0), 0.0, 0.0, 0.0));
    textureStore(ping_out, gid.xy, vec4<f32>(demod, clamp(var_est, 0.0, 1e4)));
}

// 5×5 B3 样条 À-Trous 边缘感知单轮滤波，返回 (filtered_demod_rgb, filtered_variance)
fn atrous_filter_pixel(px: vec2<i32>, w: i32, h: i32, step_size: i32) -> vec4<f32> {
    let center = textureLoad(ping_in, px, 0);
    let n_p = textureLoad(normal_tex, px, 0);
    let is_hit_p = n_p.a >= 0.5;

    // 3×3 同侧高斯预平滑方差，防止孤立高亮噪点在亮度权重里留下孤岛
    let g3 = array<f32, 3>(0.25, 0.5, 0.25);
    var v_sum = 0.0;
    var v_w = 0.0;
    for (var gy = -1; gy <= 1; gy = gy + 1) {
        for (var gx = -1; gx <= 1; gx = gx + 1) {
            let q = px + vec2<i32>(gx, gy);
            if (q.x >= 0 && q.y >= 0 && q.x < w && q.y < h) {
                let q_hit = textureLoad(normal_tex, q, 0).a >= 0.5;
                if (q_hit == is_hit_p) {
                    let kw = g3[gx + 1] * g3[gy + 1];
                    v_sum += textureLoad(ping_in, q, 0).a * kw;
                    v_w += kw;
                }
            }
        }
    }
    let var_p = select(center.a, v_sum / v_w, v_w > 1e-6);

    // 纯背景且无散射噪点（如干净天空/渐变背景）直接保持原值，零模糊开销
    if (!is_hit_p && var_p <= 1e-10) {
        return center;
    }

    let d_p = textureLoad(depth_tex, px, 0).r;
    let l_p = luma(center.rgb);
    let alb_p = textureLoad(albedo_tex, px, 0).rgb;

    // 局部深度斜率（仅命中几何体时使用，取左右/上下最小差分避免轮廓处拉爆）
    var dz_x = 0.0;
    var dz_y = 0.0;
    if (is_hit_p) {
        let dx_r = abs(textureLoad(depth_tex, vec2<i32>(min(px.x + 1, w - 1), px.y), 0).r - d_p);
        let dx_l = abs(textureLoad(depth_tex, vec2<i32>(max(px.x - 1, 0), px.y), 0).r - d_p);
        let dy_d = abs(textureLoad(depth_tex, vec2<i32>(px.x, min(px.y + 1, h - 1)), 0).r - d_p);
        let dy_u = abs(textureLoad(depth_tex, vec2<i32>(px.x, max(px.y - 1, 0)), 0).r - d_p);
        dz_x = min(dx_r, dx_l);
        dz_y = min(dy_d, dy_u);
    }

    let phi_luma = params.weights.y;
    let phi_normal = params.weights.z;
    let phi_depth = params.weights.w;
    // 背景/全局雾没有法线和深度边界保护，采用更严格的亮度停边避免糊掉光束与阴影通道轮廓
    let eff_phi_luma = select(phi_luma * 0.5, phi_luma, is_hit_p);
    let sigma_l = eff_phi_luma * sqrt(max(var_p, 0.0)) + select(1e-4, 1e-3, is_hit_p);

    let k5 = array<f32, 5>(0.0625, 0.25, 0.375, 0.25, 0.0625);
    let w_center = k5[2] * k5[2];
    var sum_c = center.rgb * w_center;
    var sum_v = center.a * (w_center * w_center);
    var sum_w = w_center;

    for (var dy = -2; dy <= 2; dy = dy + 1) {
        for (var dx = -2; dx <= 2; dx = dx + 1) {
            if (dx == 0 && dy == 0) {
                continue;
            }
            let off = vec2<i32>(dx * step_size, dy * step_size);
            let q = px + off;
            if (q.x < 0 || q.y < 0 || q.x >= w || q.y >= h) {
                continue;
            }
            let n_q = textureLoad(normal_tex, q, 0);
            let is_hit_q = n_q.a >= 0.5;
            if (is_hit_q != is_hit_p) {
                continue;
            }
            let q_val = textureLoad(ping_in, q, 0);

            var w_geom = 1.0;
            if (is_hit_p) {
                let d_q = textureLoad(depth_tex, q, 0).r;
                let w_n = pow(clamp(dot(n_p.xyz, n_q.xyz), 0.0, 1.0), phi_normal);
                let z_tol = max(dz_x * abs(f32(off.x)) + dz_y * abs(f32(off.y)), 0.015 * max(d_p, 0.05)) + 1e-4;
                let w_z = exp(-abs(d_p - d_q) / (phi_depth * z_tol));
                // 共面材质边界仍有反射率突变。
                let da = textureLoad(albedo_tex, q, 0).rgb - alb_p;
                let w_albedo = 1.0 / (1.0 + 16.0 * dot(da, da));
                w_geom = w_n * w_z * w_albedo;
            }
            let w_l = exp(-abs(l_p - luma(q_val.rgb)) / sigma_l);

            let w_total = k5[dx + 2] * k5[dy + 2] * w_geom * w_l;
            sum_c += q_val.rgb * w_total;
            sum_v += q_val.a * (w_total * w_total);
            sum_w += w_total;
        }
    }

    let inv_w = 1.0 / max(sum_w, 1e-6);
    return vec4<f32>(sum_c * inv_w, sum_v * inv_w * inv_w);
}

// 中间轮（步长 1, 2, 4, 8）：写回 ping-pong Rgba32Float
@compute @workgroup_size(8, 8, 1)
fn atrous_step_main(@builtin(global_invocation_id) gid: vec3<u32>) {
    let w = i32(params.info.x);
    let h = i32(params.info.y);
    if (i32(gid.x) >= w || i32(gid.y) >= h) {
        return;
    }
    let filtered = atrous_filter_pixel(vec2<i32>(i32(gid.x), i32(gid.y)), w, h, i32(params.info.w));
    textureStore(ping_out, gid.xy, filtered);
}

// 末轮（步长 16）：乘回反照率，按空间平滑后的剩余相对标准误差平滑混合原始颜色与降噪结果
@compute @workgroup_size(8, 8, 1)
fn atrous_final_main(@builtin(global_invocation_id) gid: vec3<u32>) {
    let w = i32(params.info.x);
    let h = i32(params.info.y);
    if (i32(gid.x) >= w || i32(gid.y) >= h) {
        return;
    }
    let px = vec2<i32>(i32(gid.x), i32(gid.y));
    let filtered = atrous_filter_pixel(px, w, h, i32(params.info.w));
    let raw = textureLoad(color_tex, px, 0);
    let n_p = textureLoad(normal_tex, px, 0);
    let is_hit_p = n_p.a >= 0.5;
    let safe_alb = max(textureLoad(albedo_tex, px, 0).rgb, vec3<f32>(0.02));
    let remod = select(sanitize3(filtered.rgb), sanitize3(filtered.rgb * safe_alb), is_hit_p);

    // 对每像素相对标准误差做 5×5 同侧边缘感知平滑，避免降噪混合系数呈块状或孤点
    let g5 = array<f32, 5>(0.0625, 0.25, 0.375, 0.25, 0.0625);
    let d_p = textureLoad(depth_tex, px, 0).r;
    var rse_sum = 0.0;
    var rse_w = 0.0;
    for (var dy = -2; dy <= 2; dy = dy + 1) {
        for (var dx = -2; dx <= 2; dx = dx + 1) {
            let q = px + vec2<i32>(dx, dy);
            if (q.x >= 0 && q.y >= 0 && q.x < w && q.y < h) {
                let n_q = textureLoad(normal_tex, q, 0);
                let is_hit_q = n_q.a >= 0.5;
                if (is_hit_p == is_hit_q) {
                    var edge_w = 1.0;
                    if (is_hit_p) {
                        let d_q = textureLoad(depth_tex, q, 0).r;
                        if (dot(n_p.xyz, n_q.xyz) < 0.75 || abs(d_p - d_q) > 0.2 * max(d_p, 0.1)) {
                            edge_w = 0.0;
                        }
                    }
                    let kw = g5[dx + 2] * g5[dy + 2] * edge_w;
                    if (kw > 0.0) {
                        rse_sum += textureLoad(rse_tex, q, 0).r * kw;
                        rse_w += kw;
                    }
                }
            }
        }
    }
    let smooth_rse = select(textureLoad(rse_tex, px, 0).r, rse_sum / rse_w, rse_w > 1e-6);
    let t_lo = max(params.weights.x, 0.0);
    let t_hi = max(t_lo * 4.0, 0.01);
    let blend = smoothstep(t_lo, t_hi, smooth_rse);

    let blended = mix(raw.rgb, remod, blend);
    textureStore(final_out, gid.xy, vec4<f32>(blended, raw.a));
}
"#;

struct AtrousGpu {
    g0_bgl: wgpu::BindGroupLayout,
    demod_g1_bgl: wgpu::BindGroupLayout,
    step_g2_bgl: wgpu::BindGroupLayout,
    demod_pipeline: wgpu::ComputePipeline,
    step_pipeline: wgpu::ComputePipeline,
    final_pipeline: wgpu::ComputePipeline,
    param_align: u64,
    param_buf: wgpu::Buffer,
    size: [u32; 2],
    _ping_tex: [wgpu::Texture; 2],
    ping_views: [wgpu::TextureView; 2],
    _rse_tex: wgpu::Texture,
    rse_view: wgpu::TextureView,
}

/// 内置 5 轮边缘感知 À-Trous 小波降噪器。
///
/// 步长序列 `1, 2, 4, 8, 16`，去纹理后按法线、线性深度与亮度方差过滤，滤完乘回反照率；
/// 混合系数由每像素剩余相对标准误差经空间平滑后决定（已收敛区域几乎不动，仍噪区域保持降噪），只影响显示不改累积缓冲。
#[derive(Default)]
pub struct AtrousDenoiser {
    gpu: Option<AtrousGpu>,
}

impl std::fmt::Debug for AtrousDenoiser {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AtrousDenoiser").field("initialized", &self.gpu.is_some()).finish()
    }
}

impl AtrousDenoiser {
    /// 创建默认的 À-Trous 小波降噪器实例
    pub fn new() -> Self {
        Self { gpu: None }
    }

    pub(super) fn prepare(&mut self, device: &wgpu::Device, size: [u32; 2]) {
        self.ensure_gpu(device, size);
    }

    fn ensure_gpu(&mut self, device: &wgpu::Device, size: [u32; 2]) -> &mut AtrousGpu {
        let size = [size[0].max(1), size[1].max(1)];
        let need_init = self.gpu.is_none();
        if need_init {
            let param_align = u64::from(device.limits().min_uniform_buffer_offset_alignment).max(DENOISE_PARAM_SIZE);
            let ro_tex = |binding: u32| wgpu::BindGroupLayoutEntry {
                binding,
                visibility: wgpu::ShaderStages::COMPUTE,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Float { filterable: false },
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            };
            let g0_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some("scene3d.pt_denoise_g0_bgl"),
                entries: &[
                    wgpu::BindGroupLayoutEntry {
                        binding: 0,
                        visibility: wgpu::ShaderStages::COMPUTE,
                        ty: wgpu::BindingType::Buffer {
                            ty: wgpu::BufferBindingType::Uniform,
                            has_dynamic_offset: true,
                            min_binding_size: NonZeroU64::new(DENOISE_PARAM_SIZE),
                        },
                        count: None,
                    },
                    ro_tex(1),
                    ro_tex(2),
                    ro_tex(3),
                    ro_tex(4),
                    ro_tex(5),
                    wgpu::BindGroupLayoutEntry {
                        binding: 6,
                        visibility: wgpu::ShaderStages::COMPUTE,
                        ty: wgpu::BindingType::StorageTexture {
                            access: wgpu::StorageTextureAccess::WriteOnly,
                            format: wgpu::TextureFormat::Rgba32Float,
                            view_dimension: wgpu::TextureViewDimension::D2,
                        },
                        count: None,
                    },
                ],
            });
            let demod_g1_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some("scene3d.pt_denoise_demod_g1_bgl"),
                entries: &[wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::StorageTexture {
                        access: wgpu::StorageTextureAccess::WriteOnly,
                        format: wgpu::TextureFormat::R32Float,
                        view_dimension: wgpu::TextureViewDimension::D2,
                    },
                    count: None,
                }],
            });
            let step_g2_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some("scene3d.pt_denoise_step_g2_bgl"),
                entries: &[
                    ro_tex(0),
                    wgpu::BindGroupLayoutEntry {
                        binding: 1,
                        visibility: wgpu::ShaderStages::COMPUTE,
                        ty: wgpu::BindingType::StorageTexture {
                            access: wgpu::StorageTextureAccess::WriteOnly,
                            format: HDR_FORMAT,
                            view_dimension: wgpu::TextureViewDimension::D2,
                        },
                        count: None,
                    },
                    ro_tex(2),
                ],
            });

            let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some("scene3d.pt_atrous_shader"),
                source: wgpu::ShaderSource::Wgsl(ATROUS_DENOISE_WGSL.into()),
            });
            let demod_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some("scene3d.pt_demod_layout"),
                bind_group_layouts: &[Some(&g0_bgl), Some(&demod_g1_bgl)],
                immediate_size: 0,
            });
            let step_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some("scene3d.pt_atrous_layout"),
                bind_group_layouts: &[Some(&g0_bgl), None, Some(&step_g2_bgl)],
                immediate_size: 0,
            });

            let make_pipe = |label, layout: &wgpu::PipelineLayout, entry| {
                device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                    label: Some(label),
                    layout: Some(layout),
                    module: &shader,
                    entry_point: Some(entry),
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                    cache: None,
                })
            };
            let demod_pipeline = make_pipe("scene3d.pt_demod_pipe", &demod_layout, "demod_main");
            let step_pipeline = make_pipe("scene3d.pt_atrous_step_pipe", &step_layout, "atrous_step_main");
            let final_pipeline = make_pipe("scene3d.pt_atrous_final_pipe", &step_layout, "atrous_final_main");

            // 6 个动态槽位：槽 0 = 去纹理，槽 1..=5 = 5 轮 À-Trous（步长 1, 2, 4, 8, 16）
            let param_buf = device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("scene3d.pt_denoise_params"),
                size: param_align * 6,
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            let (ping_tex, ping_views) = create_ping_textures(device, size);
            let (rse_tex, rse_view) = create_rse_texture(device, size);
            self.gpu = Some(AtrousGpu {
                g0_bgl,
                demod_g1_bgl,
                step_g2_bgl,
                demod_pipeline,
                step_pipeline,
                final_pipeline,
                param_align,
                param_buf,
                size,
                _ping_tex: ping_tex,
                ping_views,
                _rse_tex: rse_tex,
                rse_view,
            });
        } else if let Some(gpu) = self.gpu.as_mut()
            && gpu.size != size
        {
            let (ping_tex, ping_views) = create_ping_textures(device, size);
            let (rse_tex, rse_view) = create_rse_texture(device, size);
            gpu._ping_tex = ping_tex;
            gpu.ping_views = ping_views;
            gpu._rse_tex = rse_tex;
            gpu.rse_view = rse_view;
            gpu.size = size;
        }
        self.gpu.as_mut().expect("AtrousGpu 已初始化")
    }
}

impl Denoiser for AtrousDenoiser {
    fn denoise(&mut self, cx: &mut DenoiseContext<'_>) {
        let size = [cx.size[0].max(1), cx.size[1].max(1)];
        let samples = cx.samples.max(1);
        let threshold = if cx.denoise_threshold.is_finite() { cx.denoise_threshold.max(0.0) } else { 0.015 };

        let gpu = self.ensure_gpu(cx.device, size);

        // 写 6 个动态偏移槽：0=demod, 1..=5=5 轮 À-Trous
        let mut param_bytes = vec![0u8; (gpu.param_align * 6) as usize];
        let write_slot = |buf: &mut [u8], slot: usize, step_size: u32| {
            let off = slot * gpu.param_align as usize;
            let u_vals = [size[0], size[1], samples, step_size];
            let f_vals = [threshold, 4.0_f32, 24.0_f32, 2.0_f32];
            for (i, u) in u_vals.into_iter().enumerate() {
                buf[off + i * 4..off + (i + 1) * 4].copy_from_slice(&u.to_ne_bytes());
            }
            for (i, f) in f_vals.into_iter().enumerate() {
                buf[off + 16 + i * 4..off + 16 + (i + 1) * 4].copy_from_slice(&f.to_ne_bytes());
            }
        };
        write_slot(&mut param_bytes, 0, 1);
        for (idx, &step) in ATROUS_STEPS.iter().enumerate() {
            write_slot(&mut param_bytes, idx + 1, step);
        }
        cx.queue.write_buffer(&gpu.param_buf, 0, &param_bytes);

        let make_g0 = |out_view: &wgpu::TextureView| {
            cx.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("scene3d.pt_denoise_g0"),
                layout: &gpu.g0_bgl,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                            buffer: &gpu.param_buf,
                            offset: 0,
                            size: NonZeroU64::new(DENOISE_PARAM_SIZE),
                        }),
                    },
                    wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(cx.color_view) },
                    wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::TextureView(cx.normal_view) },
                    wgpu::BindGroupEntry { binding: 3, resource: wgpu::BindingResource::TextureView(cx.depth_view) },
                    wgpu::BindGroupEntry { binding: 4, resource: wgpu::BindingResource::TextureView(cx.albedo_view) },
                    wgpu::BindGroupEntry { binding: 5, resource: wgpu::BindingResource::TextureView(cx.moments_view) },
                    wgpu::BindGroupEntry { binding: 6, resource: wgpu::BindingResource::TextureView(out_view) },
                ],
            })
        };
        let demod_g1 = cx.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("scene3d.pt_denoise_demod_g1"),
            layout: &gpu.demod_g1_bgl,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::TextureView(&gpu.rse_view),
            }],
        });
        let make_g2 = |in_view: &wgpu::TextureView| {
            cx.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("scene3d.pt_denoise_step_g2"),
                layout: &gpu.step_g2_bgl,
                entries: &[
                    wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(in_view) },
                    wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(cx.output_view) },
                    wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::TextureView(&gpu.rse_view) },
                ],
            })
        };

        // ping_views[0] 作为 demod 输出与偶数轮输入；ping_views[1] 作为奇数轮输入
        let g0_to_0 = make_g0(&gpu.ping_views[0]);
        let g0_to_1 = make_g0(&gpu.ping_views[1]);
        let g2_from_0 = make_g2(&gpu.ping_views[0]);
        let g2_from_1 = make_g2(&gpu.ping_views[1]);

        let wg_x = size[0].div_ceil(8);
        let wg_y = size[1].div_ceil(8);

        let mut pass = cx.encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
            label: Some("scene3d.pt_atrous_denoise_pass"),
            timestamp_writes: None,
        });

        // 0. 去纹理 + 方差与相对标准误差估计 -> ping[0], rse_tex
        pass.set_pipeline(&gpu.demod_pipeline);
        pass.set_bind_group(0, &g0_to_0, &[0]);
        pass.set_bind_group(1, &demod_g1, &[]);
        pass.dispatch_workgroups(wg_x, wg_y, 1);

        // 1..=4. 前 4 轮 À-Trous（步长 1, 2, 4, 8）：ping[0] <-> ping[1]
        pass.set_pipeline(&gpu.step_pipeline);
        let mut src = 0usize;
        for round in 0..4 {
            let dyn_off = ((round + 1) as u64 * gpu.param_align) as u32;
            let (g0, g2) = if src == 0 { (&g0_to_1, &g2_from_0) } else { (&g0_to_0, &g2_from_1) };
            pass.set_bind_group(0, g0, &[dyn_off]);
            pass.set_bind_group(2, g2, &[]);
            pass.dispatch_workgroups(wg_x, wg_y, 1);
            src = 1 - src;
        }

        // 5. 末轮 À-Trous（步长 16）：乘回反照率并按平滑后的相对标准误差与原始颜色混合写入 cx.output_view
        pass.set_pipeline(&gpu.final_pipeline);
        let final_off = (5 * gpu.param_align) as u32;
        let (g0, g2) = if src == 0 { (&g0_to_1, &g2_from_0) } else { (&g0_to_0, &g2_from_1) };
        pass.set_bind_group(0, g0, &[final_off]);
        pass.set_bind_group(2, g2, &[]);
        pass.dispatch_workgroups(wg_x, wg_y, 1);
    }
}

fn create_ping_textures(device: &wgpu::Device, size: [u32; 2]) -> ([wgpu::Texture; 2], [wgpu::TextureView; 2]) {
    let extent = wgpu::Extent3d { width: size[0], height: size[1], depth_or_array_layers: 1 };
    let make = |label| {
        let tex = device.create_texture(&wgpu::TextureDescriptor {
            label: Some(label),
            size: extent,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba32Float,
            usage: wgpu::TextureUsages::STORAGE_BINDING | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        });
        let view = tex.create_view(&wgpu::TextureViewDescriptor::default());
        (tex, view)
    };
    let (t0, v0) = make("scene3d.pt_denoise_ping_0");
    let (t1, v1) = make("scene3d.pt_denoise_ping_1");
    ([t0, t1], [v0, v1])
}

fn create_rse_texture(device: &wgpu::Device, size: [u32; 2]) -> (wgpu::Texture, wgpu::TextureView) {
    let tex = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("scene3d.pt_denoise_rse"),
        size: wgpu::Extent3d { width: size[0], height: size[1], depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::R32Float,
        usage: wgpu::TextureUsages::STORAGE_BINDING | wgpu::TextureUsages::TEXTURE_BINDING,
        view_formats: &[],
    });
    let view = tex.create_view(&wgpu::TextureViewDescriptor::default());
    (tex, view)
}
