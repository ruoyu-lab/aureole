//! 建模拓扑操作：面区域挤出、边挤出与点挤出。

use std::collections::{HashMap, HashSet, VecDeque};

use crate::math::Vec3;

use super::mesh::{EdgeId, EditMesh, FaceId, HalfEdgeId, VertId, dedup_edges, dedup_faces, dedup_verts, is_finite_vec3};
use super::{EditError, ExtrudeResult};

#[inline]
pub(super) fn lerp_uv(a: [f32; 2], b: [f32; 2], t: f32) -> [f32; 2] {
    [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t]
}

/// 将选中面集合 `selected` 在每个接触顶点处按共享选区内边划分成连通扇区，
/// 避免蝶结/棋盘格对角选区在共享角点上挤出非流形四面边。
/// 返回：
/// - `interior_verts`: 完全位于选区内部（所有相连半边与对边均属于选区）的顶点集合；
/// - `fan_map`: `(VertId, FaceId) -> fan_id`（仅包含非内部顶点的选区面角）。
pub(super) type SelectionFans = (HashSet<VertId>, HashMap<(VertId, FaceId), usize>);

pub(super) fn partition_selection_fans(mesh: &EditMesh, selected: &HashSet<FaceId>) -> Result<SelectionFans, EditError> {
    let mut touched: HashSet<VertId> = HashSet::new();
    for &f in selected {
        for v in mesh.face_vertices(f)? {
            touched.insert(v);
        }
    }

    let mut interior = HashSet::new();
    let mut fan_map: HashMap<(VertId, FaceId), usize> = HashMap::new();

    for v in touched {
        let out_hes = mesh.vertex_half_edges(v)?;
        let all_in_sel = !out_hes.is_empty()
            && !mesh.extra_umbrellas.contains_key(&v)
            && out_hes.iter().all(|&h| {
                mesh.he(h).is_ok_and(|hr| {
                    hr.face.is_some_and(|f| selected.contains(&f))
                        && mesh.he(hr.twin).is_ok_and(|tr| tr.face.is_some_and(|tf| selected.contains(&tf)))
                })
            });
        if all_in_sel {
            interior.insert(v);
            continue;
        }

        // 收集该顶点处的选区面，以及在选区内部经共享边连通的邻接关系
        let mut sel_faces: Vec<FaceId> = Vec::new();
        let mut adj: HashMap<FaceId, Vec<FaceId>> = HashMap::new();
        for &h in &out_hes {
            let hr = mesh.he(h)?;
            if let Some(f) = hr.face
                && selected.contains(&f)
            {
                if !sel_faces.contains(&f) {
                    sel_faces.push(f);
                }
                if let Some(tf) = mesh.he(hr.twin)?.face
                    && selected.contains(&tf)
                    && tf != f
                {
                    adj.entry(f).or_default().push(tf);
                    adj.entry(tf).or_default().push(f);
                }
            }
        }

        let mut visited: HashSet<FaceId> = HashSet::with_capacity(sel_faces.len());
        let mut fan_id = 0usize;
        for &seed in &sel_faces {
            if !visited.insert(seed) {
                continue;
            }
            let mut q = VecDeque::new();
            q.push_back(seed);
            while let Some(cur) = q.pop_front() {
                fan_map.insert((v, cur), fan_id);
                if let Some(nbrs) = adj.get(&cur) {
                    for &nb in nbrs {
                        if visited.insert(nb) {
                            q.push_back(nb);
                        }
                    }
                }
            }
            fan_id += 1;
        }
    }

    Ok((interior, fan_map))
}

impl EditMesh {
    /// 面区域整体挤出：沿给定偏移向量 `offset` 将选中面区域整体推出，自动沿选区边界生成侧壁四边形，
    /// 并返回新建的顶面、侧壁面、顶点和边。
    ///
    /// 若选区为空、包含无效面、参数非有限数或选中面构成无边界的闭合壳体，返回 `Err` 且原网格保持不变。
    pub fn extrude_faces(&mut self, faces: &[FaceId], offset: Vec3) -> Result<ExtrudeResult, EditError> {
        if !is_finite_vec3(offset) {
            return Err(EditError::InvalidParameter("挤出偏移量包含非有限数"));
        }
        let unique_faces = dedup_faces(self, faces)?;
        let selected: HashSet<FaceId> = unique_faces.iter().copied().collect();

        // 收集选区边界半边（面在选区内、对边不在选区内）
        let mut boundary_hes: Vec<HalfEdgeId> = Vec::new();
        for &f in &unique_faces {
            for h in self.face_half_edges(f)? {
                let twin = self.he(h)?.twin;
                let outside = self.he(twin)?.face.is_none_or(|tf| !selected.contains(&tf));
                if outside {
                    boundary_hes.push(h);
                }
            }
        }
        if boundary_hes.is_empty() {
            return Err(EditError::InvalidTopology("选中的面构成无边界闭合区域，无法挤出侧壁".into()));
        }

        let (interior_verts, fan_map) = partition_selection_fans(self, &selected)?;

        // 记录旧面拓扑与边界边信息（准备在工作副本上提交）
        struct SavedFace {
            id: FaceId,
            corners: Vec<(VertId, [f32; 2])>,
            mat_slot: u32,
        }
        struct SideSpec {
            u: VertId,
            w: VertId,
            uv_u: [f32; 2],
            uv_w: [f32; 2],
            fan_u: Option<usize>,
            fan_w: Option<usize>,
            mat_slot: u32,
        }

        let mut saved_faces = Vec::with_capacity(unique_faces.len());
        let mut touched_verts: HashSet<VertId> = HashSet::new();
        for &f in &unique_faces {
            let hes = self.face_half_edges(f)?;
            let mut corners = Vec::with_capacity(hes.len());
            for h in hes {
                let hr = self.he(h)?;
                touched_verts.insert(hr.origin);
                corners.push((hr.origin, hr.uv));
            }
            saved_faces.push(SavedFace { id: f, corners, mat_slot: self.face_rec(f)?.mat_slot });
        }

        let mut sides = Vec::with_capacity(boundary_hes.len());
        for &h in &boundary_hes {
            let hr = self.he(h)?;
            let f = hr.face.ok_or_else(|| EditError::InvalidTopology("边界半边缺少所属面".into()))?;
            let u = hr.origin;
            let w = self.he_dest(h)?;
            let uv_u = hr.uv;
            let uv_w = self.he(hr.next)?.uv;
            sides.push(SideSpec {
                u,
                w,
                uv_u,
                uv_w,
                fan_u: fan_map.get(&(u, f)).copied(),
                fan_w: fan_map.get(&(w, f)).copied(),
                mat_slot: self.face_rec(f)?.mat_slot,
            });
        }

        // 在工作副本上执行拓扑改写，失败自动丢弃，保证 self 零损坏
        let mut work = self.clone();
        let existing_edges: HashSet<EdgeId> = work.edge_ids().into_iter().collect();

        // 1. 移动完全内部的顶点；为每个非内部 (v, fan_id) 创建新的顶面顶点
        for &v in &interior_verts {
            work.vert_mut(v)?.pos += offset;
        }
        let mut new_vert_map: HashMap<(VertId, usize), VertId> = HashMap::new();
        let mut new_vertices = Vec::new();
        for &(v, f) in fan_map.keys() {
            let fan_id = fan_map[&(v, f)];
            if let std::collections::hash_map::Entry::Vacant(entry) = new_vert_map.entry((v, fan_id)) {
                let vr = work.vert(v)?;
                let nv = work.add_vertex_colored(vr.pos + offset, vr.color);
                entry.insert(nv);
                new_vertices.push(nv);
            }
        }

        // 2. 移除选区旧面，清理不再被任何面使用的旧选区边
        let mut freed_edges: HashSet<EdgeId> = HashSet::new();
        for sf in &saved_faces {
            for e in work.remove_face_raw(sf.id)? {
                freed_edges.insert(e);
            }
        }
        for e in freed_edges {
            work.remove_free_edge_raw(e);
        }

        // 3. 沿边界生成侧壁四边形 [u, w, w_new, u_new]
        let mut side_faces = Vec::with_capacity(sides.len());
        for s in &sides {
            let u_new = s.fan_u.and_then(|fi| new_vert_map.get(&(s.u, fi)).copied()).unwrap_or(s.u);
            let w_new = s.fan_w.and_then(|fi| new_vert_map.get(&(s.w, fi)).copied()).unwrap_or(s.w);
            let quad = [(s.u, s.uv_u), (s.w, s.uv_w), (w_new, s.uv_w), (u_new, s.uv_u)];
            side_faces.push(work.add_face_raw(&quad, s.mat_slot)?);
        }

        // 4. 在新顶点上重建选区顶面
        let mut top_faces = Vec::with_capacity(saved_faces.len());
        for sf in &saved_faces {
            let mut new_corners = Vec::with_capacity(sf.corners.len());
            for &(v, uv) in &sf.corners {
                let nv = fan_map
                    .get(&(v, sf.id))
                    .and_then(|&fi| new_vert_map.get(&(v, fi)).copied())
                    .unwrap_or(v);
                new_corners.push((nv, uv));
            }
            top_faces.push(work.add_face_raw(&new_corners, sf.mat_slot)?);
        }

        work.relink_boundaries();
        for v in touched_verts {
            if work.vert(v).is_ok_and(|vr| vr.half_edge.is_none()) {
                work.remove_isolated_vert_raw(v);
            }
        }
        work.validate_invariants().map_err(EditError::InvalidTopology)?;
        work.bump_revision();

        let new_edges: Vec<EdgeId> = work.edge_ids().into_iter().filter(|e| !existing_edges.contains(e)).collect();
        *self = work;
        Ok(ExtrudeResult { vertices: new_vertices, edges: new_edges, faces: top_faces, side_faces })
    }

    /// 沿选中面区域的平均法线方向整体挤出指定距离 `distance`
    pub fn extrude_faces_normal(&mut self, faces: &[FaceId], distance: f32) -> Result<ExtrudeResult, EditError> {
        if !distance.is_finite() {
            return Err(EditError::InvalidParameter("挤出距离必须为有限数"));
        }
        let unique = dedup_faces(self, faces)?;
        let mut avg = Vec3::ZERO;
        for &f in &unique {
            avg += self.face_normal(f)?;
        }
        let dir = avg.normalize_or_zero();
        if dir.length_squared() < 0.25 {
            return Err(EditError::InvalidTopology("选中面的平均法线为零，请改用显式偏移向量 extrude_faces".into()));
        }
        self.extrude_faces(&unique, dir * distance)
    }

    /// 边挤出：沿偏移向量 `offset` 将选中的边界边或线边挤出为四边形带。
    ///
    /// 若包含两侧都已有面的内部边，或在某顶点处产生三面非流形边，返回 `Err` 且网格保持原样。
    pub fn extrude_edges(&mut self, edges: &[EdgeId], offset: Vec3) -> Result<ExtrudeResult, EditError> {
        if !is_finite_vec3(offset) {
            return Err(EditError::InvalidParameter("挤出偏移量包含非有限数"));
        }
        let unique_edges = dedup_edges(self, edges)?;

        // 为每条选中边选择空闲半边（边界边唯一确定；线边按连通链一致定向）
        let mut directed: Vec<HalfEdgeId> = Vec::with_capacity(unique_edges.len());
        let mut wire_edges: Vec<EdgeId> = Vec::new();
        for &e in &unique_edges {
            let [h0, h1] = self.edge_half_edges(e)?;
            let (r0, r1) = (self.he(h0)?, self.he(h1)?);
            match (r0.face, r1.face) {
                (Some(_), Some(_)) => {
                    return Err(EditError::NonManifold("内部边两侧均已有面，不能直接挤出为流形面".into()));
                }
                (Some(_), None) => directed.push(h1),
                (None, Some(_)) => directed.push(h0),
                (None, None) => wire_edges.push(e),
            }
        }

        // 统计边界边已占用的顶点入度/出度，再一致定向线边
        let mut in_deg: HashMap<VertId, usize> = HashMap::new();
        let mut out_deg: HashMap<VertId, usize> = HashMap::new();
        for &h in &directed {
            let u = self.he(h)?.origin;
            let w = self.he_dest(h)?;
            *out_deg.entry(u).or_insert(0) += 1;
            *in_deg.entry(w).or_insert(0) += 1;
        }
        for e in wire_edges {
            let [h0, h1] = self.edge_half_edges(e)?;
            let u0 = self.he(h0)?.origin;
            let w0 = self.he(h1)?.origin;
            // 选择不与已有入/出度冲突的方向
            let pick = if out_deg.get(&u0).copied().unwrap_or(0) == 0 && in_deg.get(&w0).copied().unwrap_or(0) == 0 {
                h0
            } else {
                h1
            };
            let u = self.he(pick)?.origin;
            let w = self.he_dest(pick)?;
            *out_deg.entry(u).or_insert(0) += 1;
            *in_deg.entry(w).or_insert(0) += 1;
            directed.push(pick);
        }

        // 检查每个顶点最多 1 入 1 出，否则挤出后的竖边会连接超过 2 个面
        for (&v, &c) in &in_deg {
            if c > 1 {
                return Err(EditError::NonManifold(format!("顶点 {v:?} 处有多条挤出边汇入，会产生非流形边")));
            }
        }
        for (&v, &c) in &out_deg {
            if c > 1 {
                return Err(EditError::NonManifold(format!("顶点 {v:?} 处有多条挤出边分叉，会产生非流形边")));
            }
        }

        let mut work = self.clone();
        let existing_edges: HashSet<EdgeId> = work.edge_ids().into_iter().collect();
        let mut vert_map: HashMap<VertId, VertId> = HashMap::new();
        let mut new_verts = Vec::new();
        let mut new_faces = Vec::with_capacity(directed.len());

        for h in directed {
            let hr = self.he(h)?;
            let u = hr.origin;
            let w = self.he_dest(h)?;
            let twin_r = self.he(hr.twin)?;
            let (uv_u, uv_w, mat_slot) = if let Some(adj_f) = twin_r.face {
                let uv_w = twin_r.uv;
                let uv_u = self.he(twin_r.next)?.uv;
                (uv_u, uv_w, self.face_rec(adj_f)?.mat_slot)
            } else {
                ([0.0, 0.0], [1.0, 0.0], 0)
            };

            let u_new = if let Some(&nv) = vert_map.get(&u) {
                nv
            } else {
                let vr = work.vert(u)?;
                let nv = work.add_vertex_colored(vr.pos + offset, vr.color);
                vert_map.insert(u, nv);
                new_verts.push(nv);
                nv
            };
            let w_new = if let Some(&nv) = vert_map.get(&w) {
                nv
            } else {
                let vr = work.vert(w)?;
                let nv = work.add_vertex_colored(vr.pos + offset, vr.color);
                vert_map.insert(w, nv);
                new_verts.push(nv);
                nv
            };

            let quad = [(u, uv_u), (w, uv_w), (w_new, uv_w), (u_new, uv_u)];
            new_faces.push(work.add_face_raw(&quad, mat_slot)?);
        }

        work.relink_boundaries();
        work.validate_invariants().map_err(EditError::InvalidTopology)?;
        work.bump_revision();

        let new_edges: Vec<EdgeId> = work.edge_ids().into_iter().filter(|e| !existing_edges.contains(e)).collect();
        *self = work;
        Ok(ExtrudeResult { vertices: new_verts, edges: new_edges, faces: new_faces, side_faces: Vec::new() })
    }

    /// 顶点挤出：沿偏移向量 `offset` 复制每个选中顶点，并生成连接新旧顶点的线边。
    pub fn extrude_vertices(&mut self, verts: &[VertId], offset: Vec3) -> Result<ExtrudeResult, EditError> {
        if !is_finite_vec3(offset) {
            return Err(EditError::InvalidParameter("挤出偏移量包含非有限数"));
        }
        let unique_verts = dedup_verts(self, verts)?;

        let mut work = self.clone();
        let mut new_verts = Vec::with_capacity(unique_verts.len());
        let mut new_edges = Vec::with_capacity(unique_verts.len());

        for v in unique_verts {
            let vr = work.vert(v)?;
            let nv = work.add_vertex_colored(vr.pos + offset, vr.color);
            let h = work.ensure_half_edge(v, nv)?;
            let e = work.he(h)?.edge;
            new_verts.push(nv);
            new_edges.push(e);
        }

        work.relink_boundaries();
        work.validate_invariants().map_err(EditError::InvalidTopology)?;
        work.bump_revision();

        *self = work;
        Ok(ExtrudeResult { vertices: new_verts, edges: new_edges, faces: Vec::new(), side_faces: Vec::new() })
    }
}
