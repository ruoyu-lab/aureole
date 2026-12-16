//! 在索引拓扑内折叠边。每轮只同时处理互不接触的单环邻域。
//! 保留原始顶点属性，锁定边界、非流形边和锐边，不把接缝两侧的同位置顶点合并。

use super::build::Face;
use crate::{Vec3, Vertex3D};
use std::collections::{HashMap, HashSet};

struct Edge {
    count: u32,
    orientation: i32,
    normal: Vec3,
    sharp: bool,
}

pub(super) fn reduce(faces: &mut Vec<Face>, vertices: &[Vertex3D], max: usize) -> f32 {
    let target = max.min(faces.len().div_ceil(2)).max(1);
    let pos = |v: u32| Vec3::from(vertices[v as usize].position);
    let normal = |f: Face| (pos(f[1]) - pos(f[0])).cross(pos(f[2]) - pos(f[0])).normalize_or_zero();
    let mut error = 0.0_f32;
    let mut accumulated = HashMap::<u32, f32>::new();
    for _ in 0..16 {
        if faces.len() <= target + 1 {
            break;
        }
        let mut ring: HashMap<u32, Vec<usize>> = HashMap::new();
        let mut edges = HashMap::new();
        let normals: Vec<_> = faces.iter().copied().map(normal).collect();
        for (i, &f) in faces.iter().enumerate() {
            let n = normals[i];
            for j in 0..3 {
                let (a, b) = (f[j], f[(j + 1) % 3]);
                ring.entry(a).or_default().push(i);
                let e = edges.entry((a.min(b), a.max(b))).or_insert(Edge {
                    count: 0,
                    orientation: 0,
                    normal: n,
                    sharp: false,
                });
                e.count += 1;
                e.orientation += if a < b { 1 } else { -1 };
                e.sharp |= e.normal.dot(n) < 0.65;
            }
        }
        let mut locked = HashSet::new();
        for (&(a, b), e) in &edges {
            if e.count != 2 || e.orientation != 0 || e.sharp {
                locked.extend([a, b]);
            }
        }
        let mut candidates = Vec::new();
        for &(a, b) in edges.keys() {
            for (from, to) in [(a, b), (b, a)] {
                if locked.contains(&from) || ring[&from].len() > 48 || ring[&to].len() > 48 {
                    continue;
                }
                let d = pos(to) - pos(from);
                // 点到所有相邻三角平面的平方距离，平坦区域用边长破同分。
                let q = ring[&from].iter().map(|&i| normals[i].dot(d).powi(2)).sum::<f32>();
                candidates.push((q + d.length_squared() * 0.001, from, to));
            }
        }
        candidates.sort_unstable_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)).then(a.2.cmp(&b.2)));
        let mut collapse = HashMap::new();
        let mut taken = HashSet::new();
        for (_, from, to) in candidates {
            if taken.contains(&from) || taken.contains(&to) {
                continue;
            }
            let src = &ring[&from];
            let dst = &ring[&to];
            // 公共邻点须恰为此边的两个对顶点，同时排除四面体折成双面重合三角形。
            let mut opposite = Vec::new();
            for &i in src {
                if faces[i].contains(&to) {
                    opposite.extend(faces[i].into_iter().filter(|&v| v != from && v != to));
                }
            }
            if opposite.len() != 2 || opposite[0] == opposite[1] {
                continue;
            }
            if src.iter().any(|&i| {
                let f = faces[i];
                if f.contains(&to) {
                    return false;
                }
                let new = f.map(|v| if v == from { to } else { v });
                normals[i].dot(normal(new)) < 0.35
                    || f.iter()
                        .any(|&v| v != from && !opposite.contains(&v) && dst.iter().any(|&j| faces[j].contains(&v)))
                    || dst.iter().any(|&j| new.iter().all(|v| faces[j].contains(v)))
            }) {
                continue;
            }
            // 沿同一条折叠链累计法向偏差。互不相交的操作取最大值，平面保留少量切向代价。
            let d = pos(to) - pos(from);
            let displacement = src.iter().map(|&i| normals[i].dot(d).abs()).fold(d.length() * 0.005, f32::max);
            let propagated = accumulated.get(&from).copied().unwrap_or_default() + displacement;
            let e = accumulated.entry(to).or_default();
            *e = e.max(propagated);
            error = error.max(*e);
            collapse.insert(from, to);
            for &i in src.iter().chain(dst) {
                taken.extend(faces[i]);
            }
            if faces.len() <= target + collapse.len() * 2 + 1 {
                break;
            }
        }
        if collapse.is_empty() {
            break;
        }
        faces.retain_mut(|f| {
            for v in f.iter_mut() {
                if let Some(&u) = collapse.get(v) {
                    *v = u;
                }
            }
            f[0] != f[1] && f[1] != f[2] && f[2] != f[0]
        });
    }
    error
}
