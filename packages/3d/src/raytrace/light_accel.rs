//! 路径追踪大量局部光源包围盒树（Light BVH）与自发光三角形直接采样表。
//!
//! - **大量局部光源**：点光与聚光总数超过 4 盏时，在 CPU 按“能量 × 包围盒表面积”启发式构建紧凑的光源包围盒树，
//!   并将 `local_lights` 原地重排为叶子连续区间；着色器以零栈随机遍历（按子树总功率、最短距离、影响半径裁剪与表面法线朝向）
//!   在 $O(\log N)$ 步内挑出附近高权重光源并精确修正概率密度；4 盏及以内时不建树、全量评估，零额外开销。
//! - **发光网格直接采样**：为所有 `emissive` 非零的可见实例三角形按“世界面积 × 亮度”构造归一化 CDF，
//!   供下一事件估计按功率重要性采样并与 BSDF 采样做多重重要性采样（MIS）；无发光三角形时跳过构建。
//! - 两份数据合并打包进同一个只读存储缓冲（`@group(1) @binding(7)`），保证硬件与软件两条路径均不超过
//!   WebGPU 基础限额的 8 个存储缓冲槽位。

use std::collections::HashMap;
use std::sync::Arc;

use aureole::gpu::wgpu;

use crate::geometry::MeshData;
use crate::light::{PointLight, SpotLight};
use crate::math::{Aabb, Mat4, Vec3};
use crate::renderer::{GpuMaterial, create_buffer_init};
use crate::scene::{MaterialId, MeshId};

/// 单个 `PtLight` 在 GPU 存储缓冲中的字节步长（4 个 `vec4` = 64 字节）
pub(crate) const PT_LIGHT_STRIDE: u64 = 64;
/// 单个 `LightBvhNode` 占用的 `vec4` 个数（3 × 16 = 48 字节）
pub(crate) const LIGHT_BVH_NODE_V4S: u32 = 3;
/// 单条 `EmissiveTri` 占用的 `vec4` 个数（2 × 16 = 32 字节）
#[allow(dead_code)]
pub(crate) const EMISSIVE_TRI_V4S: u32 = 2;
/// 局部光源数量超过该阈值时构建 Light BVH
pub(crate) const LIGHT_BVH_THRESHOLD: usize = 4;

const LIGHT_BVH_BINS: usize = 12;
const LIGHT_BVH_MAX_LEAF: usize = 4;
const LIGHT_BVH_MAX_DEPTH: usize = 48;

/// 扁平 GPU 光源包围盒树节点（3 个 `vec4` = 48 字节）
#[derive(Clone, Copy, Debug)]
pub(crate) struct LightBvhNode {
    pub(crate) aabb_min: [f32; 3],
    pub(crate) energy: f32,
    pub(crate) aabb_max: [f32; 3],
    pub(crate) max_range: f32,
    pub(crate) left_or_first: u32,
    pub(crate) right_or_count: u32,
    pub(crate) is_leaf: u32,
    pub(crate) _pad: u32,
}

impl LightBvhNode {
    #[inline]
    fn write_bytes(self, out: &mut Vec<u8>) {
        for f in [
            self.aabb_min[0],
            self.aabb_min[1],
            self.aabb_min[2],
            self.energy,
            self.aabb_max[0],
            self.aabb_max[1],
            self.aabb_max[2],
            self.max_range,
        ] {
            out.extend_from_slice(&f.to_ne_bytes());
        }
        for u in [self.left_or_first, self.right_or_count, self.is_leaf, self._pad] {
            out.extend_from_slice(&u.to_ne_bytes());
        }
    }
}

/// 打包前的单盏局部光源条目（供 Light BVH 原地重排）
#[derive(Clone, Copy, Debug)]
struct LocalLightItem {
    pos: Vec3,
    range: f32,
    dir: Vec3,
    is_spot: bool,
    rad: [f32; 3],
    cos_inner: f32,
    cos_outer: f32,
    energy: f32,
}

/// 供发光三角形表构建使用的只读实例摘要
#[derive(Clone, Copy)]
pub(crate) struct EmissiveInstanceRef {
    pub(crate) inst_idx: u32,
    pub(crate) mesh_id: MeshId,
    pub(crate) mat_id: MaterialId,
    pub(crate) mat_idx: u32,
    pub(crate) tri_count: u32,
    pub(crate) world: Mat4,
}

/// 局部光源与自发光网格加速缓冲管理器
pub(crate) struct LightAccelData {
    pub(crate) light_buf: wgpu::Buffer,
    light_capacity: u64,
    pub(crate) local_light_count: u32,
    pub(crate) accel_buf: wgpu::Buffer,
    accel_capacity: u64,
    pub(crate) light_bvh_node_count: u32,
    pub(crate) emissive_v4_offset: u32,
    pub(crate) emissive_count: u32,
    pub(crate) emissive_total_power: f32,
}

impl LightAccelData {
    pub(crate) fn new(device: &wgpu::Device, queue: &wgpu::Queue) -> Self {
        let light_buf = create_buffer_init(
            device,
            queue,
            "scene3d.pt_lights",
            &[0u8; PT_LIGHT_STRIDE as usize],
            wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
        );
        let accel_buf = create_buffer_init(
            device,
            queue,
            "scene3d.pt_light_accel",
            &[0u8; 64],
            wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
        );
        Self {
            light_buf,
            light_capacity: PT_LIGHT_STRIDE,
            local_light_count: 0,
            accel_buf,
            accel_capacity: 64,
            light_bvh_node_count: 0,
            emissive_v4_offset: 0,
            emissive_count: 0,
            emissive_total_power: 0.0,
        }
    }

    /// 同步点光/聚光（超 4 盏时建 Light BVH 并重排）与自发光三角形列表。
    /// 返回是否更换了存储缓冲句柄（需要重建 `@group(1)` 绑定组）。
    pub(crate) fn sync(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        point_lights: &[PointLight],
        spot_lights: &[SpotLight],
        instances: &[EmissiveInstanceRef],
        gpu_materials: &HashMap<MaterialId, GpuMaterial>,
        mesh_data: &HashMap<MeshId, (u64, u64, Arc<MeshData>)>,
    ) -> bool {
        let mut rebind = false;

        // 1. 收集有效局部光源，超过阈值时构建 Light BVH 并重排局部光源顺序
        let mut items = collect_local_lights(point_lights, spot_lights);
        let bvh_nodes = if items.len() > LIGHT_BVH_THRESHOLD {
            build_light_bvh(&mut items)
        } else {
            Vec::new()
        };

        self.local_light_count = items.len() as u32;
        let mut light_bytes = Vec::with_capacity(items.len().max(1) * PT_LIGHT_STRIDE as usize);
        for item in &items {
            push_f4(&mut light_bytes, [item.pos.x, item.pos.y, item.pos.z, item.range]);
            push_f4(&mut light_bytes, [item.dir.x, item.dir.y, item.dir.z, if item.is_spot { 1.0 } else { 0.0 }]);
            push_f4(&mut light_bytes, [item.rad[0], item.rad[1], item.rad[2], item.cos_inner]);
            push_f4(&mut light_bytes, [item.cos_outer, item.energy, 0.0, 0.0]);
        }
        if light_bytes.is_empty() {
            light_bytes.resize(PT_LIGHT_STRIDE as usize, 0);
        }
        let light_needed = light_bytes.len() as u64;
        if light_needed > self.light_capacity {
            let next_cap = light_needed.next_power_of_two().max(PT_LIGHT_STRIDE * 16);
            self.light_buf = device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("scene3d.pt_lights"),
                size: next_cap,
                usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            self.light_capacity = next_cap;
            rebind = true;
        }
        queue.write_buffer(&self.light_buf, 0, &light_bytes);

        // 2. 收集自发光三角形并构造按“面积 × 亮度”归一化的 CDF
        let (emissive_tris, total_power) = collect_emissive_triangles(instances, gpu_materials, mesh_data);

        // 3. 将 Light BVH 与自发光三角形表顺序打包进同一个存储缓冲
        self.light_bvh_node_count = bvh_nodes.len() as u32;
        self.emissive_v4_offset = self.light_bvh_node_count * LIGHT_BVH_NODE_V4S;
        self.emissive_count = emissive_tris.len() as u32;
        self.emissive_total_power = total_power;

        let mut accel_bytes = Vec::with_capacity(bvh_nodes.len() * 48 + emissive_tris.len() * 32);
        for node in &bvh_nodes {
            node.write_bytes(&mut accel_bytes);
        }
        for tri in &emissive_tris {
            accel_bytes.extend_from_slice(&tri.inst_idx.to_ne_bytes());
            accel_bytes.extend_from_slice(&tri.prim_idx.to_ne_bytes());
            accel_bytes.extend_from_slice(&tri.mat_idx.to_ne_bytes());
            accel_bytes.extend_from_slice(&tri.area.to_ne_bytes());
            push_f4(&mut accel_bytes, [tri.cdf, tri.pmf, tri.luma, 1.0 / tri.area.max(1e-8)]);
        }
        if accel_bytes.len() < 64 {
            accel_bytes.resize(64, 0);
        }
        let accel_needed = accel_bytes.len() as u64;
        if accel_needed > self.accel_capacity {
            let next_cap = accel_needed.next_power_of_two().max(256);
            self.accel_buf = device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("scene3d.pt_light_accel"),
                size: next_cap,
                usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            self.accel_capacity = next_cap;
            rebind = true;
        }
        queue.write_buffer(&self.accel_buf, 0, &accel_bytes);

        rebind
    }
}

#[inline]
fn push_f4(out: &mut Vec<u8>, v: [f32; 4]) {
    for f in v {
        out.extend_from_slice(&f.to_ne_bytes());
    }
}

#[inline]
pub(crate) fn rgb_luma(c: [f32; 3]) -> f32 {
    0.2126 * c[0].max(0.0) + 0.7152 * c[1].max(0.0) + 0.0722 * c[2].max(0.0)
}

fn collect_local_lights(point_lights: &[PointLight], spot_lights: &[SpotLight]) -> Vec<LocalLightItem> {
    let mut items = Vec::with_capacity(point_lights.len() + spot_lights.len());
    for &pl in point_lights {
        if pl.intensity <= 1e-4 || pl.range <= 1e-3 {
            continue;
        }
        let rad = [pl.color[0] * pl.intensity, pl.color[1] * pl.intensity, pl.color[2] * pl.intensity];
        let energy = rgb_luma(rad).max(1e-5);
        items.push(LocalLightItem {
            pos: pl.position,
            range: pl.range,
            dir: Vec3::new(0.0, -1.0, 0.0),
            is_spot: false,
            rad,
            cos_inner: 0.0,
            cos_outer: 0.0,
            energy,
        });
    }
    for &sl in spot_lights {
        if sl.intensity <= 1e-4 || sl.range <= 1e-3 {
            continue;
        }
        let dir = sl.direction.normalize_or_zero();
        let rad = [sl.color[0] * sl.intensity, sl.color[1] * sl.intensity, sl.color[2] * sl.intensity];
        let cos_inner = sl.inner_angle.cos();
        let cos_outer = sl.outer_angle.cos();
        // 聚光灯按外锥立体角比例加权，避免窄聚光在功率分布上过度挤压全向点光
        let cone_frac = ((1.0 - cos_outer) * 0.5).clamp(0.05, 1.0);
        let energy = (rgb_luma(rad) * cone_frac).max(1e-5);
        items.push(LocalLightItem {
            pos: sl.position,
            range: sl.range,
            dir,
            is_spot: true,
            rad,
            cos_inner,
            cos_outer,
            energy,
        });
    }
    items
}

fn build_light_bvh(items: &mut [LocalLightItem]) -> Vec<LightBvhNode> {
    if items.is_empty() {
        return Vec::new();
    }
    let mut nodes = Vec::with_capacity(items.len() * 2);
    build_light_bvh_rec(items, &mut nodes, 0, items.len(), 0);
    nodes
}

fn build_light_bvh_rec(
    items: &mut [LocalLightItem],
    nodes: &mut Vec<LightBvhNode>,
    start: usize,
    end: usize,
    depth: usize,
) -> u32 {
    let node_idx = nodes.len() as u32;
    nodes.push(LightBvhNode {
        aabb_min: [0.0; 3],
        energy: 0.0,
        aabb_max: [0.0; 3],
        max_range: 0.0,
        left_or_first: 0,
        right_or_count: 0,
        is_leaf: 1,
        _pad: 0,
    });

    let mut bounds = Aabb::EMPTY;
    let mut total_energy = 0.0_f64;
    let mut max_range = 0.0_f32;
    for it in &items[start..end] {
        bounds.include(it.pos);
        total_energy += f64::from(it.energy);
        max_range = max_range.max(it.range);
    }

    let count = end - start;
    let extent = bounds.max - bounds.min;
    let max_ext = extent.x.max(extent.y).max(extent.z);
    if count <= LIGHT_BVH_MAX_LEAF || depth >= LIGHT_BVH_MAX_DEPTH || max_ext <= 1e-5 {
        nodes[node_idx as usize] = LightBvhNode {
            aabb_min: bounds.min.to_array(),
            energy: total_energy as f32,
            aabb_max: bounds.max.to_array(),
            max_range,
            left_or_first: start as u32,
            right_or_count: count as u32,
            is_leaf: 1,
            _pad: 0,
        };
        return node_idx;
    }

    // 12 桶能量加权表面积启发式划分：最小化 SA(L)*E(L) + SA(R)*E(R)
    let mut best_cost = f64::INFINITY;
    let mut best_axis = 0usize;
    let mut best_split = 0usize;

    for axis in 0..3 {
        let min_c = axis_val(bounds.min, axis);
        let ext = axis_val(extent, axis);
        if ext <= 1e-5 {
            continue;
        }
        let inv_ext = LIGHT_BVH_BINS as f32 / ext;
        let mut bin_bounds = [Aabb::EMPTY; LIGHT_BVH_BINS];
        let mut bin_energy = [0.0_f64; LIGHT_BVH_BINS];
        let mut bin_count = [0usize; LIGHT_BVH_BINS];

        for it in &items[start..end] {
            let b = (((axis_val(it.pos, axis) - min_c) * inv_ext) as usize).min(LIGHT_BVH_BINS - 1);
            bin_bounds[b].include(it.pos);
            bin_energy[b] += f64::from(it.energy);
            bin_count[b] += 1;
        }

        let mut left_area = [0.0_f64; LIGHT_BVH_BINS - 1];
        let mut left_e = [0.0_f64; LIGHT_BVH_BINS - 1];
        let mut left_c = [0usize; LIGHT_BVH_BINS - 1];
        let mut cur_b = Aabb::EMPTY;
        let mut cur_e = 0.0_f64;
        let mut cur_c = 0usize;
        for i in 0..(LIGHT_BVH_BINS - 1) {
            if bin_count[i] > 0 {
                cur_b = cur_b.union(bin_bounds[i]);
                cur_e += bin_energy[i];
                cur_c += bin_count[i];
            }
            left_area[i] = aabb_measure(cur_b);
            left_e[i] = cur_e;
            left_c[i] = cur_c;
        }

        let mut right_b = Aabb::EMPTY;
        let mut right_e = 0.0_f64;
        let mut right_c = 0usize;
        for i in (1..LIGHT_BVH_BINS).rev() {
            if bin_count[i] > 0 {
                right_b = right_b.union(bin_bounds[i]);
                right_e += bin_energy[i];
                right_c += bin_count[i];
            }
            let lc = left_c[i - 1];
            if lc == 0 || right_c == 0 {
                continue;
            }
            let cost = left_area[i - 1] * left_e[i - 1] + aabb_measure(right_b) * right_e;
            if cost < best_cost {
                best_cost = cost;
                best_axis = axis;
                best_split = i;
            }
        }
    }

    let mid = if best_cost.is_finite() {
        let min_c = axis_val(bounds.min, best_axis);
        let inv_ext = LIGHT_BVH_BINS as f32 / axis_val(extent, best_axis);
        let mut i = start;
        let mut j = end;
        while i < j {
            let b = (((axis_val(items[i].pos, best_axis) - min_c) * inv_ext) as usize).min(LIGHT_BVH_BINS - 1);
            if b < best_split {
                i += 1;
            } else {
                j -= 1;
                items.swap(i, j);
            }
        }
        i
    } else {
        start
    };

    let mid = if mid == start || mid == end {
        let axis = if extent.x >= extent.y && extent.x >= extent.z {
            0
        } else if extent.y >= extent.z {
            1
        } else {
            2
        };
        let half = start + count / 2;
        items[start..end].select_nth_unstable_by(half - start, |a, b| {
            axis_val(a.pos, axis).total_cmp(&axis_val(b.pos, axis))
        });
        half
    } else {
        mid
    };

    let left = build_light_bvh_rec(items, nodes, start, mid, depth + 1);
    let right = build_light_bvh_rec(items, nodes, mid, end, depth + 1);
    nodes[node_idx as usize] = LightBvhNode {
        aabb_min: bounds.min.to_array(),
        energy: total_energy as f32,
        aabb_max: bounds.max.to_array(),
        max_range,
        left_or_first: left,
        right_or_count: right,
        is_leaf: 0,
        _pad: 0,
    };
    node_idx
}

#[inline]
fn axis_val(v: Vec3, axis: usize) -> f32 {
    match axis {
        0 => v.x,
        1 => v.y,
        _ => v.z,
    }
}

/// 包围盒测度：表面积叠加微弱边长项，保证所有光源共线或共面时划分仍稳定
#[inline]
fn aabb_measure(b: Aabb) -> f64 {
    if b.is_empty() {
        return 0.0;
    }
    let e = b.max - b.min;
    let ex = f64::from(e.x.max(0.0));
    let ey = f64::from(e.y.max(0.0));
    let ez = f64::from(e.z.max(0.0));
    2.0 * (ex * ey + ey * ez + ez * ex) + (ex + ey + ez) * 1e-3
}

struct EmissiveTriEntry {
    inst_idx: u32,
    prim_idx: u32,
    mat_idx: u32,
    area: f32,
    luma: f32,
    cdf: f32,
    pmf: f32,
}

fn collect_emissive_triangles(
    instances: &[EmissiveInstanceRef],
    gpu_materials: &HashMap<MaterialId, GpuMaterial>,
    mesh_data: &HashMap<MeshId, (u64, u64, Arc<MeshData>)>,
) -> (Vec<EmissiveTriEntry>, f32) {
    // 场景中没有任何自发光材质时立即跳过，避免遍历任何三角形
    let any_emissive = instances.iter().any(|inst| {
        gpu_materials
            .get(&inst.mat_id)
            .is_some_and(|gm| rgb_luma(gm.cached.emissive) > 1e-5)
    });
    if !any_emissive {
        return (Vec::new(), 0.0);
    }

    let mut raw: Vec<(u32, u32, u32, f32, f32, f64)> = Vec::new();
    let mut total_power = 0.0_f64;

    for inst in instances {
        let Some(gm) = gpu_materials.get(&inst.mat_id) else { continue };
        let luma = rgb_luma(gm.cached.emissive);
        if luma <= 1e-5 {
            continue;
        }
        let Some((_, _, mesh)) = mesh_data.get(&inst.mesh_id) else { continue };
        if mesh.vertices.is_empty() {
            continue;
        }
        let max_v = mesh.vertices.len() - 1;
        let tri_count = (inst.tri_count as usize).min(mesh.indices.len() / 3);
        raw.reserve(tri_count);
        for t in 0..tri_count {
            let i0 = (mesh.indices[t * 3] as usize).min(max_v);
            let i1 = (mesh.indices[t * 3 + 1] as usize).min(max_v);
            let i2 = (mesh.indices[t * 3 + 2] as usize).min(max_v);
            let p0 = inst.world.transform_point3(Vec3::from(mesh.vertices[i0].position));
            let p1 = inst.world.transform_point3(Vec3::from(mesh.vertices[i1].position));
            let p2 = inst.world.transform_point3(Vec3::from(mesh.vertices[i2].position));
            let area = 0.5 * (p1 - p0).cross(p2 - p0).length();
            if area <= 1e-8 || !area.is_finite() {
                continue;
            }
            let power = f64::from(area) * f64::from(luma);
            total_power += power;
            raw.push((inst.inst_idx, t as u32, inst.mat_idx, area, luma, power));
        }
    }

    if raw.is_empty() || total_power <= 1e-12 {
        return (Vec::new(), 0.0);
    }

    let inv_total = 1.0 / total_power;
    let mut accum = 0.0_f64;
    let mut out = Vec::with_capacity(raw.len());
    for (inst_idx, prim_idx, mat_idx, area, luma, power) in raw {
        accum += power;
        out.push(EmissiveTriEntry {
            inst_idx,
            prim_idx,
            mat_idx,
            area,
            luma,
            cdf: (accum * inv_total).clamp(0.0, 1.0) as f32,
            pmf: (power * inv_total) as f32,
        });
    }
    if let Some(last) = out.last_mut() {
        last.cdf = 1.0;
    }
    (out, total_power as f32)
}
