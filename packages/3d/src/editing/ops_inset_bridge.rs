//! 建模拓扑操作：内插面（整体/逐个）与边环桥接。

use std::collections::{HashMap, HashSet};

use crate::math::Vec3;

use super::convert::newell_normal;
use super::mesh::{EdgeId, EditMesh, FaceId, HalfEdgeId, VertId, dedup_edges, dedup_faces};
use super::ops_extrude::{lerp_uv, partition_selection_fans};
use super::{BridgeResult, EditError, InsetResult};

impl EditMesh {
    /// 内插面：在选中面的边界向内收缩指定厚度 `thickness`，生成内侧面与外圈过渡四边形。
    /// - `individual = true`：对每个选中面分别独立内插；
    /// - `individual = false`：将选中面视作一个整体区域，只沿区域外边界内插。
    pub fn inset_faces(&mut self, faces: &[FaceId], thickness: f32, individual: bool) -> Result<InsetResult, EditError> {
        if !thickness.is_finite() || thickness <= 0.0 {
            return Err(EditError::InvalidParameter("内插厚度必须为正有限数"));
        }
        let unique_faces = dedup_faces(self, faces)?;
        if individual || unique_faces.len() == 1 {
            self.inset_faces_individual(&unique_faces, thickness)
        } else {
            self.inset_faces_region(&unique_faces, thickness)
        }
    }

    fn inset_faces_individual(&mut self, faces: &[FaceId], thickness: f32) -> Result<InsetResult, EditError> {
        let mut work = self.clone();
        let mut new_verts = Vec::new();
        let mut inner_faces = Vec::with_capacity(faces.len());
        let mut border_faces = Vec::new();

        for &f in faces {
            let hes = work.face_half_edges(f)?;
            let k = hes.len();
            let mat_slot = work.face_rec(f)?.mat_slot;

            let mut verts = Vec::with_capacity(k);
            let mut pts = Vec::with_capacity(k);
            let mut uvs = Vec::with_capacity(k);
            let mut colors = Vec::with_capacity(k);
            let mut center = Vec3::ZERO;
            let mut uv_center = [0.0f32; 2];

            for &h in &hes {
                let hr = work.he(h)?;
                let vr = work.vert(hr.origin)?;
                verts.push(hr.origin);
                pts.push(vr.pos);
                uvs.push(hr.uv);
                colors.push(vr.color);
                center += vr.pos;
                uv_center[0] += hr.uv[0];
                uv_center[1] += hr.uv[1];
            }
            center = center / k as f32;
            uv_center[0] /= k as f32;
            uv_center[1] /= k as f32;

            let face_n_area = newell_normal(&pts);
            let face_n = face_n_area.normalize_or_zero();
            if face_n.length_squared() < 0.25 {
                return Err(EditError::InvalidTopology("退化面无法执行内插".into()));
            }

            let mut inner_pts = Vec::with_capacity(k);
            let mut inner_uvs = Vec::with_capacity(k);
            for i in 0..k {
                let p_prev = pts[(i + k - 1) % k];
                let p_curr = pts[i];
                let p_next = pts[(i + 1) % k];
                let e_prev = (p_curr - p_prev).normalize_or_zero();
                let e_next = (p_next - p_curr).normalize_or_zero();
                let n_prev = face_n.cross(e_prev).normalize_or_zero();
                let n_next = face_n.cross(e_next).normalize_or_zero();
                let denom = 1.0 + n_prev.dot(n_next);
                let miter = if denom > 0.2 {
                    let m = (n_prev + n_next) / denom;
                    let len = m.length();
                    if len > 3.0 { m * (3.0 / len) } else { m }
                } else {
                    (center - p_curr).normalize_or_zero()
                };
                let p_in = p_curr + miter * thickness;
                let dist_c = (center - p_curr).length().max(1e-6);
                let ratio = ((p_in - p_curr).length() / dist_c).clamp(0.0, 0.99);
                inner_pts.push(p_in);
                inner_uvs.push(lerp_uv(uvs[i], uv_center, ratio));
            }

            // 检验内插后的面及所有外圈四边形没有翻转或退化
            let inner_n = newell_normal(&inner_pts);
            if inner_n.dot(face_n) <= 1e-7 {
                return Err(EditError::InvalidParameter("内插厚度过大，导致内侧面翻转或退化"));
            }
            for i in 0..k {
                let j = (i + 1) % k;
                if (inner_pts[j] - inner_pts[i]).length() <= 1e-6 {
                    return Err(EditError::InvalidParameter("内插厚度过大，导致内边塌缩"));
                }
                let qn = newell_normal(&[pts[i], pts[j], inner_pts[j], inner_pts[i]]);
                if qn.dot(face_n) <= 1e-7 {
                    return Err(EditError::InvalidParameter("内插厚度过大，导致外圈过渡面翻转"));
                }
            }

            work.remove_face_raw(f)?;
            let mut iverts = Vec::with_capacity(k);
            for i in 0..k {
                let nv = work.add_vertex_colored(inner_pts[i], colors[i]);
                iverts.push(nv);
                new_verts.push(nv);
            }
            for i in 0..k {
                let j = (i + 1) % k;
                let quad = [(verts[i], uvs[i]), (verts[j], uvs[j]), (iverts[j], inner_uvs[j]), (iverts[i], inner_uvs[i])];
                border_faces.push(work.add_face_raw(&quad, mat_slot)?);
            }
            let inner_corners: Vec<(VertId, [f32; 2])> = iverts.into_iter().zip(inner_uvs).collect();
            inner_faces.push(work.add_face_raw(&inner_corners, mat_slot)?);
        }

        work.relink_boundaries();
        work.validate_invariants().map_err(EditError::InvalidTopology)?;
        work.bump_revision();
        *self = work;
        Ok(InsetResult { vertices: new_verts, inner_faces, border_faces })
    }

    fn inset_faces_region(&mut self, faces: &[FaceId], thickness: f32) -> Result<InsetResult, EditError> {
        let selected: HashSet<FaceId> = faces.iter().copied().collect();
        let mut boundary_hes: Vec<HalfEdgeId> = Vec::new();
        for &f in faces {
            for h in self.face_half_edges(f)? {
                let twin = self.he(h)?.twin;
                if self.he(twin)?.face.is_none_or(|tf| !selected.contains(&tf)) {
                    boundary_hes.push(h);
                }
            }
        }
        if boundary_hes.is_empty() {
            return Err(EditError::InvalidTopology("选中的面构成无边界闭合区域，整体内插无外边界可收缩".into()));
        }

        let (_interior_verts, fan_map) = partition_selection_fans(self, &selected)?;

        let mut inward_acc: HashMap<(VertId, usize), Vec<Vec3>> = HashMap::new();
        for &h in &boundary_hes {
            let hr = self.he(h)?;
            let f = hr.face.ok_or_else(|| EditError::InvalidTopology("边界半边缺少所属面".into()))?;
            let u = hr.origin;
            let w = self.he_dest(h)?;
            let dir = (self.vert(w)?.pos - self.vert(u)?.pos).normalize_or_zero();
            let fn_u = self.face_normal(f)?;
            let in_n = fn_u.cross(dir).normalize_or_zero();
            if in_n.length_squared() < 0.25 {
                return Err(EditError::InvalidTopology("选区边界存在退化边，无法整体内插".into()));
            }
            if let Some(&fu) = fan_map.get(&(u, f)) {
                inward_acc.entry((u, fu)).or_default().push(in_n);
            }
            if let Some(&fw) = fan_map.get(&(w, f)) {
                inward_acc.entry((w, fw)).or_default().push(in_n);
            }
        }

        let mut work = self.clone();
        let mut new_vert_map: HashMap<(VertId, usize), VertId> = HashMap::new();
        let mut new_verts = Vec::new();

        for (&(v, fan_id), dirs) in &inward_acc {
            let vr = work.vert(v)?;
            let miter = if dirs.len() == 2 {
                let denom = 1.0 + dirs[0].dot(dirs[1]);
                if denom > 0.2 {
                    let m = (dirs[0] + dirs[1]) / denom;
                    let len = m.length();
                    if len > 3.0 { m * (3.0 / len) } else { m }
                } else {
                    (dirs[0] + dirs[1]).normalize_or_zero()
                }
            } else {
                let sum: Vec3 = dirs.iter().copied().fold(Vec3::ZERO, |a, b| a + b);
                sum.normalize_or_zero()
            };
            let nv = work.add_vertex_colored(vr.pos + miter * thickness, vr.color);
            new_vert_map.insert((v, fan_id), nv);
            new_verts.push(nv);
        }

        struct SavedFace {
            id: FaceId,
            corners: Vec<(VertId, [f32; 2])>,
            center: Vec3,
            uv_center: [f32; 2],
            normal: Vec3,
            mat_slot: u32,
        }
        let mut saved_faces = Vec::with_capacity(faces.len());
        let mut touched_verts: HashSet<VertId> = HashSet::new();
        for &f in faces {
            let hes = self.face_half_edges(f)?;
            let mut corners = Vec::with_capacity(hes.len());
            let mut center = Vec3::ZERO;
            let mut uv_center = [0.0f32; 2];
            for h in hes {
                let hr = self.he(h)?;
                touched_verts.insert(hr.origin);
                center += self.vert(hr.origin)?.pos;
                uv_center[0] += hr.uv[0];
                uv_center[1] += hr.uv[1];
                corners.push((hr.origin, hr.uv));
            }
            let k = corners.len() as f32;
            saved_faces.push(SavedFace {
                id: f,
                corners,
                center: center / k,
                uv_center: [uv_center[0] / k, uv_center[1] / k],
                normal: self.face_normal(f)?,
                mat_slot: self.face_rec(f)?.mat_slot,
            });
        }

        struct BorderSpec {
            u: VertId,
            w: VertId,
            uv_u: [f32; 2],
            uv_w: [f32; 2],
            u_new: VertId,
            w_new: VertId,
            uv_u_new: [f32; 2],
            uv_w_new: [f32; 2],
            normal: Vec3,
            mat_slot: u32,
        }
        let face_by_id: HashMap<FaceId, &SavedFace> = saved_faces.iter().map(|sf| (sf.id, sf)).collect();
        let mut borders = Vec::with_capacity(boundary_hes.len());
        for &h in &boundary_hes {
            let hr = self.he(h)?;
            let f = hr.face.ok_or_else(|| EditError::InvalidTopology("边界半边缺少所属面".into()))?;
            let sf = face_by_id[&f];
            let u = hr.origin;
            let w = self.he_dest(h)?;
            let uv_u = hr.uv;
            let uv_w = self.he(hr.next)?.uv;
            let u_new = fan_map.get(&(u, f)).and_then(|&fi| new_vert_map.get(&(u, fi)).copied()).unwrap_or(u);
            let w_new = fan_map.get(&(w, f)).and_then(|&fi| new_vert_map.get(&(w, fi)).copied()).unwrap_or(w);
            let ru = ((work.vert(u_new)?.pos - work.vert(u)?.pos).length() / (sf.center - work.vert(u)?.pos).length().max(1e-6)).clamp(0.0, 0.99);
            let rw = ((work.vert(w_new)?.pos - work.vert(w)?.pos).length() / (sf.center - work.vert(w)?.pos).length().max(1e-6)).clamp(0.0, 0.99);
            borders.push(BorderSpec {
                u,
                w,
                uv_u,
                uv_w,
                u_new,
                w_new,
                uv_u_new: lerp_uv(uv_u, sf.uv_center, ru),
                uv_w_new: lerp_uv(uv_w, sf.uv_center, rw),
                normal: sf.normal,
                mat_slot: sf.mat_slot,
            });
        }

        for sf in &saved_faces {
            let mut pts = Vec::with_capacity(sf.corners.len());
            for &(v, _) in &sf.corners {
                let nv = fan_map.get(&(v, sf.id)).and_then(|&fi| new_vert_map.get(&(v, fi)).copied()).unwrap_or(v);
                pts.push(work.vert(nv)?.pos);
            }
            if newell_normal(&pts).dot(sf.normal) <= 1e-7 {
                return Err(EditError::InvalidParameter("整体内插厚度过大，导致内侧面翻转或退化"));
            }
        }
        for b in &borders {
            let qn = newell_normal(&[work.vert(b.u)?.pos, work.vert(b.w)?.pos, work.vert(b.w_new)?.pos, work.vert(b.u_new)?.pos]);
            if qn.dot(b.normal) <= 1e-7 {
                return Err(EditError::InvalidParameter("整体内插厚度过大，导致外圈过渡面翻转"));
            }
        }

        let mut freed_edges = HashSet::new();
        for sf in &saved_faces {
            for e in work.remove_face_raw(sf.id)? {
                freed_edges.insert(e);
            }
        }
        for e in freed_edges {
            work.remove_free_edge_raw(e);
        }

        let mut border_faces = Vec::with_capacity(borders.len());
        for b in &borders {
            let quad = [(b.u, b.uv_u), (b.w, b.uv_w), (b.w_new, b.uv_w_new), (b.u_new, b.uv_u_new)];
            border_faces.push(work.add_face_raw(&quad, b.mat_slot)?);
        }

        let mut inner_faces = Vec::with_capacity(saved_faces.len());
        for sf in &saved_faces {
            let mut corners = Vec::with_capacity(sf.corners.len());
            for &(v, uv) in &sf.corners {
                let nv = fan_map.get(&(v, sf.id)).and_then(|&fi| new_vert_map.get(&(v, fi)).copied()).unwrap_or(v);
                let uv_new = if nv == v {
                    uv
                } else {
                    let r = ((work.vert(nv)?.pos - work.vert(v)?.pos).length() / (sf.center - work.vert(v)?.pos).length().max(1e-6)).clamp(0.0, 0.99);
                    lerp_uv(uv, sf.uv_center, r)
                };
                corners.push((nv, uv_new));
            }
            inner_faces.push(work.add_face_raw(&corners, sf.mat_slot)?);
        }

        work.relink_boundaries();
        for v in touched_verts {
            if work.vert(v).is_ok_and(|vr| vr.half_edge.is_none()) {
                work.remove_isolated_vert_raw(v);
            }
        }
        work.validate_invariants().map_err(EditError::InvalidTopology)?;
        work.bump_revision();
        *self = work;
        Ok(InsetResult { vertices: new_verts, inner_faces, border_faces })
    }

    /// 桥接两条边数相等的开放边界边环（或边界边链）：自动对齐最小扭曲配对，用一圈四边形连通两条边环。
    pub fn bridge_edge_loops(&mut self, loop_a: &[EdgeId], loop_b: &[EdgeId]) -> Result<BridgeResult, EditError> {
        let edges_a = dedup_edges(self, loop_a)?;
        let edges_b = dedup_edges(self, loop_b)?;
        if edges_a.len() != edges_b.len() {
            return Err(EditError::InvalidTopology("两条边环的边数不一致，无法一一桥接".into()));
        }
        let set_a: HashSet<EdgeId> = edges_a.iter().copied().collect();
        if edges_b.iter().any(|e| set_a.contains(e)) {
            return Err(EditError::InvalidTopology("两条待桥接的边环存在重叠边".into()));
        }

        let (chain_a, closed_a) = order_boundary_chain(self, &edges_a)?;
        let (chain_b, closed_b) = order_boundary_chain(self, &edges_b)?;
        if closed_a != closed_b {
            return Err(EditError::InvalidTopology("两条边环的闭合状态不一致（一条闭合、一条开放）".into()));
        }

        let n = chain_a.len();
        let best_offset = if closed_a {
            let mut best = (0usize, f32::INFINITY);
            for offset in 0..n {
                let mut cost = 0.0f32;
                for (i, &ha) in chain_a.iter().enumerate() {
                    let j = (offset + n - i) % n;
                    let hb = chain_b[j];
                    let u0 = self.vert(self.he(ha)?.origin)?.pos;
                    let u1 = self.vert(self.he_dest(ha)?)?.pos;
                    let w0 = self.vert(self.he(hb)?.origin)?.pos;
                    let w1 = self.vert(self.he_dest(hb)?)?.pos;
                    cost += (u0 - w1).length_squared() + (u1 - w0).length_squared();
                }
                if cost < best.1 {
                    best = (offset, cost);
                }
            }
            best.0
        } else {
            n - 1
        };

        let mut work = self.clone();
        let existing_edges: HashSet<EdgeId> = work.edge_ids().into_iter().collect();
        let mut new_faces = Vec::with_capacity(n);

        for (i, &ha) in chain_a.iter().enumerate() {
            let j = if closed_a { (best_offset + n - i) % n } else { n - 1 - i };
            let hb = chain_b[j];

            let ra = self.he(ha)?;
            let rb = self.he(hb)?;
            let u0 = ra.origin;
            let u1 = self.he_dest(ha)?;
            let w0 = rb.origin;
            let w1 = self.he_dest(hb)?;

            let (uv_u0, uv_u1, mat_slot) = if let Some(fa) = self.he(ra.twin)?.face {
                let ta = self.he(ra.twin)?;
                (self.he(ta.next)?.uv, ta.uv, self.face_rec(fa)?.mat_slot)
            } else {
                ([0.0, 0.0], [1.0, 0.0], 0)
            };
            let (uv_w0, uv_w1) = if self.he(rb.twin)?.face.is_some() {
                let tb = self.he(rb.twin)?;
                (self.he(tb.next)?.uv, tb.uv)
            } else {
                ([1.0, 1.0], [0.0, 1.0])
            };

            let quad = [(u0, uv_u0), (u1, uv_u1), (w0, uv_w0), (w1, uv_w1)];
            new_faces.push(work.add_face_raw(&quad, mat_slot)?);
        }

        work.relink_boundaries();
        work.validate_invariants().map_err(EditError::InvalidTopology)?;
        work.bump_revision();

        let new_edges: Vec<EdgeId> = work.edge_ids().into_iter().filter(|e| !existing_edges.contains(e)).collect();
        *self = work;
        Ok(BridgeResult { faces: new_faces, edges: new_edges })
    }
}

/// 将一组开放边界边排序成首尾相连的有向无面半边序列，返回 `(有序半边, 是否闭环)`
fn order_boundary_chain(mesh: &EditMesh, edges: &[EdgeId]) -> Result<(Vec<HalfEdgeId>, bool), EditError> {
    let mut free_hes: Vec<HalfEdgeId> = Vec::with_capacity(edges.len());
    for &e in edges {
        let [h0, h1] = mesh.edge_half_edges(e)?;
        let (r0, r1) = (mesh.he(h0)?, mesh.he(h1)?);
        match (r0.face, r1.face) {
            (Some(_), None) => free_hes.push(h1),
            (None, Some(_)) => free_hes.push(h0),
            (Some(_), Some(_)) => {
                return Err(EditError::NonManifold("桥接仅支持开放边界边，不能包含两侧已有面的内部边".into()));
            }
            (None, None) => {
                return Err(EditError::InvalidTopology("桥接边环包含无邻接面的线边".into()));
            }
        }
    }

    let mut by_origin: HashMap<VertId, Vec<HalfEdgeId>> = HashMap::with_capacity(free_hes.len());
    let mut has_incoming: HashSet<VertId> = HashSet::with_capacity(free_hes.len());
    for &h in &free_hes {
        let u = mesh.he(h)?.origin;
        let w = mesh.he_dest(h)?;
        by_origin.entry(u).or_default().push(h);
        has_incoming.insert(w);
    }
    if by_origin.values().any(|v| v.len() > 1) {
        return Err(EditError::InvalidTopology("待桥接边集在某顶点分叉，不是单一连续边环".into()));
    }

    let start_h = free_hes
        .iter()
        .copied()
        .find(|&h| mesh.he(h).is_ok_and(|r| !has_incoming.contains(&r.origin)))
        .unwrap_or(free_hes[0]);

    let mut ordered = Vec::with_capacity(free_hes.len());
    let mut used = HashSet::with_capacity(free_hes.len());
    let mut cur = start_h;
    loop {
        if !used.insert(cur) {
            break;
        }
        ordered.push(cur);
        let dest = mesh.he_dest(cur)?;
        match by_origin.get(&dest).and_then(|v| v.first().copied()) {
            Some(next_h) if !used.contains(&next_h) => cur = next_h,
            _ => break,
        }
    }

    if ordered.len() != free_hes.len() {
        return Err(EditError::InvalidTopology("待桥接边集不连通，未构成单一连续边环或边链".into()));
    }
    let Some(&last_he) = ordered.last() else {
        return Err(EditError::EmptySelection);
    };
    let first_orig = mesh.he(ordered[0])?.origin;
    let last_dest = mesh.he_dest(last_he)?;
    let closed = first_orig == last_dest;
    Ok((ordered, closed))
}
