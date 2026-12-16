//! 路径追踪场景数据打包：材质存储缓冲、贴图绑定数组（或无数组回退）、
//! 环境贴图亮度 CDF（2D `R32Float` 纹理）与 GGX 能量补偿 LUT。

use std::collections::HashMap;
use std::f32::consts::TAU;

use aureole::gpu::wgpu;

use crate::light::Environment3D;
use crate::pbr::{AlphaMode, Material3D};
use crate::renderer::ibl::{ENV_HEIGHT, ENV_WIDTH, build_env_level0, f32_to_f16_bits};
use crate::renderer::{GpuMaterial, GpuTexture, create_buffer_init};
use crate::scene::{MaterialId, TextureId};

/// 单个 `PtMaterial` 在 GPU 存储缓冲中的字节步长（11 个 `vec4` = 176 字节）
pub(crate) const PT_MAT_STRIDE: u64 = 176;

/// 路径追踪用的材质、贴图索引表与环境重要性采样数据
pub(crate) struct PtSceneData {
    pub(crate) mat_buf: wgpu::Buffer,
    mat_capacity: u64,
    pub(crate) mat_indices: HashMap<MaterialId, u32>,
    pub(crate) _env_cdf_tex: wgpu::Texture,
    pub(crate) env_cdf_view: wgpu::TextureView,
    pub(crate) env_has_cdf: bool,
    pub(crate) env_version: u64,
    pub(crate) _brdf_tex: wgpu::Texture,
    pub(crate) brdf_view: wgpu::TextureView,
    pub(crate) brdf_sampler: wgpu::Sampler,
    pub(crate) tex_sampler: wgpu::Sampler,
    pub(crate) tex_bind_group: Option<wgpu::BindGroup>,
    last_scene_rev: u64,
    warned_custom_shader: bool,
    warned_no_binding_array: bool,
}

/// 同步场景数据后的状态标记
pub(crate) struct SceneDataSync {
    /// 存储缓冲句柄变化（需要重建 `@group(1)` 绑定组）
    pub(crate) rebind_scene: bool,
    /// 环境 CDF 纹理变化（需要重建 `@group(0)` 绑定组）
    pub(crate) rebind_frame: bool,
    /// 当前所需贴图槽位数（用于检查是否超出当前绑定数组容量）
    pub(crate) needed_textures: u32,
}

impl PtSceneData {
    /// 初始化占位缓冲、环境 CDF 纹理、采样器与高度相关 Smith GGX 能量补偿查找表
    pub(crate) fn new(device: &wgpu::Device, queue: &wgpu::Queue) -> Self {
        let mat_buf = create_buffer_init(
            device,
            queue,
            "scene3d.pt_materials",
            &[0u8; PT_MAT_STRIDE as usize],
            wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
        );
        // 环境 CDF 存在 (ENV_WIDTH + 1) × (ENV_HEIGHT + 1) 的 R32Float 纹理里：
        // 第 0 行为行边缘 CDF [0..=H]，第 1..=H 行为各行条件 CDF [0..=W]；不占用存储缓冲槽位
        let env_cdf_tex = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("scene3d.pt_env_cdf_tex"),
            size: wgpu::Extent3d {
                width: ENV_WIDTH + 1,
                height: ENV_HEIGHT + 1,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::R32Float,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        let env_cdf_view = env_cdf_tex.create_view(&wgpu::TextureViewDescriptor::default());

        let (brdf_tex, brdf_view) = create_ggx_energy_lut(device, queue);
        let brdf_sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("scene3d.pt_brdf_sampler"),
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        let tex_sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("scene3d.pt_tex_sampler"),
            address_mode_u: wgpu::AddressMode::Repeat,
            address_mode_v: wgpu::AddressMode::Repeat,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            mipmap_filter: wgpu::MipmapFilterMode::Linear,
            ..Default::default()
        });
        Self {
            mat_buf,
            mat_capacity: PT_MAT_STRIDE,
            mat_indices: HashMap::new(),
            _env_cdf_tex: env_cdf_tex,
            env_cdf_view,
            env_has_cdf: false,
            env_version: u64::MAX,
            _brdf_tex: brdf_tex,
            brdf_view,
            brdf_sampler,
            tex_sampler,
            tex_bind_group: None,
            last_scene_rev: u64::MAX,
            warned_custom_shader: false,
            warned_no_binding_array: false,
        }
    }

    /// 同步材质、贴图绑定数组（或无数组回退）与环境贴图 CDF
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn sync(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        scene_rev: u64,
        env: &Environment3D,
        env_version: u64,
        gpu_materials: &HashMap<MaterialId, GpuMaterial>,
        gpu_textures: &HashMap<TextureId, GpuTexture>,
        default_white_view: &wgpu::TextureView,
        ui_textures_changed: bool,
        tex_bgl: &wgpu::BindGroupLayout,
        tex_array_count: u32,
        supports_binding_array: bool,
    ) -> SceneDataSync {
        let mut rebind_scene = false;
        let mut rebind_frame = false;

        // 1. 环境贴图亮度边缘/条件 CDF（写入 2D R32Float 纹理，环境版本变化时在 CPU 重算一次）
        if self.env_version != env_version {
            let level0 = build_env_level0(env);
            let w = ENV_WIDTH as usize;
            let h = ENV_HEIGHT as usize;
            let (cdf, has_cdf) = build_env_cdf(&level0, w, h);
            let row_w = w + 1;
            let tex_h = h + 1;
            let mut tex_floats = vec![0.0_f32; row_w * tex_h];
            // 第 0 行：行边缘 CDF [0..=h]
            tex_floats[..=h].copy_from_slice(&cdf[..=h]);
            // 第 1..=h 行：每行条件 CDF [0..=w]
            for y in 0..h {
                let src_base = (h + 1) + y * (w + 1);
                let dst_base = (y + 1) * row_w;
                tex_floats[dst_base..dst_base + row_w].copy_from_slice(&cdf[src_base..src_base + row_w]);
            }
            let mut bytes = Vec::with_capacity(tex_floats.len() * 4);
            for v in tex_floats {
                bytes.extend_from_slice(&v.to_ne_bytes());
            }
            queue.write_texture(
                self._env_cdf_tex.as_image_copy(),
                &bytes,
                wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some((row_w * 4) as u32),
                    rows_per_image: Some(tex_h as u32),
                },
                wgpu::Extent3d { width: row_w as u32, height: tex_h as u32, depth_or_array_layers: 1 },
            );
            self.env_has_cdf = has_cdf;
            self.env_version = env_version;
            rebind_frame = true;
        }

        // 2. 材质、贴图数组与局部光源（仅场景版本或 UI 贴图变化时重打包）
        let mut needed_textures = 1u32;
        if self.last_scene_rev != scene_rev || ui_textures_changed || self.tex_bind_group.is_none() {
            let mut tex_ids: Vec<TextureId> = gpu_textures.keys().copied().collect();
            tex_ids.sort_unstable();
            let mut tex_index_map: HashMap<TextureId, i32> = HashMap::new();
            let mut views: Vec<&wgpu::TextureView> = Vec::new();

            if supports_binding_array {
                let max_slots = tex_array_count.max(1) as usize;
                views.reserve(tex_ids.len().min(max_slots).max(1));
                for id in &tex_ids {
                    if views.len() >= max_slots {
                        break;
                    }
                    if let Some(gt) = gpu_textures.get(id) {
                        tex_index_map.insert(*id, views.len() as i32);
                        views.push(&gt.view);
                    }
                }
                needed_textures = (tex_ids.len() as u32).max(1);
            } else if !tex_ids.is_empty() && !self.warned_no_binding_array {
                self.warned_no_binding_array = true;
                tracing::warn!("当前 GPU 设备不支持贴图绑定数组，软件路径追踪将跳过材质贴图并按基础色渲染");
            }

            // 打包材质存储缓冲
            let mut mat_ids: Vec<MaterialId> = gpu_materials.keys().copied().collect();
            mat_ids.sort_unstable();
            self.mat_indices.clear();
            let mut mat_bytes = Vec::with_capacity(mat_ids.len().max(1) * PT_MAT_STRIDE as usize);
            for (idx, id) in mat_ids.iter().enumerate() {
                self.mat_indices.insert(*id, idx as u32);
                let mat = &gpu_materials[id].cached;
                if mat.shader.is_some() && !self.warned_custom_shader {
                    self.warned_custom_shader = true;
                    tracing::warn!("路径追踪暂不支持自定义表面着色器，已按材质的标准物理参数渲染");
                }
                pack_pt_mat(&mut mat_bytes, mat, &tex_index_map);
            }
            if mat_bytes.is_empty() {
                pack_pt_mat(&mut mat_bytes, &Material3D::default(), &tex_index_map);
            }
            let mat_needed = mat_bytes.len() as u64;
            if mat_needed > self.mat_capacity {
                let next_cap = mat_needed.next_power_of_two().max(PT_MAT_STRIDE * 16);
                self.mat_buf = device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("scene3d.pt_materials"),
                    size: next_cap,
                    usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                });
                self.mat_capacity = next_cap;
                rebind_scene = true;
            }
            queue.write_buffer(&self.mat_buf, 0, &mat_bytes);

            // 构建 `@group(2)` 贴图绑定组
            if supports_binding_array {
                let max_slots = tex_array_count.max(1) as usize;
                let partially_bound = device.features().contains(wgpu::Features::PARTIALLY_BOUND_BINDING_ARRAY);
                if views.is_empty() {
                    views.push(default_white_view);
                }
                if !partially_bound || max_slots <= 256 {
                    while views.len() < max_slots {
                        views.push(default_white_view);
                    }
                }
                self.tex_bind_group = Some(device.create_bind_group(&wgpu::BindGroupDescriptor {
                    label: Some("scene3d.pt_tex_bg"),
                    layout: tex_bgl,
                    entries: &[
                        wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureViewArray(&views) },
                        wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::Sampler(&self.tex_sampler) },
                    ],
                }));
            } else {
                self.tex_bind_group = Some(device.create_bind_group(&wgpu::BindGroupDescriptor {
                    label: Some("scene3d.pt_tex_fallback_bg"),
                    layout: tex_bgl,
                    entries: &[
                        wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(default_white_view) },
                        wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::Sampler(&self.tex_sampler) },
                    ],
                }));
            }

            self.last_scene_rev = scene_rev;
        }

        SceneDataSync { rebind_scene, rebind_frame, needed_textures }
    }

    /// 绑定数组容量增长后强制下次重新构建贴图绑定组
    pub(crate) fn invalidate_tex_bind_group(&mut self) {
        self.tex_bind_group = None;
    }
}

#[inline]
fn push_f4(out: &mut Vec<u8>, v: [f32; 4]) {
    for f in v {
        out.extend_from_slice(&f.to_ne_bytes());
    }
}

#[inline]
fn push_i4(out: &mut Vec<u8>, v: [i32; 4]) {
    for i in v {
        out.extend_from_slice(&i.to_ne_bytes());
    }
}

fn pack_pt_mat(out: &mut Vec<u8>, mat: &Material3D, tex_map: &HashMap<TextureId, i32>) {
    let lookup = |slot: Option<TextureId>| slot.and_then(|id| tex_map.get(&id).copied()).unwrap_or(-1);
    let (alpha_mode, alpha_cutoff) = match mat.alpha_mode {
        AlphaMode::Opaque => (0i32, -1.0f32),
        AlphaMode::Mask(c) => (1i32, c),
        AlphaMode::Blend => (2i32, -1.0f32),
    };
    let (sin_r, cos_r) = mat.uv_rotation.sin_cos();
    let flags = i32::from(mat.double_sided) | (i32::from(mat.unlit) << 1) | (i32::from(mat.pixelated) << 2);
    let grid = (i32::from(mat.tile_grid[0].clamp(1, 4095)) << 12) | i32::from(mat.tile_grid[1].clamp(1, 4095));

    let (vol_density, vol_albedo, vol_g) = match mat.volume {
        Some(v) if v.density > 1e-6 => (
            v.density.max(0.0),
            [
                v.scattering_color[0].clamp(0.0, 1.0),
                v.scattering_color[1].clamp(0.0, 1.0),
                v.scattering_color[2].clamp(0.0, 1.0),
            ],
            v.anisotropy.clamp(-0.99, 0.99),
        ),
        _ => (0.0, [0.0; 3], 0.0),
    };
    let (sss_color, sss_radius) = match mat.subsurface {
        Some(s) if s.radius > 1e-5 => (
            [s.color[0].clamp(0.0, 1.0), s.color[1].clamp(0.0, 1.0), s.color[2].clamp(0.0, 1.0)],
            s.radius.max(0.0),
        ),
        _ => ([0.0; 3], 0.0),
    };

    push_f4(out, mat.base_color);
    push_f4(out, [mat.emissive[0], mat.emissive[1], mat.emissive[2], alpha_cutoff]);
    push_f4(out, [mat.metallic, mat.roughness, mat.reflectance, mat.clearcoat]);
    push_f4(out, [mat.clearcoat_roughness, mat.normal_scale, mat.occlusion_strength, mat.transmission]);
    push_f4(out, [mat.ior, mat.thickness, cos_r, sin_r]);
    push_f4(out, [mat.attenuation_color[0], mat.attenuation_color[1], mat.attenuation_color[2], vol_g]);
    push_f4(out, [mat.uv_scale[0], mat.uv_scale[1], mat.uv_offset[0], mat.uv_offset[1]]);
    push_f4(out, [vol_albedo[0], vol_albedo[1], vol_albedo[2], vol_density]);
    push_f4(out, [sss_color[0], sss_color[1], sss_color[2], sss_radius]);
    push_i4(
        out,
        [
            lookup(mat.base_color_texture),
            lookup(mat.metallic_roughness_texture),
            lookup(mat.normal_texture),
            lookup(mat.occlusion_texture),
        ],
    );
    push_i4(out, [lookup(mat.emissive_texture), alpha_mode, flags, grid]);
}

/// 由等距柱状投影线性 RGBA 环境图构造亮度的边缘/条件累积分布函数（`[0..H+1]` 为行边缘 CDF，之后逐行放 `W+1` 个列条件 CDF）。
/// 每个纹素权重为 `luminance * sin(theta)`，匹配球面立体角测度。若整张环境全黑返回 `has_cdf = false`
pub(crate) fn build_env_cdf(rgba: &[f32], w: usize, h: usize) -> (Vec<f32>, bool) {
    let mut cdf = vec![0.0_f32; (h + 1) + h * (w + 1)];
    let mut row_sums = vec![0.0_f64; h];
    let mut total_sum = 0.0_f64;

    for (y, row_sum) in row_sums.iter_mut().enumerate() {
        let theta = ((y as f64 + 0.5) / h as f64) * std::f64::consts::PI;
        let sin_theta = theta.sin().max(1e-6);
        let row_base = (h + 1) + y * (w + 1);
        let mut accum = 0.0_f64;
        cdf[row_base] = 0.0;
        for x in 0..w {
            let i = (y * w + x) * 4;
            let luma = (0.2126 * f64::from(rgba[i].max(0.0))
                + 0.7152 * f64::from(rgba[i + 1].max(0.0))
                + 0.0722 * f64::from(rgba[i + 2].max(0.0)))
            .max(0.0);
            accum += luma * sin_theta;
            cdf[row_base + x + 1] = accum as f32;
        }
        *row_sum = accum;
        total_sum += accum;
        if accum > 1e-12 {
            let inv = 1.0 / accum;
            for v in &mut cdf[row_base + 1..row_base + w + 1] {
                *v = ((f64::from(*v) * inv).clamp(0.0, 1.0)) as f32;
            }
            cdf[row_base + w] = 1.0;
        } else {
            for (x, v) in cdf[row_base..row_base + w + 1].iter_mut().enumerate() {
                *v = x as f32 / w as f32;
            }
        }
    }

    if total_sum <= 1e-12 {
        for (y, v) in cdf.iter_mut().enumerate().take(h + 1) {
            *v = y as f32 / h as f32;
        }
        return (cdf, false);
    }

    let mut marg_accum = 0.0_f64;
    cdf[0] = 0.0;
    for (y, &rs) in row_sums.iter().enumerate() {
        marg_accum += rs;
        cdf[y + 1] = ((marg_accum / total_sum).clamp(0.0, 1.0)) as f32;
    }
    cdf[h] = 1.0;
    (cdf, true)
}

/// 预计算 32×32 高度相关 Smith GGX `(scale, bias)` 能量查找表（VNDF 重要采样）：
/// 满足 `E_ggx(n·v, roughness) = scale + bias` 与 `R_spec_single(n·v, roughness) = F0 * scale + bias`，
/// 配合多重散射能量补偿可保证漫反射与粗糙金属在均匀白炉环境下的精确能量守恒
fn create_ggx_energy_lut(device: &wgpu::Device, queue: &wgpu::Queue) -> (wgpu::Texture, wgpu::TextureView) {
    const SIZE: u32 = 32;
    const SAMPLES: u32 = 64;
    let mut data = vec![0.0_f32; (SIZE * SIZE * 4) as usize];

    for y in 0..SIZE {
        let roughness = ((y as f32 + 0.5) / SIZE as f32).clamp(0.04, 1.0);
        let a = (roughness * roughness).max(0.0016);
        let a2 = a * a;
        for x in 0..SIZE {
            let n_dot_v = ((x as f32 + 0.5) / SIZE as f32).clamp(0.004, 1.0);
            let vx = (1.0 - n_dot_v * n_dot_v).max(0.0).sqrt();
            let vz = n_dot_v;
            let sv = (n_dot_v * n_dot_v * (1.0 - a2) + a2).sqrt();

            let mut scale = 0.0_f32;
            let mut bias = 0.0_f32;
            for i in 0..SAMPLES {
                let u1 = (i as f32 + 0.5) / SAMPLES as f32;
                let u2 = radical_inverse_vdc(i);
                let vh_raw = [a * vx, 0.0, vz];
                let vh_len = (vh_raw[0] * vh_raw[0] + vh_raw[2] * vh_raw[2]).sqrt().max(1e-7);
                let (vhx, vhz) = (vh_raw[0] / vh_len, vh_raw[2] / vh_len);
                let r = u1.clamp(0.0, 0.999_999).sqrt();
                let phi = TAU * u2;
                let p1 = r * phi.cos();
                let s = 0.5 * (1.0 + vhz);
                let p2 = (1.0 - s) * (1.0 - p1 * p1).max(0.0).sqrt() + s * (r * phi.sin());
                let p3 = (1.0 - p1 * p1 - p2 * p2).max(0.0).sqrt();
                let nhx = -vhz * p2 + vhx * p3;
                let nhy = p1;
                let nhz = vhx * p2 + vhz * p3;
                let hx_u = a * nhx;
                let hy_u = a * nhy;
                let hz_u = nhz.max(0.0);
                let h_len = (hx_u * hx_u + hy_u * hy_u + hz_u * hz_u).sqrt().max(1e-7);
                let (hx, hy, hz) = (hx_u / h_len, hy_u / h_len, hz_u / h_len);
                let _ = hy;
                let v_dot_h = (vx * hx + vz * hz).clamp(0.0, 1.0);
                let n_dot_l = 2.0 * v_dot_h * hz - vz;
                if n_dot_l > 0.0 {
                    let sl = (n_dot_l * n_dot_l * (1.0 - a2) + a2).sqrt();
                    let g2_over_g1 = n_dot_l * (n_dot_v + sv) / (n_dot_l * sv + n_dot_v * sl).max(1e-6);
                    let fc = (1.0 - v_dot_h).powi(5);
                    scale += (1.0 - fc) * g2_over_g1;
                    bias += fc * g2_over_g1;
                }
            }
            let idx = ((y * SIZE + x) * 4) as usize;
            data[idx] = scale / SAMPLES as f32;
            data[idx + 1] = bias / SAMPLES as f32;
            data[idx + 2] = 0.0;
            data[idx + 3] = 1.0;
        }
    }

    let mut bytes = Vec::with_capacity(data.len() * 2);
    for v in data {
        bytes.extend_from_slice(&f32_to_f16_bits(v.clamp(0.0, 1.0)).to_ne_bytes());
    }
    let tex = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("scene3d.pt_ggx_lut"),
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
