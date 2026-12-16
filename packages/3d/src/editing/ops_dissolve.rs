//! 建模拓扑操作：溶解边（`dissolve_edges`）与溶解顶点（`dissolve_vertices`）。

use std::collections::{HashMap, HashSet, VecDeque};

use super::mesh::{EdgeId, EditMesh, FaceId, HalfEdgeId, VertId, dedup_edges, dedup_verts};
use super::{DissolveResult, EditError};

impl EditMesh {
    /// 溶解边：移除选中的内部边并将其两侧相邻面合并为更大的多边形（选中的线边直接移除）。
    ///
    /// 若包含开放边界边，或合并后会产生带洞面/退化面，返回 `Err` 且原网格保持不变。
    pub fn dissolve_edges(&mut self, edges: &[EdgeId]) -> Result<DissolveResult, EditError> {
        let unique_edges = dedup_edges(self, edges)?;

        let mut wire_edges = Vec::new();
        let mut interior_edges = Vec::new();
        for &e in &unique_edges {
            let ef = self.edge_faces(e)?;
            match ef.len() {
                0 => wire_edges.push(e),
                1 => return Err(EditError::InvalidTopology("边界边仅一侧有面，无法溶解".into())),
                _ => interior_edges.push(e),
            }
        }

        let dissolve_set: HashSet<EdgeId> = interior_edges.iter().copied().collect();

        // 将经待溶解边相连的面划分成连通合并组
        let mut adj: HashMap<FaceId, Vec<FaceId>> = HashMap::new();
        let mut involved_faces: Vec<FaceId> = Vec::new();
        let mut involved_set: HashSet<FaceId> = HashSet::new();
        for &e in &interior_edges {
            let ef = self.edge_faces(e)?;
            if ef.len() != 2 || ef[0] == ef[1] {
                return Err(EditError::InvalidTopology("待溶解边两侧不是两个不同的面".into()));
            }
            for &f in &ef {
                if involved_set.insert(f) {
                    involved_faces.push(f);
                }
            }
            adj.entry(ef[0]).or_default().push(ef[1]);
            adj.entry(ef[1]).or_default().push(ef[0]);
        }

        let mut visited: HashSet<FaceId> = HashSet::with_capacity(involved_faces.len());
        let mut groups: Vec<Vec<FaceId>> = Vec::new();
        for &seed in &involved_faces {
            if !visited.insert(seed) {
                continue;
            }
            let mut g = Vec::new();
            let mut q = VecDeque::new();
            q.push_back(seed);
            while let Some(f) = q.pop_front() {
                g.push(f);
                if let Some(nbrs) = adj.get(&f) {
                    for &nb in nbrs {
                        if visited.insert(nb) {
                            q.push_back(nb);
                        }
                    }
                }
            }
            groups.push(g);
        }

        struct MergedSpec {
            old_faces: Vec<FaceId>,
            corners: Vec<(VertId, [f32; 2])>,
            mat_slot: u32,
        }
        let mut specs: Vec<MergedSpec> = Vec::with_capacity(groups.len());
        let mut touched_verts: HashSet<VertId> = HashSet::new();

        for g in groups {
            let gset: HashSet<FaceId> = g.iter().copied().collect();
            let mut outer_hes: Vec<HalfEdgeId> = Vec::new();
            for &f in &g {
                for h in self.face_half_edges(f)? {
                    let hr = self.he(h)?;
                    touched_verts.insert(hr.origin);
                    let twin_f = self.he(hr.twin)?.face;
                    if twin_f.is_some_and(|tf| gset.contains(&tf)) {
                        if !dissolve_set.contains(&hr.edge) {
                            return Err(EditError::InvalidTopology("待合并面之间存在未被选中的共享内边，无法合并为单一多边形".into()));
                        }
                    } else {
                        outer_hes.push(h);
                    }
                }
            }
            if outer_hes.len() < 3 {
                return Err(EditError::InvalidTopology("溶解后外边界边数不足 3 条，无法构成多边形".into()));
            }
            let mut next_by_orig: HashMap<VertId, Vec<HalfEdgeId>> = HashMap::with_capacity(outer_hes.len());
            for &h in &outer_hes {
                next_by_orig.entry(self.he(h)?.origin).or_default().push(h);
            }
            if next_by_orig.values().any(|v| v.len() != 1) {
                return Err(EditError::InvalidTopology("溶解后的区域外边界存在捏点或自交，无法构成单一多边形".into()));
            }
            let mut corners = Vec::with_capacity(outer_hes.len());
            let mut seen_verts = HashSet::with_capacity(outer_hes.len());
            let mut cur = outer_hes[0];
            for _ in 0..outer_hes.len() {
                let hr = self.he(cur)?;
                if !seen_verts.insert(hr.origin) {
                    return Err(EditError::InvalidTopology("溶解后多边形出现重复顶点".into()));
                }
                corners.push((hr.origin, hr.uv));
                let dest = self.he_dest(cur)?;
                let Some(next_h) = next_by_orig.get(&dest).and_then(|v| v.first().copied()) else {
                    return Err(EditError::InvalidTopology("溶解后外边界未闭合".into()));
                };
                cur = next_h;
            }
            if cur != outer_hes[0] || corners.len() != outer_hes.len() {
                return Err(EditError::InvalidTopology("溶解选中的边会产生带洞面，无法合并为单个多边形".into()));
            }
            let mat_slot = self.face_rec(g[0])?.mat_slot;
            specs.push(MergedSpec { old_faces: g, corners, mat_slot });
        }

        let mut work = self.clone();
        let before_edges = work.edge_count();
        let before_verts = work.vertex_count();

        for e in wire_edges {
            let [u, w] = work.edge_vertices(e)?;
            touched_verts.insert(u);
            touched_verts.insert(w);
            work.remove_free_edge_raw(e);
        }

        let mut freed_edges = HashSet::new();
        for sp in &specs {
            for &f in &sp.old_faces {
                for e in work.remove_face_raw(f)? {
                    freed_edges.insert(e);
                }
            }
        }
        for e in freed_edges {
            work.remove_free_edge_raw(e);
        }

        let mut merged_faces = Vec::with_capacity(specs.len());
        for sp in specs {
            merged_faces.push(work.add_face_raw(&sp.corners, sp.mat_slot)?);
        }

        work.relink_boundaries();
        for v in touched_verts {
            if work.vert(v).is_ok_and(|vr| vr.half_edge.is_none()) {
                work.remove_isolated_vert_raw(v);
            }
        }
        work.validate_invariants().map_err(EditError::InvalidTopology)?;
        work.bump_revision();

        let removed_edges = before_edges.saturating_sub(work.edge_count());
        let removed_vertices = before_verts.saturating_sub(work.vertex_count());
        *self = work;
        Ok(DissolveResult { merged_faces, removed_edges, removed_vertices })
    }

    /// 溶解顶点：移除选中的顶点，将其周围的相邻面合并为一个多边形（度为 2 的边上中点则将两边接直）。
    ///
    /// 若顶点无法安全溶解（如会产生退化二边形、重复边或非流形冲突），返回 `Err` 且原网格保持不变。
    pub fn dissolve_vertices(&mut self, verts: &[VertId]) -> Result<DissolveResult, EditError> {
        let unique_verts = dedup_verts(self, verts)?;
        let mut work = self.clone();
        let before_edges = work.edge_count();
        let before_verts = work.vertex_count();
        let mut merged_faces = Vec::new();

        for v in unique_verts {
            if !work.contains_vertex(v) {
                continue;
            }
            if let Some(new_f) = dissolve_single_vertex(&mut work, v)? {
                merged_faces.push(new_f);
            }
        }

        work.relink_boundaries();
        work.validate_invariants().map_err(EditError::InvalidTopology)?;
        work.bump_revision();

        let removed_edges = before_edges.saturating_sub(work.edge_count());
        let removed_vertices = before_verts.saturating_sub(work.vertex_count());
        *self = work;
        Ok(DissolveResult { merged_faces, removed_edges, removed_vertices })
    }
}

/// 在工作副本上溶解单个顶点，返回合并后新建的面（孤立顶点或接直度为 2 边时返回 `None`）
fn dissolve_single_vertex(work: &mut EditMesh, v: VertId) -> Result<Option<FaceId>, EditError> {
    if work.extra_umbrellas.contains_key(&v) {
        return Err(EditError::NonManifold(format!("顶点 {v:?} 为非流形捏点，无法溶解")));
    }
    let inc_edges = work.vertex_edges(v)?;
    if inc_edges.is_empty() {
        work.remove_isolated_vert_raw(v);
        return Ok(None);
    }

    let inc_faces = work.vertex_faces(v)?;
    if inc_faces.is_empty() {
        if inc_edges.len() == 1 {
            work.remove_free_edge_raw(inc_edges[0]);
            work.remove_isolated_vert_raw(v);
            work.relink_boundaries();
            return Ok(None);
        }
        if inc_edges.len() == 2 {
            let nbrs = work.vertex_neighbors(v)?;
            if nbrs[0] == nbrs[1] {
                return Err(EditError::InvalidTopology("溶解该线顶点会产生自环边".into()));
            }
            for e in inc_edges {
                work.remove_free_edge_raw(e);
            }
            work.remove_isolated_vert_raw(v);
            work.ensure_half_edge(nbrs[0], nbrs[1])?;
            work.relink_boundaries();
            return Ok(None);
        }
        return Err(EditError::InvalidTopology("分叉线顶点无法溶解".into()));
    }

    if inc_edges.iter().any(|&e| work.is_wire_edge(e)) {
        return Err(EditError::NonManifold("顶点附带无面线边，无法溶解".into()));
    }

    if inc_edges.len() == 2 {
        let nbrs = work.vertex_neighbors(v)?;
        if nbrs.len() != 2 || nbrs[0] == nbrs[1] || work.find_edge(nbrs[0], nbrs[1]).is_some() {
            return Err(EditError::InvalidTopology("溶解度为 2 的顶点会产生重复边或退化面".into()));
        }
        let mut rebuilt = Vec::with_capacity(inc_faces.len());
        for &f in &inc_faces {
            let hes = work.face_half_edges(f)?;
            if hes.len() < 4 {
                return Err(EditError::InvalidTopology("三角形上的度为 2 顶点溶解后会退化为二边形".into()));
            }
            let mat_slot = work.face_rec(f)?.mat_slot;
            let mut corners = Vec::with_capacity(hes.len() - 1);
            for h in hes {
                let hr = work.he(h)?;
                if hr.origin != v {
                    corners.push((hr.origin, hr.uv));
                }
            }
            rebuilt.push((f, corners, mat_slot));
        }
        let mut freed = HashSet::new();
        for (f, _, _) in &rebuilt {
            for e in work.remove_face_raw(*f)? {
                freed.insert(e);
            }
        }
        for e in freed {
            work.remove_free_edge_raw(e);
        }
        work.remove_isolated_vert_raw(v);
        let mut last_f = None;
        for (_, corners, mat_slot) in rebuilt {
            last_f = Some(work.add_face_raw(&corners, mat_slot)?);
        }
        work.relink_boundaries();
        return Ok(last_f);
    }

    let is_boundary = work.is_boundary_vertex(v);
    let mut outer_hes: Vec<HalfEdgeId> = Vec::new();
    for &f in &inc_faces {
        for h in work.face_half_edges(f)? {
            let hr = work.he(h)?;
            let dest = work.he_dest(h)?;
            if hr.origin != v && dest != v {
                outer_hes.push(h);
            }
        }
    }
    if outer_hes.is_empty() {
        return Err(EditError::InvalidTopology("溶解该顶点后没有剩余外边界".into()));
    }

    let mut by_orig: HashMap<VertId, Vec<HalfEdgeId>> = HashMap::with_capacity(outer_hes.len());
    let mut has_in: HashSet<VertId> = HashSet::with_capacity(outer_hes.len());
    for &h in &outer_hes {
        by_orig.entry(work.he(h)?.origin).or_default().push(h);
        has_in.insert(work.he_dest(h)?);
    }
    if by_orig.values().any(|list| list.len() != 1) {
        return Err(EditError::InvalidTopology("顶点周围的外边界存在分叉，无法合并为单一多边形".into()));
    }

    let start_h = if is_boundary {
        outer_hes
            .iter()
            .copied()
            .find(|&h| work.he(h).is_ok_and(|r| !has_in.contains(&r.origin)))
            .ok_or_else(|| EditError::InvalidTopology("边界顶点周围外链缺少起点".into()))?
    } else {
        outer_hes[0]
    };

    let mut corners: Vec<(VertId, [f32; 2])> = Vec::with_capacity(outer_hes.len() + 1);
    let mut seen = HashSet::with_capacity(outer_hes.len() + 1);
    let mut cur = start_h;
    let mut visited_count = 0usize;
    loop {
        let hr = work.he(cur)?;
        if !seen.insert(hr.origin) {
            return Err(EditError::InvalidTopology("溶解顶点后外边界出现重复顶点".into()));
        }
        corners.push((hr.origin, hr.uv));
        visited_count += 1;
        let last_he = cur;
        let dest = work.he_dest(cur)?;
        match by_orig.get(&dest).and_then(|list| list.first().copied()) {
            Some(next_h) if next_h != start_h => cur = next_h,
            Some(_) => break,
            None => {
                if !seen.insert(dest) {
                    return Err(EditError::InvalidTopology("溶解边界顶点后外边界终点重复".into()));
                }
                let next_in_face = work.he(last_he)?.next;
                let dest_uv = work.he(next_in_face)?.uv;
                corners.push((dest, dest_uv));
                break;
            }
        }
    }

    if visited_count != outer_hes.len() || corners.len() < 3 {
        return Err(EditError::InvalidTopology("溶解顶点后无法形成单一有效多边形".into()));
    }
    if is_boundary {
        let first_v = corners[0].0;
        let last_v = corners[corners.len() - 1].0;
        if work.find_edge(last_v, first_v).is_some() {
            return Err(EditError::InvalidTopology("溶解边界顶点会产生重复边界边".into()));
        }
    }

    let mat_slot = work.face_rec(inc_faces[0])?.mat_slot;
    let mut freed = HashSet::new();
    for f in inc_faces {
        for e in work.remove_face_raw(f)? {
            freed.insert(e);
        }
    }
    for e in freed {
        work.remove_free_edge_raw(e);
    }
    work.remove_isolated_vert_raw(v);
    let new_f = work.add_face_raw(&corners, mat_slot)?;
    work.relink_boundaries();
    Ok(Some(new_f))
}
