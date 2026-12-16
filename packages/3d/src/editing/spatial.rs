//! 屏幕选区在网格局部空间的视锥。索引只做粗筛，最后仍按屏幕像素精判。
//! 点、边分开按需建树，线边和孤立点也能命中。叶子按原编号返回，保持等距时的选择顺序。

use std::sync::{Arc, OnceLock};

use crate::camera::Camera3D;
use crate::math::{Aabb, Frustum, Mat4, Vec2, Vec3};
use super::{EdgeId, EditMesh, VertId};

pub(super) use crate::picking::screen_region as region;

pub(super) fn pointer_region(camera: &Camera3D, size: [f32; 2], world: Mat4, pointer: Vec2, radius: f32) -> Frustum {
    let r = Vec2::new(radius, radius);
    region(camera, size, world, pointer - r, pointer + r)
}

#[derive(Clone, Debug, Default)]
pub(super) struct SpatialIndex {
    points: OnceLock<Arc<Tree<VertId>>>,
    edges: OnceLock<Arc<Tree<EdgeId>>>,
    moved_points: std::collections::BTreeSet<VertId>,
    moved_edges: std::collections::BTreeSet<EdgeId>,
}

impl EditMesh {
    // 查询时补测移动过的元素。只保存少量偏离树中旧包围盒的编号，过多则下次重建。
    pub(super) fn positions_changed(&mut self, ids: &[VertId]) {
        self.revision = self.revision.wrapping_add(1);
        if self.spatial.points.get().is_some() {
            self.spatial.moved_points.extend(ids.iter().copied());
        }
        if self.spatial.edges.get().is_some() {
            for &id in ids {
                if let Ok(edges) = self.vertex_edges(id) {
                    self.spatial.moved_edges.extend(edges);
                }
            }
        }
        if self.spatial.moved_edges.len() + self.spatial.moved_points.len() > 512 {
            self.spatial = Default::default();
        }
    }

    pub(super) fn near_vertices(&self, region: &Frustum) -> Vec<VertId> {
        self.spatial.points.get_or_init(|| Arc::new(Tree::build(self.vertex_ids(), |v| {
            let p = self.vertex_position(v)?;
            Some(Aabb { min: p, max: p })
        }))).query(region, &self.spatial.moved_points)
    }

    pub(super) fn near_edges(&self, region: &Frustum) -> Vec<EdgeId> {
        self.spatial.edges.get_or_init(|| Arc::new(Tree::build(self.edge_ids(), |e| {
            let [u, v] = self.edge_vertices(e).ok()?;
            let mut bounds = Aabb::EMPTY;
            bounds.include(self.vertex_position(u)?);
            bounds.include(self.vertex_position(v)?);
            Some(bounds)
        }))).query(region, &self.spatial.moved_edges)
    }
}

#[derive(Debug)]
struct Tree<I> {
    ids: Vec<I>,
    nodes: Vec<Node>,
}

#[derive(Debug)]
struct Node {
    bounds: Aabb,
    first: usize,
    end: usize,
    // 深度优先排列，不相交时直接跳过整棵子树。
    next: usize,
}

impl<I: Copy + Ord> Tree<I> {
    fn build(ids: Vec<I>, bounds: impl Fn(I) -> Option<Aabb>) -> Self {
        let mut entries: Vec<_> = ids.into_iter().filter_map(|id| Some((id, bounds(id)?))).collect();
        let mut tree = Self { ids: Vec::with_capacity(entries.len()), nodes: Vec::new() };
        if !entries.is_empty() {
            tree.partition(&mut entries);
        }
        tree
    }

    fn partition(&mut self, items: &mut [(I, Aabb)]) {
        let bounds = items.iter().fold(Aabb::EMPTY, |b, (_, item)| b.union(*item));
        let index = self.nodes.len();
        self.nodes.push(Node { bounds, first: self.ids.len(), end: self.ids.len(), next: 0 });
        if items.len() <= 16 {
            self.ids.extend(items.iter().map(|i| i.0));
            self.nodes[index].end = self.ids.len();
        } else {
            let span = bounds.max - bounds.min;
            let axis = if span.x >= span.y && span.x >= span.z { Vec3::X } else if span.y >= span.z { Vec3::Y } else { Vec3::Z };
            let mid = items.len() / 2;
            items.select_nth_unstable_by(mid, |a, b| a.1.center().dot(axis).total_cmp(&b.1.center().dot(axis)));
            let (left, right) = items.split_at_mut(mid);
            self.partition(left);
            self.partition(right);
        }
        self.nodes[index].next = self.nodes.len();
    }

    fn query(&self, region: &Frustum, moved: &std::collections::BTreeSet<I>) -> Vec<I> {
        let mut out = Vec::new();
        let mut i = 0;
        while let Some(node) = self.nodes.get(i) {
            if region.intersects_aabb(node.bounds) {
                out.extend_from_slice(&self.ids[node.first..node.end]);
                i += 1;
            } else {
                i = node.next;
            }
        }
        out.extend(moved.iter().copied());
        out.sort_unstable();
        out.dedup();
        out
    }
}
