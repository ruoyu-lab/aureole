//! 3D Clustered Forward 多光源分簇引擎（16×9×24 = 3,456 空间视锥体簇，支持最多 256 盏动态点光源与聚光灯）
//! 与按需懒分配的局部光源阴影图集（`512×512×12` `Depth32Float`，支持最多 12 盏聚光灯、2 盏 6 面 360° 全向点光源或任意混排）。

use aureole::gpu::wgpu;

use crate::camera::{Camera3D, Projection3D};
use crate::light::{PointLight, SpotLight};
use crate::math::{Frustum, Mat4, Vec3};

/// 屏幕水平方向分簇列数
pub(crate) const CLUSTER_X: usize = 16;
/// 屏幕垂直方向分簇行数
pub(crate) const CLUSTER_Y: usize = 9;
/// 视图深度方向分簇切片数（透视对数切片 / 正交线性切片）
pub(crate) const CLUSTER_Z: usize = 24;
/// 总视锥体簇数（`16 × 9 × 24 = 3456`）
pub(crate) const TOTAL_CLUSTERS: usize = CLUSTER_X * CLUSTER_Y * CLUSTER_Z;
/// 单帧支持的动态局部光源上限（点光源 + 聚光灯合计）
pub(crate) const MAX_LOCAL_LIGHTS: usize = 256;
/// 单簇内记录的光源索引上限（防止极端重叠时缓冲无限膨胀）
pub(crate) const MAX_LIGHTS_PER_CLUSTER: u32 = 64;
/// 单个 `LocalLightGpu` 在 GPU 只读存储缓冲中的字节步长
pub(crate) const LOCAL_LIGHT_STRIDE: usize = 64;

/// 局部光阴影图集单层边长（`512×512×12` `Depth32Float` 共约 12 MB，未启用时零显存分配）
pub(crate) const LOCAL_SHADOW_SIZE: u32 = 512;
/// 局部光阴影图集最大深度层数（聚光灯占 1 层，全向点光源占 6 层）
pub(crate) const MAX_LOCAL_SHADOW_SLOTS: usize = 12;
/// 局部光阴影渲染通道每层动态偏移 uniform 步长（满足金属/Vulkan/DX12 256 字节对齐）
pub(crate) const LOCAL_SHADOW_UNIFORM_STRIDE: u64 = 256;
/// `LocalShadowVps` 片段 uniform 缓冲总字节数（`12 × 64 = 768`）
pub(crate) const LOCAL_SHADOW_VP_UNIFORM_SIZE: u64 = (MAX_LOCAL_SHADOW_SLOTS * 64) as u64;

/// 单个待渲染的局部光阴影图集槽位
#[derive(Clone, Copy, Debug)]
pub(crate) struct LocalShadowSlot {
    /// 对应局部光（或点光源立方体单面）的标准深度 `[0, 1]` 视图投影矩阵
    pub(crate) light_vp: Mat4,
    /// 6 平面局部阴影视锥（用于剔除不在该局部光照射范围内的投射批次）
    pub(crate) frustum: Frustum,
    /// 图集目标数组层索引（`0..12`）
    pub(crate) layer: u32,
}

/// 单帧打包完成的 3D Clustered Forward 光源与局部阴影上传数据
pub(crate) struct ClusteredLightFrame {
    /// 打包后的 `array<LocalLightGpu>` 字节流（至少 64 字节）
    pub(crate) light_bytes: Vec<u8>,
    /// 打包后的 `array<u32>` 簇表（前 `TOTAL_CLUSTERS * 2` 为 `(offset, count)`，后接光源索引数组）
    pub(crate) cluster_u32s: Vec<u32>,
    /// 当帧待渲染的局部光阴影图集槽位列表（无局部阴影光源时为空）
    pub(crate) shadow_slots: Vec<LocalShadowSlot>,
    /// 全部 12 槽位的 `mat4x4<f32>` 紧凑字节流（固定 768 字节，供片段着色器采样）
    pub(crate) shadow_vp_bytes: Vec<u8>,
    /// 当帧生效的局部光源总数（已过滤零强度/零半径光源，上限 256）
    pub(crate) active_lights: u32,
    /// 当帧获得局部阴影槽位的局部光源盏数
    pub(crate) local_shadow_casters: u32,
    /// 深度分簇近边界（透视正深度；正交为视图空间近平面）
    pub(crate) z_near: f32,
    /// 深度分簇远边界
    pub(crate) z_far: f32,
    /// 片段着色器复用的深度归一化系数（透视为 `1 / ln(z_far / z_near)`，正交为 `1 / (z_far - z_near)`）
    pub(crate) inv_depth_scale: f32,
}

/// 懒分配的局部光阴影图集 GPU 资源
struct LocalShadowAtlas {
    _texture: wgpu::Texture,
    array_view: wgpu::TextureView,
    layer_views: [wgpu::TextureView; MAX_LOCAL_SHADOW_SLOTS],
    uniform_buf: wgpu::Buffer,
    bind_group: wgpu::BindGroup,
}

/// 局部光阴影图集管理器：无局部阴影光源时仅持有一个 `1×1×1` 占位深度纹理（0 MB 显存），
/// 首次遇到 `cast_shadows == true` 的聚光灯或点光源时再按需创建 `512×512×12` 图集。
pub(crate) struct LocalShadowResources {
    _dummy_tex: wgpu::Texture,
    dummy_view: wgpu::TextureView,
    atlas: Option<LocalShadowAtlas>,
}

impl LocalShadowResources {
    pub(crate) fn new(device: &wgpu::Device) -> Self {
        let dummy_tex = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("scene3d.local_shadow_dummy"),
            size: wgpu::Extent3d { width: 1, height: 1, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Depth32Float,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        });
        let dummy_view = dummy_tex.create_view(&wgpu::TextureViewDescriptor {
            label: Some("scene3d.local_shadow_dummy_view"),
            dimension: Some(wgpu::TextureViewDimension::D2Array),
            ..Default::default()
        });
        Self { _dummy_tex: dummy_tex, dummy_view, atlas: None }
    }

    /// 获取供 `Frame` BindGroup `@binding(11)` 使用的 `texture_depth_2d_array` 视图
    pub(crate) fn array_view(&self) -> &wgpu::TextureView {
        match &self.atlas {
            Some(atlas) => &atlas.array_view,
            None => &self.dummy_view,
        }
    }

    /// 当存在局部阴影需求时按需分配 `512×512×12` 图集；若本次触发了新建，返回 `true` 提示重建 `Frame` BindGroup
    pub(crate) fn ensure_atlas(
        &mut self,
        device: &wgpu::Device,
        shadow_bgl: &wgpu::BindGroupLayout,
        skin_buf: &wgpu::Buffer,
        clip_buf: &wgpu::Buffer,
        need_atlas: bool,
    ) -> bool {
        if !need_atlas || self.atlas.is_some() {
            return false;
        }
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("scene3d.local_shadow_atlas"),
            size: wgpu::Extent3d {
                width: LOCAL_SHADOW_SIZE,
                height: LOCAL_SHADOW_SIZE,
                depth_or_array_layers: MAX_LOCAL_SHADOW_SLOTS as u32,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Depth32Float,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        });
        let array_view = texture.create_view(&wgpu::TextureViewDescriptor {
            label: Some("scene3d.local_shadow_atlas_array_view"),
            dimension: Some(wgpu::TextureViewDimension::D2Array),
            ..Default::default()
        });
        let layer_views = std::array::from_fn(|i| {
            texture.create_view(&wgpu::TextureViewDescriptor {
                label: Some("scene3d.local_shadow_layer_view"),
                dimension: Some(wgpu::TextureViewDimension::D2),
                base_array_layer: i as u32,
                array_layer_count: Some(1),
                ..Default::default()
            })
        });
        let uniform_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("scene3d.local_shadow_uniforms"),
            size: LOCAL_SHADOW_UNIFORM_STRIDE * MAX_LOCAL_SHADOW_SLOTS as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let bind_group = build_local_shadow_bg(device, shadow_bgl, &uniform_buf, skin_buf, clip_buf);
        self.atlas = Some(LocalShadowAtlas { _texture: texture, array_view, layer_views, uniform_buf, bind_group });
        true
    }

    /// 蒙皮存储缓冲扩容后同步重绑局部阴影通道 BindGroup
    pub(crate) fn rebind_skin(
        &mut self,
        device: &wgpu::Device,
        shadow_bgl: &wgpu::BindGroupLayout,
        skin_buf: &wgpu::Buffer,
        clip_buf: &wgpu::Buffer,
    ) {
        if let Some(atlas) = &mut self.atlas {
            atlas.bind_group = build_local_shadow_bg(device, shadow_bgl, &atlas.uniform_buf, skin_buf, clip_buf);
        }
    }

    /// 上传各激活槽位的 `light_vp` 与当前帧时间到动态偏移 uniform 缓冲，并返回图集绑定组与层视图切片供阴影通道绘制
    pub(crate) fn prepare_pass(
        &self,
        queue: &wgpu::Queue,
        slots: &[LocalShadowSlot],
        time: f32,
    ) -> Option<(&wgpu::BindGroup, &[wgpu::TextureView; MAX_LOCAL_SHADOW_SLOTS])> {
        let atlas = self.atlas.as_ref()?;
        if slots.is_empty() {
            return None;
        }
        let mut buf = vec![0u8; (LOCAL_SHADOW_UNIFORM_STRIDE as usize) * MAX_LOCAL_SHADOW_SLOTS];
        let mut mat_bytes = Vec::with_capacity(64);
        let time_bytes = time.to_ne_bytes();
        for slot in slots {
            let idx = slot.layer as usize;
            if idx < MAX_LOCAL_SHADOW_SLOTS {
                mat_bytes.clear();
                slot.light_vp.write_bytes(&mut mat_bytes);
                let start = idx * LOCAL_SHADOW_UNIFORM_STRIDE as usize;
                buf[start..start + 64].copy_from_slice(&mat_bytes);
                buf[start + 64..start + 68].copy_from_slice(&time_bytes);
            }
        }
        queue.write_buffer(&atlas.uniform_buf, 0, &buf);
        Some((&atlas.bind_group, &atlas.layer_views))
    }
}

fn build_local_shadow_bg(
    device: &wgpu::Device,
    bgl: &wgpu::BindGroupLayout,
    uniform_buf: &wgpu::Buffer,
    skin_buf: &wgpu::Buffer,
    clip_buf: &wgpu::Buffer,
) -> wgpu::BindGroup {
    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("scene3d.local_shadow_bg"),
        layout: bgl,
        entries: &[
            wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                    buffer: uniform_buf,
                    offset: 0,
                    size: std::num::NonZeroU64::new(80),
                }),
            },
            wgpu::BindGroupEntry { binding: 1, resource: skin_buf.as_entire_binding() },
            wgpu::BindGroupEntry { binding: 2, resource: clip_buf.as_entire_binding() },
        ],
    })
}

#[derive(Clone, Copy)]
enum LightKind {
    Point(PointLight),
    Spot(SpotLight),
}

struct CandidateLight {
    kind: LightKind,
    cast_shadows: bool,
    dist_sq_cam: f32,
    bound_center: Vec3,
    bound_radius: f32,
    shadow_base: f32,
    world_texel_per_unit: f32,
}

/// 计算聚光灯截球圆锥的紧密外接球（相比 `(pos, range)` 可将分簇重叠量降低约 3–4×）
fn spot_bounding_sphere(pos: Vec3, dir: Vec3, range: f32, outer_angle: f32) -> (Vec3, f32) {
    let d = dir.normalize_or_zero();
    let theta = outer_angle.clamp(0.01, std::f32::consts::FRAC_PI_2 - 0.01);
    if theta > std::f32::consts::FRAC_PI_4 {
        let center = pos + d * (range * theta.cos());
        let radius = range * theta.sin();
        (center, radius)
    } else {
        let radius = range / (2.0 * theta.cos().max(1e-4));
        let center = pos + d * radius;
        (center, radius)
    }
}

/// 在 CPU 侧完成 256 盏局部光筛选、局部阴影图集槽位分配与 `16×9×24` 视锥体簇索引构建
pub(crate) fn build_clustered_lights(
    camera: Camera3D,
    view: Mat4,
    proj: Mat4,
    point_lights: &[PointLight],
    spot_lights: &[SpotLight],
) -> ClusteredLightFrame {
    let mut candidates: Vec<CandidateLight> = Vec::with_capacity((point_lights.len() + spot_lights.len()).min(MAX_LOCAL_LIGHTS + 16));

    for &pl in point_lights {
        if pl.intensity <= 1e-4 || pl.range <= 1e-3 {
            continue;
        }
        candidates.push(CandidateLight {
            kind: LightKind::Point(pl),
            cast_shadows: pl.cast_shadows,
            dist_sq_cam: (pl.position - camera.position).length_squared(),
            bound_center: pl.position,
            bound_radius: pl.range,
            shadow_base: -1.0,
            world_texel_per_unit: 0.0,
        });
    }

    for &sl in spot_lights {
        if sl.intensity <= 1e-4 || sl.range <= 1e-3 {
            continue;
        }
        let (bc, br) = spot_bounding_sphere(sl.position, sl.direction, sl.range, sl.outer_angle);
        candidates.push(CandidateLight {
            kind: LightKind::Spot(sl),
            cast_shadows: sl.cast_shadows,
            dist_sq_cam: (sl.position - camera.position).length_squared(),
            bound_center: bc,
            bound_radius: br,
            shadow_base: -1.0,
            world_texel_per_unit: 0.0,
        });
    }

    // 超出 256 盏上限时优先保留开启阴影及离相机更近的局部光源
    if candidates.len() > MAX_LOCAL_LIGHTS {
        candidates.sort_by(|a, b| {
            b.cast_shadows
                .cmp(&a.cast_shadows)
                .then_with(|| a.dist_sq_cam.total_cmp(&b.dist_sq_cam))
        });
        candidates.truncate(MAX_LOCAL_LIGHTS);
    }

    // 为开启 `cast_shadows` 的局部光分配局部阴影图集槽位（按离相机远近优先，上限 12 层）
    let mut shadow_order: Vec<usize> = candidates
        .iter()
        .enumerate()
        .filter_map(|(i, c)| c.cast_shadows.then_some(i))
        .collect();
    if shadow_order.len() > 1 {
        shadow_order.sort_by(|&a, &b| candidates[a].dist_sq_cam.total_cmp(&candidates[b].dist_sq_cam));
    }

    let mut shadow_slots: Vec<LocalShadowSlot> = Vec::new();
    let mut shadow_vps = [Mat4::IDENTITY; MAX_LOCAL_SHADOW_SLOTS];
    let mut local_shadow_casters = 0u32;

    // 立方体 6 面方向与朝上向量；将半视场扩大 4 纹素边距，确保 9-tap PCF 跨越面边界时零接缝
    const CUBE_FACES: [(Vec3, Vec3); 6] = [
        (Vec3::new(1.0, 0.0, 0.0), Vec3::new(0.0, -1.0, 0.0)),
        (Vec3::new(-1.0, 0.0, 0.0), Vec3::new(0.0, -1.0, 0.0)),
        (Vec3::new(0.0, 1.0, 0.0), Vec3::new(0.0, 0.0, 1.0)),
        (Vec3::new(0.0, -1.0, 0.0), Vec3::new(0.0, 0.0, -1.0)),
        (Vec3::new(0.0, 0.0, 1.0), Vec3::new(0.0, -1.0, 0.0)),
        (Vec3::new(0.0, 0.0, -1.0), Vec3::new(0.0, -1.0, 0.0)),
    ];
    let point_half_tan = 1.0 + 4.0 / LOCAL_SHADOW_SIZE as f32;
    let point_fov_y = 2.0 * point_half_tan.atan();

    for idx in shadow_order {
        match candidates[idx].kind {
            LightKind::Spot(sl) => {
                if shadow_slots.len() + 1 > MAX_LOCAL_SHADOW_SLOTS {
                    continue;
                }
                let layer = shadow_slots.len();
                let outer = sl.outer_angle.clamp(0.05, std::f32::consts::FRAC_PI_2 - 0.02);
                let fov_y = (outer * 2.0).clamp(0.1, std::f32::consts::PI - 0.04);
                let near = (sl.range * 0.015).clamp(0.05, 0.25);
                let dir = sl.direction.normalize_or_zero();
                let up = if dir.y.abs() > 0.95 { Vec3::Z } else { Vec3::Y };
                let light_view = Mat4::look_at_rh(sl.position, sl.position + dir, up);
                let light_proj = Mat4::perspective_rh(fov_y, 1.0, near, sl.range);
                let light_vp = light_proj * light_view;
                shadow_vps[layer] = light_vp;
                shadow_slots.push(LocalShadowSlot {
                    light_vp,
                    frustum: Frustum::from_view_proj_standard_z(light_vp),
                    layer: layer as u32,
                });
                candidates[idx].shadow_base = layer as f32;
                candidates[idx].world_texel_per_unit = (2.0 * (fov_y * 0.5).tan()) / LOCAL_SHADOW_SIZE as f32;
                local_shadow_casters += 1;
            }
            LightKind::Point(pl) => {
                if shadow_slots.len() + 6 > MAX_LOCAL_SHADOW_SLOTS {
                    continue;
                }
                let base_layer = shadow_slots.len();
                let near = (pl.range * 0.015).clamp(0.05, 0.25);
                let light_proj = Mat4::perspective_rh(point_fov_y, 1.0, near, pl.range);
                for (face, (dir, up)) in CUBE_FACES.iter().enumerate() {
                    let layer = base_layer + face;
                    let light_view = Mat4::look_at_rh(pl.position, pl.position + *dir, *up);
                    let light_vp = light_proj * light_view;
                    shadow_vps[layer] = light_vp;
                    shadow_slots.push(LocalShadowSlot {
                        light_vp,
                        frustum: Frustum::from_view_proj_standard_z(light_vp),
                        layer: layer as u32,
                    });
                }
                candidates[idx].shadow_base = base_layer as f32;
                candidates[idx].world_texel_per_unit = (2.0 * point_half_tan) / LOCAL_SHADOW_SIZE as f32;
                local_shadow_casters += 1;
            }
        }
    }

    let mut shadow_vp_bytes = Vec::with_capacity(LOCAL_SHADOW_VP_UNIFORM_SIZE as usize);
    for mat in &shadow_vps {
        mat.write_bytes(&mut shadow_vp_bytes);
    }

    // 确定深度分簇范围（透视自适应远界覆盖所有最远光源，正交严格匹配 near..far）
    let (is_ortho, z_near, z_far, inv_depth_scale) = match camera.projection {
        Projection3D::Perspective { near, .. } => {
            let zn = near.max(0.05);
            let mut max_reach = 120.0_f32;
            for c in &candidates {
                let cv = view.transform_point3(c.bound_center);
                let far_d = -cv.z + c.bound_radius;
                if far_d > max_reach {
                    max_reach = far_d;
                }
            }
            let zf = max_reach.clamp(zn + 10.0, 2000.0);
            (false, zn, zf, 1.0 / (zf / zn).ln())
        }
        Projection3D::Orthographic { near, far, .. } => {
            let zn = near.min(far - 1.0);
            let zf = far.max(zn + 1.0);
            (true, zn, zf, 1.0 / (zf - zn))
        }
    };

    let depth_to_slice = |d: f32| -> usize {
        let norm = if is_ortho {
            ((d - z_near) * inv_depth_scale).clamp(0.0, 0.99999)
        } else {
            let dc = d.clamp(z_near, z_far);
            ((dc / z_near).ln() * inv_depth_scale).clamp(0.0, 0.99999)
        };
        ((norm * CLUSTER_Z as f32) as usize).min(CLUSTER_Z - 1)
    };

    // 打包 GPU `LocalLightGpu` 数组并执行 3D 视锥体簇分桶
    let active_lights = candidates.len() as u32;
    let mut light_bytes = Vec::with_capacity((candidates.len().max(1)) * LOCAL_LIGHT_STRIDE);
    let push_f4 = |buf: &mut Vec<u8>, v: [f32; 4]| {
        for f in v {
            buf.extend_from_slice(&f.to_ne_bytes());
        }
    };
    let inv_shadow_res = 1.0 / LOCAL_SHADOW_SIZE as f32;

    if candidates.is_empty() {
        light_bytes.resize(LOCAL_LIGHT_STRIDE, 0);
    } else {
        for c in &candidates {
            match c.kind {
                LightKind::Point(pl) => {
                    push_f4(&mut light_bytes, [pl.position.x, pl.position.y, pl.position.z, pl.range]);
                    push_f4(&mut light_bytes, [0.0, -1.0, 0.0, 0.0]);
                    push_f4(
                        &mut light_bytes,
                        [pl.color[0] * pl.intensity, pl.color[1] * pl.intensity, pl.color[2] * pl.intensity, 0.0],
                    );
                    push_f4(&mut light_bytes, [0.0, c.shadow_base, inv_shadow_res, c.world_texel_per_unit]);
                }
                LightKind::Spot(sl) => {
                    let dir = sl.direction.normalize_or_zero();
                    push_f4(&mut light_bytes, [sl.position.x, sl.position.y, sl.position.z, sl.range]);
                    push_f4(&mut light_bytes, [dir.x, dir.y, dir.z, 1.0]);
                    push_f4(
                        &mut light_bytes,
                        [sl.color[0] * sl.intensity, sl.color[1] * sl.intensity, sl.color[2] * sl.intensity, sl.inner_angle.cos()],
                    );
                    push_f4(&mut light_bytes, [sl.outer_angle.cos(), c.shadow_base, inv_shadow_res, c.world_texel_per_unit]);
                }
            }
        }
    }

    let mut counts = [0u32; TOTAL_CLUSTERS];
    let mut pairs: Vec<(u16, u16)> = Vec::with_capacity(candidates.len() * 32);

    for (light_idx, c) in candidates.iter().enumerate() {
        let center_vs = view.transform_point3(c.bound_center);
        let r = c.bound_radius;
        let depth = -center_vs.z;
        let min_d = depth - r;
        let max_d = depth + r;
        if max_d < z_near || min_d > z_far {
            continue;
        }

        let cz_min = depth_to_slice(min_d);
        let cz_max = depth_to_slice(max_d);

        let (cx_min, cx_max, cy_min, cy_max) = if !is_ortho && min_d <= z_near {
            // 透视下光源球跨过近平面（例如相机处于点光范围内），保守覆盖全屏幕 XY 簇
            (0usize, CLUSTER_X - 1, 0usize, CLUSTER_Y - 1)
        } else {
            let mut min_nx = f32::INFINITY;
            let mut max_nx = f32::NEG_INFINITY;
            let mut min_ny = f32::INFINITY;
            let mut max_ny = f32::NEG_INFINITY;
            for sx in [-1.0_f32, 1.0] {
                for sy in [-1.0_f32, 1.0] {
                    for sz in [-1.0_f32, 1.0] {
                        let p = Vec3::new(center_vs.x + sx * r, center_vs.y + sy * r, center_vs.z + sz * r);
                        let clip = proj.mul_vec4(p.extend(1.0));
                        let inv_w = if clip.w.abs() > 1e-6 { 1.0 / clip.w } else { 1.0 };
                        let nx = clip.x * inv_w;
                        let ny = clip.y * inv_w;
                        min_nx = min_nx.min(nx);
                        max_nx = max_nx.max(nx);
                        min_ny = min_ny.min(ny);
                        max_ny = max_ny.max(ny);
                    }
                }
            }
            if max_nx < -1.0 || min_nx > 1.0 || max_ny < -1.0 || min_ny > 1.0 {
                continue;
            }
            // wgpu 屏幕坐标 Y=0 对应 NDC +1（顶部），与片段着色器 `frag_xy / viewport` 完全一致
            let u_min = (min_nx * 0.5 + 0.5).clamp(0.0, 0.99999);
            let u_max = (max_nx * 0.5 + 0.5).clamp(0.0, 0.99999);
            let v_min = (0.5 - max_ny * 0.5).clamp(0.0, 0.99999);
            let v_max = (0.5 - min_ny * 0.5).clamp(0.0, 0.99999);
            (
                ((u_min * CLUSTER_X as f32) as usize).min(CLUSTER_X - 1),
                ((u_max * CLUSTER_X as f32) as usize).min(CLUSTER_X - 1),
                ((v_min * CLUSTER_Y as f32) as usize).min(CLUSTER_Y - 1),
                ((v_max * CLUSTER_Y as f32) as usize).min(CLUSTER_Y - 1),
            )
        };

        let li = light_idx as u16;
        for cz in cz_min..=cz_max {
            let z_base = cz * CLUSTER_Y;
            for cy in cy_min..=cy_max {
                let row_base = (z_base + cy) * CLUSTER_X;
                for cx in cx_min..=cx_max {
                    let cid = row_base + cx;
                    if counts[cid] < MAX_LIGHTS_PER_CLUSTER {
                        counts[cid] += 1;
                        pairs.push((cid as u16, li));
                    }
                }
            }
        }
    }

    // 两趟前缀和紧密装填为扁平 `cluster_u32s`
    let header_len = TOTAL_CLUSTERS * 2;
    let mut cluster_u32s = vec![0u32; header_len + pairs.len().max(1)];
    let mut write_pos = [0u32; TOTAL_CLUSTERS];
    let mut cursor = header_len as u32;
    for c in 0..TOTAL_CLUSTERS {
        cluster_u32s[c * 2] = cursor;
        cluster_u32s[c * 2 + 1] = counts[c];
        write_pos[c] = cursor;
        cursor += counts[c];
    }
    for (cid, li) in pairs {
        let p = write_pos[cid as usize] as usize;
        cluster_u32s[p] = u32::from(li);
        write_pos[cid as usize] += 1;
    }

    ClusteredLightFrame {
        light_bytes,
        cluster_u32s,
        shadow_slots,
        shadow_vp_bytes,
        active_lights,
        local_shadow_casters,
        z_near,
        z_far,
        inv_depth_scale,
    }
}
