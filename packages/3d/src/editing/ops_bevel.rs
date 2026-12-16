//! 建模拓扑操作：边倒角与圆角（`bevel_edges`）。

use std::collections::{HashMap, HashSet};

use crate::math::Vec3;

use super::mesh::{EdgeId, EditMesh, FaceId, HalfEdgeId, VertId, dedup_edges};
use super::ops_extrude::lerp_uv;
use super::{BevelResult, EditError};

/// 倒角最大允许段数
const MAX_BEVEL_SEGMENTS: u32 = 64;

#[inline]
fn quad_bezier(p0: Vec3, ctrl: Vec3, p1: Vec3, t: f32) -> Vec3 {
    let u = 1.0 - t;
    p0 * (u * u) + ctrl * (2.0 * u * t) + p1 * (t * t)
}

/// 沿半边 `h`（从 `v = h.origin` 出发）滑移距离 `width` 的位置与比例 `t`
fn slide_along_half_edge(mesh: &EditMesh, h: HalfEdgeId, width: f32) -> Result<(Vec3, f32), EditError> {
    let u = mesh.he(h)?.origin;
    let w = mesh.he_dest(h)?;
    let pu = mesh.vert(u)?.pos;
    let pw = mesh.vert(w)?.pos;
    let len = (pw - pu).length();
    if len <= 1e-6 {
        return Err(EditError::InvalidTopology("倒角接触到零长度退化边".into()));
    }
    let t = width / len;
    if t >= 0.48 {
        return Err(EditError::InvalidParameter("倒角宽度相对于相邻边长过大"));
    }
    Ok((pu.lerp(pw, t), t))
}

/// 在面 `f` 的角点 `v` 处，当两条邻边（入半边 `h_in`、出半边 `h_out`）都倒角时，
/// 计算两条内偏 `width` 直线在面平面内的交点位置与两边的滑移比例 `(t_out, t_in)`
fn inset_corner_point(mesh: &EditMesh, f: FaceId, h_in: HalfEdgeId, h_out: HalfEdgeId, width: f32) -> Result<(Vec3, f32, f32), EditError> {
    let v = mesh.he(h_out)?.origin;
    let v_prev = mesh.he(h_in)?.origin;
    let v_next = mesh.he_dest(h_out)?;
    let pv = mesh.vert(v)?.pos;
    let p_prev = mesh.vert(v_prev)?.pos;
    let p_next = mesh.vert(v_next)?.pos;

    let d_in = p_prev - pv;
    let d_out = p_next - pv;
    let len_in = d_in.length();
    let len_out = d_out.length();
    if len_in <= 1e-6 || len_out <= 1e-6 {
        return Err(EditError::InvalidTopology("倒角面存在零长度边".into()));
    }
    let u_in = d_in / len_in;
    let u_out = d_out / len_out;
    let face_n = mesh.face_normal(f)?;
    // 面内两条边各自的向内单位法线
    let n_out = face_n.cross(u_out).normalize_or_zero();
    let n_in = (-u_in).cross(face_n).normalize_or_zero();
    let denom = 1.0 + n_out.dot(n_in);
    let offset = if denom > 0.2 {
        let m = (n_out + n_in) / denom;
        let ml = m.length();
        let clamped = if ml > 3.0 { m * (3.0 / ml) } else { m };
        clamped * width
    } else {
        (u_in + u_out).normalize_or_zero() * width
    };

    let t_out = (offset.dot(u_out) / len_out).clamp(0.0, 0.48);
    let t_in = (offset.dot(u_in) / len_in).clamp(0.0, 0.48);
    if width / len_in >= 0.48 || width / len_out >= 0.48 {
        return Err(EditError::InvalidParameter("倒角宽度相对于面边长过大"));
    }
    Ok((pv + offset, t_out, t_in))
}

/// 以逆时针顺序收集流形顶点 `v` 的全部出发半边；若 `v` 在开放边界上，则边界无面半边位于末尾
fn ordered_umbrella(mesh: &EditMesh, v: VertId) -> Result<(Vec<HalfEdgeId>, bool), EditError> {
    if mesh.extra_umbrellas.contains_key(&v) {
        return Err(EditError::NonManifold(format!("顶点 {v:?} 为非流形捏点或附带线边，无法倒角")));
    }
    let all = mesh.vertex_half_edges(v)?;
    if all.is_empty() {
        return Err(EditError::InvalidTopology("孤立顶点无法倒角".into()));
    }
    let boundary_hes: Vec<HalfEdgeId> = all.iter().copied().filter(|&h| mesh.he(h).is_ok_and(|r| r.face.is_none())).collect();
    if boundary_hes.len() > 1 {
        return Err(EditError::NonManifold(format!("顶点 {v:?} 位于多条边界交汇处，无法倒角")));
    }
    let is_boundary = !boundary_hes.is_empty();
    let start = if is_boundary {
        let b = boundary_hes[0];
        let prev = mesh.he(b)?.prev;
        mesh.he(prev)?.twin
    } else {
        all[0]
    };

    let mut ordered = Vec::with_capacity(all.len());
    let mut cur = start;
    for _ in 0..all.len() {
        ordered.push(cur);
        let prev = mesh.he(cur)?.prev;
        cur = mesh.he(prev)?.twin;
    }
    Ok((ordered, is_boundary))
}

impl EditMesh {
    /// 边倒角/圆角：按指定宽度 `width` 与段数 `segments` 对选中的内部边做倒角（`segments == 1`）或圆角（`segments > 1`）。
    ///
    /// 支持单边、边链、闭合边环及多条倒角边交汇的角点（如立方体全部 12 条边）。
    /// 若选中了边界边/线边、宽度超出相邻边承受范围或涉及非流形顶点，返回 `Err` 且原网格保持不变。
    pub fn bevel_edges(&mut self, edges: &[EdgeId], width: f32, segments: u32) -> Result<BevelResult, EditError> {
        if !width.is_finite() || width <= 0.0 {
            return Err(EditError::InvalidParameter("倒角宽度必须为正有限数"));
        }
        if segments == 0 || segments > MAX_BEVEL_SEGMENTS {
            return Err(EditError::InvalidParameter("倒角段数须在 1 到 64 之间"));
        }
        let unique_edges = dedup_edges(self, edges)?;
        let selected: HashSet<EdgeId> = unique_edges.iter().copied().collect();

        // 1. 校验每条选中边都是双面流形内部边，并收集受影响顶点
        let mut touched_verts_order: Vec<VertId> = Vec::new();
        let mut touched_set: HashSet<VertId> = HashSet::new();
        for &e in &unique_edges {
            let [h0, h1] = self.edge_half_edges(e)?;
            let (r0, r1) = (self.he(h0)?, self.he(h1)?);
            if r0.face.is_none() || r1.face.is_none() || r0.face == r1.face {
                return Err(EditError::InvalidTopology("倒角仅支持两侧各有一个不同面的内部边".into()));
            }
            if touched_set.insert(r0.origin) {
                touched_verts_order.push(r0.origin);
            }
            if touched_set.insert(r1.origin) {
                touched_verts_order.push(r1.origin);
            }
        }

        // 记录受影响的既有面（至少包含一个 touched 顶点）
        let mut affected_faces: HashSet<FaceId> = HashSet::new();
        for &v in &touched_verts_order {
            for f in self.vertex_faces(v)? {
                affected_faces.insert(f);
            }
        }

        // 在工作副本上构建新顶点、倒角条带与角面
        let mut work = self.clone();
        let segs = segments as usize;

        // 每个从 touched 顶点出发的选中半边 h，在 v 端记录其轮廓顶点链：
        // profile[h] = [R_right(h), Q_1, ..., Q_{s-1}, R_left(h)]（长度 s + 1）
        let mut profiles: HashMap<HalfEdgeId, Vec<VertId>> = HashMap::new();
        // 对每个受影响面角的替换顶点序列：(FaceId, VertId) -> Vec<(VertId, w_out, w_in)>
        type CornerReplMap = HashMap<(FaceId, VertId), Vec<(VertId, f32, f32)>>;
        let mut face_corner_repl: CornerReplMap = HashMap::new();
        // 每个受影响顶点处需要封口的角面顶点列表
        enum CornerFill {
            Polygon(Vec<VertId>),
            Quads { apex: VertId, ring: Vec<VertId>, spokes: usize },
            Fan { apex: VertId, ring: Vec<VertId> },
        }
        let mut corner_fills: Vec<(CornerFill, u32, [f32; 2])> = Vec::new();
        let mut new_verts: Vec<VertId> = Vec::new();
        let mut kept_old_verts: HashSet<VertId> = HashSet::new();

        for &v in &touched_verts_order {
            let v_pos = self.vert(v)?.pos;
            let v_col = self.vert(v)?.color;
            let (umb, is_boundary) = ordered_umbrella(self, v)?;
            let d = umb.len();
            let mut b_idx: Vec<usize> = Vec::new();
            for (i, &h) in umb.iter().enumerate() {
                if selected.contains(&self.he(h)?.edge) {
                    b_idx.push(i);
                }
            }
            let k = b_idx.len();

            if is_boundary {
                // 边界顶点支持单条内部倒角边终止于任意度 d >= 3 的边界顶点
                if k != 1 || d < 3 {
                    return Err(EditError::InvalidTopology("边界顶点处仅支持单条内部倒角边终止于边界".into()));
                }
                let bi = b_idx[0];
                if bi == 0 || bi >= d - 1 {
                    return Err(EditError::InvalidTopology("边界顶点处的倒角边必须是内部边".into()));
                }
                let h_b = umb[bi];
                let h_left_edge = umb[bi + 1];
                let h_right_edge = umb[bi - 1];
                let f_left = self.he(h_b)?.face.ok_or_else(|| EditError::InvalidTopology("缺少左侧面".into()))?;
                let f_right = self.he(self.he(h_b)?.twin)?.face.ok_or_else(|| EditError::InvalidTopology("缺少右侧面".into()))?;
                let (p_left, t_left) = slide_along_half_edge(self, h_left_edge, width)?;
                let (p_right, t_right) = slide_along_half_edge(self, h_right_edge, width)?;
                let vl = work.add_vertex_colored(p_left, v_col);
                let vr_id = work.add_vertex_colored(p_right, v_col);
                new_verts.push(vl);
                new_verts.push(vr_id);

                let mut prof = Vec::with_capacity(segs + 1);
                prof.push(vr_id);
                for s_i in 1..segs {
                    let t = s_i as f32 / segs as f32;
                    let qv = work.add_vertex_colored(quad_bezier(p_right, v_pos, p_left, t), v_col);
                    new_verts.push(qv);
                    prof.push(qv);
                }
                prof.push(vl);
                profiles.insert(h_b, prof.clone());

                // f_left 中 h_b 为出边、h_left_edge.twin 为入边
                face_corner_repl.insert((f_left, v), vec![(vl, 0.0, t_left)]);
                // f_right 中 h_right_edge 为出边、h_b.twin 为入边
                face_corner_repl.insert((f_right, v), vec![(vr_id, t_right, 0.0)]);

                if d >= 4 {
                    // 边界顶点两侧还存在其他邻接面时，保留原顶点 v 并以 v 为扇心封闭倒角端面
                    kept_old_verts.insert(v);
                    if bi + 1 < d - 1 {
                        let f_after = self.he(h_left_edge)?.face.ok_or_else(|| EditError::InvalidTopology("缺少左外侧面".into()))?;
                        face_corner_repl.insert((f_after, v), vec![(v, 0.0, 0.0), (vl, t_left, 0.0)]);
                    }
                    if bi > 1 {
                        let f_before = self.he(umb[bi - 2])?.face.ok_or_else(|| EditError::InvalidTopology("缺少右外侧面".into()))?;
                        face_corner_repl.insert((f_before, v), vec![(vr_id, 0.0, t_right), (v, 0.0, 0.0)]);
                    }
                    let mat_slot = self.face_mat_slot(f_left).unwrap_or(0);
                    let uv = self.he(h_b)?.uv;
                    corner_fills.push((CornerFill::Fan { apex: v, ring: prof }, mat_slot, uv));
                }
                continue;
            }

            // ---- 内部流形顶点 ----
            // 先为每个扇区 [b_idx[m] .. b_idx[(m+1)%k]] 确定 R_left(b_m) 与 R_right(b_{m+1})
            let mut r_left: Vec<VertId> = vec![v; k];
            let mut r_right: Vec<VertId> = vec![v; k];
            // 记录每个扇区的额外信息以便后续拼角面环
            enum SectorKind {
                Shared,                  // r == 0 或 r == 1：R_left(b_m) == R_right(b_{m+1})
                SingleBridge(VertId),    // r == 2：中间 1 个面 f_mid，在角面环上接 P_start -> P_end
                MultiWithCenter(VertId), // r >= 3：保留原顶点 v，在角面环上接 P_start -> v -> P_end
            }
            let mut sector_kinds: Vec<SectorKind> = Vec::with_capacity(k);

            for m in 0..k {
                let bi = b_idx[m];
                let bj = b_idx[(m + 1) % k];
                let step = (bj + d - bi) % d;
                let step = if step == 0 { d } else { step }; // k == 1 时绕一整圈
                let r = step - 1; // 扇区内非倒角边的条数

                if r == 0 {
                    // 单个面 f_0 夹在 b_m 与 b_{m+1} 之间
                    let h_out = umb[bi];
                    let f0 = self.he(h_out)?.face.ok_or_else(|| EditError::InvalidTopology("扇区缺少面".into()))?;
                    let h_in = self.he(h_out)?.prev;
                    let (pos, t_out, t_in) = inset_corner_point(self, f0, h_in, h_out, width)?;
                    let c_id = work.add_vertex_colored(pos, v_col);
                    new_verts.push(c_id);
                    r_left[m] = c_id;
                    r_right[(m + 1) % k] = c_id;
                    face_corner_repl.insert((f0, v), vec![(c_id, t_out, t_in)]);
                    sector_kinds.push(SectorKind::Shared);
                } else if r == 1 {
                    // 两个面 f_0, f_1 由一条非倒角边 u_1 分隔
                    let h_u1 = umb[(bi + 1) % d];
                    let f0 = self.he(umb[bi])?.face.ok_or_else(|| EditError::InvalidTopology("扇区缺少面".into()))?;
                    let f1 = self.he(h_u1)?.face.ok_or_else(|| EditError::InvalidTopology("扇区缺少面".into()))?;
                    let (pos, t) = slide_along_half_edge(self, h_u1, width)?;
                    let p_id = work.add_vertex_colored(pos, v_col);
                    new_verts.push(p_id);
                    r_left[m] = p_id;
                    r_right[(m + 1) % k] = p_id;
                    // f0 中 h_u1.twin 是入边；f1 中 h_u1 是出边
                    face_corner_repl.insert((f0, v), vec![(p_id, 0.0, t)]);
                    face_corner_repl.insert((f1, v), vec![(p_id, t, 0.0)]);
                    sector_kinds.push(SectorKind::Shared);
                } else {
                    // r >= 2：首条非倒角边 u_1 上滑出 P_start，末条非倒角边 u_r 上滑出 P_end
                    let h_u1 = umb[(bi + 1) % d];
                    let h_ur = umb[(bi + r) % d];
                    let f_first = self.he(umb[bi])?.face.ok_or_else(|| EditError::InvalidTopology("扇区缺少面".into()))?;
                    let f_last = self.he(h_ur)?.face.ok_or_else(|| EditError::InvalidTopology("扇区缺少面".into()))?;
                    let (p_start, t_start) = slide_along_half_edge(self, h_u1, width)?;
                    let (p_end, t_end) = slide_along_half_edge(self, h_ur, width)?;
                    let v_start = work.add_vertex_colored(p_start, v_col);
                    let v_end = work.add_vertex_colored(p_end, v_col);
                    new_verts.push(v_start);
                    new_verts.push(v_end);
                    r_left[m] = v_start;
                    r_right[(m + 1) % k] = v_end;
                    face_corner_repl.insert((f_first, v), vec![(v_start, 0.0, t_start)]);
                    face_corner_repl.insert((f_last, v), vec![(v_end, t_end, 0.0)]);

                    if r == 2 {
                        let f_mid = self.he(h_u1)?.face.ok_or_else(|| EditError::InvalidTopology("扇区缺少中间面".into()))?;
                        if k == 1 {
                            // 稍后填入完整 profile [P_end, Q_1..Q_{s-1}, P_start]，不额外建角面
                            face_corner_repl.insert((f_mid, v), Vec::new());
                        } else {
                            face_corner_repl.insert((f_mid, v), vec![(v_end, 0.0, t_end), (v_start, t_start, 0.0)]);
                        }
                        sector_kinds.push(SectorKind::SingleBridge(v_start));
                    } else {
                        // r >= 3：原顶点 v 留在中间扇区
                        kept_old_verts.insert(v);
                        let f_adj_start = self.he(h_u1)?.face.ok_or_else(|| EditError::InvalidTopology("扇区缺少面".into()))?;
                        let f_adj_end = self.he(umb[(bi + r - 1) % d])?.face.ok_or_else(|| EditError::InvalidTopology("扇区缺少面".into()))?;
                        face_corner_repl.insert((f_adj_start, v), vec![(v, 0.0, 0.0), (v_start, t_start, 0.0)]);
                        face_corner_repl.insert((f_adj_end, v), vec![(v_end, 0.0, t_end), (v, 0.0, 0.0)]);
                        for mid_off in 2..(r - 1) {
                            let f_in = self.he(umb[(bi + mid_off) % d])?.face.ok_or_else(|| EditError::InvalidTopology("扇区缺少面".into()))?;
                            face_corner_repl.insert((f_in, v), vec![(v, 0.0, 0.0)]);
                        }
                        sector_kinds.push(SectorKind::MultiWithCenter(v_start));
                    }
                }
            }

            // 特判 k == 2 且两侧均为 Shared（平滑边链/闭环）：两条倒角边共用同一条反向轮廓，无需角面
            if k == 2 && matches!(sector_kinds[0], SectorKind::Shared) && matches!(sector_kinds[1], SectorKind::Shared) {
                let p0 = work.vert(r_right[0])?.pos;
                let p1 = work.vert(r_left[0])?.pos;
                let mut prof0 = Vec::with_capacity(segs + 1);
                prof0.push(r_right[0]);
                for s_i in 1..segs {
                    let t = s_i as f32 / segs as f32;
                    let qv = work.add_vertex_colored(quad_bezier(p0, v_pos, p1, t), v_col);
                    new_verts.push(qv);
                    prof0.push(qv);
                }
                prof0.push(r_left[0]);
                let mut prof1 = prof0.clone();
                prof1.reverse();
                profiles.insert(umb[b_idx[0]], prof0);
                profiles.insert(umb[b_idx[1]], prof1);
                continue;
            }

            // 为每条倒角边生成 profile[m] = [R_right(b_m), Q_1, ..., Q_{s-1}, R_left(b_m)]
            let mut local_profs: Vec<Vec<VertId>> = Vec::with_capacity(k);
            for m in 0..k {
                let p0 = work.vert(r_right[m])?.pos;
                let p1 = work.vert(r_left[m])?.pos;
                let mut prof = Vec::with_capacity(segs + 1);
                prof.push(r_right[m]);
                for s_i in 1..segs {
                    let t = s_i as f32 / segs as f32;
                    let qv = work.add_vertex_colored(quad_bezier(p0, v_pos, p1, t), v_col);
                    new_verts.push(qv);
                    prof.push(qv);
                }
                prof.push(r_left[m]);
                profiles.insert(umb[b_idx[m]], prof.clone());
                local_profs.push(prof);
            }

            // k == 1 且 r == 2：将整条轮廓直接并入端面 f_mid，无角面
            if k == 1 && matches!(sector_kinds[0], SectorKind::SingleBridge(_)) {
                let bi = b_idx[0];
                let h_u1 = umb[(bi + 1) % d];
                let h_u2 = umb[(bi + 2) % d];
                let f_mid = self.he(h_u1)?.face.ok_or_else(|| EditError::InvalidTopology("缺少端面".into()))?;
                let (_, t_start) = slide_along_half_edge(self, h_u1, width)?;
                let (_, t_end) = slide_along_half_edge(self, h_u2, width)?;
                let prof = &local_profs[0];
                let repl: Vec<(VertId, f32, f32)> = prof
                    .iter()
                    .enumerate()
                    .map(|(idx, &vid)| {
                        let frac = idx as f32 / segs as f32;
                        (vid, t_start * frac, t_end * (1.0 - frac))
                    })
                    .collect();
                face_corner_repl.insert((f_mid, v), repl);
                continue;
            }

            // 拼接角面边界环 H(v)
            let mut ring: Vec<VertId> = Vec::new();
            for m in 0..k {
                // 加入 prof[m][0..segs]（最后一个元素由下一段或扇区衔接）
                for &vid in &local_profs[m][..segs] {
                    ring.push(vid);
                }
                match sector_kinds[m] {
                    SectorKind::Shared => {}
                    SectorKind::SingleBridge(v_start) => ring.push(v_start),
                    SectorKind::MultiWithCenter(v_start) => {
                        ring.push(v_start);
                        ring.push(v);
                    }
                }
            }

            let mat_slot = self.he(umb[b_idx[0]])?.face.and_then(|f| self.face_mat_slot(f)).unwrap_or(0);
            let corner_uv = self.he(umb[b_idx[0]])?.uv;

            if k == 1 && matches!(sector_kinds[0], SectorKind::MultiWithCenter(_)) {
                // 单倒角边遇到 r >= 3 顶点：以原顶点 v 为扇心，扇形连接 prof[0]
                if segs == 1 {
                    corner_fills.push((CornerFill::Polygon(ring), mat_slot, corner_uv));
                } else {
                    corner_fills.push((CornerFill::Fan { apex: v, ring: local_profs[0].clone() }, mat_slot, corner_uv));
                }
            } else if segs == 1 {
                corner_fills.push((CornerFill::Polygon(ring), mat_slot, corner_uv));
            } else if segs == 2 && sector_kinds.iter().all(|sk| matches!(sk, SectorKind::Shared)) && k >= 3 {
                // 经典 2 段圆角：加中心顶点生成 k 个纯四边形
                let mut sum = Vec3::ZERO;
                for &rv in &ring {
                    sum += work.vert(rv)?.pos;
                }
                let avg = sum / ring.len() as f32;
                let apex_pos = avg.lerp(v_pos, 0.35);
                let apex = work.add_vertex_colored(apex_pos, v_col);
                new_verts.push(apex);
                corner_fills.push((CornerFill::Quads { apex, ring, spokes: k }, mat_slot, corner_uv));
            } else {
                // 多段圆角：生成平滑球面化圆角顶点并扇形封口
                let mut sum = Vec3::ZERO;
                for &rv in &ring {
                    sum += work.vert(rv)?.pos;
                }
                let avg = sum / ring.len() as f32;
                let apex_pos = avg.lerp(v_pos, 0.32);
                let apex = work.add_vertex_colored(apex_pos, v_col);
                new_verts.push(apex);
                corner_fills.push((CornerFill::Fan { apex, ring }, mat_slot, corner_uv));
            }
        }

        // 2. 在工作副本上移除所有受影响的既有面并重建收缩后的面
        struct RebuiltFace {
            corners: Vec<(VertId, [f32; 2])>,
            mat_slot: u32,
        }
        let mut rebuilt_faces: Vec<RebuiltFace> = Vec::with_capacity(affected_faces.len());
        let mut freed_edges: HashSet<EdgeId> = HashSet::new();

        for &f in &affected_faces {
            let hes = self.face_half_edges(f)?;
            let n = hes.len();
            let mat_slot = self.face_rec(f)?.mat_slot;
            let mut new_corners: Vec<(VertId, [f32; 2])> = Vec::with_capacity(n + 4);
            for i in 0..n {
                let h = hes[i];
                let h_prev = hes[(i + n - 1) % n];
                let h_next = hes[(i + 1) % n];
                let v = self.he(h)?.origin;
                let uv_v = self.he(h)?.uv;
                let uv_prev = self.he(h_prev)?.uv;
                let uv_next = self.he(h_next)?.uv;

                if let Some(repl) = face_corner_repl.get(&(f, v)) {
                    for &(nv, w_out, w_in) in repl {
                        let uv = [
                            uv_v[0] + (uv_next[0] - uv_v[0]) * w_out + (uv_prev[0] - uv_v[0]) * w_in,
                            uv_v[1] + (uv_next[1] - uv_v[1]) * w_out + (uv_prev[1] - uv_v[1]) * w_in,
                        ];
                        new_corners.push((nv, uv));
                    }
                } else {
                    new_corners.push((v, uv_v));
                }
            }
            rebuilt_faces.push(RebuiltFace { corners: new_corners, mat_slot });
        }

        // 记录每条选中倒角边的两端 UV 与材质槽（必须在移除旧面前读取）
        struct StripSpec {
            prof_u: Vec<VertId>,
            prof_w: Vec<VertId>,
            uv_u_left: [f32; 2],
            uv_w_left: [f32; 2],
            uv_u_right: [f32; 2],
            uv_w_right: [f32; 2],
            mat_slot: u32,
        }
        let mut strips: Vec<StripSpec> = Vec::with_capacity(unique_edges.len());
        for &e in &unique_edges {
            let [h0, h1] = self.edge_half_edges(e)?;
            let r0 = self.he(h0)?;
            let r1 = self.he(h1)?;
            let prof_u = profiles.get(&h0).ok_or_else(|| EditError::InvalidTopology("缺少倒角轮廓".into()))?.clone();
            let prof_w = profiles.get(&h1).ok_or_else(|| EditError::InvalidTopology("缺少倒角轮廓".into()))?.clone();
            let uv_u_left = r0.uv;
            let uv_w_left = self.he(r0.next)?.uv;
            let uv_w_right = r1.uv;
            let uv_u_right = self.he(r1.next)?.uv;
            let mat_slot = r0.face.and_then(|f| self.face_mat_slot(f)).unwrap_or(0);
            strips.push(StripSpec { prof_u, prof_w, uv_u_left, uv_w_left, uv_u_right, uv_w_right, mat_slot });
        }

        // 删除旧面并清理悬空边
        for &f in &affected_faces {
            for e in work.remove_face_raw(f)? {
                freed_edges.insert(e);
            }
        }
        for e in freed_edges {
            work.remove_free_edge_raw(e);
        }

        // 重建所有收缩后的原面
        for rf in rebuilt_faces {
            work.add_face_raw(&rf.corners, rf.mat_slot)?;
        }

        // 3. 构建每条倒角边的 s 个条带四边形
        // h0 从 u 指向 w：prof_u 从 R_right(h0) 到 R_left(h0)，prof_w 从 R_right(h1) 到 R_left(h1)；
        // 注意 R_right(h0) 与 R_left(h1) 位于同一侧（f_right），R_left(h0) 与 R_right(h1) 位于同一侧（f_left）
        let mut strip_faces = Vec::with_capacity(strips.len() * segs);
        for st in &strips {
            for j in 0..segs {
                let t0 = j as f32 / segs as f32;
                let t1 = (j + 1) as f32 / segs as f32;
                let u_a = st.prof_u[j];
                let u_b = st.prof_u[j + 1];
                let w_a = st.prof_w[segs - j];
                let w_b = st.prof_w[segs - j - 1];
                let uv_ua = lerp_uv(st.uv_u_right, st.uv_u_left, t0);
                let uv_ub = lerp_uv(st.uv_u_right, st.uv_u_left, t1);
                let uv_wa = lerp_uv(st.uv_w_right, st.uv_w_left, t0);
                let uv_wb = lerp_uv(st.uv_w_right, st.uv_w_left, t1);
                // 绕序 [u_a, w_a, w_b, u_b]：
                // j=0 时底边 u_a -> w_a 与右侧面 w_a -> u_a 相反；
                // j=segs-1 时顶边 w_b -> u_b 与左侧面 u_b -> w_b 相反；
                // u 端横边 u_b -> u_a 与角面环 u_a -> u_b 相反！
                let quad = [(u_a, uv_ua), (w_a, uv_wa), (w_b, uv_wb), (u_b, uv_ub)];
                strip_faces.push(work.add_face_raw(&quad, st.mat_slot)?);
            }
        }

        // 4. 填充多边交汇角面
        let mut corner_faces = Vec::new();
        for (fill, mat_slot, uv) in corner_fills {
            match fill {
                CornerFill::Polygon(ring) => {
                    let corners: Vec<(VertId, [f32; 2])> = ring.into_iter().map(|vid| (vid, uv)).collect();
                    corner_faces.push(work.add_face_raw(&corners, mat_slot)?);
                }
                CornerFill::Quads { apex, ring, spokes } => {
                    // ring 长度为 2 * spokes：偶数下标为角点 C_m，奇数下标为弧中点 M_m
                    let len = ring.len();
                    for m in 0..spokes {
                        let m_prev = ring[(2 * m + len - 1) % len];
                        let c_curr = ring[2 * m];
                        let m_curr = ring[(2 * m + 1) % len];
                        let quad = [(apex, uv), (m_prev, uv), (c_curr, uv), (m_curr, uv)];
                        corner_faces.push(work.add_face_raw(&quad, mat_slot)?);
                    }
                }
                CornerFill::Fan { apex, ring } => {
                    let closed = ring.len() >= 3 && !kept_old_verts.contains(&apex);
                    let count = if closed { ring.len() } else { ring.len().saturating_sub(1) };
                    for i in 0..count {
                        let a = ring[i];
                        let b = ring[(i + 1) % ring.len()];
                        if a == apex || b == apex || a == b {
                            continue;
                        }
                        let tri = [(apex, uv), (a, uv), (b, uv)];
                        corner_faces.push(work.add_face_raw(&tri, mat_slot)?);
                    }
                }
            }
        }

        // 5. 清理已不再被任何面引用的原倒角顶点并重连边界
        work.relink_boundaries();
        for &v in &touched_verts_order {
            if !kept_old_verts.contains(&v) && work.vert(v).is_ok_and(|vr| vr.half_edge.is_none()) {
                work.remove_isolated_vert_raw(v);
            }
        }
        work.validate_invariants().map_err(EditError::InvalidTopology)?;
        work.bump_revision();
        *self = work;
        Ok(BevelResult { vertices: new_verts, strip_faces, corner_faces })
    }
}
