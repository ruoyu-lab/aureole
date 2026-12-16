//! 程序化摄影棚 IBL（Studio Softbox / Sky / 自定义 `.hdr`）、多级粗糙度预滤波贴图与 Split-Sum BRDF 查找表（纯 Rust 零外部依赖）。

use std::f32::consts::{PI, TAU};

use aureole::gpu::wgpu;

use crate::light::{Environment3D, EnvironmentBackdrop, HdrImage};
use crate::math::Vec3;

pub(crate) use crate::half::f32_to_f16_bits;

fn rgba_f32_to_f16_bytes(rgba: &[f32]) -> Vec<u8> {
    let mut out = Vec::with_capacity(rgba.len() * 2);
    for &v in rgba {
        let clamped = if v.is_finite() { v.clamp(0.0, 65504.0) } else { 0.0 };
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
    const LUT: &[u8; 64 * 64 * 4] = include_bytes!(concat!(env!("OUT_DIR"), "/ggx.rg16"));
    let tex = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("scene3d.brdf_lut"),
        size: wgpu::Extent3d { width: SIZE, height: SIZE, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rg16Float,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    queue.write_texture(
        tex.as_image_copy(),
        LUT,
        wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(SIZE * 4), rows_per_image: Some(SIZE) },
        wgpu::Extent3d { width: SIZE, height: SIZE, depth_or_array_layers: 1 },
    );
    let view = tex.create_view(&wgpu::TextureViewDescriptor::default());
    (tex, view)
}

/// 等距柱状环境贴图的第 0 级分辨率（光栅 IBL 与路径追踪环境重要性采样共用）
pub(crate) const ENV_WIDTH: u32 = 256;
pub(crate) const ENV_HEIGHT: u32 = 128;

/// 在 CPU 侧生成等距柱状环境贴图第 0 级（线性 RGBA32F，尺寸为 `ENV_WIDTH × ENV_HEIGHT`）
pub(crate) fn build_env_level0(env: &Environment3D) -> Vec<f32> {
    if let Some(hdr) = &env.hdr {
        resample_hdr(hdr, ENV_WIDTH, ENV_HEIGHT)
    } else {
        match env.backdrop {
            EnvironmentBackdrop::Sky => generate_sky_env(ENV_WIDTH, ENV_HEIGHT),
            EnvironmentBackdrop::Gradient { zenith, horizon, ground } => {
                generate_gradient_sky_env(ENV_WIDTH, ENV_HEIGHT, zenith, horizon, ground)
            }
            _ => generate_studio_env(ENV_WIDTH, ENV_HEIGHT, env.dark_backdrop),
        }
    }
}

/// 生成带 7 级预滤波 Mip 链的环境贴图（`256×128 Rgba16Float`）
fn create_environment_texture(device: &wgpu::Device, queue: &wgpu::Queue, env: &Environment3D) -> (wgpu::Texture, wgpu::TextureView, f32) {
    const BASE_W: u32 = ENV_WIDTH;
    const BASE_H: u32 = ENV_HEIGHT;
    const MIP_LEVELS: u32 = 7; // 256x128 -> 4x2

    // 只缓存固定预设的 CPU 字节，不持有设备、场景或用户 HDR 资产。
    static BUILTINS: [std::sync::OnceLock<Vec<Vec<u8>>>; 3] = [const { std::sync::OnceLock::new() }; 3];
    let slot = match (&env.hdr, &env.backdrop) {
        (None, EnvironmentBackdrop::Sky) => Some(2),
        (None, EnvironmentBackdrop::Studio | EnvironmentBackdrop::Solid(_) | EnvironmentBackdrop::Transparent) => {
            Some(usize::from(env.dark_backdrop))
        }
        _ => None,
    };
    let generated;
    let levels = if let Some(index) = slot {
        BUILTINS[index].get_or_init(|| environment_levels(env, MIP_LEVELS))
    } else {
        generated = environment_levels(env, MIP_LEVELS);
        &generated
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

    for (mip, bytes) in (0..MIP_LEVELS).zip(levels) {
        let (cur_w, cur_h) = (BASE_W >> mip, BASE_H >> mip);
        queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &tex,
                mip_level: mip,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            bytes,
            wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(cur_w * 8), rows_per_image: Some(cur_h) },
            wgpu::Extent3d { width: cur_w, height: cur_h, depth_or_array_layers: 1 },
        );
    }

    let view = tex.create_view(&wgpu::TextureViewDescriptor::default());
    (tex, view, (MIP_LEVELS - 1) as f32)
}

fn environment_levels(env: &Environment3D, count: u32) -> Vec<Vec<u8>> {
    let mut level0 = build_env_level0(env);
    let (mut cur_w, mut cur_h) = (ENV_WIDTH, ENV_HEIGHT);
    let mut levels = Vec::with_capacity(count as usize);
    for mip in 0..count {
        levels.push(rgba_f32_to_f16_bytes(&level0));
        if mip + 1 < count {
            let next_w = (cur_w / 2).max(1);
            let next_h = (cur_h / 2).max(1);
            // 先做一轮水平循环模糊再降采样，让粗糙度高光过渡如丝般顺滑且无接缝
            let blurred = blur_equirect(&level0, cur_w as usize, cur_h as usize);
            level0 = downsample_2x(&blurred, cur_w as usize, cur_h as usize, next_w as usize, next_h as usize);
            cur_w = next_w;
            cur_h = next_h;
        }
    }

    levels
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
    let z = zenith.to_linear();
    let hz = horizon.to_linear();
    let g = ground.to_linear();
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
