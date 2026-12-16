//! 固定拓扑的局部位移。只转换受影响法线依赖的两圈面，复用完整转换器的三角化、接缝和切线规则。

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::Arc;

use crate::scene::Change;
use crate::geometry::compute_bounds;
use crate::history::SceneOp;
use crate::math::Aabb;
use crate::scene::MeshRecord;
use crate::{MeshData, MeshId, Scene3D, Vec3, Vertex3D};
use super::{EditError, EditMesh, EditSource, VertId, mesh::is_finite_vec3};

const BLOCK: usize = 256;

#[derive(Default)]
pub(crate) struct Deformation {
    bounds: Vec<Aabb>,
    recent: VecDeque<(u64, Vec<VertId>)>,
    refit: crate::picking::Refit,
    edit_refit: crate::picking::Refit,
}

impl Deformation {
    pub(crate) fn since(&self, previous: u64, current: u64) -> Option<BTreeSet<VertId>> {
        if previous == current {
            return Some(BTreeSet::new());
        }
        if self.recent.front()?.0 > previous + 1 || self.recent.back()?.0 != current {
            return None;
        }
        Some(self.recent.iter().filter(|(n, _)| *n > previous).flat_map(|(_, ids)| ids.iter().copied()).collect())
    }
}

#[derive(Clone)]
pub(crate) struct VertexPatch {
    controls: Vec<(VertId, Vec3)>,
    rendered: Vec<(u32, Vertex3D)>,
    triangles: Arc<[usize]>,
}

impl VertexPatch {
    pub(crate) fn estimated_bytes(&self) -> usize {
        std::mem::size_of_val(self.controls.as_slice()) + std::mem::size_of_val(self.rendered.as_slice())
            + std::mem::size_of_val(&*self.triangles)
    }

    pub(crate) fn same_region(&self, other: &Self) -> bool {
        self.controls.iter().map(|p| p.0).eq(other.controls.iter().map(|p| p.0))
            && self.rendered.iter().map(|p| p.0).eq(other.rendered.iter().map(|p| p.0))
    }

    pub(crate) fn apply(&self, rec: &mut MeshRecord) {
        let Some(source) = &mut rec.edit_mesh else { return };
        let mesh = Arc::make_mut(&mut source.mesh);
        let mut moved = Vec::with_capacity(self.controls.len());
        for &(id, pos) in &self.controls {
            mesh.vert_mut(id).expect("位移补丁与控制网格拓扑一致").pos = pos;
            moved.push(id);
        }
        mesh.positions_changed(&moved);
        rec.evaluation = 0;
        rec.vertex_seq += 1;
        let cache = &mut rec.deformation;
        cache.recent.push_back((rec.vertex_seq, moved));
        if cache.recent.len() > 16 {
            cache.recent.pop_front();
        }
        if self.rendered.is_empty() {
            return;
        }
        let data = Arc::make_mut(&mut rec.data);
        for &(index, vertex) in &self.rendered {
            data.vertices[index as usize] = vertex;
        }
        if cache.bounds.is_empty() {
            cache.bounds = data.vertices.chunks(BLOCK).map(compute_bounds).collect();
        } else {
            for group in self.rendered.chunk_by(|a, b| a.0 as usize / BLOCK == b.0 as usize / BLOCK) {
                let block = group[0].0 as usize / BLOCK;
                let end = ((block + 1) * BLOCK).min(data.vertices.len());
                cache.bounds[block] = compute_bounds(&data.vertices[block * BLOCK..end]);
            }
        }
        data.bounds = cache.bounds.iter().copied().fold(Aabb::EMPTY, Aabb::union);
        if let Some(tree) = rec.edit_bvh.as_mut().and_then(Arc::get_mut) {
            tree.refit(data, &self.triangles, &mut cache.edit_refit);
        } else {
            rec.edit_bvh = None;
            cache.edit_refit = Default::default();
        }
        if let Some(tree) = rec.bvh.as_mut().and_then(Arc::get_mut) {
            tree.refit(data, &self.triangles, &mut cache.refit);
        } else {
            rec.bvh = None;
            cache.refit = Default::default();
        }
        for group in self.rendered.chunk_by(|a, b| b.0 - a.0 <= 3) {
            let start = group[0].0 as usize;
            let end = group[group.len() - 1].0 as usize;
            let mut bytes = Vec::with_capacity((end - start + 1) * Vertex3D::STRIDE as usize);
            for vertex in &rec.data.vertices[start..=end] {
                vertex.write_bytes(&mut bytes);
            }
            rec.push_write(start, false, bytes);
        }
    }
}

fn prepare(source: &EditSource, data: &MeshData, positions: &BTreeMap<VertId, Vec3>) -> Option<(VertexPatch, VertexPatch)> {
    if source.subdivision.is_some_and(|s| s.viewport > 0) {
        return None;
    }
    let layout = source.layout.as_ref()?;
    if positions.len() > 128 {
        return None;
    }
    let mesh = &source.mesh;
    let mut affected = BTreeSet::new();
    let mut faces = BTreeSet::new();
    let mut triangles = BTreeSet::new();
    for &v in positions.keys() {
        for face in mesh.vertex_faces(v).ok()? {
            triangles.extend(layout.triangles(face));
            affected.extend(mesh.face_vertices(face).ok()?);
        }
    }
    for &v in &affected {
        faces.extend(mesh.vertex_faces(v).ok()?);
        if faces.len() > 256 {
            return None;
        }
    }
    let mut local = EditMesh::new();
    let mut ids = BTreeMap::new();
    let mut original = Vec::new();
    for &f in &faces {
        let mut corners = Vec::new();
        for h in mesh.face_half_edges(f).ok()? {
            let he = mesh.he(h).ok()?;
            let v = mesh.vert(he.origin).ok()?;
            let id = ids.entry(he.origin).or_insert_with(|| {
                original.push(he.origin);
                local.add_vertex_colored(v.pos, v.color)
            });
            corners.push((*id, he.uv));
        }
        local.add_face_raw(&corners, 0).ok()?;
    }
    let mut ends = Vec::new();
    let mut origins = Vec::new();
    let old = local.convert(source.normals, Some(&mut ends), Some(&mut origins));
    for (&id, &pos) in positions {
        if let Some(&v) = ids.get(&id) {
            local.set_vertex_position(v, pos).ok()?;
        }
    }
    let new = local.to_mesh(source.normals);
    // 三角化或平滑分组改变时，原渲染索引不再安全，交给完整转换。
    if old.indices != new.indices || old.vertices.len() != new.vertices.len() {
        return None;
    }
    let mut indices = BTreeMap::new();
    let mut reverse = BTreeMap::new();
    let mut start = 0;
    for (face, end) in faces.into_iter().zip(ends) {
        let range = layout.triangles(face);
        if range.len() != end - start {
            return None;
        }
        let global = &data.indices[3 * range.start..3 * range.end];
        for (&a, &b) in old.indices[3 * start..3 * end].iter().zip(global) {
            let id = original[origins[a as usize].index() as usize];
            if affected.contains(&id)
                && (indices.insert(b, a).is_some_and(|i| i != a) || reverse.insert(a, b).is_some_and(|i| i != b))
            {
                return None;
            }
        }
        start = end;
    }
    let triangles: Arc<[usize]> = triangles.into_iter().collect();
    let before = VertexPatch {
        controls: positions.keys().map(|&id| (id, mesh.vertex_position(id).unwrap())).collect(),
        rendered: indices.keys().map(|&i| (i, data.vertices[i as usize])).collect(),
        triangles: triangles.clone(),
    };
    let after = VertexPatch {
        controls: positions.iter().map(|(&v, &p)| (v, p)).collect(),
        rendered: indices.into_iter().map(|(i, j)| (i, new.vertices[j as usize])).collect(),
        triangles,
    };
    Some((before, after))
}

impl Scene3D {
    /// 原子更新一组控制点的局部坐标。重复编号取最后一个位置。拓扑稳定时只更新相邻区域。
    pub fn move_vertices(&self, id: MeshId, updates: &[(VertId, Vec3)]) -> Result<(), EditError> {
        self.move_control_points(id, updates, None)
    }

    /// 在给定的子面预算内拖动，低于一级时显示控制网格。完成后调用 [`Self::refine_subdivision`]。
    pub fn preview_vertices(&self, id: MeshId, updates: &[(VertId, Vec3)], max_faces: usize) -> Result<(), EditError> {
        self.move_control_points(id, updates, Some(max_faces))
    }

    fn move_control_points(&self, id: MeshId, updates: &[(VertId, Vec3)], budget: Option<usize>) -> Result<(), EditError> {
        let (source, data, key) = {
            let s = self.lock();
            let rec = s.meshes.get(&id).ok_or(EditError::MissingMesh)?;
            (rec.edit_mesh.clone(), rec.data.clone(), rec.geometry_key())
        };
        let mut positions = BTreeMap::new();
        for &(v, p) in updates {
            if !is_finite_vec3(p) {
                return Err(EditError::InvalidParameter("顶点坐标包含非有限数"));
            }
            if let Some(source) = &source {
                source.mesh.vert(v)?;
            }
            positions.insert(v, p);
        }
        if positions.is_empty() || source.as_ref().is_some_and(|s| positions.iter().all(|(&v, &p)| s.mesh.vertex_position(v) == Some(p))) {
            return Ok(());
        }
        let Some((before, after)) = source.as_ref().and_then(|src| prepare(src, &data, &positions)) else {
            let mut changed = source.clone().unwrap_or_else(|| EditSource::new(Arc::new(EditMesh::from_mesh(&data)), Default::default()));
            let mesh = Arc::make_mut(&mut changed.mesh);
            for (v, p) in positions {
                mesh.set_vertex_position(v, p)?;
            }
            let (changed, data) = match budget {
                Some(max_faces) => changed.preview(max_faces)?,
                None => changed.interactive()?,
            };
            let refine = budget.is_none() && changed.needs_refinement();
            let action = super::EditAction::Control("移动顶点", source.as_ref());
            self.publish_edit(id, key, None, super::EvaluatedMesh::new(changed, data), action)?;
            if refine {
                self.refine_subdivision(id);
            }
            return Ok(());
        };
        drop((source, data));
        crate::lock(&self.shared.query).take();
        self.edit_scene(|s| {
            let rec = s.meshes.get_mut(&id).ok_or(EditError::MissingMesh)?;
            if rec.geometry_key() != key {
                return Err(EditError::Superseded);
            }
            after.apply(rec);
            if s.history.is_some() {
                s.push_history("移动顶点", SceneOp::MoveVertices { id, before, after });
            }
            s.touch(Change::Geometry);
            Ok(())
        })
    }
}
