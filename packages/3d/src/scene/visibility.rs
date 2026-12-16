//! 渲染只看自己的相机，资源驻留则要考虑其他视口最后一次看到的东西。
//! 相机与资源版本相同的视口共用一次查询，卸载即移除对应需求。
use super::{streaming_ops::select_lod_for_distance, *};
use crate::math::{Frustum, Vec4};
use std::collections::HashSet;

#[derive(Clone, Copy, PartialEq)]
struct Key {
    camera: Camera3D,
    planes: ([Vec4; 6], usize),
    versions: [u64; 6],
    budgeted: bool,
}

#[derive(Default, Clone)]
pub(super) struct Demand {
    pub meshes: HashMap<MeshId, f32>,
    pub textures: HashMap<TextureId, f32>,
    pub fallback: HashSet<MeshId>,
}

fn merge<K: std::hash::Hash + Copy + Eq>(dst: &mut HashMap<K, f32>, src: &HashMap<K, f32>) {
    for (&id, &distance) in src {
        dst.entry(id).and_modify(|d| *d = d.min(distance)).or_insert(distance);
    }
}

#[derive(Default)]
pub(crate) struct Visibility {
    views: HashMap<u64, Option<(Key, Arc<Demand>)>>,
    merged: Option<Arc<Demand>>,
    empty: Option<(u64, u64, bool)>,
}

impl Visibility {
    pub(super) fn register(&mut self, id: u64) {
        self.views.insert(id, None);
    }
    pub(super) fn remove(&mut self, id: u64) {
        self.views.remove(&id);
        self.merged = None;
    }
    fn find(&self, key: Key) -> Option<Arc<Demand>> {
        self.views.values().flatten().find(|(k, _)| *k == key).map(|(_, v)| v.clone())
    }
    fn update(&mut self, token: u64, key: Key, current: Arc<Demand>) -> Arc<Demand> {
        let Some(slot) = self.views.get_mut(&token) else {
            return current;
        };
        if slot.as_ref().is_some_and(|(_, v)| Arc::ptr_eq(v, &current))
            && let Some(merged) = &self.merged
        {
            return merged.clone();
        }
        *slot = Some((key, current.clone()));
        let mut merged = current.clone();
        for (_, demand) in self.views.values().flatten() {
            if Arc::ptr_eq(demand, &current) {
                continue;
            }
            let all = Arc::make_mut(&mut merged);
            merge(&mut all.meshes, &demand.meshes);
            merge(&mut all.textures, &demand.textures);
            all.fallback.extend(&demand.fallback);
        }
        self.merged = Some(merged.clone());
        merged
    }
}

impl Scene3D {
    pub(super) fn resource_demand(
        &self,
        camera: &Camera3D,
        frustum: &Frustum,
        budgeted: bool,
        token: Option<u64>,
    ) -> Option<Arc<Demand>> {
        let key_for = |v: SceneVersions| Key {
            camera: *camera,
            planes: frustum.raw_planes(),
            budgeted,
            versions: [v.structure, v.transforms, v.instances, v.bindings, v.materials, v.geometry],
        };
        {
            let versions = self.versions();
            let key = key_for(versions);
            let mut st = crate::lock(&self.shared.streaming);
            if st.visibility.empty == Some((versions.geometry, versions.materials, budgeted)) {
                return None;
            }
            if let Some(id) = token && let Some(hit) = st.visibility.find(key) {
                st.stats.visibility_reuses += 1;
                return Some(st.visibility.update(id, key, hit));
            }
        }
        let s = self.lock();
        // 仅有程序生成的常驻资源时，不为 LRU 遍历实例表。
        let mesh_source = |m: &MeshRecord| m.source.is_some() && (budgeted || m.degraded);
        let texture_source =
            |t: &TextureRecord| (budgeted || t.mip_drop > 0) && matches!(&t.source, TextureSource::Static(d) if d.source.is_some());
        let textures = s.textures.values().any(texture_source);
        if !textures && !s.meshes.values().any(mesh_source) {
            let empty = (s.versions.geometry, s.versions.materials, budgeted);
            drop(s);
            let mut st = crate::lock(&self.shared.streaming);
            st.visibility.empty = Some(empty);
            st.visibility.merged = None;
            for entry in st.visibility.views.values_mut() { *entry = None; }
            return None;
        }
        let key = key_for(s.versions);
        let reloadable_texture = |id| s.textures.get(&id).is_some_and(texture_source);
        let mat_textures = |id: MaterialId| {
            s.materials
                .get(&id)
                .into_iter()
                .flat_map(|rec| {
                    let m = &rec.mat;
                    [
                        m.base_color_texture,
                        m.metallic_roughness_texture,
                        m.normal_texture,
                        m.occlusion_texture,
                        m.emissive_texture,
                        m.shader_textures[0],
                        m.shader_textures[1],
                    ]
                    .into_iter()
                    .flatten()
                })
                .filter(|&id| reloadable_texture(id))
        };
        let required = |id: MeshId, lods: &[LodLevel], mat: MaterialId| {
            std::iter::once(id)
                .chain(lods.iter().map(|l| l.mesh))
                .any(|k| s.meshes.get(&k).is_some_and(mesh_source))
                || (textures && mat_textures(mat).next().is_some())
        };
        let mut worlds = WorldCache::sparse(&s.nodes);
        let mut vm: HashMap<MeshId, f32> = HashMap::new();
        let mut vt: HashMap<TextureId, f32> = HashMap::new();
        // 每个带 LOD 的对象至少保留其最低级 LOD，确保降级期间始终有几何可画
        let mut keep_fallback: std::collections::HashSet<MeshId> = std::collections::HashSet::new();

        let mut mark_mat_textures = |mat_id: MaterialId, dist: f32| {
            for tid in mat_textures(mat_id) {
                vt.entry(tid).and_modify(|d| *d = d.min(dist)).or_insert(dist);
            }
        };
        for (&nid, node) in &s.nodes {
            let Some(primary) = node.mesh.or_else(|| node.lods.first().map(|l| l.mesh)) else {
                continue;
            };
            if !required(primary, &node.lods, node.mat.unwrap_or(s.default_mat)) {
                continue;
            }
            let Some((world, visible)) = worlds.get(nid) else { continue };
            if !visible {
                continue;
            }
            if let Some(lowest) = node.lods.last() {
                keep_fallback.insert(lowest.mesh);
            }
            let Some(mrec) = s.meshes.get(&primary) else { continue };
            let local_sphere = mrec.data.bounds.bounding_sphere();
            let mut any_vis = false;
            let mut min_dist = f32::INFINITY;
            if node.instances.is_empty() {
                let ws = local_sphere.transform(world);
                if !node.frustum_cull || frustum.intersects_sphere(ws) {
                    any_vis = true;
                    min_dist = (ws.center - camera.position).length();
                }
            } else {
                for inst in node.instances.iter() {
                    let ws = local_sphere.transform(world * inst.transform.to_mat4());
                    if !node.frustum_cull || frustum.intersects_sphere(ws) {
                        any_vis = true;
                        min_dist = min_dist.min((ws.center - camera.position).length());
                    }
                }
            }
            if any_vis {
                let target_mesh = select_lod_for_distance(node.mesh, &node.lods, min_dist).unwrap_or(primary);
                vm.entry(target_mesh).and_modify(|d| *d = d.min(min_dist)).or_insert(min_dist);
                let mat_id = node.mat.unwrap_or(s.default_mat);
                mark_mat_textures(mat_id, min_dist);
            }
        }

        for rec in s.instance_batches.values() {
            let b = &rec.batch;
            if !b.visible || b.transforms.is_empty() || !required(b.mesh, &b.lods, b.mat) {
                continue;
            }
            if let Some(lowest) = b.lods.last() {
                keep_fallback.insert(lowest.mesh);
            }
            let Some(mrec) = s.meshes.get(&b.mesh) else { continue };
            let local_sphere = mrec.data.bounds.bounding_sphere();
            let mut any_vis = false;
            let mut min_dist = f32::INFINITY;
            for (_, tf) in b.transforms.candidates(local_sphere, b.frustum_cull.then_some(frustum)) {
                let ws = local_sphere.transform(tf.to_mat4());
                if !b.frustum_cull || frustum.intersects_sphere(ws) {
                    any_vis = true;
                    let d = (ws.center - camera.position).length();
                    min_dist = min_dist.min(d);
                    let target_mesh = select_lod_for_distance(Some(b.mesh), &b.lods, d).unwrap_or(b.mesh);
                    vm.entry(target_mesh).and_modify(|cur| *cur = cur.min(d)).or_insert(d);
                }
            }
            if any_vis {
                mark_mat_textures(b.mat, min_dist);
            }
        }

        let current = Arc::new(Demand {
            meshes: vm,
            textures: vt,
            fallback: keep_fallback,
        });
        drop(s);
        let mut st = crate::lock(&self.shared.streaming);
        st.stats.visibility_scans += 1;
        Some(if let Some(id) = token {
            st.visibility.update(id, key, current)
        } else {
            current
        })
    }
}
