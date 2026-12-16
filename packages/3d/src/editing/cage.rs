//! 编辑层按槽位增量更新。基础点线缓冲只在拓扑变化时重建，选中的元素由高亮层单独绘制。

use std::collections::BTreeSet;

use crate::{LineSet, MeshData, PointSet, Vertex3D, Vec3};
use super::convert::{newell_normal, triangulate_polygon_3d};
use super::{EdgeId, EditMesh, ElementSelection, FaceMap, VertId};

#[derive(Default)]
pub(crate) struct CageSlots {
    edges: Vec<u32>,
    points: Vec<u32>,
    highlighted: BTreeSet<EdgeId>,
}

#[derive(Default)]
pub(crate) struct CageChanges {
    pub(crate) base: Option<(LineSet, PointSet)>,
    pub(crate) lines: LineSet,
    pub(crate) points: PointSet,
    pub(crate) writes: Vec<CageWrite>,
}

pub(crate) enum CageWrite {
    Mask { edge: bool, slot: u32, visible: bool },
    Edge { slot: u32, start: Vec3, end: Vec3 },
    Point { slot: u32, position: Vec3, spacing: f32 },
}

impl CageSlots {
    pub(crate) fn update(&mut self, mesh: &EditMesh, old: Option<&ElementSelection>, selection: &ElementSelection, moved: &BTreeSet<VertId>) -> CageChanges {
        let mut changed = CageChanges::default();
        let mut highlighted = selection.edges.clone();
        for &face in &selection.faces {
            if let Ok(edges) = mesh.face_edges(face) {
                highlighted.extend(edges);
            }
        }
        let white = [1.0; 4];
        for &e in &highlighted {
            if let Ok([a, b]) = mesh.edge_vertices(e)
                && let (Some(a), Some(b)) = (mesh.vertex_position(a), mesh.vertex_position(b))
            {
                changed.lines.push_segment(a, b, white);
            }
        }
        for &v in &selection.vertices {
            if let Some(p) = mesh.vertex_position(v) {
                changed.points.push(p, white);
            }
        }

        if let Some(old) = old {
            for &e in self.highlighted.symmetric_difference(&highlighted) {
                if mesh.contains_edge(e) {
                    changed.writes.push(CageWrite::Mask { edge: true, slot: self.edges[e.index() as usize], visible: !highlighted.contains(&e) });
                }
            }
            for &v in old.vertices.symmetric_difference(&selection.vertices) {
                if mesh.contains_vertex(v) {
                    changed.writes.push(CageWrite::Mask { edge: false, slot: self.points[v.index() as usize], visible: !selection.vertices.contains(&v) });
                }
            }
        }
        if old.is_some() && !moved.is_empty() {
            self.update_positions(mesh, moved, &mut changed.writes);
        }
        self.highlighted = highlighted;
        // 大选区整批切换时避免数十万次单独的队列写入。
        if old.is_none() || changed.writes.len() > 4096 {
            changed.writes.clear();
            changed.base = Some(self.base(mesh, &selection.vertices));
        }
        changed
    }

    fn update_positions(&self, mesh: &EditMesh, moved: &BTreeSet<VertId>, writes: &mut Vec<CageWrite>) {
        let mut points = moved.clone();
        let mut edges = BTreeSet::new();
        for &v in moved {
            if let Ok(incident) = mesh.vertex_edges(v) {
                edges.extend(incident);
            }
        }
        for edge in edges {
            let Ok([a, b]) = mesh.edge_vertices(edge) else { continue };
            points.extend([a, b]);
            if let (Some(start), Some(end)) = (mesh.vertex_position(a), mesh.vertex_position(b)) {
                writes.push(CageWrite::Edge { slot: self.edges[edge.index() as usize], start, end });
            }
        }
        for v in points {
            let Some(position) = mesh.vertex_position(v) else { continue };
            let mut spacing = f32::INFINITY;
            for edge in mesh.vertex_edges(v).unwrap_or_default() {
                if let Ok([a, b]) = mesh.edge_vertices(edge)
                    && let Some(p) = mesh.vertex_position(if a == v { b } else { a })
                {
                    spacing = spacing.min(position.distance(p));
                }
            }
            let spacing = if spacing.is_finite() { spacing } else { -1.0 };
            writes.push(CageWrite::Point { slot: self.points[v.index() as usize], position, spacing });
        }
    }

    fn base(&mut self, mesh: &EditMesh, selected: &BTreeSet<VertId>) -> (LineSet, PointSet) {
        let mut edges = LineSet::new();
        let mut vertices = PointSet::new();
        self.edges.resize(mesh.edges.slots.len(), 0);
        self.points.resize(mesh.verts.slots.len(), 0);
        let mut shortest = vec![f32::INFINITY; mesh.verts.slots.len()];
        for e in mesh.edge_ids() {
            let Ok([u, v]) = mesh.edge_vertices(e) else { continue };
            let (Some(pa), Some(pb)) = (mesh.vertex_position(u), mesh.vertex_position(v)) else { continue };
            let len = pa.distance(pb);
            for id in [u, v] {
                let s = &mut shortest[id.index() as usize];
                *s = s.min(len);
            }
            self.edges[e.index() as usize] = edges.segments.len() as u32;
            let visible = if self.highlighted.contains(&e) { 0.0 } else { 1.0 };
            edges.push_segment(pa, pb, [1.0, 1.0, 1.0, visible]);
        }
        for v in mesh.vertex_ids() {
            let Some(p) = mesh.vertex_position(v) else { continue };
            self.points[v.index() as usize] = vertices.positions.len() as u32;
            let visible = if selected.contains(&v) { 0.0 } else { 1.0 };
            let spacing = shortest[v.index() as usize];
            vertices.push(p, [if spacing.is_finite() { spacing } else { -1.0 }, 1.0, 1.0, visible]);
        }
        (edges, vertices)
    }
}

pub(crate) fn face_fill(mesh: &EditMesh, selection: &ElementSelection, data: &MeshData, surface: Option<&FaceMap>) -> Option<MeshData> {
    // 选中面三角化填充：沿面法线按相对包围盒尺寸做极小外偏，避免与原实体表面抢深度闪烁
    if selection.faces.is_empty() {
        None
    } else {
        let bounds = data.bounds;
        let diag = if bounds.is_empty() { 1.0 } else { (bounds.max - bounds.min).length().max(1e-3) };
        let offset_eps = (diag * 1.2e-3).clamp(3e-4, 0.02);
        let mut verts = Vec::new();
        let mut indices = Vec::new();
        for &f in &selection.faces {
            if let Some(map) = surface {
                for i in map.triangles(f) {
                    let tri = super::FaceMap::triangle(data, i);
                    let n = (tri[1] - tri[0]).cross(tri[2] - tri[0]).normalize_or_zero();
                    for p in tri {
                        indices.push(verts.len() as u32);
                        verts.push(Vertex3D::new((p + n * offset_eps).to_array(), n.to_array(), [0.0; 2]));
                    }
                }
                continue;
            }
            let Ok(fverts) = mesh.face_vertices(f) else { continue };
            if fverts.len() < 3 {
                continue;
            }
            let mut pts = Vec::with_capacity(fverts.len());
            for v in fverts {
                if let Some(p) = mesh.vertex_position(v) {
                    pts.push(p);
                }
            }
            if pts.len() < 3 {
                continue;
            }
            let n = newell_normal(&pts).normalize_or_zero();
            let normal = if n.length_squared() > 0.5 { n } else { Vec3::Y };
            let tris = triangulate_polygon_3d(&pts, normal);
            let base = verts.len() as u32;
            for p in &pts {
                let shifted = *p + normal * offset_eps;
                verts.push(Vertex3D::new(shifted.to_array(), normal.to_array(), [0.0, 0.0]));
            }
            for tri in tris {
                indices.extend_from_slice(&[base + tri[0] as u32, base + tri[1] as u32, base + tri[2] as u32]);
            }
        }
        if indices.is_empty() {
            None
        } else {
            Some(MeshData::new(verts, indices))
        }
    }
}
