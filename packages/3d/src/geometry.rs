//! 三维网格数据结构、局部缓冲动态更新、切线空间生成与程序化基础几何体库。

use std::f32::consts::{PI, TAU};

pub(crate) const GEOMETRY_VERTEX_WGSL: &str = include_str!("geometry_vertex.wgsl");

use crate::math::{Aabb, Vec3};

/// 单个三维顶点（64 字节对齐，直接按连续字节流上传 GPU）：
/// 位置 + 法线 + 切线（含副切线手性 `w = ±1`）+ UV + 线性顶点色
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Vertex3D {
    /// 局部空间位置
    pub position: [f32; 3],
    /// 单位法线
    pub normal: [f32; 3],
    /// 切线向量与手性 `[tx, ty, tz, handedness]`
    pub tangent: [f32; 4],
    /// 纹理坐标 `[u, v]`
    pub uv: [f32; 2],
    /// 线性 RGBA 顶点颜色（默认全白）
    pub color: [f32; 4],
}

impl Vertex3D {
    /// 单个顶点的字节步长（64 字节）
    pub const STRIDE: u64 = 64;

    /// 按位置、法线与 UV 构造默认白顶点（切线留待自动生成或默认 `+X`）
    pub const fn new(position: [f32; 3], normal: [f32; 3], uv: [f32; 2]) -> Self {
        Self { position, normal, tangent: [1.0, 0.0, 0.0, 1.0], uv, color: [1.0, 1.0, 1.0, 1.0] }
    }

    /// 链式设置切线
    pub const fn with_tangent(mut self, tangent: [f32; 4]) -> Self {
        self.tangent = tangent;
        self
    }

    /// 链式设置顶点颜色（线性 RGBA）
    pub const fn with_color(mut self, color: [f32; 4]) -> Self {
        self.color = color;
        self
    }

    /// 写入小端字节流（64 字节）
    #[inline]
    pub fn write_bytes(self, out: &mut Vec<u8>) {
        // 每个顶点只做一次容量检查，让编译器把连续字段合并为向量拷贝。
        let [x, y, z] = self.position;
        let [nx, ny, nz] = self.normal;
        let [tx, ty, tz, sign] = self.tangent;
        let [u, v] = self.uv;
        let [r, g, b, a] = self.color;
        let words = [x, y, z, nx, ny, nz, tx, ty, tz, sign, u, v, r, g, b, a];
        out.extend_from_slice(words.map(f32::to_ne_bytes).as_flattened());
    }
}

/// 单个顶点的骨骼蒙皮影响权重（24 字节对齐，最多 4 根骨骼影响，支持高达 65535 根骨骼）
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SkinVertex {
    /// 影响本顶点的 4 个骨骼索引
    pub joints: [u16; 4],
    /// 对应 4 个归一化混合权重（之和为 `1.0`）
    pub weights: [f32; 4],
}

impl SkinVertex {
    /// 单个蒙皮顶点的字节步长（24 字节：`u16x4` + `f32x4`）
    pub const STRIDE: u64 = 24;

    /// 构造带自动权重归一化的蒙皮顶点
    pub fn new(joints: [u16; 4], weights: [f32; 4]) -> Self {
        let sum = weights[0] + weights[1] + weights[2] + weights[3];
        let norm = if sum > 1e-6 {
            [weights[0] / sum, weights[1] / sum, weights[2] / sum, weights[3] / sum]
        } else {
            [1.0, 0.0, 0.0, 0.0]
        };
        Self { joints, weights: norm }
    }

    /// 写入小端字节流（24 字节）
    #[inline]
    pub fn write_bytes(self, out: &mut Vec<u8>) {
        for j in self.joints {
            out.extend_from_slice(&j.to_ne_bytes());
        }
        for w in self.weights {
            out.extend_from_slice(&w.to_ne_bytes());
        }
    }
}

/// 网格变形目标（Morph Target）：在基础几何顶点上叠加位置与法线偏移量，支持面部表情/呼吸/形变混合
#[derive(Clone, Debug, PartialEq)]
pub struct MorphTarget {
    /// 变形目标名称
    pub name: String,
    /// 每个顶点的位置偏移量（长度与 `MeshData::vertices` 对齐）
    pub position_deltas: Vec<[f32; 3]>,
    /// 可选每个顶点的法线偏移量
    pub normal_deltas: Option<Vec<[f32; 3]>>,
}

/// 自定义顶点数据每个顶点占的字节数
pub(crate) const CUSTOM_STRIDE: u64 = 16;

/// 网格顶点/索引打包数据：支持静态不可变上传、高频局部动态更新、GPU 骨骼蒙皮与 Morph Targets 变形
#[derive(Clone, Debug)]
pub struct MeshData {
    /// 顶点数组
    pub vertices: Vec<Vertex3D>,
    /// 三角形索引数组（每 3 个构成一个逆时针正面三角形）
    pub indices: Vec<u32>,
    /// 局部轴对齐包围盒（用于视锥剔除、阴影包围与一键聚焦）
    pub bounds: Aabb,
    /// 是否高频动态更新（设为 `true` 时保留可变缓冲策略并支持局部范围直写）
    pub dynamic: bool,
    /// 可选 GPU 骨骼蒙皮权重数组（长度与 `vertices` 相同）
    pub skin_weights: Option<Vec<SkinVertex>>,
    /// 可选变形目标列表（按节点 `morph_weights` 权重加权混合）
    pub morph_targets: Vec<MorphTarget>,
    /// 自定义顶点数据：每个顶点 4 个数（和 `vertices` 一一对应；空的是没有）。
    /// 给自定义着色器用（着色器里是 `input.custom`，在三角形上插值），比如仿真算出来的应力、温度，按顶点的选区权重。
    /// 少于顶点数时缺的按 0 算
    pub custom: Vec<[f32; 4]>,
}

impl MeshData {
    /// 由顶点与索引构造网格并自动计算包围盒与切线空间
    pub fn new(mut vertices: Vec<Vertex3D>, indices: Vec<u32>) -> Self {
        compute_tangents(&mut vertices, &indices);
        let bounds = compute_bounds(&vertices);
        Self { vertices, indices, bounds, dynamic: false, skin_weights: None, morph_targets: Vec::new(), custom: Vec::new() }
    }

    /// 设置是否为高频动态可变网格（支持局部顶点更新）
    pub fn with_dynamic(mut self, dynamic: bool) -> Self {
        self.dynamic = dynamic;
        self
    }

    /// 附加 GPU 骨骼蒙皮顶点权重
    pub fn with_skin_weights(mut self, weights: Vec<SkinVertex>) -> Self {
        if weights.len() == self.vertices.len() {
            self.skin_weights = Some(weights);
        }
        self
    }

    /// 附加 Morph Targets 变形目标列表
    pub fn with_morph_targets(mut self, targets: Vec<MorphTarget>) -> Self {
        self.morph_targets = targets;
        self
    }

    /// 附加自定义顶点数据（每个顶点 4 个数，见 [`Self::custom`]）；个数和顶点数对不上时不附加
    pub fn with_custom(mut self, custom: Vec<[f32; 4]>) -> Self {
        if custom.len() == self.vertices.len() {
            self.custom = custom;
        }
        self
    }

    /// 自定义顶点数据的字节流（16 字节一个顶点，按顶点数补零或截断）；没有自定义数据时是 `None`
    pub(crate) fn custom_bytes(&self) -> Option<Vec<u8>> {
        if self.custom.is_empty() {
            return None;
        }
        let mut buf = Vec::with_capacity(self.vertices.len() * CUSTOM_STRIDE as usize);
        for i in 0..self.vertices.len() {
            for f in self.custom.get(i).copied().unwrap_or([0.0; 4]) {
                buf.extend_from_slice(&f.to_ne_bytes());
            }
        }
        Some(buf)
    }

    /// 序列化骨骼蒙皮缓冲字节流（24B/顶点）
    pub fn skin_vertex_bytes(&self) -> Option<Vec<u8>> {
        let weights = self.skin_weights.as_ref()?;
        let mut buf = Vec::with_capacity(weights.len() * SkinVertex::STRIDE as usize);
        for sv in weights {
            sv.write_bytes(&mut buf);
        }
        Some(buf)
    }

    /// 按给定的变形权重评估最终混合顶点字节流（先应用 Morph Targets，随后 GPU 管线再应用骨骼蒙皮）
    pub fn evaluate_morph_vertex_bytes(&self, weights: &[f32]) -> Vec<u8> {
        let mut buf = Vec::with_capacity(self.vertices.len() * Vertex3D::STRIDE as usize);
        let active: Vec<_> = self.active_morphs(weights).collect();
        self.write_morph_range(&active, !active.is_empty(), 0..self.vertices.len(), &mut buf);
        buf
    }

    pub(crate) fn active_morphs<'a>(&self, weights: &'a [f32]) -> impl Iterator<Item = (usize, f32)> + 'a {
        weights
            .iter()
            .take(self.morph_targets.len())
            .copied()
            .enumerate()
            .filter(|(_, w)| w.abs() > 1e-5)
    }

    pub(crate) fn write_morph_range(
        &self,
        active: &[(usize, f32)],
        normalize: bool,
        range: std::ops::Range<usize>,
        buf: &mut Vec<u8>,
    ) {
        if !normalize {
            for v in &self.vertices[range] {
                v.write_bytes(buf);
            }
            return;
        }
        for vi in range {
            let mut v = self.vertices[vi];
            let mut p = Vec3::from(v.position);
            let mut n = Vec3::from(v.normal);
            for &(ti, w) in active {
                let target = &self.morph_targets[ti];
                if let Some(&dp) = target.position_deltas.get(vi) {
                    p += Vec3::from(dp) * w;
                }
                if let Some(dn_list) = &target.normal_deltas
                    && let Some(&dn) = dn_list.get(vi)
                {
                    n += Vec3::from(dn) * w;
                }
            }
            v.position = p.to_array();
            let nu = n.normalize_or_zero();
            if nu.length_squared() > 0.5 {
                v.normal = nu.to_array();
            }
            v.write_bytes(buf);
        }
    }

    /// 依据当前顶点与索引重新计算平滑顶点法线与切线空间（适合动态变形或无自带法线的网格）
    pub fn recompute_normals_and_tangents(&mut self) {
        let mut accum = vec![Vec3::ZERO; self.vertices.len()];
        for tri in self.indices.as_chunks::<3>().0 {
            let (i0, i1, i2) = (tri[0] as usize, tri[1] as usize, tri[2] as usize);
            if i0 >= self.vertices.len() || i1 >= self.vertices.len() || i2 >= self.vertices.len() {
                continue;
            }
            let p0 = Vec3::from(self.vertices[i0].position);
            let p1 = Vec3::from(self.vertices[i1].position);
            let p2 = Vec3::from(self.vertices[i2].position);
            let fn_area = (p1 - p0).cross(p2 - p0);
            accum[i0] += fn_area;
            accum[i1] += fn_area;
            accum[i2] += fn_area;
        }
        for (v, n) in self.vertices.iter_mut().zip(accum) {
            let unit = n.normalize_or_zero();
            v.normal = if unit.length_squared() > 0.5 { unit.to_array() } else { [0.0, 1.0, 0.0] };
        }
        compute_tangents(&mut self.vertices, &self.indices);
        self.bounds = compute_bounds(&self.vertices);
    }

    /// 序列化全部顶点为紧密字节数组（供 GPU 上传）
    pub fn vertex_bytes(&self) -> Vec<u8> {
        let mut buf = Vec::with_capacity(self.vertices.len() * Vertex3D::STRIDE as usize);
        for v in &self.vertices {
            v.write_bytes(&mut buf);
        }
        buf
    }

    /// 序列化全部索引为紧密小端 `u32` 字节数组
    pub fn index_bytes(&self) -> Vec<u8> {
        let mut buf = Vec::with_capacity(self.indices.len() * 4);
        for idx in &self.indices {
            buf.extend_from_slice(&idx.to_ne_bytes());
        }
        buf
    }

    /// 生成边长为 `size` 的标准立方体（24 顶点、硬边法线）
    pub fn cube(size: f32) -> Self {
        Self::box_mesh(size, size, size)
    }

    /// 生成宽 `w`、高 `h`、深 `d` 的长方体（硬边法线与完整 UV）
    pub fn box_mesh(w: f32, h: f32, d: f32) -> Self {
        let (hx, hy, hz) = (w * 0.5, h * 0.5, d * 0.5);
        let faces: [([f32; 3], [[f32; 3]; 4]); 6] = [
            ([0.0, 0.0, 1.0], [[-hx, -hy, hz], [hx, -hy, hz], [hx, hy, hz], [-hx, hy, hz]]),
            ([0.0, 0.0, -1.0], [[hx, -hy, -hz], [-hx, -hy, -hz], [-hx, hy, -hz], [hx, hy, -hz]]),
            ([0.0, 1.0, 0.0], [[-hx, hy, hz], [hx, hy, hz], [hx, hy, -hz], [-hx, hy, -hz]]),
            ([0.0, -1.0, 0.0], [[-hx, -hy, -hz], [hx, -hy, -hz], [hx, -hy, hz], [-hx, -hy, hz]]),
            ([1.0, 0.0, 0.0], [[hx, -hy, hz], [hx, -hy, -hz], [hx, hy, -hz], [hx, hy, hz]]),
            ([-1.0, 0.0, 0.0], [[-hx, -hy, -hz], [-hx, -hy, hz], [-hx, hy, hz], [-hx, hy, -hz]]),
        ];
        let uvs = [[0.0, 1.0], [1.0, 1.0], [1.0, 0.0], [0.0, 0.0]];
        let mut vertices = Vec::with_capacity(24);
        let mut indices = Vec::with_capacity(36);
        for (normal, quad) in faces {
            let base = vertices.len() as u32;
            for (pos, uv) in quad.into_iter().zip(uvs) {
                vertices.push(Vertex3D::new(pos, normal, uv));
            }
            indices.extend_from_slice(&[base, base + 1, base + 2, base, base + 2, base + 3]);
        }
        Self::new(vertices, indices)
    }

    /// 生成半径 `radius` 的高精度经纬球体（`segments` 经度分段、`rings` 纬度分段）
    pub fn sphere(radius: f32, segments: u32, rings: u32) -> Self {
        let segs = segments.max(8);
        let rings = rings.max(6);
        let mut vertices = Vec::with_capacity(((rings + 1) * (segs + 1)) as usize);
        let mut indices = Vec::with_capacity((rings * segs * 6) as usize);

        for r in 0..=rings {
            let v = r as f32 / rings as f32;
            let phi = v * PI;
            let (sp, cp) = phi.sin_cos();
            for s in 0..=segs {
                let u = s as f32 / segs as f32;
                let theta = u * TAU;
                let (st, ct) = theta.sin_cos();
                let nx = sp * ct;
                let ny = cp;
                let nz = sp * st;
                let pos = [nx * radius, ny * radius, nz * radius];
                let tangent = [-st, 0.0, ct, 1.0];
                vertices.push(Vertex3D::new(pos, [nx, ny, nz], [u, v]).with_tangent(tangent));
            }
        }

        let stride = segs + 1;
        for r in 0..rings {
            for s in 0..segs {
                let a = r * stride + s;
                let b = a + 1;
                let c = a + stride;
                let d = c + 1;
                // 右手外法线（逆时针绕序）
                indices.extend_from_slice(&[a, b, c, b, d, c]);
            }
        }
        let bounds = compute_bounds(&vertices);
        Self { vertices, indices, bounds, dynamic: false, skin_weights: None, morph_targets: Vec::new(), custom: Vec::new() }
    }

    /// 生成圆环体（主半径 `major_radius`、管径 `minor_radius`，极佳展示高光与清漆曲率）
    pub fn torus(major_radius: f32, minor_radius: f32, major_segments: u32, minor_segments: u32) -> Self {
        let maj = major_segments.max(12);
        let min = minor_segments.max(8);
        let mut vertices = Vec::with_capacity(((maj + 1) * (min + 1)) as usize);
        let mut indices = Vec::with_capacity((maj * min * 6) as usize);

        for i in 0..=maj {
            let u = i as f32 / maj as f32;
            let theta = u * TAU;
            let (st, ct) = theta.sin_cos();
            for j in 0..=min {
                let v = j as f32 / min as f32;
                let phi = v * TAU;
                let (sp, cp) = phi.sin_cos();
                let ring = major_radius + minor_radius * cp;
                let pos = [ring * ct, minor_radius * sp, ring * st];
                let normal = [cp * ct, sp, cp * st];
                let tangent = [-st, 0.0, ct, 1.0];
                vertices.push(Vertex3D::new(pos, normal, [u * 2.0, v]).with_tangent(tangent));
            }
        }
        let stride = min + 1;
        for i in 0..maj {
            for j in 0..min {
                let a = i * stride + j;
                let b = a + stride;
                let c = a + 1;
                let d = b + 1;
                indices.extend_from_slice(&[a, c, b, c, d, b]);
            }
        }
        let bounds = compute_bounds(&vertices);
        Self { vertices, indices, bounds, dynamic: false, skin_weights: None, morph_targets: Vec::new(), custom: Vec::new() }
    }

    /// 生成圆柱体（半径 `radius`、总高 `height`、径向分段 `segments`）
    pub fn cylinder(radius: f32, height: f32, segments: u32) -> Self {
        let segs = segments.max(8);
        let hh = height * 0.5;
        let mut vertices = Vec::new();
        let mut indices = Vec::new();

        // 侧面
        let side_base = 0u32;
        for i in 0..=segs {
            let u = i as f32 / segs as f32;
            let theta = u * TAU;
            let (st, ct) = theta.sin_cos();
            let n = [ct, 0.0, st];
            vertices.push(Vertex3D::new([radius * ct, -hh, radius * st], n, [u, 1.0]));
            vertices.push(Vertex3D::new([radius * ct, hh, radius * st], n, [u, 0.0]));
        }
        for i in 0..segs {
            let a = side_base + i * 2;
            indices.extend_from_slice(&[a, a + 1, a + 2, a + 1, a + 3, a + 2]);
        }

        // 顶盖与底盖
        for (y, ny, flip) in [(hh, 1.0_f32, false), (-hh, -1.0_f32, true)] {
            let center_idx = vertices.len() as u32;
            vertices.push(Vertex3D::new([0.0, y, 0.0], [0.0, ny, 0.0], [0.5, 0.5]));
            let ring_base = vertices.len() as u32;
            for i in 0..=segs {
                let theta = (i as f32 / segs as f32) * TAU;
                let (st, ct) = theta.sin_cos();
                vertices.push(Vertex3D::new([radius * ct, y, radius * st], [0.0, ny, 0.0], [ct * 0.5 + 0.5, st * 0.5 + 0.5]));
            }
            for i in 0..segs {
                let a = ring_base + i;
                let b = ring_base + i + 1;
                if flip {
                    indices.extend_from_slice(&[center_idx, a, b]);
                } else {
                    indices.extend_from_slice(&[center_idx, b, a]);
                }
            }
        }

        Self::new(vertices, indices)
    }

    /// 生成位于 XZ 平面、朝向 `+Y` 的地面/平面网格（`subdivisions` 细分段数，便于动态波浪/地形测试）
    pub fn plane(width: f32, depth: f32, subdivisions: u32) -> Self {
        let sub = subdivisions.max(1);
        let mut vertices = Vec::with_capacity(((sub + 1) * (sub + 1)) as usize);
        let mut indices = Vec::with_capacity((sub * sub * 6) as usize);
        for z in 0..=sub {
            let vz = z as f32 / sub as f32;
            let pz = (vz - 0.5) * depth;
            for x in 0..=sub {
                let vx = x as f32 / sub as f32;
                let px = (vx - 0.5) * width;
                vertices.push(Vertex3D::new([px, 0.0, pz], [0.0, 1.0, 0.0], [vx, vz]).with_tangent([1.0, 0.0, 0.0, 1.0]));
            }
        }
        let stride = sub + 1;
        for z in 0..sub {
            for x in 0..sub {
                let a = z * stride + x;
                let b = a + 1;
                let c = a + stride;
                let d = c + 1;
                indices.extend_from_slice(&[a, c, b, b, c, d]);
            }
        }
        let bounds = compute_bounds(&vertices);
        Self { vertices, indices, bounds, dynamic: false, skin_weights: None, morph_targets: Vec::new(), custom: Vec::new() }
    }

    /// 生成位于 XY 平面、朝向 `+Z` 的竖直矩形展示面（UV 左上 `(0, 0)` → 右下 `(1, 1)`，适合平直 3D 显示器/仪表盘/海报）
    pub fn quad_xy(width: f32, height: f32) -> Self {
        Self::curved_screen(width, height, 0.0, 1)
    }

    /// 生成朝向 `+Z` 的弧形曲面屏幕网格（`arc_angle_rad > 0` 向观看者微微内凹包裹，为 0 时退化为平面，UV 严格对齐 2D UI 坐标）
    pub fn curved_screen(width: f32, height: f32, arc_angle_rad: f32, segments: u32) -> Self {
        let segs = segments.max(1);
        let half_h = height * 0.5;
        let arc = arc_angle_rad.clamp(-std::f32::consts::PI * 0.9, std::f32::consts::PI * 0.9);
        let curved = arc.abs() > 1e-3;
        let radius = if curved { width / arc } else { 0.0 };

        let mut vertices = Vec::with_capacity(((segs + 1) * 2) as usize);
        let mut indices = Vec::with_capacity((segs * 6) as usize);

        for i in 0..=segs {
            let u = i as f32 / segs as f32;
            let (x, z, nx, nz, tx, tz) = if curved {
                let theta = (u - 0.5) * arc;
                let (st, ct) = theta.sin_cos();
                let px = radius * st;
                let pz = radius * (1.0 - ct);
                let sign = if radius >= 0.0 { 1.0 } else { -1.0 };
                (px, pz, -st * sign, ct * sign, ct * sign, st * sign)
            } else {
                ((u - 0.5) * width, 0.0, 0.0, 1.0, 1.0, 0.0)
            };
            vertices.push(Vertex3D::new([x, half_h, z], [nx, 0.0, nz], [u, 0.0]).with_tangent([tx, 0.0, tz, 1.0]));
            vertices.push(Vertex3D::new([x, -half_h, z], [nx, 0.0, nz], [u, 1.0]).with_tangent([tx, 0.0, tz, 1.0]));
        }

        for i in 0..segs {
            let a = i * 2;
            let c = a + 1;
            let b = a + 2;
            let d = a + 3;
            indices.extend_from_slice(&[a, c, b, b, c, d]);
        }

        let bounds = compute_bounds(&vertices);
        Self { vertices, indices, bounds, dynamic: false, skin_weights: None, morph_targets: Vec::new(), custom: Vec::new() }
    }

    /// 生成一根沿 `+Y` 方向（底端在 `y = 0`）多段平滑绑骨的柔和柱体，方便快速搭建和测试 GPU 骨骼蒙皮与变形动画
    pub fn skinned_column(radius: f32, height: f32, radial_segs: u32, height_segs: u32, joint_count: u16) -> Self {
        let r_segs = radial_segs.max(12);
        let h_segs = height_segs.max(8);
        let joints = joint_count.max(2);
        let mut vertices = Vec::with_capacity(((h_segs + 1) * (r_segs + 1)) as usize);
        let mut skin_weights = Vec::with_capacity(((h_segs + 1) * (r_segs + 1)) as usize);
        let mut indices = Vec::with_capacity((h_segs * r_segs * 6) as usize);

        for iy in 0..=h_segs {
            let v = iy as f32 / h_segs as f32;
            let y = v * height;
            // 轻微收腰渐变轮廓，弯曲时更有雕塑曲线感
            let taper = 1.0 - 0.32 * v;
            let rad = radius * taper;

            // 平滑映射到相邻两根骨骼的混合权重
            let jf = v * f32::from(joints - 1);
            let j0 = (jf.floor() as u16).min(joints - 1);
            let j1 = (j0 + 1).min(joints - 1);
            let w1 = (jf - f32::from(j0)).clamp(0.0, 1.0);
            let w0 = 1.0 - w1;

            for ix in 0..=r_segs {
                let u = ix as f32 / r_segs as f32;
                let theta = u * TAU;
                let (st, ct) = theta.sin_cos();
                let pos = [rad * ct, y, rad * st];
                let n = Vec3::new(ct, 0.32 * radius / height.max(0.1), st).normalize_or_zero().to_array();
                vertices.push(Vertex3D::new(pos, n, [u * 2.0, v * 2.0]).with_tangent([-st, 0.0, ct, 1.0]));
                skin_weights.push(SkinVertex::new([j0, j1, 0, 0], [w0, w1, 0.0, 0.0]));
            }
        }

        let stride = r_segs + 1;
        for iy in 0..h_segs {
            for ix in 0..r_segs {
                let a = iy * stride + ix;
                let b = a + 1;
                let c = a + stride;
                let d = c + 1;
                indices.extend_from_slice(&[a, c, b, b, c, d]);
            }
        }

        // 顶盖
        let top_center = vertices.len() as u32;
        let top_r = radius * 0.68;
        let top_j = joints - 1;
        vertices.push(Vertex3D::new([0.0, height, 0.0], [0.0, 1.0, 0.0], [0.5, 0.5]));
        skin_weights.push(SkinVertex::new([top_j, 0, 0, 0], [1.0, 0.0, 0.0, 0.0]));
        let ring_base = vertices.len() as u32;
        for ix in 0..=r_segs {
            let theta = (ix as f32 / r_segs as f32) * TAU;
            let (st, ct) = theta.sin_cos();
            vertices.push(Vertex3D::new([top_r * ct, height, top_r * st], [0.0, 1.0, 0.0], [ct * 0.5 + 0.5, st * 0.5 + 0.5]));
            skin_weights.push(SkinVertex::new([top_j, 0, 0, 0], [1.0, 0.0, 0.0, 0.0]));
        }
        for ix in 0..r_segs {
            indices.extend_from_slice(&[top_center, ring_base + ix + 1, ring_base + ix]);
        }

        let bounds = compute_bounds(&vertices);
        Self { vertices, indices, bounds, dynamic: false, skin_weights: Some(skin_weights), morph_targets: Vec::new(), custom: Vec::new() }
    }
}

/// 计算局部轴对齐包围盒
pub fn compute_bounds(vertices: &[Vertex3D]) -> Aabb {
    let mut aabb = Aabb::EMPTY;
    for v in vertices {
        aabb.include(Vec3::from(v.position));
    }
    aabb
}

/// 自动按三角形 UV 偏导计算正交切线与副切线手性
pub fn compute_tangents(vertices: &mut [Vertex3D], indices: &[u32]) {
    let n = vertices.len();
    let mut tan1 = vec![Vec3::ZERO; n];
    let mut tan2 = vec![Vec3::ZERO; n];

    for tri in indices.as_chunks::<3>().0 {
        let (i0, i1, i2) = (tri[0] as usize, tri[1] as usize, tri[2] as usize);
        if i0 >= n || i1 >= n || i2 >= n {
            continue;
        }
        let p0 = Vec3::from(vertices[i0].position);
        let p1 = Vec3::from(vertices[i1].position);
        let p2 = Vec3::from(vertices[i2].position);
        let uv0 = vertices[i0].uv;
        let uv1 = vertices[i1].uv;
        let uv2 = vertices[i2].uv;

        let e1 = p1 - p0;
        let e2 = p2 - p0;
        let du1 = uv1[0] - uv0[0];
        let dv1 = uv1[1] - uv0[1];
        let du2 = uv2[0] - uv0[0];
        let dv2 = uv2[1] - uv0[1];
        let denom = du1 * dv2 - du2 * dv1;
        if denom.abs() < 1e-8 {
            continue;
        }
        let r = 1.0 / denom;
        let sdir = (e1 * dv2 - e2 * dv1) * r;
        let tdir = (e2 * du1 - e1 * du2) * r;
        for i in [i0, i1, i2] {
            tan1[i] += sdir;
            tan2[i] += tdir;
        }
    }

    for i in 0..n {
        let normal = Vec3::from(vertices[i].normal).normalize_or_zero();
        let t = tan1[i];
        let ortho = (t - normal * normal.dot(t)).normalize_or_zero();
        let tangent = if ortho.length_squared() > 0.5 {
            ortho
        } else {
            let helper = if normal.y.abs() < 0.99 { Vec3::Y } else { Vec3::X };
            helper.cross(normal).normalize_or_zero()
        };
        let handedness = if normal.cross(tangent).dot(tan2[i]) < 0.0 { -1.0 } else { 1.0 };
        vertices[i].tangent = [tangent.x, tangent.y, tangent.z, handedness];
    }
}
