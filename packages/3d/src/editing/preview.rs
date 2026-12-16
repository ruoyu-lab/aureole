//! 交互预览只缓存受预算约束的拓扑和插值规则。首帧建立，后续位移只读取控制点坐标。
//! 每级的新点按面、边、原顶点排序，边点和顶点可直接引用同一级已经求出的面点。

use crate::Vec3;
use super::{EditError, EditMesh, SubdivideMode, VertId, ops_subdivide::subdivide_once};

pub(super) enum Rule {
    Face(Vec<VertId>, f32),
    Edge([VertId; 2], Option<[VertId; 2]>),
    Fixed(VertId),
    Boundary(VertId, [VertId; 2]),
    Interior { vertex: VertId, faces: Vec<VertId>, edges: Vec<[VertId; 2]>, valence: f32 },
}

impl Rule {
    fn position(&self, input: &[Vec3], output: &[Vec3]) -> Vec3 {
        let p = |id: VertId| input[id.index() as usize];
        let q = |id: VertId| output[id.index() as usize];
        match self {
            Self::Face(ids, weight) => ids.iter().fold(Vec3::ZERO, |sum, &v| sum + p(v)) * *weight,
            Self::Edge([a, b], None) => (p(*a) + p(*b)) * 0.5,
            Self::Edge([a, b], Some([c, d])) => (p(*a) + p(*b) + q(*c) + q(*d)) * 0.25,
            Self::Fixed(v) => p(*v),
            Self::Boundary(v, [a, b]) => (p(*a) + p(*b) + p(*v) * 6.0) * 0.125,
            Self::Interior { vertex, faces, edges, valence } => {
                let center = faces.iter().fold(Vec3::ZERO, |sum, &f| sum + q(f)) / faces.len() as f32;
                let mid = edges.iter().fold(Vec3::ZERO, |sum, &[a, b]| sum + (p(a) + p(b)) * 0.5) / *valence;
                (center + mid * 2.0 + p(*vertex) * (*valence - 3.0)) / *valence
            }
        }
    }
}

pub(super) struct PreviewPlan {
    levels: Vec<Vec<Rule>>,
    topology: EditMesh,
}

impl PreviewPlan {
    pub(super) fn build(mesh: &EditMesh, count: u32, mode: SubdivideMode) -> Result<Self, EditError> {
        let mut surface = None;
        let mut levels = Vec::new();
        for _ in 0..count {
            let mut rules = Vec::new();
            surface = Some(subdivide_once(surface.as_ref().unwrap_or(mesh), mode, Some(&mut rules))?);
            levels.push(rules);
        }
        Ok(Self { levels, topology: surface.ok_or(EditError::EmptySelection)? })
    }

    pub(super) fn evaluate(&self, mesh: &EditMesh) -> EditMesh {
        let mut positions = vec![Vec3::ZERO; mesh.verts.slots.len()];
        for (index, _, vertex) in mesh.verts.iter() {
            positions[index as usize] = vertex.pos;
        }
        let mut next = Vec::new();
        for level in &self.levels {
            next.clear();
            next.reserve(level.len());
            for rule in level {
                next.push(rule.position(&positions, &next));
            }
            std::mem::swap(&mut positions, &mut next);
        }
        let mut surface = self.topology.clone();
        for (v, p) in surface.vertex_ids().into_iter().zip(positions) {
            surface.vert_mut(v).unwrap().pos = p;
        }
        surface
    }
}
