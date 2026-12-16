//! `EditMesh` 与渲染用 [`MeshData`] 的互转：空间网格焊接、凸面扇形/凹面耳切三角化、按角度平滑组法线。

use std::collections::{HashMap, HashSet};
use std::f32::consts::PI;

use crate::geometry::{MeshData, Vertex3D};
use crate::math::{Vec2, Vec3};

use super::NormalMode;
use super::mesh::{EditMesh, VertId, is_finite_vec3};

/// 默认从 `MeshData` 焊接重复顶点的位置容差
const DEFAULT_WELD_EPS: f32 = 1e-5;

impl EditMesh {
    /// 从三角网格 [`MeshData`] 构建可编辑半边网格：
    /// 按位置（默认容差 `1e-5`）合并因法线或贴图接缝拆开的重复顶点，同时保留每个面角各自的贴图坐标。
    ///
    /// 退化三角形、越界下标或非流形重复三角形会被安全跳过，不会触发 panic。
    pub fn from_mesh(mesh: &MeshData) -> Self {
        Self::from_mesh_with_tolerance(mesh, DEFAULT_WELD_EPS)
    }

    /// 按指定距离容差焊接重复顶点，从 [`MeshData`] 构建可编辑半边网格。
    pub fn from_mesh_with_tolerance(mesh: &MeshData, eps: f32) -> Self {
        let eps = if eps.is_finite() && eps >= 0.0 { eps } else { DEFAULT_WELD_EPS };
        let eps_sq = eps * eps;
        let cell_size = eps.max(1e-5);
        let inv_cell = 1.0 / cell_size;

        let mut out = Self::new();
        let mut grid: HashMap<(i64, i64, i64), Vec<VertId>> = HashMap::with_capacity(mesh.vertices.len());
        let mut remap: Vec<Option<VertId>> = Vec::with_capacity(mesh.vertices.len());

        for v in &mesh.vertices {
            let pos = Vec3::from(v.position);
            if !is_finite_vec3(pos) {
                remap.push(None);
                continue;
            }
            let cx = (pos.x * inv_cell).floor() as i64;
            let cy = (pos.y * inv_cell).floor() as i64;
            let cz = (pos.z * inv_cell).floor() as i64;

            let mut found: Option<(VertId, f32)> = None;
            for dx in -1..=1 {
                for dy in -1..=1 {
                    for dz in -1..=1 {
                        if let Some(bucket) = grid.get(&(cx + dx, cy + dy, cz + dz)) {
                            for &cand in bucket {
                                if let Some(cp) = out.vertex_position(cand) {
                                    let d2 = (cp - pos).length_squared();
                                    if d2 <= eps_sq && found.is_none_or(|(_, best)| d2 < best) {
                                        found = Some((cand, d2));
                                    }
                                }
                            }
                        }
                    }
                }
            }

            let color = if v.color == [1.0, 1.0, 1.0, 1.0] { None } else { Some(v.color) };
            let vid = if let Some((existing, _)) = found {
                if color.is_some()
                    && let Ok(vr) = out.vert_mut(existing)
                    && vr.color.is_none()
                {
                    vr.color = color;
                }
                existing
            } else {
                let id = out.add_vertex_colored(pos, color);
                grid.entry((cx, cy, cz)).or_default().push(id);
                id
            };
            remap.push(Some(vid));
        }

        for tri in mesh.indices.as_chunks::<3>().0 {
            let (i0, i1, i2) = (tri[0] as usize, tri[1] as usize, tri[2] as usize);
            let (Some(Some(v0)), Some(Some(v1)), Some(Some(v2))) = (remap.get(i0), remap.get(i1), remap.get(i2)) else {
                continue;
            };
            if *v0 == *v1 || *v1 == *v2 || *v2 == *v0 {
                continue;
            }
            let corners = [(*v0, mesh.vertices[i0].uv), (*v1, mesh.vertices[i1].uv), (*v2, mesh.vertices[i2].uv)];
            // 忽略非流形重复三角形，保持半边拓扑严格有效
            let _ = out.add_face_raw(&corners, 0);
        }

        // 清理未被引用的孤立顶点（例如全部依附于退化三角形的顶点）
        let mut used: HashSet<VertId> = HashSet::with_capacity(out.vertex_count());
        for (_, _, hr) in out.half_edges.iter() {
            used.insert(hr.origin);
        }
        let unused: Vec<VertId> = out.vertex_ids().into_iter().filter(|v| !used.contains(v)).collect();
        for v in unused {
            out.remove_isolated_vert_raw(v);
        }

        out.relink_boundaries();
        out.bump_revision();
        out
    }

    /// 转换为可供 GPU 渲染的三角网格 [`MeshData`]：
    /// - 三角形直接输出，凸多边形扇形三角化，凹多边形使用耳切法三角化；
    /// - 保留全部面角贴图坐标与顶点颜色，并按 [`NormalMode`] 生成硬边/平滑/平滑组法线与切线空间。
    pub fn to_mesh(&self, normal_mode: NormalMode) -> MeshData {
        self.convert(normal_mode, None, None)
    }

    pub(super) fn convert(&self, normal_mode: NormalMode, mut triangle_ends: Option<&mut Vec<usize>>, mut origins: Option<&mut Vec<VertId>>) -> MeshData {
        // 每个面的角（面里第 k 个半边的起点）编成连续的“角号”，各面的角和三角形都摊平在几条大数组里，后面全按号查：
        // 十万个面时逐面分配小数组、按顶点建哈希表、逐面广度搜索要两三百毫秒，拖一个点每帧都要转一遍
        struct FaceSpan {
            first_corner: usize,
            len: usize,
            unit_normal: Vec3,
            first_tri: usize,
            tri_count: usize,
        }

        let cap = self.half_edges.len;
        let mut faces: Vec<FaceSpan> = Vec::with_capacity(self.faces.len);
        let mut c_he: Vec<u32> = Vec::with_capacity(cap);
        let mut c_vert: Vec<VertId> = Vec::with_capacity(cap);
        let mut c_pos: Vec<Vec3> = Vec::with_capacity(cap);
        let mut c_uv: Vec<[f32; 2]> = Vec::with_capacity(cap);
        // 三角形里是面内的局部角序号
        let mut tris: Vec<[u32; 3]> = Vec::with_capacity(cap);
        let limit = self.half_edges.len.max(1);
        for (_, _, fr) in self.faces.iter() {
            let first_corner = c_he.len();
            let start = fr.half_edge;
            let mut cur = start;
            let mut broken = false;
            for _ in 0..limit {
                let Ok(hr) = self.he(cur) else {
                    broken = true;
                    break;
                };
                if let Ok(vr) = self.vert(hr.origin) {
                    c_he.push(cur.index);
                    c_vert.push(hr.origin);
                    c_uv.push(hr.uv);
                    c_pos.push(vr.pos);
                }
                cur = hr.next;
                if cur == start {
                    break;
                }
            }
            let len = c_he.len() - first_corner;
            if broken || len < 3 {
                c_he.truncate(first_corner);
                c_vert.truncate(first_corner);
                c_uv.truncate(first_corner);
                c_pos.truncate(first_corner);
                continue;
            }
            let pts = &c_pos[first_corner..];
            let unit = newell_normal(pts).normalize_or_zero();
            let unit_normal = if unit.length_squared() > 0.5 { unit } else { Vec3::Y };
            let first_tri = tris.len();
            // 三角形和凸四边形（最常见的两种）直接出，和通用三角化在凸多边形上的扇形结果一样，只是不用分配
            if len == 3 {
                tris.push([0, 1, 2]);
            } else if len == 4 && (0..4).all(|i| (pts[i] - pts[(i + 3) % 4]).cross(pts[(i + 1) % 4] - pts[i]).dot(unit_normal) > 0.0) {
                tris.push([0, 1, 2]);
                tris.push([0, 2, 3]);
            } else {
                tris.extend(triangulate_polygon_3d(pts, unit_normal).into_iter().map(|t| [t[0] as u32, t[1] as u32, t[2] as u32]));
            }
            if let Some(ends) = &mut triangle_ends {
                ends.push(tris.len());
            }
            faces.push(FaceSpan { first_corner, len, unit_normal, first_tri, tri_count: tris.len() - first_tri });
        }
        let corner_count = c_he.len();

        let mut out_verts: Vec<Vertex3D> = Vec::with_capacity(corner_count);
        let mut out_indices: Vec<u32> = Vec::with_capacity(tris.len() * 3);
        let color_of = |v: VertId| self.vert(v).ok().and_then(|r| r.color).unwrap_or([1.0, 1.0, 1.0, 1.0]);

        match normal_mode {
            NormalMode::Flat => {
                for fs in &faces {
                    let base = out_verts.len() as u32;
                    let n = fs.unit_normal.to_array();
                    for c in fs.first_corner..fs.first_corner + fs.len {
                        if let Some(ids) = &mut origins { ids.push(c_vert[c]); }
                        out_verts.push(Vertex3D::new(c_pos[c].to_array(), n, c_uv[c]).with_color(color_of(c_vert[c])));
                    }
                    for t in &tris[fs.first_tri..fs.first_tri + fs.tri_count] {
                        out_indices.extend_from_slice(&[base + t[0], base + t[1], base + t[2]]);
                    }
                }
            }
            NormalMode::Smooth | NormalMode::ByAngle(_) => {
                // 平滑组：每个角先自成一组，共享一条边、两侧面夹角在阈值内时，把这条边两端在两个面里的角并成一组
                // （和“绕顶点按相邻面逐个扩散”分出的组完全一样）；整体平滑就是同一个顶点的角全并在一起
                let mut parent: Vec<u32> = (0..corner_count as u32).collect();
                fn find(parent: &mut [u32], mut x: u32) -> u32 {
                    while parent[x as usize] != x {
                        let up = parent[parent[x as usize] as usize];
                        parent[x as usize] = up;
                        x = up;
                    }
                    x
                }
                fn union(parent: &mut [u32], a: u32, b: u32) {
                    let (ra, rb) = (find(parent, a), find(parent, b));
                    if ra != rb {
                        parent[ra.max(rb) as usize] = ra.min(rb);
                    }
                }
                match normal_mode {
                    NormalMode::Smooth => {
                        let mut first_corner_of_vert = vec![u32::MAX; self.verts.slots.len()];
                        for (c, v) in c_vert.iter().enumerate() {
                            let slot = &mut first_corner_of_vert[v.index as usize];
                            if *slot == u32::MAX {
                                *slot = c as u32;
                            } else {
                                union(&mut parent, *slot, c as u32);
                            }
                        }
                    }
                    NormalMode::ByAngle(angle_rad) => {
                        let clamped = if angle_rad.is_finite() { angle_rad.clamp(0.0, PI) } else { 0.0 };
                        let cos_thresh = clamped.cos();
                        let merge_all = clamped >= PI - 1e-5;
                        // 半边槽位 -> (角号, 所在面在 faces 里的序号)
                        let mut corner_of_he = vec![(u32::MAX, u32::MAX); self.half_edges.slots.len()];
                        for (fi, fs) in faces.iter().enumerate() {
                            for c in fs.first_corner..fs.first_corner + fs.len {
                                corner_of_he[c_he[c] as usize] = (c as u32, fi as u32);
                            }
                        }
                        for (idx, _, hr) in self.half_edges.iter() {
                            let t = hr.twin;
                            if t.index <= idx {
                                continue;
                            }
                            let (Ok(tr), Some(&(cu1, f1))) = (self.he(t), corner_of_he.get(idx as usize)) else { continue };
                            let Some(&(cv2, f2)) = corner_of_he.get(t.index as usize) else { continue };
                            if cu1 == u32::MAX || cv2 == u32::MAX || f1 == f2 {
                                continue;
                            }
                            let (n1, n2) = (faces[f1 as usize].unit_normal, faces[f2 as usize].unit_normal);
                            if !merge_all && n1.dot(n2) < cos_thresh - 1e-5 {
                                continue;
                            }
                            // 这条边两端：u 是本半边起点、v 是对边起点；各自在另一个面里的角是对方半边的下一条
                            let cv1 = corner_of_he.get(hr.next.index as usize).map_or(u32::MAX, |c| c.0);
                            let cu2 = corner_of_he.get(tr.next.index as usize).map_or(u32::MAX, |c| c.0);
                            if cu2 != u32::MAX {
                                union(&mut parent, cu1, cu2);
                            }
                            if cv1 != u32::MAX {
                                union(&mut parent, cv1, cv2);
                            }
                        }
                    }
                    NormalMode::Flat => unreachable!(),
                }

                // 每组的法线：组里各角按内角加权的面法线之和
                let mut group_sum = vec![Vec3::ZERO; corner_count];
                let mut group_weight = vec![0.0f32; corner_count];
                let mut group_fallback = vec![Vec3::ZERO; corner_count];
                for fs in &faces {
                    let (f0, n) = (fs.first_corner, fs.len);
                    for k in 0..n {
                        let r = find(&mut parent, (f0 + k) as u32) as usize;
                        let w = corner_angle_weight_pos(c_pos[f0 + (k + n - 1) % n], c_pos[f0 + k], c_pos[f0 + (k + 1) % n]);
                        group_sum[r] += fs.unit_normal * w;
                        group_weight[r] += w;
                        if group_fallback[r] == Vec3::ZERO {
                            group_fallback[r] = fs.unit_normal;
                        }
                    }
                }

                // 出顶点：同一组、同一贴图坐标和颜色的角共用一个顶点（每组挂一条短链，接缝处才会有第二个）
                let mut chain_head = vec![u32::MAX; corner_count];
                let mut chain_next: Vec<u32> = Vec::new();
                let mut chain_key: Vec<([u32; 2], [u32; 4])> = Vec::new();
                let mut local_idx: Vec<u32> = Vec::new();
                for fs in &faces {
                    local_idx.clear();
                    for c in fs.first_corner..fs.first_corner + fs.len {
                        let r = find(&mut parent, c as u32) as usize;
                        let col = color_of(c_vert[c]);
                        let key = (quantize_uv(c_uv[c]), quantize_color(col));
                        let mut cur = chain_head[r];
                        while cur != u32::MAX && chain_key[cur as usize] != key {
                            cur = chain_next[cur as usize];
                        }
                        if cur == u32::MAX {
                            // 正反面对折的退化处加权和几乎抵消成零，归一化出来只是浮点噪声：用组里第一个面的法线
                            let sum = group_sum[r];
                            let n = if sum.length() > 1e-3 * group_weight[r] { sum.normalize_or_zero() } else { group_fallback[r] };
                            cur = out_verts.len() as u32;
                            if let Some(ids) = &mut origins { ids.push(c_vert[c]); }
                            out_verts.push(Vertex3D::new(c_pos[c].to_array(), n.to_array(), c_uv[c]).with_color(col));
                            chain_key.push(key);
                            chain_next.push(chain_head[r]);
                            chain_head[r] = cur;
                        }
                        local_idx.push(cur);
                    }
                    for t in &tris[fs.first_tri..fs.first_tri + fs.tri_count] {
                        out_indices.extend_from_slice(&[local_idx[t[0] as usize], local_idx[t[1] as usize], local_idx[t[2] as usize]]);
                    }
                }
            }
        }

        MeshData::new(out_verts, out_indices)
    }

}

/// 顶点在多边形内角处的角度权重（弧度），使平滑法线不因四边形对角线拆法而偏移
fn corner_angle_weight_pos(pp: Vec3, pc: Vec3, pn: Vec3) -> f32 {
    let e0 = (pp - pc).normalize_or_zero();
    let e1 = (pn - pc).normalize_or_zero();
    if e0.length_squared() < 0.25 || e1.length_squared() < 0.25 {
        return 1e-4;
    }
    e0.dot(e1).clamp(-1.0, 1.0).acos().max(1e-4)
}

/// Newell 算法计算任意三维多边形的面积加权法线（大小约等于多边形面积的 2 倍）
pub(crate) fn newell_normal(points: &[Vec3]) -> Vec3 {
    let n = points.len();
    if n < 3 {
        return Vec3::ZERO;
    }
    let mut normal = Vec3::ZERO;
    for i in 0..n {
        let a = points[i];
        let b = points[(i + 1) % n];
        normal.x += (a.y - b.y) * (a.z + b.z);
        normal.y += (a.z - b.z) * (a.x + b.x);
        normal.z += (a.x - b.x) * (a.y + b.y);
    }
    normal
}

/// 构造垂直于单位法线 `normal` 的右手正交切空间基 `(u, v)`（满足 `u × v == normal`）
pub(crate) fn tangent_basis(normal: Vec3) -> (Vec3, Vec3) {
    let n = normal.normalize_or_zero();
    let n = if n.length_squared() > 0.5 { n } else { Vec3::Y };
    let helper = if n.y.abs() < 0.9 { Vec3::Y } else { Vec3::X };
    let u = helper.cross(n).normalize_or_zero();
    let v = n.cross(u).normalize_or_zero();
    (u, v)
}

/// 将三维多边形投影到其法线平面并三角化：凸面采用扇形，凹面采用耳切法。
/// 返回局部顶点下标三元组列表（共 `points.len() - 2` 个）。
pub(crate) fn triangulate_polygon_3d(points: &[Vec3], normal: Vec3) -> Vec<[usize; 3]> {
    triangulate_polygon_3d_filtered(points, normal, |_, _| true)
}

/// 带对角线合法性过滤回调的三角化（用于拓扑 `triangulate` 避开已存在的外部边）
pub(crate) fn triangulate_polygon_3d_filtered(
    points: &[Vec3],
    normal: Vec3,
    mut allow_diagonal: impl FnMut(usize, usize) -> bool,
) -> Vec<[usize; 3]> {
    let n = points.len();
    if n < 3 {
        return Vec::new();
    }
    if n == 3 {
        return vec![[0, 1, 2]];
    }

    let (u, mut v) = tangent_basis(normal);
    let origin = points[0];
    let mut pts2: Vec<Vec2> = points
        .iter()
        .map(|&p| {
            let d = p - origin;
            Vec2::new(d.dot(u), d.dot(v))
        })
        .collect();

    // 确保二维投影为逆时针方向（正面积）
    let mut area2 = signed_area_2d(&pts2);
    if area2 < 0.0 {
        v = -v;
        for (p2, &p3) in pts2.iter_mut().zip(points) {
            let d = p3 - origin;
            p2.y = d.dot(v);
        }
        area2 = -area2;
    }

    let scale = area2.abs().max(1e-8);
    let eps = 1e-6 * scale;

    // 凸性判断：若全部拐角非负且允许从顶点 0 切分，直接扇形三角化
    let is_convex = (0..n).all(|i| {
        let a = pts2[(i + n - 1) % n];
        let b = pts2[i];
        let c = pts2[(i + 1) % n];
        cross2(b - a, c - b) >= -eps
    });
    if is_convex {
        // 优先尝试是否存在某个顶点 `pivot` 使全部扇形对角线都合法
        for pivot in 0..n {
            let ok = (2..(n - 1)).all(|step| allow_diagonal(pivot, (pivot + step) % n));
            if ok {
                let mut tris = Vec::with_capacity(n - 2);
                for step in 1..(n - 1) {
                    tris.push([pivot, (pivot + step) % n, (pivot + step + 1) % n]);
                }
                return tris;
            }
        }
    }

    // 凹多边形或存在禁用对角线时使用耳切法
    ear_clip_2d(&pts2, scale, allow_diagonal)
}

fn ear_clip_2d(pts: &[Vec2], scale: f32, mut allow_diagonal: impl FnMut(usize, usize) -> bool) -> Vec<[usize; 3]> {
    let n = pts.len();
    let mut rem: Vec<usize> = (0..n).collect();
    let mut tris = Vec::with_capacity(n.saturating_sub(2));
    let area_eps = 1e-9 * scale;

    while rem.len() > 3 {
        let m = rem.len();
        let mut best_ear: Option<(usize, f32)> = None;

        for pos in 0..m {
            let i_prev = rem[(pos + m - 1) % m];
            let i_curr = rem[pos];
            let i_next = rem[(pos + 1) % m];

            if !allow_diagonal(i_prev, i_next) {
                continue;
            }
            let a = pts[i_prev];
            let b = pts[i_curr];
            let c = pts[i_next];
            let cr = cross2(b - a, c - b);
            if cr <= area_eps {
                continue;
            }
            // 检查其余未消去顶点是否落在三角形 (a, b, c) 内部或边上
            let mut contains_other = false;
            for &other in &rem {
                if other == i_prev || other == i_curr || other == i_next {
                    continue;
                }
                if point_in_tri_2d(pts[other], a, b, c, area_eps) {
                    contains_other = true;
                    break;
                }
            }
            if contains_other {
                continue;
            }
            // 用三角形紧凑度（面积 / 边长平方和）择优，减少狭长退化三角形
            let perimeter_sq = len_sq2(b - a) + len_sq2(c - b) + len_sq2(a - c);
            let quality = cr / perimeter_sq.max(1e-12);
            if best_ear.is_none_or(|(_, q)| quality > q) {
                best_ear = Some((pos, quality));
            }
        }

        let pick = if let Some((pos, _)) = best_ear {
            pos
        } else {
            // 数值退化或自交兜底：优先选满足对角线约束且有向面积最大的拐角，保证算法必终止
            let mut fallback: Option<(usize, f32)> = None;
            for pos in 0..m {
                let i_prev = rem[(pos + m - 1) % m];
                let i_curr = rem[pos];
                let i_next = rem[(pos + 1) % m];
                if !allow_diagonal(i_prev, i_next) {
                    continue;
                }
                let cr = cross2(pts[i_curr] - pts[i_prev], pts[i_next] - pts[i_curr]);
                if fallback.is_none_or(|(_, best)| cr > best) {
                    fallback = Some((pos, cr));
                }
            }
            match fallback {
                Some((pos, _)) => pos,
                None => {
                    // 全部对角线都被外部边阻挡时放弃继续切分（调用方检查返回数量 < n - 2 即可报错回滚）
                    return Vec::new();
                }
            }
        };

        let i_prev = rem[(pick + m - 1) % m];
        let i_curr = rem[pick];
        let i_next = rem[(pick + 1) % m];
        tris.push([i_prev, i_curr, i_next]);
        rem.remove(pick);
    }

    if rem.len() == 3 {
        tris.push([rem[0], rem[1], rem[2]]);
    }
    tris
}

#[inline]
fn cross2(a: Vec2, b: Vec2) -> f32 {
    a.x * b.y - a.y * b.x
}

#[inline]
fn len_sq2(a: Vec2) -> f32 {
    a.x * a.x + a.y * a.y
}

fn signed_area_2d(pts: &[Vec2]) -> f32 {
    let n = pts.len();
    let mut sum = 0.0;
    for i in 0..n {
        let a = pts[i];
        let b = pts[(i + 1) % n];
        sum += a.x * b.y - b.x * a.y;
    }
    sum * 0.5
}

#[inline]
fn point_in_tri_2d(p: Vec2, a: Vec2, b: Vec2, c: Vec2, eps: f32) -> bool {
    let c0 = cross2(b - a, p - a);
    let c1 = cross2(c - b, p - b);
    let c2 = cross2(a - c, p - c);
    c0 >= -eps && c1 >= -eps && c2 >= -eps
}

#[inline]
fn quantize_uv(uv: [f32; 2]) -> [u32; 2] {
    [(uv[0] * 1e5).round() as i64 as u32, (uv[1] * 1e5).round() as i64 as u32]
}

#[inline]
fn quantize_color(c: [f32; 4]) -> [u32; 4] {
    [
        (c[0] * 1e4).round() as i64 as u32,
        (c[1] * 1e4).round() as i64 as u32,
        (c[2] * 1e4).round() as i64 as u32,
        (c[3] * 1e4).round() as i64 as u32,
    ]
}
