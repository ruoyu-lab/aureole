//! 建模拓扑操作：环切（`loop_cut`）与细分（`subdivide`，Catmull–Clark 平滑细分与线性细分）。

use std::collections::{HashMap, HashSet};

use crate::math::Vec3;

use super::mesh::{EdgeId, EditMesh, FaceId, HalfEdgeId, VertId};
use super::ops_extrude::lerp_uv;
use super::preview::Rule;
use super::{EditError, LoopCutResult, SubdivideMode, SubdivideResult};

/// 单次细分允许的最大预估面数（防止过大级数导致内存耗尽）
pub(super) const MAX_SUBDIVIDE_FACES: usize = 2_000_000;

#[inline]
fn lerp_color(a: Option<[f32; 4]>, b: Option<[f32; 4]>, t: f32) -> Option<[f32; 4]> {
    match (a, b) {
        (Some(ca), Some(cb)) => Some([
            ca[0] + (cb[0] - ca[0]) * t,
            ca[1] + (cb[1] - ca[1]) * t,
            ca[2] + (cb[2] - ca[2]) * t,
            ca[3] + (cb[3] - ca[3]) * t,
        ]),
        (Some(c), None) | (None, Some(c)) => Some(c),
        (None, None) => None,
    }
}

impl EditMesh {
    /// 环切：在包含 `edge` 的四边形边圈上均匀切出 `cuts` 刀（将带上的每个四边形分成 `cuts + 1` 个子四边形）。
    ///
    /// 若开放边圈端点紧邻非四边形面（如圆柱端盖或三角形），会自动在对应边上插入新顶点以保持严格流形、无 T 型裂缝。
    pub fn loop_cut(&mut self, edge: EdgeId, cuts: u32) -> Result<LoopCutResult, EditError> {
        if cuts == 0 || cuts > 256 {
            return Err(EditError::InvalidParameter("环切刀数须在 1 到 256 之间"));
        }
        self.edge_rec(edge)?;

        let [h0, h1] = self.edge_half_edges(edge)?;
        let is_quad = |f: FaceId| self.face_half_edges(f).is_ok_and(|hes| hes.len() == 4);

        let walk_dir = |start_he: HalfEdgeId, used_faces: &mut HashSet<FaceId>| -> (Vec<HalfEdgeId>, Vec<FaceId>, bool) {
            let mut hes = Vec::new();
            let mut quads = Vec::new();
            let mut cur = start_he;
            let mut closed = false;
            let limit = self.faces.len.max(1);
            for _ in 0..limit {
                let Ok(Some(f)) = self.he(cur).map(|r| r.face) else { break };
                if !is_quad(f) || !used_faces.insert(f) {
                    break;
                }
                quads.push(f);
                let Ok(n1) = self.he(cur).map(|r| r.next) else { break };
                let Ok(opp) = self.he(n1).map(|r| r.next) else { break };
                let Ok(next_he) = self.he(opp).map(|r| r.twin) else { break };
                let Ok(next_e) = self.he(next_he).map(|r| r.edge) else { break };
                if next_e == edge {
                    closed = true;
                    break;
                }
                hes.push(next_he);
                cur = next_he;
            }
            (hes, quads, closed)
        };

        let mut used_faces = HashSet::new();
        let (fwd_hes, fwd_quads, closed) = walk_dir(h0, &mut used_faces);

        let (ordered_hes, ordered_quads, mobius_flip) = if closed {
            let last_he = *fwd_hes.last().unwrap_or(&h0);
            let opp_of_last = self.he(self.he(last_he)?.next)?.next;
            let back_he = self.he(opp_of_last)?.twin;
            let flip = back_he != h0;
            let mut all_hes = Vec::with_capacity(1 + fwd_hes.len());
            all_hes.push(h0);
            all_hes.extend(fwd_hes);
            (all_hes, fwd_quads, flip)
        } else {
            let (bwd_hes_rev, mut bwd_quads, _) = walk_dir(h1, &mut used_faces);
            let mut all_hes = Vec::with_capacity(bwd_hes_rev.len() + 1 + fwd_hes.len());
            for &bh in bwd_hes_rev.iter().rev() {
                all_hes.push(self.he(bh)?.twin);
            }
            all_hes.push(h0);
            all_hes.extend(fwd_hes);
            bwd_quads.reverse();
            bwd_quads.extend(fwd_quads);
            (all_hes, bwd_quads, false)
        };

        if ordered_quads.is_empty() {
            return Err(EditError::InvalidTopology("环切至少需要一个相邻四边形面".into()));
        }

        let n_cuts = cuts as usize;
        let mut work = self.clone();

        let mut split_verts_per_he: Vec<Vec<VertId>> = Vec::with_capacity(ordered_hes.len());
        let mut split_by_edge: HashMap<EdgeId, (VertId, VertId, Vec<VertId>)> = HashMap::with_capacity(ordered_hes.len());
        let mut all_new_verts: Vec<VertId> = Vec::with_capacity(ordered_hes.len() * n_cuts);

        for &h in &ordered_hes {
            let hr = self.he(h)?;
            let u = hr.origin;
            let w = self.he_dest(h)?;
            let vu = self.vert(u)?;
            let vw = self.vert(w)?;
            let mut vs = Vec::with_capacity(n_cuts);
            for k in 0..n_cuts {
                let t = (k + 1) as f32 / (n_cuts + 1) as f32;
                let nv = work.add_vertex_colored(vu.pos.lerp(vw.pos, t), lerp_color(vu.color, vw.color, t));
                vs.push(nv);
                all_new_verts.push(nv);
            }
            split_by_edge.insert(hr.edge, (u, w, vs.clone()));
            split_verts_per_he.push(vs);
        }

        let strip_face_set: HashSet<FaceId> = ordered_quads.iter().copied().collect();
        let mut neighbor_non_strip: HashSet<FaceId> = HashSet::new();
        for &e in split_by_edge.keys() {
            for f in self.edge_faces(e)? {
                if !strip_face_set.contains(&f) {
                    neighbor_non_strip.insert(f);
                }
            }
        }

        type FacePatch = (FaceId, Vec<(VertId, [f32; 2])>, u32);
        let mut patched_neighbors: Vec<FacePatch> = Vec::with_capacity(neighbor_non_strip.len());
        for &nf in &neighbor_non_strip {
            let hes = self.face_half_edges(nf)?;
            let mat_slot = self.face_rec(nf)?.mat_slot;
            let mut corners = Vec::with_capacity(hes.len() + n_cuts);
            for h in hes {
                let hr = self.he(h)?;
                let next_uv = self.he(hr.next)?.uv;
                corners.push((hr.origin, hr.uv));
                if let Some((su, _sw, svs)) = split_by_edge.get(&hr.edge) {
                    if hr.origin == *su {
                        for (k, &nv) in svs.iter().enumerate() {
                            let t = (k + 1) as f32 / (n_cuts + 1) as f32;
                            corners.push((nv, lerp_uv(hr.uv, next_uv, t)));
                        }
                    } else {
                        for (k, &nv) in svs.iter().rev().enumerate() {
                            let t = (k + 1) as f32 / (n_cuts + 1) as f32;
                            corners.push((nv, lerp_uv(hr.uv, next_uv, t)));
                        }
                    }
                }
            }
            patched_neighbors.push((nf, corners, mat_slot));
        }

        struct QuadSpec {
            f: FaceId,
            u0: VertId,
            w0: VertId,
            w1: VertId,
            u1: VertId,
            uv_u0: [f32; 2],
            uv_w0: [f32; 2],
            uv_w1: [f32; 2],
            uv_u1: [f32; 2],
            mat_slot: u32,
            splits0: Vec<VertId>,
            splits1: Vec<VertId>,
        }
        let mut quad_specs: Vec<QuadSpec> = Vec::with_capacity(ordered_quads.len());
        for (i, &f) in ordered_quads.iter().enumerate() {
            let h_bot = ordered_hes[i];
            let r_bot = self.he(h_bot)?;
            let h_right = r_bot.next;
            let h_top = self.he(h_right)?.next;
            let h_left = self.he(h_top)?.next;
            let u0 = r_bot.origin;
            let w0 = self.he(h_right)?.origin;
            let w1 = self.he(h_top)?.origin;
            let u1 = self.he(h_left)?.origin;
            let splits0 = split_verts_per_he[i].clone();
            let next_i = (i + 1) % ordered_hes.len();
            let mut splits1 = split_verts_per_he[next_i].clone();
            if closed && i + 1 == ordered_quads.len() && mobius_flip {
                splits1.reverse();
            }
            quad_specs.push(QuadSpec {
                f,
                u0,
                w0,
                w1,
                u1,
                uv_u0: r_bot.uv,
                uv_w0: self.he(h_right)?.uv,
                uv_w1: self.he(h_top)?.uv,
                uv_u1: self.he(h_left)?.uv,
                mat_slot: self.face_rec(f)?.mat_slot,
                splits0,
                splits1,
            });
        }

        let mut freed_edges = HashSet::new();
        for qs in &quad_specs {
            for e in work.remove_face_raw(qs.f)? {
                freed_edges.insert(e);
            }
        }
        for (nf, _, _) in &patched_neighbors {
            for e in work.remove_face_raw(*nf)? {
                freed_edges.insert(e);
            }
        }
        for e in freed_edges {
            work.remove_free_edge_raw(e);
        }

        let mut new_faces = Vec::with_capacity(quad_specs.len() * (n_cuts + 1));
        let mut cut_edge_pairs: Vec<(VertId, VertId)> = Vec::with_capacity(quad_specs.len() * n_cuts);

        for qs in &quad_specs {
            let mut bot_row = Vec::with_capacity(n_cuts + 2);
            bot_row.push((qs.u0, qs.uv_u0));
            for (k, &sv) in qs.splits0.iter().enumerate() {
                let t = (k + 1) as f32 / (n_cuts + 1) as f32;
                bot_row.push((sv, lerp_uv(qs.uv_u0, qs.uv_w0, t)));
            }
            bot_row.push((qs.w0, qs.uv_w0));

            let mut top_row = Vec::with_capacity(n_cuts + 2);
            top_row.push((qs.u1, qs.uv_u1));
            for (k, &sv) in qs.splits1.iter().enumerate() {
                let t = (k + 1) as f32 / (n_cuts + 1) as f32;
                top_row.push((sv, lerp_uv(qs.uv_u1, qs.uv_w1, t)));
            }
            top_row.push((qs.w1, qs.uv_w1));

            for k in 0..=n_cuts {
                let quad = [bot_row[k], bot_row[k + 1], top_row[k + 1], top_row[k]];
                new_faces.push(work.add_face_raw(&quad, qs.mat_slot)?);
                if k < n_cuts {
                    cut_edge_pairs.push((bot_row[k + 1].0, top_row[k + 1].0));
                }
            }
        }
        for (_, corners, mat_slot) in patched_neighbors {
            work.add_face_raw(&corners, mat_slot)?;
        }

        work.relink_boundaries();
        work.validate_invariants().map_err(EditError::InvalidTopology)?;
        work.bump_revision();

        let cut_edges: Vec<EdgeId> = cut_edge_pairs.into_iter().filter_map(|(a, b)| work.find_edge(a, b)).collect();
        *self = work;
        Ok(LoopCutResult { vertices: all_new_verts, cut_edges, faces: new_faces })
    }

    /// 网格细分：支持 [`SubdivideMode::CatmullClark`]（平滑曲面细分）与 [`SubdivideMode::Linear`]（线性细分），执行 `levels` 级。
    ///
    /// 每一级将每个 `k` 边形面拆为 `k` 个四边形；对 6 面四边形立方体执行 2 级后顶点数为 `8 → 26 → 98`，面数为 `6 → 24 → 96`。
    pub fn subdivide(&mut self, levels: u32, mode: SubdivideMode) -> Result<SubdivideResult, EditError> {
        if levels == 0 {
            return Ok(SubdivideResult {
                faces: self.face_ids(),
                vertex_count: self.vertex_count(),
                edge_count: self.edge_count(),
            });
        }
        let cur = self.refined(levels, mode, || false)?;
        let res = SubdivideResult {
            faces: cur.face_ids(),
            vertex_count: cur.vertex_count(),
            edge_count: cur.edge_count(),
        };
        *self = cur;
        Ok(res)
    }

    pub(super) fn refined(&self, levels: u32, mode: SubdivideMode, cancelled: impl Fn() -> bool) -> Result<Self, EditError> {
        debug_assert!(levels > 0);
        if self.face_count() == 0 {
            return Err(EditError::EmptySelection);
        }
        if !self.is_manifold() {
            return Err(EditError::NonManifold("细分要求输入为流形网格（允许开放边界，不允许线边或捏点）".into()));
        }

        let mut est_faces: usize = 0;
        for f in self.face_ids() {
            est_faces = est_faces.saturating_add(self.face_half_edges(f)?.len());
        }
        for _ in 1..levels {
            est_faces = est_faces.saturating_mul(4);
            if est_faces > MAX_SUBDIVIDE_FACES {
                return Err(EditError::InvalidParameter("细分级数过大，超出网格面数安全上限"));
            }
        }
        if est_faces > MAX_SUBDIVIDE_FACES {
            return Err(EditError::InvalidParameter("细分级数过大，超出网格面数安全上限"));
        }

        let mut cur = None;
        for _ in 0..levels {
            if cancelled() {
                return Err(EditError::Superseded);
            }
            cur = Some(subdivide_once(cur.as_ref().unwrap_or(self), mode, None)?);
        }
        let mut cur = cur.ok_or(EditError::EmptySelection)?;
        cur.validate_invariants().map_err(EditError::InvalidTopology)?;
        cur.revision = self.revision().wrapping_add(1);
        Ok(cur)
    }
}

/// 单级细分核心实现（Catmull–Clark 与线性共用拓扑拆分，仅顶点位置公式不同）
pub(super) fn subdivide_once(src: &EditMesh, mode: SubdivideMode, mut rules: Option<&mut Vec<Rule>>) -> Result<EditMesh, EditError> {
    let mut dst = EditMesh::new();

    struct FaceCache {
        verts: Vec<VertId>,
        edges: Vec<EdgeId>,
        uvs: Vec<[f32; 2]>,
        mat_slot: u32,
        face_pt_pos: Vec3,
        face_pt_uv: [f32; 2],
        face_pt_id: VertId,
    }
    // 面、边、顶点各自按槽位下标存新点（不用哈希表：十几万个面时查表能占掉细分一半的时间）
    let face_ids = src.face_ids();
    // 新网格：每个旧点、旧边、旧面各出一个点；每个 k 边形拆成 k 个四边形，每条旧边拆成两段、面里再连 k 条
    let corner_total = src.half_edges.iter().filter(|(_, _, r)| r.face.is_some()).count();
    dst.reserve(src.vertex_count() + src.edge_count() + face_ids.len(), src.edge_count() * 2 + corner_total, corner_total);
    let mut face_cache: Vec<Option<FaceCache>> = Vec::new();
    face_cache.resize_with(src.faces.slots.len(), || None);

    for &f in &face_ids {
        let hes = src.face_half_edges(f)?;
        let k = hes.len();
        let mat_slot = src.face_rec(f)?.mat_slot;
        let mut verts = Vec::with_capacity(k);
        let mut edges = Vec::with_capacity(k);
        let mut uvs = Vec::with_capacity(k);
        let mut pos_sum = Vec3::ZERO;
        let mut uv_sum = [0.0f32; 2];
        let mut col_sum = [0.0f32; 4];
        let mut col_count = 0usize;

        for h in hes {
            let hr = src.he(h)?;
            let vr = src.vert(hr.origin)?;
            verts.push(hr.origin);
            edges.push(hr.edge);
            uvs.push(hr.uv);
            pos_sum += vr.pos;
            uv_sum[0] += hr.uv[0];
            uv_sum[1] += hr.uv[1];
            if let Some(c) = vr.color {
                for ch in 0..4 {
                    col_sum[ch] += c[ch];
                }
                col_count += 1;
            }
        }
        let inv_k = 1.0 / k as f32;
        let face_pt_pos = pos_sum * inv_k;
        let face_pt_uv = [uv_sum[0] * inv_k, uv_sum[1] * inv_k];
        let face_pt_col = if col_count > 0 {
            let inv_c = 1.0 / col_count as f32;
            Some([col_sum[0] * inv_c, col_sum[1] * inv_c, col_sum[2] * inv_c, col_sum[3] * inv_c])
        } else {
            None
        };
        if let Some(plan) = &mut rules {
            plan.push(Rule::Face(verts.clone(), inv_k));
        }
        let face_pt_id = dst.add_vertex_colored(face_pt_pos, face_pt_col);
        face_cache[f.index as usize] = Some(FaceCache { verts, edges, uvs, mat_slot, face_pt_pos, face_pt_uv, face_pt_id });
    }

    let face_pt = |f: FaceId| -> Result<&FaceCache, EditError> {
        face_cache.get(f.index as usize).and_then(Option::as_ref).ok_or(EditError::InvalidFace(f))
    };
    let edge_ids = src.edge_ids();
    let mut edge_pt_map: Vec<Option<VertId>> = vec![None; src.edges.slots.len()];
    for &e in &edge_ids {
        let [u, w] = src.edge_vertices(e)?;
        let vu = src.vert(u)?;
        let vw = src.vert(w)?;
        let ef = src.edge_faces(e)?;
        let pos = match (mode, ef.len()) {
            (SubdivideMode::CatmullClark, 2) => {
                let fp0 = face_pt(ef[0])?.face_pt_pos;
                let fp1 = face_pt(ef[1])?.face_pt_pos;
                (vu.pos + vw.pos + fp0 + fp1) * 0.25
            }
            _ => (vu.pos + vw.pos) * 0.5,
        };
        if let Some(plan) = &mut rules {
            let faces = if mode == SubdivideMode::CatmullClark && ef.len() == 2 {
                Some([face_pt(ef[0])?.face_pt_id, face_pt(ef[1])?.face_pt_id])
            } else {
                None
            };
            plan.push(Rule::Edge([u, w], faces));
        }
        let col = lerp_color(vu.color, vw.color, 0.5);
        edge_pt_map[e.index as usize] = Some(dst.add_vertex_colored(pos, col));
    }

    let vert_ids = src.vertex_ids();
    let mut vert_pt_map: Vec<Option<VertId>> = vec![None; src.verts.slots.len()];
    for &v in &vert_ids {
        let vr = src.vert(v)?;
        let mut rule = Rule::Fixed(v);
        let new_pos = match mode {
            SubdivideMode::Linear => vr.pos,
            SubdivideMode::CatmullClark => {
                let inc_edges = src.vertex_edges(v)?;
                let boundary_nbrs: Vec<VertId> = inc_edges
                    .iter()
                    .copied()
                    .filter(|&e| src.is_boundary_edge(e))
                    .filter_map(|e| {
                        let [a, b] = src.edge_vertices(e).ok()?;
                        let other = if a == v { b } else { a };
                        Some(other)
                    })
                    .collect();

                if !boundary_nbrs.is_empty() {
                    if boundary_nbrs.len() == 2 && inc_edges.len() > 2 {
                        let [a, b] = [boundary_nbrs[0], boundary_nbrs[1]];
                        rule = Rule::Boundary(v, [a, b]);
                        (src.vert(a)?.pos + src.vert(b)?.pos + vr.pos * 6.0) * 0.125
                    } else {
                        vr.pos
                    }
                } else {
                    let inc_faces = src.vertex_faces(v)?;
                    let n = inc_edges.len() as f32;
                    if n < 3.0 || inc_faces.is_empty() {
                        vr.pos
                    } else {
                        if rules.is_some() {
                            rule = Rule::Interior {
                                vertex: v,
                                faces: inc_faces.iter().map(|&f| Ok(face_pt(f)?.face_pt_id)).collect::<Result<_, EditError>>()?,
                                edges: inc_edges.iter().map(|&e| src.edge_vertices(e)).collect::<Result<_, _>>()?,
                                valence: n,
                            };
                        }
                        let mut q_sum = Vec3::ZERO;
                        for &f in &inc_faces {
                            q_sum += face_pt(f)?.face_pt_pos;
                        }
                        let q = q_sum / inc_faces.len() as f32;
                        let mut r_sum = Vec3::ZERO;
                        for &e in &inc_edges {
                            let [a, b] = src.edge_vertices(e)?;
                            r_sum += (src.vert(a)?.pos + src.vert(b)?.pos) * 0.5;
                        }
                        let r = r_sum / n;
                        (q + r * 2.0 + vr.pos * (n - 3.0)) / n
                    }
                }
            }
        };
        if let Some(plan) = &mut rules {
            plan.push(rule);
        }
        vert_pt_map[v.index as usize] = Some(dst.add_vertex_colored(new_pos, vr.color));
    }

    let vert_pt = |v: VertId| vert_pt_map.get(v.index as usize).copied().flatten().ok_or(EditError::InvalidVertex(v));
    let edge_pt = |e: EdgeId| edge_pt_map.get(e.index as usize).copied().flatten().ok_or(EditError::InvalidEdge(e));
    for &f in &face_ids {
        let fc = face_pt(f)?;
        let k = fc.verts.len();
        for i in 0..k {
            let prev = (i + k - 1) % k;
            let next = (i + 1) % k;
            let v_curr = vert_pt(fc.verts[i])?;
            let e_next = edge_pt(fc.edges[i])?;
            let e_prev = edge_pt(fc.edges[prev])?;
            let uv_v = fc.uvs[i];
            let uv_next = lerp_uv(fc.uvs[i], fc.uvs[next], 0.5);
            let uv_prev = lerp_uv(fc.uvs[prev], fc.uvs[i], 0.5);
            let quad = [(v_curr, uv_v), (e_next, uv_next), (fc.face_pt_id, fc.face_pt_uv), (e_prev, uv_prev)];
            dst.add_face_raw(&quad, fc.mat_slot)?;
        }
    }

    dst.relink_boundaries();
    Ok(dst)
}
