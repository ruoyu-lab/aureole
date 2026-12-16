//! 半边网格拓扑与几何查询：边环、边圈、点/边/面邻接元素、流形判定、欧拉示性数与连通分量。

use std::collections::{HashSet, VecDeque};

use crate::math::Vec3;

use super::EditError;
use super::convert::newell_normal;
use super::mesh::{EdgeId, EditMesh, FaceId, HalfEdgeId, VertId};

impl EditMesh {
    // ---- 顶点邻接查询 ----

    /// 从顶点出发的全部半边（完整覆盖所有伞形，包括边界边与线边）
    pub fn vertex_half_edges(&self, v: VertId) -> Result<Vec<HalfEdgeId>, EditError> {
        let vr = self.vert(v)?;
        let Some(primary) = vr.half_edge else {
            return Ok(Vec::new());
        };
        let mut out = Vec::new();
        let mut visited = None;
        self.collect_umbrella(primary, &mut out, &mut visited);
        if let Some(extras) = self.extra_umbrellas.get(&v) {
            for &head in extras {
                self.collect_umbrella(head, &mut out, &mut visited);
            }
        }
        Ok(out)
    }

    /// 绕顶点走一圈伞形。走过的半边就在 `out` 里：一圈通常只有四五条，直接在里面找；
    /// 超过 32 条才另建哈希集合，免得高度数顶点上变成平方复杂度
    fn collect_umbrella(&self, start: HalfEdgeId, out: &mut Vec<HalfEdgeId>, visited: &mut Option<HashSet<HalfEdgeId>>) {
        const LINEAR_LIMIT: usize = 32;
        let mut cur = start;
        let limit = self.half_edges.len.max(1);
        for _ in 0..limit {
            let seen = match visited {
                Some(set) => !set.insert(cur),
                None if out.len() < LINEAR_LIMIT => out.contains(&cur),
                None => {
                    let mut set: HashSet<HalfEdgeId> = out.iter().copied().collect();
                    let seen = !set.insert(cur);
                    *visited = Some(set);
                    seen
                }
            };
            if seen {
                break;
            }
            out.push(cur);
            let Ok(hr) = self.he(cur) else { break };
            let Ok(pr) = self.he(hr.prev) else { break };
            cur = pr.twin;
            if cur == start {
                break;
            }
        }
    }

    /// 顶点的全部相邻顶点
    pub fn vertex_neighbors(&self, v: VertId) -> Result<Vec<VertId>, EditError> {
        let hes = self.vertex_half_edges(v)?;
        let mut out = Vec::with_capacity(hes.len());
        for h in hes {
            out.push(self.he_dest(h)?);
        }
        Ok(out)
    }

    /// 与顶点相连的全部无向边
    pub fn vertex_edges(&self, v: VertId) -> Result<Vec<EdgeId>, EditError> {
        let hes = self.vertex_half_edges(v)?;
        let mut out = Vec::with_capacity(hes.len());
        for h in hes {
            out.push(self.he(h)?.edge);
        }
        Ok(out)
    }

    /// 包含该顶点的全部面（去重）
    pub fn vertex_faces(&self, v: VertId) -> Result<Vec<FaceId>, EditError> {
        let hes = self.vertex_half_edges(v)?;
        let mut seen = HashSet::with_capacity(hes.len());
        let mut out = Vec::with_capacity(hes.len());
        for h in hes {
            if let Some(f) = self.he(h)?.face
                && seen.insert(f)
            {
                out.push(f);
            }
        }
        Ok(out)
    }

    /// 顶点是否位于开放边界上（至少存在一条无面半边）
    pub fn is_boundary_vertex(&self, v: VertId) -> bool {
        let Ok(hes) = self.vertex_half_edges(v) else { return false };
        hes.iter().any(|&h| self.he(h).is_ok_and(|r| r.face.is_none()))
    }

    // ---- 边邻接查询 ----

    /// 边的两条互为对边的半边
    pub fn edge_half_edges(&self, e: EdgeId) -> Result<[HalfEdgeId; 2], EditError> {
        let h0 = self.edge_rec(e)?.half_edge;
        let h1 = self.he(h0)?.twin;
        Ok([h0, h1])
    }

    /// 边的两个端点顶点
    pub fn edge_vertices(&self, e: EdgeId) -> Result<[VertId; 2], EditError> {
        let [h0, h1] = self.edge_half_edges(e)?;
        Ok([self.he(h0)?.origin, self.he(h1)?.origin])
    }

    /// 依附于该边的面（0 个为线边、1 个为边界边、2 个为内部边）
    pub fn edge_faces(&self, e: EdgeId) -> Result<Vec<FaceId>, EditError> {
        let [h0, h1] = self.edge_half_edges(e)?;
        let mut out = Vec::with_capacity(2);
        if let Some(f0) = self.he(h0)?.face {
            out.push(f0);
        }
        if let Some(f1) = self.he(h1)?.face
            && !out.contains(&f1)
        {
            out.push(f1);
        }
        Ok(out)
    }

    /// 是否为开放边界边（恰有 1 个相邻面）
    pub fn is_boundary_edge(&self, e: EdgeId) -> bool {
        let Ok([h0, h1]) = self.edge_half_edges(e) else { return false };
        let (Ok(r0), Ok(r1)) = (self.he(h0), self.he(h1)) else { return false };
        r0.face.is_some() ^ r1.face.is_some()
    }

    /// 是否为线边（两侧均无面）
    pub fn is_wire_edge(&self, e: EdgeId) -> bool {
        let Ok([h0, h1]) = self.edge_half_edges(e) else { return false };
        let (Ok(r0), Ok(r1)) = (self.he(h0), self.he(h1)) else { return false };
        r0.face.is_none() && r1.face.is_none()
    }

    /// 边长度
    pub fn edge_length(&self, e: EdgeId) -> Result<f32, EditError> {
        let [u, v] = self.edge_vertices(e)?;
        Ok((self.vert(v)?.pos - self.vert(u)?.pos).length())
    }

    // ---- 面邻接与几何查询 ----

    /// 面的有序半边环（逆时针方向）
    pub fn face_half_edges(&self, f: FaceId) -> Result<Vec<HalfEdgeId>, EditError> {
        let start = self.face_rec(f)?.half_edge;
        let mut out = Vec::new();
        let mut cur = start;
        let limit = self.half_edges.len.max(1);
        for _ in 0..limit {
            out.push(cur);
            cur = self.he(cur)?.next;
            if cur == start {
                break;
            }
        }
        Ok(out)
    }

    /// 面的有序顶点列表（逆时针方向）
    pub fn face_vertices(&self, f: FaceId) -> Result<Vec<VertId>, EditError> {
        let hes = self.face_half_edges(f)?;
        let mut out = Vec::with_capacity(hes.len());
        for h in hes {
            out.push(self.he(h)?.origin);
        }
        Ok(out)
    }

    /// 面的有序边列表
    pub fn face_edges(&self, f: FaceId) -> Result<Vec<EdgeId>, EditError> {
        let hes = self.face_half_edges(f)?;
        let mut out = Vec::with_capacity(hes.len());
        for h in hes {
            out.push(self.he(h)?.edge);
        }
        Ok(out)
    }

    /// 面的有序面角贴图坐标列表（与 [`Self::face_vertices`] 一一对应）
    pub fn face_uvs(&self, f: FaceId) -> Result<Vec<[f32; 2]>, EditError> {
        let hes = self.face_half_edges(f)?;
        let mut out = Vec::with_capacity(hes.len());
        for h in hes {
            out.push(self.he(h)?.uv);
        }
        Ok(out)
    }

    /// 与该面共享至少一条边的相邻面列表（去重）
    pub fn face_neighbors(&self, f: FaceId) -> Result<Vec<FaceId>, EditError> {
        let hes = self.face_half_edges(f)?;
        let mut seen = HashSet::with_capacity(hes.len());
        let mut out = Vec::with_capacity(hes.len());
        for h in hes {
            let twin = self.he(h)?.twin;
            if let Some(nb) = self.he(twin)?.face
                && nb != f
                && seen.insert(nb)
            {
                out.push(nb);
            }
        }
        Ok(out)
    }

    /// 面的单位法线（按 Newell 多边形法线计算，退化面返回 `Vec3::ZERO`）
    pub fn face_normal(&self, f: FaceId) -> Result<Vec3, EditError> {
        let verts = self.face_vertices(f)?;
        let mut pts = Vec::with_capacity(verts.len());
        for v in verts {
            pts.push(self.vert(v)?.pos);
        }
        Ok(newell_normal(&pts).normalize_or_zero())
    }

    /// 面的顶点几何中心
    pub fn face_centroid(&self, f: FaceId) -> Result<Vec3, EditError> {
        let verts = self.face_vertices(f)?;
        let mut sum = Vec3::ZERO;
        for &v in &verts {
            sum += self.vert(v)?.pos;
        }
        Ok(sum / verts.len().max(1) as f32)
    }

    /// 面的近似面积（Newell 法线长度的一半）
    pub fn face_area(&self, f: FaceId) -> Result<f32, EditError> {
        let verts = self.face_vertices(f)?;
        let mut pts = Vec::with_capacity(verts.len());
        for v in verts {
            pts.push(self.vert(v)?.pos);
        }
        Ok(newell_normal(&pts).length() * 0.5)
    }

    // ---- 边环（Edge Loop）与边圈（Edge Ring）查询 ----

    /// 查询包含 `start` 的**边环（Edge Loop）**：
    /// - 若 `start` 是开放边界边，则沿所在边界轮廓完整追踪整条边界环；
    /// - 若 `start` 是内部边，则沿度为 4 的内部顶点直线穿越两端，遇极点（度 ≠ 4）或边界停下。
    pub fn edge_loop(&self, start: EdgeId) -> Result<Vec<EdgeId>, EditError> {
        let [h0, h1] = self.edge_half_edges(start)?;
        let (r0, r1) = (self.he(h0)?, self.he(h1)?);

        // 边界边：沿 face == None 半边环追踪
        if r0.face.is_none() ^ r1.face.is_none() {
            let b_start = if r0.face.is_none() { h0 } else { h1 };
            let mut result = vec![start];
            let mut seen = HashSet::new();
            seen.insert(start);
            let mut cur = self.he(b_start)?.next;
            let limit = self.edges.len.max(1);
            for _ in 0..limit {
                if cur == b_start {
                    break;
                }
                let e = self.he(cur)?.edge;
                if !self.is_boundary_edge(e) || !seen.insert(e) {
                    break;
                }
                result.push(e);
                cur = self.he(cur)?.next;
            }
            return Ok(result);
        }

        // 线边：只返回自身
        if r0.face.is_none() && r1.face.is_none() {
            return Ok(vec![start]);
        }

        // 内部边：分别沿 h0（走向 h0.dest）和 h1（走向 h1.dest）两个方向穿过 4-度内部顶点
        let walk_dir = |first_in: HalfEdgeId| -> Vec<EdgeId> {
            let mut chain = Vec::new();
            let mut visited = HashSet::new();
            visited.insert(start);
            let mut cur_in = first_in;
            let limit = self.edges.len.max(1);
            for _ in 0..limit {
                let Ok(v) = self.he_dest(cur_in) else { break };
                if self.is_boundary_vertex(v) || self.extra_umbrellas.contains_key(&v) {
                    break;
                }
                let Ok(v_hes) = self.vertex_half_edges(v) else { break };
                if v_hes.len() != 4 {
                    break;
                }
                // 4 度内部顶点上直通对边：cur_in.next.twin.next
                let Ok(step1) = self.he(cur_in).map(|r| r.next) else { break };
                let Ok(step2) = self.he(step1).map(|r| r.twin) else { break };
                let Ok(next_out) = self.he(step2).map(|r| r.next) else { break };
                let Ok(next_e) = self.he(next_out).map(|r| r.edge) else { break };
                if !visited.insert(next_e) {
                    break;
                }
                chain.push(next_e);
                cur_in = next_out;
            }
            chain
        };

        let forward = walk_dir(h0);
        // 检查 forward 是否已经绕成闭环回到 start 的另一端
        let closed = forward.last().is_some_and(|&last| {
            let Ok([la, lb]) = self.edge_vertices(last) else { return false };
            let Ok(start_orig) = self.he(h0).map(|r| r.origin) else { return false };
            la == start_orig || lb == start_orig
        });
        if closed {
            let mut out = Vec::with_capacity(1 + forward.len());
            out.push(start);
            out.extend(forward);
            return Ok(out);
        }

        let mut backward = walk_dir(h1);
        backward.reverse();
        let mut out = Vec::with_capacity(backward.len() + 1 + forward.len());
        let mut seen = HashSet::with_capacity(backward.len() + 1 + forward.len());
        for e in backward.into_iter().chain(std::iter::once(start)).chain(forward) {
            if seen.insert(e) {
                out.push(e);
            }
        }
        Ok(out)
    }

    /// 查询包含 `start` 的**边圈（Edge Ring）**：
    /// 沿相邻四边形面的对边向两侧依次穿越，遇三角形、五边形以上多边形或开放边界停下。
    pub fn edge_ring(&self, start: EdgeId) -> Result<Vec<EdgeId>, EditError> {
        let [h0, h1] = self.edge_half_edges(start)?;

        let walk_across = |first_he: HalfEdgeId, used_faces: &mut HashSet<FaceId>| -> Vec<EdgeId> {
            let mut chain = Vec::new();
            let mut visited_edges = HashSet::new();
            visited_edges.insert(start);
            let mut cur_he = first_he;
            let limit = self.faces.len.max(1);
            for _ in 0..limit {
                let Ok(Some(f)) = self.he(cur_he).map(|r| r.face) else { break };
                if !used_faces.insert(f) {
                    break;
                }
                let Ok(f_hes) = self.face_half_edges(f) else { break };
                if f_hes.len() != 4 {
                    break;
                }
                let Ok(n1) = self.he(cur_he).map(|r| r.next) else { break };
                let Ok(opp) = self.he(n1).map(|r| r.next) else { break };
                let Ok(opp_edge) = self.he(opp).map(|r| r.edge) else { break };
                if !visited_edges.insert(opp_edge) {
                    break;
                }
                chain.push(opp_edge);
                let Ok(next_he) = self.he(opp).map(|r| r.twin) else { break };
                cur_he = next_he;
            }
            chain
        };

        let mut used_faces = HashSet::new();
        let forward = walk_across(h0, &mut used_faces);
        let mut backward = walk_across(h1, &mut used_faces);
        backward.reverse();

        let mut out = Vec::with_capacity(backward.len() + 1 + forward.len());
        let mut seen = HashSet::with_capacity(backward.len() + 1 + forward.len());
        for e in backward.into_iter().chain(std::iter::once(start)).chain(forward) {
            if seen.insert(e) {
                out.push(e);
            }
        }
        Ok(out)
    }

    // ---- 全局拓扑指标 ----

    /// 检查网格是否为流形网格（允许开放边界）：
    /// - 无孤立顶点、无线边（每条边有 1 或 2 个相邻面）；
    /// - 每个顶点的邻接面构成单一连续扇区（无捏点/蝶结顶点）。
    pub fn is_manifold(&self) -> bool {
        if self.verts.len == 0 && self.edges.len == 0 && self.faces.len == 0 {
            return true;
        }
        if !self.extra_umbrellas.is_empty() {
            return false;
        }
        // 不存在无面线边
        for (_, _, er) in self.edges.iter() {
            let Ok(r0) = self.he(er.half_edge) else { return false };
            let Ok(r1) = self.he(r0.twin) else { return false };
            if r0.face.is_none() && r1.face.is_none() {
                return false;
            }
        }
        // 不存在孤立顶点，且每个顶点最多有 1 条边界出发半边（排除了多个边界环共用同一顶点的捏点）
        for (vi, vg, vr) in self.verts.iter() {
            let v = VertId::from_raw(vi, vg);
            if vr.half_edge.is_none() {
                return false;
            }
            let Ok(hes) = self.vertex_half_edges(v) else { return false };
            let boundary_out = hes.iter().filter(|&&h| self.he(h).is_ok_and(|r| r.face.is_none())).count();
            if boundary_out > 1 {
                return false;
            }
        }
        true
    }

    /// 检查网格是否为闭合流形（非空、流形且无任何开放边界边）
    pub fn is_closed(&self) -> bool {
        if self.faces.len == 0 || !self.is_manifold() {
            return false;
        }
        self.half_edges.iter().all(|(_, _, r)| r.face.is_some())
    }

    /// 计算欧拉示性数 `χ = V - E + F`（闭合球面拓扑为 `2`，单洞开放平面为 `1`，环面为 `0`）
    #[inline]
    pub fn euler_characteristic(&self) -> i64 {
        self.verts.len as i64 - self.edges.len as i64 + self.faces.len as i64
    }

    /// 按共享边划分面的连通分量（每个子列表为一个连通壳体）
    pub fn connected_face_components(&self) -> Vec<Vec<FaceId>> {
        let all = self.face_ids();
        let mut visited: HashSet<FaceId> = HashSet::with_capacity(all.len());
        let mut components = Vec::new();
        for seed in all {
            if !visited.insert(seed) {
                continue;
            }
            let mut comp = Vec::new();
            let mut queue = VecDeque::new();
            queue.push_back(seed);
            while let Some(f) = queue.pop_front() {
                comp.push(f);
                if let Ok(nbrs) = self.face_neighbors(f) {
                    for nb in nbrs {
                        if visited.insert(nb) {
                            queue.push_back(nb);
                        }
                    }
                }
            }
            components.push(comp);
        }
        components
    }
}
