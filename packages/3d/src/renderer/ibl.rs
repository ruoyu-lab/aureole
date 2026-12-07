//! 程序化摄影棚 IBL（Studio Softbox / Sky / 自定义 `.hdr`）、多级粗糙度预滤波贴图与 Split-Sum BRDF 查找表（纯 Rust 零外部依赖）。

use std::f32::consts::{PI, TAU};

use aureole::gpu::wgpu;

use crate::light::{Environment3D, EnvironmentBackdrop, HdrImage};
use crate::math::Vec3;

/// `f32` 转 IEEE-754 半精度 `f16` 位模式（供 `Rgba16Float` 纹理上传）
#[inline]
pub(crate) fn f32_to_f16_bits(val: f32) -> u16 {
    let bits = val.to_bits();
    let sign = ((bits >> 16) & 0x8000) as u16;
    let exp = ((bits >> 23) & 0xff) as i32;
    let mant = bits & 0x007f_ffff;

    if exp == 255 {
        return sign | 0x7c00 | if mant != 0 { 0x0200 } else { 0 };
    }
    let half_exp = exp - 127 + 15;
    if half_exp >= 31 {
        return sign | 0x7bff; // 钳位到最大有限 f16 (65504.0)，避免出现 Inf 污染高光
    }
    if half_exp <= 0 {
        if half_exp < -10 {
            return sign;
        }
        let m = (mant | 0x0080_0000) >> (1 - half_exp);
        return sign | ((m + 0x1000) >> 13) as u16;
    }
    sign | ((half_exp as u16) << 10) | ((mant + 0x1000) >> 13) as u16
}

fn rgba_f32_to_f16_bytes(rgba: &[f32]) -> Vec<u8> {
    let mut out = Vec::with_capacity(rgba.len() * 2);
    for &v in rgba {
        let clamped = if v.is_finite() { v.clamp(0.0, 65000.0) } else { 0.0 };
        out.extend_from_slice(&f32_to_f16_bits(clamped).to_ne_bytes());
    }
    out
}

/// GPU 端预计算 IBL 纹理套件（环境贴图 Mip 链 + BRDF LUT）
pub(crate) struct IblResources {
    pub(crate) _env_texture: wgpu::Texture,
    pub(crate) env_view: wgpu::TextureView,
    pub(crate) env_sampler: wgpu::Sampler,
    pub(crate) max_mip: f32,
    pub(crate) _brdf_texture: wgpu::Texture,
    pub(crate) brdf_view: wgpu::TextureView,
    pub(crate) brdf_sampler: wgpu::Sampler,
}

impl IblResources {
    /// 初始化 BRDF LUT 与指定环境配置的环境贴图
    pub(crate) fn new(device: &wgpu::Device, queue: &wgpu::Queue, env: &Environment3D) -> Self {
        let (brdf_tex, brdf_view) = create_brdf_lut(device, queue);
        let brdf_sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("scene3d.brdf_sampler"),
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        let env_sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("scene3d.env_sampler"),
            address_mode_u: wgpu::AddressMode::Repeat,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            mipmap_filter: wgpu::MipmapFilterMode::Linear,
            ..Default::default()
        });
        let (env_tex, env_view, max_mip) = create_environment_texture(device, queue, env);
        Self {
            _env_texture: env_tex,
            env_view,
            env_sampler,
            max_mip,
            _brdf_texture: brdf_tex,
            brdf_view,
            brdf_sampler,
        }
    }

    /// 仅重建环境贴图（切换暗/浅摄影棚、天空或加载新 `.hdr` 时调用，复用 BRDF LUT）
    pub(crate) fn rebuild_environment(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, env: &Environment3D) {
        let (env_tex, env_view, max_mip) = create_environment_texture(device, queue, env);
        self._env_texture = env_tex;
        self.env_view = env_view;
        self.max_mip = max_mip;
    }
}

/// 生成 64×64 Split-Sum GGX BRDF 查找表（`R = scale`, `G = bias`）
fn create_brdf_lut(device: &wgpu::Device, queue: &wgpu::Queue) -> (wgpu::Texture, wgpu::TextureView) {
    const SIZE: u32 = 64;
    const SAMPLES: u32 = 32;
    let mut data = vec![0.0_f32; (SIZE * SIZE * 4) as usize];

    for y in 0..SIZE {
        let roughness = ((y as f32 + 0.5) / SIZE as f32).clamp(0.02, 1.0);
        let a = roughness * roughness;
        for x in 0..SIZE {
            let n_dot_v = ((x as f32 + 0.5) / SIZE as f32).clamp(0.002, 1.0);
            let vx = (1.0 - n_dot_v * n_dot_v).max(0.0).sqrt();
            let vz = n_dot_v;

            let mut scale = 0.0_f32;
            let mut bias = 0.0_f32;

            for i in 0..SAMPLES {
                let xi1 = i as f32 / SAMPLES as f32;
                let xi2 = radical_inverse_vdc(i);
                let phi = TAU * xi1;
                let cos_theta = ((1.0 - xi2) / (1.0 + (a * a - 1.0) * xi2)).max(0.0).sqrt();
                let sin_theta = (1.0 - cos_theta * cos_theta).max(0.0).sqrt();

                let hx = phi.cos() * sin_theta;
                let hy = phi.sin() * sin_theta;
                let hz = cos_theta;

                let v_dot_h = (vx * hx + vz * hz).max(0.0);
                let lx = 2.0 * v_dot_h * hx - vx;
                let ly = 2.0 * v_dot_h * hy;
                let lz = 2.0 * v_dot_h * hz - vz;
                let _ = (lx, ly);

                let n_dot_l = lz.max(0.0);
                let n_dot_h = hz.max(0.0);
                if n_dot_l > 0.0 {
                    let g = geometry_smith_ibl(n_dot_v, n_dot_l, roughness);
                    let g_vis = (g * v_dot_h) / (n_dot_h * n_dot_v).max(1e-5);
                    let fc = (1.0 - v_dot_h).powi(5);
                    scale += (1.0 - fc) * g_vis;
                    bias += fc * g_vis;
                }
            }
            let idx = ((y * SIZE + x) * 4) as usize;
            data[idx] = scale / SAMPLES as f32;
            data[idx + 1] = bias / SAMPLES as f32;
            data[idx + 2] = 0.0;
            data[idx + 3] = 1.0;
        }
    }

    let bytes = rgba_f32_to_f16_bytes(&data);
    let tex = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("scene3d.brdf_lut"),
        size: wgpu::Extent3d { width: SIZE, height: SIZE, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba16Float,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    queue.write_texture(
        tex.as_image_copy(),
        &bytes,
        wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(SIZE * 8), rows_per_image: Some(SIZE) },
        wgpu::Extent3d { width: SIZE, height: SIZE, depth_or_array_layers: 1 },
    );
    let view = tex.create_view(&wgpu::TextureViewDescriptor::default());
    (tex, view)
}

#[inline]
fn radical_inverse_vdc(mut bits: u32) -> f32 {
    bits = bits.rotate_right(16);
    bits = ((bits & 0x5555_5555) << 1) | ((bits & 0xAAAA_AAAA) >> 1);
    bits = ((bits & 0x3333_3333) << 2) | ((bits & 0xCCCC_CCCC) >> 2);
    bits = ((bits & 0x0F0F_0F0F) << 4) | ((bits & 0xF0F0_F0F0) >> 4);
    bits = ((bits & 0x00FF_00FF) << 8) | ((bits & 0xFF00_FF00) >> 8);
    (bits as f32) * 2.328_306_4e-10
}

#[inline]
fn geometry_smith_ibl(n_dot_v: f32, n_dot_l: f32, roughness: f32) -> f32 {
    let k = (roughness * roughness) * 0.5;
    let gv = n_dot_v / (n_dot_v * (1.0 - k) + k).max(1e-5);
    let gl = n_dot_l / (n_dot_l * (1.0 - k) + k).max(1e-5);
    gv * gl
}

/// 生成带 7 级预滤波 Mip 链的环境贴图（`256×128 Rgba16Float`）
fn create_environment_texture(device: &wgpu::Device, queue: &wgpu::Queue, env: &Environment3D) -> (wgpu::Texture, wgpu::TextureView, f32) {
    const BASE_W: u32 = 256;
    const BASE_H: u32 = 128;
    const MIP_LEVELS: u32 = 7; // 256x128 -> 4x2

    let mut level0 = if let Some(hdr) = &env.hdr {
        resample_hdr(hdr, BASE_W, BASE_H)
    } else {
        match env.backdrop {
            EnvironmentBackdrop::Sky => generate_sky_env(BASE_W, BASE_H),
            EnvironmentBackdrop::Gradient { zenith, horizon, ground } => {
                generate_gradient_sky_env(BASE_W, BASE_H, zenith, horizon, ground)
            }
            _ => generate_studio_env(BASE_W, BASE_H, env.dark_backdrop),
        }
    };

    let tex = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("scene3d.env_equirect"),
        size: wgpu::Extent3d { width: BASE_W, height: BASE_H, depth_or_array_layers: 1 },
        mip_level_count: MIP_LEVELS,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba16Float,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });

    let mut cur_w = BASE_W;
    let mut cur_h = BASE_H;
    for mip in 0..MIP_LEVELS {
        let bytes = rgba_f32_to_f16_bytes(&level0);
        queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &tex,
                mip_level: mip,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            &bytes,
            wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(cur_w * 8), rows_per_image: Some(cur_h) },
            wgpu::Extent3d { width: cur_w, height: cur_h, depth_or_array_layers: 1 },
        );
        if mip + 1 < MIP_LEVELS {
            let next_w = (cur_w / 2).max(1);
            let next_h = (cur_h / 2).max(1);
            // 先做一轮水平循环模糊再降采样，让粗糙度高光过渡如丝般顺滑且无接缝
            let blurred = blur_equirect(&level0, cur_w as usize, cur_h as usize);
            level0 = downsample_2x(&blurred, cur_w as usize, cur_h as usize, next_w as usize, next_h as usize);
            cur_w = next_w;
            cur_h = next_h;
        }
    }

    let view = tex.create_view(&wgpu::TextureViewDescriptor::default());
    (tex, view, (MIP_LEVELS - 1) as f32)
}

/// 在球面上评估一块带柔和羽化边缘的工业摄影棚矩形柔光箱
#[inline]
fn rect_softbox(dir: Vec3, center: Vec3, up_hint: Vec3, half_w: f32, half_h: f32, feather: f32) -> f32 {
    let front = dir.dot(center);
    if front <= 0.1 {
        return 0.0;
    }
    let right = center.cross(up_hint).normalize_or_zero();
    let up = right.cross(center).normalize_or_zero();
    let u = dir.dot(right) / front;
    let v = dir.dot(up) / front;
    let du = (u.abs() - half_w).max(0.0);
    let dv = (v.abs() - half_h).max(0.0);
    let dist = (du * du + dv * dv).sqrt();
    1.0 - smoothstep(0.0, feather, dist)
}

/// 程序化工业摄影棚矩形柔光箱环境贴图（弧形天幕灯带 + 右前斜倾矩形主柔光箱 + 左侧长条补光板 + 轮廓灯条）
fn generate_studio_env(w: u32, h: u32, dark: bool) -> Vec<f32> {
    let mut out = vec![0.0_f32; (w * h * 4) as usize];
    let key_dir = Vec3::new(0.62, 0.54, 0.57).normalize_or_zero();
    let fill_dir = Vec3::new(-0.78, 0.30, 0.54).normalize_or_zero();
    let rim_dir = Vec3::new(-0.36, 0.42, -0.83).normalize_or_zero();
    let top_dir = Vec3::new(0.06, 0.96, 0.24).normalize_or_zero();
    let base_gain = if dark { 1.0 } else { 1.22 };

    for y in 0..h {
        let v = (y as f32 + 0.5) / h as f32;
        let theta = v * PI;
        let (st, ct) = theta.sin_cos();
        for x in 0..w {
            let u = (x as f32 + 0.5) / w as f32;
            let phi = (u - 0.5) * TAU;
            let (sp, cp) = phi.sin_cos();
            let dir = Vec3::new(st * cp, ct, st * sp);

            // 基础影棚穹顶与地面柔和反光（纯中性灰度底板）
            let hemi = (dir.y * 0.5 + 0.5).clamp(0.0, 1.0);
            let ambient = if dark {
                0.07 + 0.20 * hemi * hemi
            } else {
                0.24 + 0.34 * hemi
            };
            let mut r = ambient;
            let mut g = ambient;
            let mut b = ambient;

            // 1. 顶部修长天幕光带（在球面与圆环顶部拉出流畅弧形高光带）
            let overhead = rect_softbox(dir, top_dir, Vec3::Z, 0.62, 0.22, 0.16);
            r += overhead * 2.55;
            g += overhead * 2.52;
            b += overhead * 2.48;

            // 2. 右前主矩形柔光箱（暖白质感，在金属球面呈干练矩形弧光反射）
            let key_box = rect_softbox(dir, key_dir, Vec3::Y, 0.26, 0.40, 0.10);
            let key_glow = smoothstep(0.45, 0.96, dir.dot(key_dir)) * 0.34;
            r += (key_box * 4.8 + key_glow) * 1.04;
            g += (key_box * 4.8 + key_glow) * 1.00;
            b += (key_box * 4.8 + key_glow) * 0.95;

            // 3. 左侧长条补光灯箱（清冷中性，平衡暗面层次）
            let fill_box = rect_softbox(dir, fill_dir, Vec3::Y, 0.16, 0.52, 0.12);
            r += fill_box * 2.25 * 0.95;
            g += fill_box * 2.25 * 0.98;
            b += fill_box * 2.25 * 1.04;

            // 4. 后侧窄条轮廓灯（锐利勾勒物体边缘）
            let rim_strip = rect_softbox(dir, rim_dir, Vec3::Y, 0.50, 0.14, 0.10);
            r += rim_strip * 3.0 * 0.95;
            g += rim_strip * 3.0 * 0.98;
            b += rim_strip * 3.0 * 1.05;

            // 5. 地平线细微环境反光带，增强金属曲面层次感
            let horizon = (1.0 - (dir.y * 6.0).abs().min(1.0)).powi(2) * 0.24;
            r += horizon;
            g += horizon;
            b += horizon;

            let idx = ((y * w + x) * 4) as usize;
            out[idx] = r * base_gain;
            out[idx + 1] = g * base_gain;
            out[idx + 2] = b * base_gain;
            out[idx + 3] = 1.0;
        }
    }
    out
}

/// 物理晴空环境贴图（天顶晴蓝 / 地平线柔雾 / 太阳光盘 / 暖地面散射）
fn generate_sky_env(w: u32, h: u32) -> Vec<f32> {
    let mut out = vec![0.0_f32; (w * h * 4) as usize];
    let sun_dir = Vec3::new(0.55, 0.65, 0.45).normalize_or_zero();

    for y in 0..h {
        let v = (y as f32 + 0.5) / h as f32;
        let theta = v * PI;
        let (st, ct) = theta.sin_cos();
        for x in 0..w {
            let u = (x as f32 + 0.5) / w as f32;
            let phi = (u - 0.5) * TAU;
            let (sp, cp) = phi.sin_cos();
            let dir = Vec3::new(st * cp, ct, st * sp);

            let (mut r, mut g, mut b) = if dir.y >= 0.0 {
                let t = dir.y.powf(0.45);
                let horizon = [0.78_f32, 0.85, 0.94];
                let zenith = [0.16_f32, 0.38, 0.82];
                (
                    horizon[0] + (zenith[0] - horizon[0]) * t,
                    horizon[1] + (zenith[1] - horizon[1]) * t,
                    horizon[2] + (zenith[2] - horizon[2]) * t,
                )
            } else {
                let t = (-dir.y).powf(0.55);
                let horizon = [0.52_f32, 0.54, 0.56];
                let ground = [0.16_f32, 0.15, 0.14];
                (
                    horizon[0] + (ground[0] - horizon[0]) * t,
                    horizon[1] + (ground[1] - horizon[1]) * t,
                    horizon[2] + (ground[2] - horizon[2]) * t,
                )
            };

            let sun_dot = dir.dot(sun_dir).max(0.0);
            let sun_disc = smoothstep(0.992, 0.9985, sun_dot) * 14.0;
            let sun_halo = sun_dot.powf(12.0) * 1.1;
            r += sun_disc * 1.0 + sun_halo * 1.05;
            g += sun_disc * 0.94 + sun_halo * 0.92;
            b += sun_disc * 0.82 + sun_halo * 0.72;

            let idx = ((y * w + x) * 4) as usize;
            out[idx] = r;
            out[idx + 1] = g;
            out[idx + 2] = b;
            out[idx + 3] = 1.0;
        }
    }
    out
}

/// 自定义三段大气渐变天空环境贴图（天顶 / 地平线 / 地面反射 + 柔光天穹散射）
fn generate_gradient_sky_env(
    w: u32,
    h: u32,
    zenith: aureole::Color,
    horizon: aureole::Color,
    ground: aureole::Color,
) -> Vec<f32> {
    let z = crate::pbr::color_to_linear_rgba(zenith);
    let hz = crate::pbr::color_to_linear_rgba(horizon);
    let g = crate::pbr::color_to_linear_rgba(ground);
    let sun_dir = Vec3::new(0.55, 0.58, 0.45).normalize_or_zero();
    let mut out = vec![0.0_f32; (w * h * 4) as usize];

    for y in 0..h {
        let v = (y as f32 + 0.5) / h as f32;
        let theta = v * PI;
        let (st, ct) = theta.sin_cos();
        for x in 0..w {
            let u = (x as f32 + 0.5) / w as f32;
            let phi = (u - 0.5) * TAU;
            let (sp, cp) = phi.sin_cos();
            let dir = Vec3::new(st * cp, ct, st * sp);

            let (mut r, mut gr, mut b) = if dir.y >= 0.0 {
                let t = dir.y.powf(0.52);
                (
                    hz[0] + (z[0] - hz[0]) * t,
                    hz[1] + (z[1] - hz[1]) * t,
                    hz[2] + (z[2] - hz[2]) * t,
                )
            } else {
                let t = (-dir.y).powf(0.55);
                (
                    hz[0] * 0.85 + (g[0] - hz[0] * 0.85) * t,
                    hz[1] * 0.85 + (g[1] - hz[1] * 0.85) * t,
                    hz[2] * 0.85 + (g[2] - hz[2] * 0.85) * t,
                )
            };

            let sun_dot = dir.dot(sun_dir).max(0.0);
            let sun_halo = sun_dot.powf(10.0) * 0.65;
            let sun_disc = smoothstep(0.991, 0.998, sun_dot) * 7.5;
            let sky_luma = (0.2126 * hz[0] + 0.7152 * hz[1] + 0.0722 * hz[2]).clamp(0.18, 1.4);
            r += (sun_disc + sun_halo) * (0.65 + 0.45 * hz[0]) * sky_luma;
            gr += (sun_disc * 0.95 + sun_halo * 0.92) * (0.62 + 0.42 * hz[1]) * sky_luma;
            b += (sun_disc * 0.82 + sun_halo * 0.78) * (0.58 + 0.38 * hz[2]) * sky_luma;

            let idx = ((y * w + x) * 4) as usize;
            out[idx] = r;
            out[idx + 1] = gr;
            out[idx + 2] = b;
            out[idx + 3] = 1.0;
        }
    }
    out
}

/// 把用户加载的任意分辨率 `.hdr` 双线性重采样到等距柱状环境尺寸
fn resample_hdr(hdr: &HdrImage, dst_w: u32, dst_h: u32) -> Vec<f32> {
    let sw = hdr.width.max(1) as usize;
    let sh = hdr.height.max(1) as usize;
    let mut out = vec![0.0_f32; (dst_w * dst_h * 4) as usize];

    for y in 0..dst_h {
        let fy = ((y as f32 + 0.5) / dst_h as f32) * sh as f32 - 0.5;
        let y0 = (fy.floor() as isize).clamp(0, sh as isize - 1) as usize;
        let y1 = (y0 + 1).min(sh - 1);
        let ty = (fy - y0 as f32).clamp(0.0, 1.0);
        for x in 0..dst_w {
            let fx = ((x as f32 + 0.5) / dst_w as f32) * sw as f32 - 0.5;
            let x0 = (fx.floor() as isize).rem_euclid(sw as isize) as usize;
            let x1 = (x0 + 1) % sw;
            let tx = (fx - fx.floor()).clamp(0.0, 1.0);

            let p00 = (y0 * sw + x0) * 4;
            let p10 = (y0 * sw + x1) * 4;
            let p01 = (y1 * sw + x0) * 4;
            let p11 = (y1 * sw + x1) * 4;
            let dst = ((y * dst_w + x) * 4) as usize;
            for c in 0..3 {
                let top = hdr.rgba[p00 + c] * (1.0 - tx) + hdr.rgba[p10 + c] * tx;
                let bot = hdr.rgba[p01 + c] * (1.0 - tx) + hdr.rgba[p11 + c] * tx;
                out[dst + c] = (top * (1.0 - ty) + bot * ty).clamp(0.0, 500.0);
            }
            out[dst + 3] = 1.0;
        }
    }
    out
}

/// 等距柱状贴图可分离 5 抽头高斯模糊（水平循环包裹、垂直边界钳位）
fn blur_equirect(src: &[f32], w: usize, h: usize) -> Vec<f32> {
    let weights = [0.0625_f32, 0.25, 0.375, 0.25, 0.0625];
    let mut tmp = vec![0.0_f32; w * h * 4];
    for y in 0..h {
        for x in 0..w {
            let mut acc = [0.0_f32; 3];
            for (k, &wt) in weights.iter().enumerate() {
                let sx = (x as isize + k as isize - 2).rem_euclid(w as isize) as usize;
                let i = (y * w + sx) * 4;
                acc[0] += src[i] * wt;
                acc[1] += src[i + 1] * wt;
                acc[2] += src[i + 2] * wt;
            }
            let o = (y * w + x) * 4;
            tmp[o] = acc[0];
            tmp[o + 1] = acc[1];
            tmp[o + 2] = acc[2];
            tmp[o + 3] = 1.0;
        }
    }
    let mut dst = vec![0.0_f32; w * h * 4];
    for y in 0..h {
        for x in 0..w {
            let mut acc = [0.0_f32; 3];
            for (k, &wt) in weights.iter().enumerate() {
                let sy = (y as isize + k as isize - 2).clamp(0, h as isize - 1) as usize;
                let i = (sy * w + x) * 4;
                acc[0] += tmp[i] * wt;
                acc[1] += tmp[i + 1] * wt;
                acc[2] += tmp[i + 2] * wt;
            }
            let o = (y * w + x) * 4;
            dst[o] = acc[0];
            dst[o + 1] = acc[1];
            dst[o + 2] = acc[2];
            dst[o + 3] = 1.0;
        }
    }
    dst
}

fn downsample_2x(src: &[f32], sw: usize, sh: usize, dw: usize, dh: usize) -> Vec<f32> {
    let mut dst = vec![0.0_f32; dw * dh * 4];
    for y in 0..dh {
        let sy0 = (y * 2).min(sh - 1);
        let sy1 = (sy0 + 1).min(sh - 1);
        for x in 0..dw {
            let sx0 = (x * 2) % sw;
            let sx1 = (sx0 + 1) % sw;
            let idx = [
                (sy0 * sw + sx0) * 4,
                (sy0 * sw + sx1) * 4,
                (sy1 * sw + sx0) * 4,
                (sy1 * sw + sx1) * 4,
            ];
            let o = (y * dw + x) * 4;
            for c in 0..3 {
                dst[o + c] = 0.25 * (src[idx[0] + c] + src[idx[1] + c] + src[idx[2] + c] + src[idx[3] + c]);
            }
            dst[o + 3] = 1.0;
        }
    }
    dst
}

#[inline]
fn smoothstep(edge0: f32, edge1: f32, x: f32) -> f32 {
    let t = ((x - edge0) / (edge1 - edge0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}
