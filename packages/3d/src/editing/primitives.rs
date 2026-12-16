//! 半边网格拓扑不变量校验（[`EditMesh::validate_invariants`]）与保留多边形拓扑的基础几何体构造器。

use std::f32::consts::TAU;

use crate::math::Vec3;

use super::mesh::{EdgeId, EditMesh, FaceId, HalfEdgeId, HalfEdgeMarks, VertId, edge_key};

impl EditMesh {
    /// 全面校验半边网格的所有拓扑不变量（无悬空引用、对边对称、`next`/`prev` 成环、面归属一致、无重边）。
    ///
    /// 返回 `Ok(())` 表示所有不变量完全满足，否则返回具体的违例说明。
    pub fn validate_invariants(&self) -> Result<(), String> {
        if self.half_edges.len != self.edges.len * 2 {
            return Err(format!("半边数({}) != 2 * 边数({})", self.half_edges.len, self.edges.len));
        }

        // 1. 检查边与 edge_map 一一对应
        if self.edge_map.len() != self.edges.len {
            return Err(format!("edge_map 条目数({}) != 边数({})", self.edge_map.len(), self.edges.len));
        }
        for (ei, eg, er) in self.edges.iter() {
            let e = EdgeId::from_raw(ei, eg);
            let hr = self.half_edges.get(er.half_edge.index, er.half_edge.epoch).ok_or_else(|| format!("边 {e:?} 指向无效半边"))?;
            if hr.edge != e {
                return Err(format!("边 {e:?} 的代表半边反向归属为 {:?}", hr.edge));
            }
            let tr = self.half_edges.get(hr.twin.index, hr.twin.epoch).ok_or_else(|| format!("边 {e:?} 对边无效"))?;
            let key = edge_key(hr.origin, tr.origin);
            if self.edge_map.get(&key) != Some(&e) {
                return Err(format!("边 {e:?} 未正确登记在 edge_map[{key:?}] 中"));
            }
        }

        // 2. 检查所有半边不变量
        // 按顶点槽位计数、打记号，不用哈希表（十万级面上校验原先比细分本身还慢）
        let mut outgoing_counts = vec![0usize; self.verts.slots.len()];
        let mut face_he_total = 0usize;
        let max_cycle = self.half_edges.len.max(1);
        for (hi, hg, hr) in self.half_edges.iter() {
            let h = HalfEdgeId::from_raw(hi, hg);
            if !self.contains_vertex(hr.origin) {
                return Err(format!("半边 {h:?} 起点 {:?} 已失效", hr.origin));
            }
            outgoing_counts[hr.origin.index as usize] += 1;

            if hr.twin == h {
                return Err(format!("半边 {h:?} 的对边是自己"));
            }
            let tr = self.half_edges.get(hr.twin.index, hr.twin.epoch).ok_or_else(|| format!("半边 {h:?} 对边 {:?} 已失效", hr.twin))?;
            if tr.twin != h {
                return Err(format!("半边 {h:?} 的对边的对边不是自己（实际 {:?}）", tr.twin));
            }
            if hr.origin == tr.origin {
                return Err(format!("半边 {h:?} 出现自环（起终点相同 {:?}）", hr.origin));
            }
            if hr.edge != tr.edge || !self.contains_edge(hr.edge) {
                return Err(format!("半边 {h:?} 与对边所属边不一致或失效"));
            }

            let nr = self.half_edges.get(hr.next.index, hr.next.epoch).ok_or_else(|| format!("半边 {h:?} next {:?} 已失效", hr.next))?;
            let pr = self.half_edges.get(hr.prev.index, hr.prev.epoch).ok_or_else(|| format!("半边 {h:?} prev {:?} 已失效", hr.prev))?;
            if nr.prev != h {
                return Err(format!("半边 {h:?} 的 next.prev 不是自己"));
            }
            if pr.next != h {
                return Err(format!("半边 {h:?} 的 prev.next 不是自己"));
            }
            if nr.origin != tr.origin {
                return Err(format!("半边 {h:?} 的 next.origin({:?}) != twin.origin({:?})", nr.origin, tr.origin));
            }
            if let Some(f) = hr.face {
                if !self.contains_face(f) {
                    return Err(format!("半边 {h:?} 指向已失效的面 {f:?}"));
                }
                if nr.face != Some(f) {
                    return Err(format!("面内半边 {h:?} 与 next 所在面不一致"));
                }
                face_he_total += 1;
            } else if nr.face.is_some() {
                return Err(format!("边界半边 {h:?} 的 next 指向了面 {:?}", nr.face));
            }

            // 验证 next 成有限环
            let mut cur = hr.next;
            let mut steps = 1usize;
            while cur != h {
                cur = self.half_edges.get(cur.index, cur.epoch).ok_or_else(|| format!("半边 {h:?} 环断裂"))?.next;
                steps += 1;
                if steps > max_cycle {
                    return Err(format!("半边 {h:?} 的 next 链未能成环"));
                }
            }
        }

        // 3. 检查所有面环
        let mut visited_face_hes = 0usize;
        // 面环上的顶点记号：第几个面就记几（从 1 起），同一面里再遇到就是重复顶点
        let mut vert_stamp = vec![0u32; self.verts.slots.len()];
        for (round, (fi, fg, fr)) in self.faces.iter().enumerate() {
            let f = FaceId::from_raw(fi, fg);
            let round = round as u32 + 1;
            let start = fr.half_edge;
            let mut cur = start;
            let mut count = 0usize;
            loop {
                let hr = self.half_edges.get(cur.index, cur.epoch).ok_or_else(|| format!("面 {f:?} 半边 {cur:?} 无效"))?;
                if hr.face != Some(f) {
                    return Err(format!("面 {f:?} 环上的半边 {cur:?} 指向了 {:?}", hr.face));
                }
                let stamp = &mut vert_stamp[hr.origin.index as usize];
                if *stamp == round {
                    return Err(format!("面 {f:?} 环上出现重复顶点 {:?}", hr.origin));
                }
                *stamp = round;
                count += 1;
                visited_face_hes += 1;
                if count > max_cycle {
                    return Err(format!("面 {f:?} 半边环未闭合"));
                }
                cur = hr.next;
                if cur == start {
                    break;
                }
            }
            if count < 3 {
                return Err(format!("面 {f:?} 顶点数不足 3（实际 {count}）"));
            }
        }
        if visited_face_hes != face_he_total {
            return Err(format!("面环遍历半边总数({visited_face_hes}) != 带面半边总数({face_he_total})"));
        }

        // 4. 检查所有顶点的代表半边与伞形覆盖完整性
        let mut visited = HalfEdgeMarks::new(self);
        for (vi, vg, vr) in self.verts.iter() {
            let v = VertId::from_raw(vi, vg);
            let expected = outgoing_counts[vi as usize];
            match vr.half_edge {
                None => {
                    if expected != 0 {
                        return Err(format!("顶点 {v:?} 有 {expected} 条出发半边但 half_edge 为 None"));
                    }
                }
                Some(h0) => {
                    let hr = self.half_edges.get(h0.index, h0.epoch).ok_or_else(|| format!("顶点 {v:?} 指向无效半边"))?;
                    if hr.origin != v {
                        return Err(format!("顶点 {v:?} 的代表半边起点不是自己"));
                    }
                    visited.begin();
                    self.mark_umbrella(h0, &mut visited);
                    if let Some(extras) = self.extra_umbrellas.get(&v) {
                        for &eh in extras {
                            let ehr = self.half_edges.get(eh.index, eh.epoch).ok_or_else(|| format!("顶点 {v:?} 额外伞形指向无效半边"))?;
                            if ehr.origin != v {
                                return Err(format!("顶点 {v:?} 额外伞形起点不匹配"));
                            }
                            self.mark_umbrella(eh, &mut visited);
                        }
                    }
                    if visited.len() != expected {
                        return Err(format!("顶点 {v:?} 伞形覆盖了 {} 条半边，实际应为 {expected}", visited.len()));
                    }
                }
            }
        }

        Ok(())
    }

    /// 生成边长为 `size` 的六面四边形立方体（8 顶点、12 边、6 四边形面，带完整面角 UV）
    pub fn cube(size: f32) -> Self {
        let h = size * 0.5;
        let mut m = Self::new();
        let coords = [
            Vec3::new(-h, -h, h),
            Vec3::new(h, -h, h),
            Vec3::new(h, h, h),
            Vec3::new(-h, h, h),
            Vec3::new(-h, -h, -h),
            Vec3::new(h, -h, -h),
            Vec3::new(h, h, -h),
            Vec3::new(-h, h, -h),
        ];
        let v: Vec<VertId> = coords.into_iter().map(|p| m.add_vertex(p)).collect();
        let uv = [[0.0, 1.0], [1.0, 1.0], [1.0, 0.0], [0.0, 0.0]];
        let quads = [
            [0, 1, 2, 3], // +Z
            [5, 4, 7, 6], // -Z
            [3, 2, 6, 7], // +Y
            [4, 5, 1, 0], // -Y
            [1, 5, 6, 2], // +X
            [4, 0, 3, 7], // -X
        ];
        for q in quads {
            let corners = [(v[q[0]], uv[0]), (v[q[1]], uv[1]), (v[q[2]], uv[2]), (v[q[3]], uv[3])];
            let _ = m.add_face_raw(&corners, 0);
        }
        m.relink_boundaries();
        m.bump_revision();
        m
    }

    /// 生成位于 XZ 平面、法线朝向 `+Y` 的四边形平面网格（`subdivisions_x × subdivisions_z` 个四边形）
    pub fn plane(width: f32, depth: f32, subdivisions_x: u32, subdivisions_z: u32) -> Self {
        let sx = subdivisions_x.max(1);
        let sz = subdivisions_z.max(1);
        let mut m = Self::new();
        let mut grid = Vec::with_capacity(((sz + 1) * (sx + 1)) as usize);
        let mut uvs = Vec::with_capacity(((sz + 1) * (sx + 1)) as usize);
        for iz in 0..=sz {
            let vz = iz as f32 / sz as f32;
            let pz = (vz - 0.5) * depth;
            for ix in 0..=sx {
                let vx = ix as f32 / sx as f32;
                let px = (vx - 0.5) * width;
                grid.push(m.add_vertex(Vec3::new(px, 0.0, pz)));
                uvs.push([vx, vz]);
            }
        }
        let stride = (sx + 1) as usize;
        for iz in 0..sz as usize {
            for ix in 0..sx as usize {
                let a = iz * stride + ix;
                let b = a + 1;
                let c = a + stride;
                let d = c + 1;
                let corners = [(grid[a], uvs[a]), (grid[c], uvs[c]), (grid[d], uvs[d]), (grid[b], uvs[b])];
                let _ = m.add_face_raw(&corners, 0);
            }
        }
        m.relink_boundaries();
        m.bump_revision();
        m
    }

    /// 生成四边形侧面 + 多边形顶底盖的闭合圆柱体（`segments >= 3`）
    pub fn cylinder(radius: f32, height: f32, segments: u32) -> Self {
        let segs = segments.max(3) as usize;
        let hh = height * 0.5;
        let mut m = Self::new();
        let mut bot = Vec::with_capacity(segs);
        let mut top = Vec::with_capacity(segs);
        for i in 0..segs {
            let theta = (i as f32 / segs as f32) * TAU;
            let (st, ct) = theta.sin_cos();
            bot.push(m.add_vertex(Vec3::new(radius * ct, -hh, radius * st)));
            top.push(m.add_vertex(Vec3::new(radius * ct, hh, radius * st)));
        }
        for i in 0..segs {
            let next = (i + 1) % segs;
            let u0 = i as f32 / segs as f32;
            let u1 = (i + 1) as f32 / segs as f32;
            let corners = [(bot[i], [u0, 1.0]), (top[i], [u0, 0.0]), (top[next], [u1, 0.0]), (bot[next], [u1, 1.0])];
            let _ = m.add_face_raw(&corners, 0);
        }
        let top_cap: Vec<(VertId, [f32; 2])> = (0..segs)
            .rev()
            .map(|i| {
                let theta = (i as f32 / segs as f32) * TAU;
                let (st, ct) = theta.sin_cos();
                (top[i], [ct * 0.5 + 0.5, st * 0.5 + 0.5])
            })
            .collect();
        let _ = m.add_face_raw(&top_cap, 0);
        let bot_cap: Vec<(VertId, [f32; 2])> = (0..segs)
            .map(|i| {
                let theta = (i as f32 / segs as f32) * TAU;
                let (st, ct) = theta.sin_cos();
                (bot[i], [ct * 0.5 + 0.5, st * 0.5 + 0.5])
            })
            .collect();
        let _ = m.add_face_raw(&bot_cap, 0);
        m.relink_boundaries();
        m.bump_revision();
        m
    }
}
