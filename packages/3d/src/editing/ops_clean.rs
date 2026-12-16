//! 建模拓扑操作：按距离合并、删除（点/边/面）、翻转法线、三角化与统一朝外法线。

use std::collections::{HashMap, HashSet};

use crate::math::Vec3;

use super::convert::{newell_normal, triangulate_polygon_3d, triangulate_polygon_3d_filtered};
use super::mesh::{EdgeId, EditMesh, FaceId, VertId, dedup_edges, dedup_faces, dedup_verts};
use super::{DeleteMode, DeleteResult, EditError, MergeResult};

/// 简单并查集（用于按距离合并顶点聚类）
struct DisjointSet {
    parent: Vec<usize>,
}

impl DisjointSet {
    fn new(n: usize) -> Self {
        Self { parent: (0..n).collect() }
    }

    fn find(&mut self, mut x: usize) -> usize {
        while self.parent[x] != x {
            let p = self.parent[x];
            self.parent[x] = self.parent[p];
            x = p;
        }
        x
    }

    fn union(&mut self, a: usize, b: usize) {
        let ra = self.find(a);
        let rb = self.find(b);
        if ra != rb {
            if ra < rb {
                self.parent[rb] = ra;
            } else {
                self.parent[ra] = rb;
            }
        }
    }
}

impl EditMesh {
    /// 按距离合并顶点：将欧氏距离不超过 `threshold` 的顶点聚类合并到各自质心，自动清理退化面与悬空边。
    ///
    /// 若合并会导致某条有向边被超过一个面共享（非流形冲突），返回 `Err` 且原网格保持不变。
    pub fn merge_by_distance(&mut self, threshold: f32) -> Result<MergeResult, EditError> {
        if !threshold.is_finite() || threshold < 0.0 {
            return Err(EditError::InvalidParameter("合并距离阈值必须为非负有限数"));
        }
        let verts = self.vertex_ids();
        let n = verts.len();
        if n <= 1 {
            return Ok(MergeResult { merged_vertices: 0, removed_faces: 0 });
        }

        let thresh_sq = threshold * threshold;
        let cell_size = threshold.max(1e-5);
        let inv_cell = 1.0 / cell_size;

        let mut positions = Vec::with_capacity(n);
        let mut colors = Vec::with_capacity(n);
        let mut vert_to_idx: HashMap<VertId, usize> = HashMap::with_capacity(n);
        let mut grid: HashMap<(i64, i64, i64), Vec<usize>> = HashMap::with_capacity(n);
        let mut dsu = DisjointSet::new(n);

        for (i, &v) in verts.iter().enumerate() {
            let vr = self.vert(v)?;
            positions.push(vr.pos);
            colors.push(vr.color);
            vert_to_idx.insert(v, i);
            let cx = (vr.pos.x * inv_cell).floor() as i64;
            let cy = (vr.pos.y * inv_cell).floor() as i64;
            let cz = (vr.pos.z * inv_cell).floor() as i64;

            for dx in -1..=1 {
                for dy in -1..=1 {
                    for dz in -1..=1 {
                        if let Some(bucket) = grid.get(&(cx + dx, cy + dy, cz + dz)) {
                            for &j in bucket {
                                if (positions[j] - vr.pos).length_squared() <= thresh_sq {
                                    dsu.union(i, j);
                                }
                            }
                        }
                    }
                }
            }
            grid.entry((cx, cy, cz)).or_default().push(i);
        }

        // 按聚类分组计算质心
        let mut clusters: HashMap<usize, Vec<usize>> = HashMap::new();
        for i in 0..n {
            let r = dsu.find(i);
            clusters.entry(r).or_default().push(i);
        }
        let merged_vertices = n - clusters.len();
        if merged_vertices == 0 {
            return Ok(MergeResult { merged_vertices: 0, removed_faces: 0 });
        }

        let mut work = EditMesh::new();
        let mut root_to_new: HashMap<usize, VertId> = HashMap::with_capacity(clusters.len());
        let mut sorted_roots: Vec<usize> = clusters.keys().copied().collect();
        sorted_roots.sort_unstable();
        for root in sorted_roots {
            let members = &clusters[&root];
            let mut pos_sum = Vec3::ZERO;
            let mut col_sum = [0.0f32; 4];
            let mut col_cnt = 0usize;
            for &idx in members {
                pos_sum += positions[idx];
                if let Some(c) = colors[idx] {
                    for ch in 0..4 {
                        col_sum[ch] += c[ch];
                    }
                    col_cnt += 1;
                }
            }
            let pos = pos_sum / members.len() as f32;
            let col = if col_cnt > 0 {
                let inv = 1.0 / col_cnt as f32;
                Some([col_sum[0] * inv, col_sum[1] * inv, col_sum[2] * inv, col_sum[3] * inv])
            } else {
                None
            };
            root_to_new.insert(root, work.add_vertex_colored(pos, col));
        }

        let map_vert = |v: VertId, dsu: &mut DisjointSet| -> Option<VertId> {
            let idx = *vert_to_idx.get(&v)?;
            let root = dsu.find(idx);
            root_to_new.get(&root).copied()
        };

        // 重建所有存活面（去掉相邻重复顶点，退化到 <3 个互异顶点则丢弃）
        let mut removed_faces = 0usize;
        for f in self.face_ids() {
            let hes = self.face_half_edges(f)?;
            let mat_slot = self.face_rec(f)?.mat_slot;
            let mut mapped: Vec<(VertId, [f32; 2])> = Vec::with_capacity(hes.len());
            for h in hes {
                let hr = self.he(h)?;
                let Some(nv) = map_vert(hr.origin, &mut dsu) else { continue };
                if mapped.last().is_none_or(|&(prev, _)| prev != nv) {
                    mapped.push((nv, hr.uv));
                }
            }
            if mapped.len() >= 2 && mapped.first().map(|x| x.0) == mapped.last().map(|x| x.0) {
                mapped.pop();
            }
            // 检查合并后是否至少 3 个互异顶点（非自交蝶结面）
            let distinct: HashSet<VertId> = mapped.iter().map(|x| x.0).collect();
            if mapped.len() < 3 || distinct.len() != mapped.len() {
                removed_faces += 1;
                continue;
            }
            work.add_face_raw(&mapped, mat_slot)?;
        }

        // 重建原有的游离线边（两端未重合且尚未被面建边时保留）
        for e in self.edge_ids() {
            if !self.is_wire_edge(e) {
                continue;
            }
            let [u, w] = self.edge_vertices(e)?;
            if let (Some(nu), Some(nw)) = (map_vert(u, &mut dsu), map_vert(w, &mut dsu))
                && nu != nw
            {
                work.ensure_half_edge(nu, nw)?;
            }
        }

        work.relink_boundaries();
        work.validate_invariants().map_err(EditError::InvalidTopology)?;
        work.bump_revision();
        *self = work;
        Ok(MergeResult { merged_vertices, removed_faces })
    }

    /// 按模式删除元素（[`DeleteMode::Vertices`] / [`DeleteMode::Edges`] / [`DeleteMode::Faces`]），
    /// 自动清理因删除面而失去全部邻接面的悬空边和孤立顶点。
    pub fn delete(&mut self, mode: DeleteMode<'_>) -> Result<DeleteResult, EditError> {
        match mode {
            DeleteMode::Vertices(vs) => self.delete_vertices(vs),
            DeleteMode::Edges(es) => self.delete_edges(es),
            DeleteMode::Faces(fs) => self.delete_faces(fs),
        }
    }

    /// 删除选中的顶点以及依附于它们的全部边和面
    pub fn delete_vertices(&mut self, verts: &[VertId]) -> Result<DeleteResult, EditError> {
        let unique = dedup_verts(self, verts)?;
        let mut work = self.clone();
        let (bv, be, bf) = (work.vertex_count(), work.edge_count(), work.face_count());

        let mut faces_to_del: HashSet<FaceId> = HashSet::new();
        let mut edges_to_check: HashSet<EdgeId> = HashSet::new();
        let mut verts_to_check: HashSet<VertId> = HashSet::new();

        for &v in &unique {
            for e in work.vertex_edges(v)? {
                edges_to_check.insert(e);
                let [a, b] = work.edge_vertices(e)?;
                verts_to_check.insert(a);
                verts_to_check.insert(b);
            }
            for f in work.vertex_faces(v)? {
                faces_to_del.insert(f);
            }
        }

        for f in faces_to_del {
            for v in work.face_vertices(f)? {
                verts_to_check.insert(v);
            }
            for e in work.remove_face_raw(f)? {
                edges_to_check.insert(e);
            }
        }
        for e in edges_to_check {
            work.remove_free_edge_raw(e);
        }
        work.relink_boundaries();
        for v in unique {
            if work.contains_vertex(v) {
                work.remove_isolated_vert_raw(v);
            }
        }
        for v in verts_to_check {
            if work.vert(v).is_ok_and(|vr| vr.half_edge.is_none()) {
                work.remove_isolated_vert_raw(v);
            }
        }

        work.validate_invariants().map_err(EditError::InvalidTopology)?;
        work.bump_revision();
        let res = DeleteResult {
            removed_vertices: bv.saturating_sub(work.vertex_count()),
            removed_edges: be.saturating_sub(work.edge_count()),
            removed_faces: bf.saturating_sub(work.face_count()),
        };
        *self = work;
        Ok(res)
    }

    /// 删除选中的边以及依附于它们的面
    pub fn delete_edges(&mut self, edges: &[EdgeId]) -> Result<DeleteResult, EditError> {
        let unique = dedup_edges(self, edges)?;
        let mut work = self.clone();
        let (bv, be, bf) = (work.vertex_count(), work.edge_count(), work.face_count());

        let mut faces_to_del: HashSet<FaceId> = HashSet::new();
        let mut edges_to_check: HashSet<EdgeId> = unique.iter().copied().collect();
        let mut verts_to_check: HashSet<VertId> = HashSet::new();

        for &e in &unique {
            let [a, b] = work.edge_vertices(e)?;
            verts_to_check.insert(a);
            verts_to_check.insert(b);
            for f in work.edge_faces(e)? {
                faces_to_del.insert(f);
            }
        }

        for f in faces_to_del {
            for v in work.face_vertices(f)? {
                verts_to_check.insert(v);
            }
            for e in work.remove_face_raw(f)? {
                edges_to_check.insert(e);
            }
        }
        for e in edges_to_check {
            work.remove_free_edge_raw(e);
        }
        work.relink_boundaries();
        for v in verts_to_check {
            if work.vert(v).is_ok_and(|vr| vr.half_edge.is_none()) {
                work.remove_isolated_vert_raw(v);
            }
        }

        work.validate_invariants().map_err(EditError::InvalidTopology)?;
        work.bump_revision();
        let res = DeleteResult {
            removed_vertices: bv.saturating_sub(work.vertex_count()),
            removed_edges: be.saturating_sub(work.edge_count()),
            removed_faces: bf.saturating_sub(work.face_count()),
        };
        *self = work;
        Ok(res)
    }

    /// 删除选中的面，并清理失去全部邻接面的悬空边和孤立顶点
    pub fn delete_faces(&mut self, faces: &[FaceId]) -> Result<DeleteResult, EditError> {
        let unique = dedup_faces(self, faces)?;
        let mut work = self.clone();
        let (bv, be, bf) = (work.vertex_count(), work.edge_count(), work.face_count());

        let mut edges_to_check: HashSet<EdgeId> = HashSet::new();
        let mut verts_to_check: HashSet<VertId> = HashSet::new();

        for f in unique {
            for v in work.face_vertices(f)? {
                verts_to_check.insert(v);
            }
            for e in work.remove_face_raw(f)? {
                edges_to_check.insert(e);
            }
        }
        for e in edges_to_check {
            work.remove_free_edge_raw(e);
        }
        work.relink_boundaries();
        for v in verts_to_check {
            if work.vert(v).is_ok_and(|vr| vr.half_edge.is_none()) {
                work.remove_isolated_vert_raw(v);
            }
        }

        work.validate_invariants().map_err(EditError::InvalidTopology)?;
        work.bump_revision();
        let res = DeleteResult {
            removed_vertices: bv.saturating_sub(work.vertex_count()),
            removed_edges: be.saturating_sub(work.edge_count()),
            removed_faces: bf.saturating_sub(work.face_count()),
        };
        *self = work;
        Ok(res)
    }

    /// 翻转选中面的法线（反转半边绕序，保留每个顶点的贴图坐标）。
    ///
    /// 在流形半边网格中，共享同一条边的两个面绕序必须互补，因此选中面须构成一个或多个完整的面连通分量；
    /// 若只翻转连通分量中的一部分面，会返回 `Err(EditError::NonManifold)` 且原网格保持不变。
    pub fn flip_normals(&mut self, faces: &[FaceId]) -> Result<Vec<FaceId>, EditError> {
        let unique = dedup_faces(self, faces)?;
        let selected: HashSet<FaceId> = unique.iter().copied().collect();

        // 校验共享边不会出现同向绕序冲突
        for &f in &unique {
            for nb in self.face_neighbors(f)? {
                if !selected.contains(&nb) {
                    return Err(EditError::NonManifold("只翻转连通壳体中的部分面会破坏共享边绕序一致；请选中整个连通分量".into()));
                }
            }
        }

        struct FlippedSpec {
            id: FaceId,
            corners: Vec<(VertId, [f32; 2])>,
            mat_slot: u32,
        }
        let mut specs = Vec::with_capacity(unique.len());
        for &f in &unique {
            let hes = self.face_half_edges(f)?;
            let mut corners: Vec<(VertId, [f32; 2])> = Vec::with_capacity(hes.len());
            for h in hes {
                let hr = self.he(h)?;
                corners.push((hr.origin, hr.uv));
            }
            // 反转绕序同时保持每个顶点自身的面角 UV
            corners.reverse();
            specs.push(FlippedSpec { id: f, corners, mat_slot: self.face_rec(f)?.mat_slot });
        }

        let mut work = self.clone();
        let mut freed_edges = HashSet::new();
        for sp in &specs {
            for e in work.remove_face_raw(sp.id)? {
                freed_edges.insert(e);
            }
        }
        for e in freed_edges {
            work.remove_free_edge_raw(e);
        }
        let mut new_faces = Vec::with_capacity(specs.len());
        for sp in specs {
            new_faces.push(work.add_face_raw(&sp.corners, sp.mat_slot)?);
        }

        work.relink_boundaries();
        work.validate_invariants().map_err(EditError::InvalidTopology)?;
        work.bump_revision();
        *self = work;
        Ok(new_faces)
    }

    /// 将选中的多边形面三角化（凸面扇形、凹面耳切，保留面角 UV 与材质槽），返回结果三角形面编号。
    pub fn triangulate(&mut self, faces: &[FaceId]) -> Result<Vec<FaceId>, EditError> {
        let unique = dedup_faces(self, faces)?;
        let mut work = self.clone();
        let mut result_faces = Vec::with_capacity(unique.len());

        for f in unique {
            let hes = work.face_half_edges(f)?;
            let k = hes.len();
            if k == 3 {
                result_faces.push(f);
                continue;
            }
            let mat_slot = work.face_rec(f)?.mat_slot;
            let mut corners = Vec::with_capacity(k);
            let mut pts = Vec::with_capacity(k);
            for h in hes {
                let hr = work.he(h)?;
                corners.push((hr.origin, hr.uv));
                pts.push(work.vert(hr.origin)?.pos);
            }
            let normal = newell_normal(&pts).normalize_or_zero();
            let unit_n = if normal.length_squared() > 0.5 { normal } else { Vec3::Y };
            // 禁止切出在网格外部已经存在的对角线边（避免产生 3 面非流形边）
            let tris = triangulate_polygon_3d_filtered(&pts, unit_n, |a, b| {
                let adj = (a + 1) % k == b || (b + 1) % k == a;
                adj || work.find_edge(corners[a].0, corners[b].0).is_none()
            });
            if tris.len() != k - 2 {
                return Err(EditError::NonManifold("该多边形的内部对角线与外部已有边重合，无法流形三角化".into()));
            }
            work.remove_face_raw(f)?;
            for tri in tris {
                let tc = [corners[tri[0]], corners[tri[1]], corners[tri[2]]];
                result_faces.push(work.add_face_raw(&tc, mat_slot)?);
            }
        }

        work.relink_boundaries();
        work.validate_invariants().map_err(EditError::InvalidTopology)?;
        work.bump_revision();
        *self = work;
        Ok(result_faces)
    }

    /// 统一朝外法线：对每个面连通分量判定朝向（闭合壳体按有向体积，曲面开放壳体按相对质心的法线投影），
    /// 自动翻转朝内的连通分量，返回被翻转的面数量。
    pub fn recalc_normals_outside(&mut self) -> Result<usize, EditError> {
        let components = self.connected_face_components();
        if components.is_empty() {
            return Ok(0);
        }

        let mut to_flip: Vec<FaceId> = Vec::new();
        for comp in components {
            let comp_set: HashSet<FaceId> = comp.iter().copied().collect();
            let mut is_closed_comp = true;
            let mut signed_vol6 = 0.0f64;
            let mut vert_set: HashSet<VertId> = HashSet::new();
            let mut face_infos: Vec<(Vec3, Vec3, f32)> = Vec::with_capacity(comp.len());
            let mut min_p = Vec3::splat(f32::INFINITY);
            let mut max_p = Vec3::splat(f32::NEG_INFINITY);

            for &f in &comp {
                let hes = self.face_half_edges(f)?;
                let mut pts = Vec::with_capacity(hes.len());
                for h in hes {
                    let hr = self.he(h)?;
                    if self.he(hr.twin)?.face.is_none_or(|tf| !comp_set.contains(&tf)) {
                        is_closed_comp = false;
                    }
                    let p = self.vert(hr.origin)?.pos;
                    vert_set.insert(hr.origin);
                    min_p = min_p.min(p);
                    max_p = max_p.max(p);
                    pts.push(p);
                }
                let n_area = newell_normal(&pts);
                let unit_n = n_area.normalize_or_zero();
                let unit_n = if unit_n.length_squared() > 0.5 { unit_n } else { Vec3::Y };
                let area = n_area.length() * 0.5;
                let centroid = pts.iter().copied().fold(Vec3::ZERO, |a, b| a + b) / pts.len() as f32;
                face_infos.push((centroid, unit_n, area));

                if is_closed_comp {
                    for tri in triangulate_polygon_3d(&pts, unit_n) {
                        let a = pts[tri[0]];
                        let b = pts[tri[1]];
                        let c = pts[tri[2]];
                        let cross = [
                            f64::from(b.y) * f64::from(c.z) - f64::from(b.z) * f64::from(c.y),
                            f64::from(b.z) * f64::from(c.x) - f64::from(b.x) * f64::from(c.z),
                            f64::from(b.x) * f64::from(c.y) - f64::from(b.y) * f64::from(c.x),
                        ];
                        signed_vol6 += f64::from(a.x) * cross[0] + f64::from(a.y) * cross[1] + f64::from(a.z) * cross[2];
                    }
                }
            }

            let invert = if is_closed_comp {
                signed_vol6 < -1e-9
            } else {
                // 开放曲面：相对连通分量中心做面积加权外法线点积，纯平面不会误翻
                let mut center = Vec3::ZERO;
                for &v in &vert_set {
                    center += self.vert(v)?.pos;
                }
                center = center / vert_set.len().max(1) as f32;
                let mut total_area = 0.0f32;
                let mut outward_score = 0.0f32;
                for (fc, fn_u, area) in face_infos {
                    outward_score += (fc - center).dot(fn_u) * area;
                    total_area += area;
                }
                let diag = (max_p - min_p).length().max(1e-6);
                outward_score < -1e-4 * total_area * diag
            };

            if invert {
                to_flip.extend(comp);
            }
        }

        if to_flip.is_empty() {
            return Ok(0);
        }
        let flipped = to_flip.len();
        self.flip_normals(&to_flip)?;
        Ok(flipped)
    }
}
