//! 查询快照的顶层加速结构。普通节点按世界包围盒索引，独立批次各有一棵实例树。
//! 材质、选区和剖切变化可直接共享树。旧快照继续读取旧的包围盒页。

use std::sync::{Arc, OnceLock};

use crate::math::{Aabb, Mat4, Ray, Vec3};
use crate::picking::PickItem;
use super::{PickHit, QueryInstanceBatch, QueryMesh, ResolvedClipPlane, SceneInner, SceneQuery, spatial::BoundsTree};

pub(crate) struct Candidate<'a> {
    pub(crate) item: PickItem,
    pub(crate) mesh: &'a QueryMesh,
    pub(crate) world: Mat4,
    pub(crate) bounds: Aabb,
    pub(crate) clippable: bool,
    #[cfg(feature = "collision")]
    pub(crate) collidable: bool,
}

impl SceneQuery {
    fn node_bounds(&self, index: usize) -> Aabb {
        let node = &self.nodes[index];
        let bounds = self.meshes[&node.mesh].data.bounds;
        if node.instances.is_empty() {
            bounds.transform(node.world)
        } else {
            node.instances.iter().fold(Aabb::EMPTY, |acc, inst| acc.union(bounds.transform(node.world * inst.transform.to_mat4())))
        }
    }

    fn tree(&self) -> &BoundsTree {
        self.node_tree.get_or_init(|| BoundsTree::build(self.nodes.len(), |i| self.node_bounds(i)))
    }

    fn batch_tree(&self, index: usize) -> &BoundsTree {
        let batch = &self.instance_batches[index];
        batch.tree.get_or_init(|| {
            let bounds = self.meshes[&batch.mesh].data.bounds;
            BoundsTree::build(batch.transforms.len(), |i| bounds.transform(batch.transforms[i].to_mat4()))
        })
    }

    /// 常见的独立批次动画保留普通节点、线点和网格索引。出现新网格时交回完整捕获。
    pub(super) fn incremental(&self, s: &SceneInner) -> Option<(Self, Vec<QueryInstanceBatch>)> {
        if self.versions.structure != s.versions.structure || self.versions.geometry != s.versions.geometry {
            return None;
        }
        let mut batches = Vec::new();
        if self.versions.instances != s.versions.instances {
            batches.reserve(self.instance_batches.len());
            for (&id, rec) in &s.instance_batches {
                let b = &rec.batch;
                if !b.visible || b.transforms.is_empty() {
                    continue;
                }
                if self.instance_batches.get(batches.len())?.id != id {
                    return None;
                }
                batches.push(QueryInstanceBatch::capture(id, b));
            }
            if self.instance_batches.len() != batches.len() {
                return None;
            }
        }
        let mut next = self.clone();
        if self.versions.transforms != s.versions.transforms {
            if !self.lines.is_empty() || !self.points.is_empty() {
                return None;
            }
            next.node_transform_seq = s.node_transform_seq;
            next.node_tree = Default::default();
            if !s.visit_changed_worlds(self.node_transform_seq, |id, world| {
                if let Ok(i) = self.nodes.binary_search_by_key(&id, |n| n.id) {
                    Arc::make_mut(&mut next.nodes)[i].world = world;
                }
            }) {
                return None;
            }
        }
        next.revision = s.revision;
        next.versions = s.versions;
        if self.versions.clipping != s.versions.clipping {
            next.clip_planes = ResolvedClipPlane::resolve(&s.clip_planes, s.clip_box);
        }
        Some((next, batches))
    }

    /// 新快照只重算已经使用过的树。没有发生过空间查询时不预付建树成本。
    pub(super) fn inherit_trees(&mut self, prev: &Self, batches: &mut [QueryInstanceBatch]) {
        if self.versions.geometry == prev.versions.geometry && self.versions.structure == prev.versions.structure {
            if self.versions.transforms == prev.versions.transforms {
                self.node_tree = prev.node_tree.clone();
            } else if let Some(tree) = prev.node_tree.get() {
                let changed = self.nodes.iter().zip(prev.nodes.iter()).enumerate()
                    .filter_map(|(i, (a, b))| (a.world != b.world).then_some(i));
                self.node_tree = Arc::new(OnceLock::from(tree.refit(changed, |i| self.node_bounds(i))));
            }
        }
        for batch in batches {
            let Ok(index) = prev.instance_batches.binary_search_by_key(&batch.id, |b| b.id) else { continue };
            let old = &prev.instance_batches[index];
            if batch.mesh != old.mesh || batch.transforms.len() != old.transforms.len()
                || self.meshes[&batch.mesh].data.bounds != prev.meshes[&old.mesh].data.bounds
            {
                continue;
            }
            if batch.transforms.sequence == old.transforms.sequence {
                batch.tree = old.tree.clone();
            } else if let Some(tree) = old.tree.get() {
                let bounds = self.meshes[&batch.mesh].data.bounds;
                let mut changed = Vec::new();
                batch.transforms.changes_since(old.transforms.sequence, |run| changed.push(run));
                let at = |i: usize| bounds.transform(batch.transforms[i].to_mat4());
                let updated = if changed.len() == 1 && changed[0] == (0..batch.transforms.len()) {
                    tree.refit_all(at)
                } else {
                    tree.refit(changed.into_iter().flatten(), at)
                };
                batch.tree = Arc::new(OnceLock::from(updated));
            }
        }
    }

    /// 遍历与保守粗筛条件相交的叶子，调用方精判。条件必须对父包围盒单调。
    pub(crate) fn visit_candidates(&self, test: impl Fn(Aabb) -> bool, mut visit: impl FnMut(Candidate<'_>)) {
        let mut indices = Vec::new();
        self.tree().candidates(&test, &mut indices);
        for &index in &indices {
            let node = &self.nodes[index];
            let mesh = &self.meshes[&node.mesh];
            let mut emit = |world, instance| {
                let bounds = mesh.data.bounds.transform(world);
                if test(bounds) {
                    visit(Candidate {
                        item: PickItem::for_node(node.id, instance), mesh, world, bounds, clippable: node.clippable,
                        #[cfg(feature = "collision")]
                        collidable: node.collidable,
                    });
                }
            };
            if node.instances.is_empty() {
                emit(node.world, None);
            } else {
                for (i, inst) in node.instances.iter().enumerate() {
                    emit(node.world * inst.transform.to_mat4(), Some(i));
                }
            }
        }
        self.visit_batches(&test, &mut indices, |_, c| visit(c));
    }

    pub(crate) fn visit_batches(
        &self, test: &impl Fn(Aabb) -> bool, indices: &mut Vec<usize>,
        mut visit: impl FnMut(super::MeshId, Candidate<'_>),
    ) {
        for (b, batch) in self.instance_batches.iter().enumerate() {
            self.batch_tree(b).candidates(test, indices);
            let mesh = &self.meshes[&batch.mesh];
            for &index in indices.iter() {
                let world = batch.transforms[index].to_mat4();
                let bounds = mesh.data.bounds.transform(world);
                if test(bounds) {
                    visit(batch.mesh, Candidate {
                        item: PickItem::for_instances(batch.id, index), mesh, world, bounds, clippable: batch.clippable,
                        #[cfg(feature = "collision")]
                        collidable: batch.collidable,
                    });
                }
            }
        }
    }

    /// 所有可见网格的世界包围盒，包含全部实例，不受显示剖切影响。
    pub fn world_bounds(&self) -> Aabb {
        (0..self.instance_batches.len()).fold(self.tree().root(), |acc, i| acc.union(self.batch_tree(i).root()))
    }

    /// 遍历与世界空间包围盒相交的节点和实例，供碰撞、区域加载等使用。不按显示剖切过滤。
    pub fn query_aabb(&self, bounds: Aabb, mut visit: impl FnMut(PickItem, Aabb)) {
        self.visit_candidates(|b| b.intersects(bounds), |c| visit(c.item, c.bounds));
    }

    #[cfg(feature = "editing")]
    pub(crate) fn clipped(&self, point: Vec3) -> bool {
        ResolvedClipPlane::is_clipped(&self.clip_planes, point)
    }

    pub(crate) fn clipped_bounds(&self, b: Aabb) -> bool {
        let h = b.half_extents();
        self.clip_planes.iter().any(|plane| {
            let n = plane.normal;
            n.dot(b.center()) - Vec3::new(n.x.abs(), n.y.abs(), n.z.abs()).dot(h) > plane.distance
        })
    }

    /// 先筛世界包围盒，再在局部三角形树里寻找最近的未剖切交点。
    pub fn pick_ray(&self, ray: Ray) -> Option<PickHit> {
        let mut best: Option<PickHit> = None;
        self.visit_candidates(|b| ray.intersect_aabb(b).is_some(), |c| {
            if best.is_some_and(|b| ray.intersect_aabb(c.bounds).is_none_or(|t| t >= b.distance)) {
                return;
            }
            let Some(inv) = c.world.inverse() else { return };
            let local = inv.transform_vector3(ray.direction);
            let len = local.length();
            if len <= 1e-8 {
                return;
            }
            let local_ray = Ray { origin: inv.transform_point3(ray.origin), direction: local / len };
            let limit = best.map_or(f32::INFINITY, |b| b.distance * len);
            let hit = if c.clippable && !self.clip_planes.is_empty() {
                c.mesh.bvh.intersect_filtered(&c.mesh.data, local_ray, limit, |p| {
                    !ResolvedClipPlane::is_clipped(&self.clip_planes, c.world.transform_point3(p))
                })
            } else {
                c.mesh.bvh.intersect(&c.mesh.data, local_ray, limit)
            };
            if let Some(hit) = hit {
                let point = c.world.transform_point3(local_ray.at(hit.t));
                let distance = (point - ray.origin).length();
                if best.is_none_or(|b| distance < b.distance) {
                    best = Some(PickHit {
                        node: c.item.node, instances: c.item.instances, instance: c.item.instance,
                        distance, point,
                        normal: c.world.normal_matrix_mat4().transform_vector3(hit.normal).normalize_or_zero(),
                        uv: hit.uv, triangle: hit.triangle,
                    });
                }
            }
        });
        best
    }
}
