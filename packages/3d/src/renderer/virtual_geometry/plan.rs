//! 每份绘制拥有独立的截面。先保证所有模型的根页，再按投影误差从大到小细化。
//! 同一资产的多个使用者共用驻留与上传额度，细化必须同时容纳两个孩子。
use super::{cache::Key, *};
use std::collections::{BinaryHeap, HashSet};

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Placement {
    Single { world: Mat4, cull: bool },
    Group(f32),
}

impl Placement {
    fn group(mesh: &VirtualMesh, poses: impl Iterator<Item = Mat4>, camera: &Camera3D, height: u32) -> Self {
        let mut bounds = mesh.pages()[0];
        bounds.error = 1.;
        Self::Group(poses.map(|m| bounds.pixel_error(m, camera, height)).fold(0., f32::max))
    }
}

#[derive(Clone, Copy, Default, PartialEq)]
pub(super) struct Capacity {
    pub gpu: u64,
    pub total: u64,
}

impl Capacity {
    pub fn cost(asset: &VirtualMesh, id: u32) -> Self {
        let page = &asset.pages()[id as usize];
        let gpu = page.bytes();
        let cpu = if asset.in_memory() { 0 } else { page.decoded_bytes() };
        Self { gpu, total: gpu + cpu }
    }

    pub fn reserve(&mut self, cost: Self) -> bool {
        if cost.gpu > self.gpu || cost.total > self.total {
            return false;
        }
        self.gpu -= cost.gpu;
        self.total -= cost.total;
        true
    }
}

// 一次最多向单个读取队列追加 32 个新页。相机变化不阻止已经驻留的分支继续细化。
const READ_WINDOW: usize = 32;

pub(super) struct Snapshot {
    capacity: Capacity,
    masks: feedback::Requests,
    plan: Plan,
    limited: u32,
}

impl Snapshot {
    fn matches(&self, plan: &Plan, masks: &feedback::Requests) -> bool {
        self.capacity == plan.spare
            && self.plan.placements == plan.placements
            && masks.len() == self.masks.len()
            && masks
                .iter()
                .all(|(k, m)| self.masks.get(k).is_some_and(|prev| Arc::ptr_eq(m, prev)))
    }
}

#[derive(Default)]
pub(super) struct Plan {
    pub wanted: HashSet<Key>,
    pub order: Vec<Key>,
    pub spare: Capacity,
    pub placements: HashMap<Draw, Placement>,
    refined: HashSet<(Draw, u32)>,
}

impl Plan {
    pub fn collect(
        frame: &FrameData,
        gpu: &GpuState,
        camera: &Camera3D,
        height: u32,
        frustum: &Frustum,
        limits: (GeometryBudget, u64),
    ) -> Self {
        let (budget, available) = limits;
        let mut plan = Self {
            spare: Capacity {
                gpu: budget.resident_bytes,
                total: available,
            },
            ..Default::default()
        };
        if frame.virtual_meshes.is_empty() {
            return plan;
        }
        let mut add = |key: Draw, p: Placement| {
            // 新根页分帧上传时，禁止把上一版的根与新细节拼到同一帧。
            if gpu
                .meshes
                .get(&key.1)
                .is_none_or(|m| m.version != frame.virtual_versions[&key.1])
            {
                return;
            }
            plan.placements.insert(key, p);
        };
        for node in &frame.nodes {
            let Some(mid) = node.mesh else { continue };
            let Some(asset) = frame.virtual_meshes.get(&mid) else {
                continue;
            };
            let custom = gpu
                .materials
                .get(&node.mat)
                .is_some_and(|m| gpu.pbr.has_vertex_shader(m.cached.shader));
            let placement = if node.instances.is_empty() {
                Placement::Single {
                    world: node.world,
                    cull: node.frustum_cull && !custom,
                }
            } else {
                Placement::group(
                    asset,
                    node.instances.iter().map(|i| node.world * i.transform.to_mat4()),
                    camera,
                    height,
                )
            };
            add((node.id, mid), placement);
        }
        for b in &frame.instance_batches {
            let Some(asset) = frame.virtual_meshes.get(&b.mesh) else {
                continue;
            };
            let node = NodeId(b.id.0 | crate::scene::INSTANCE_BATCH_ID_BIT);
            let root = asset.pages()[0];
            let custom = gpu
                .materials
                .get(&b.mat)
                .is_some_and(|m| gpu.pbr.has_vertex_shader(m.cached.shader));
            let pixels = b
                .transforms
                .page_bounds(root.bounds.bounding_sphere())
                .filter(|(bounds, _)| custom || !b.frustum_cull || frustum.intersects_aabb(*bounds))
                .map(|(bounds, scale)| {
                    crate::GeometryPage {
                        bounds,
                        error: scale,
                        ..root
                    }
                    .pixel_error(Mat4::IDENTITY, camera, height)
                })
                .reduce(f32::max);
            if let Some(scale) = pixels {
                add((node, b.mesh), Placement::Group(scale));
            }
        }
        plan
    }

    #[allow(clippy::too_many_arguments)]
    pub fn resolve<'a>(
        mut self,
        frame: &FrameData,
        camera: &Camera3D,
        height: u32,
        frustum: &Frustum,
        pixel_error: f32,
        feedback: feedback::Requests,
        cache: &Cache,
        last: &'a mut Option<Snapshot>,
        stats: &mut GeometryStats,
    ) -> &'a Self {
        // 一个反馈对象只对应一次已完成查询。相机已变而查询未回收时不能缓存旧掩码的新优先级。
        let cacheable = !feedback.is_empty() && feedback.len() == self.placements.len() && stats.pending_pages == 0;
        if cacheable && last.as_ref().is_some_and(|prev| prev.matches(&self, &feedback)) {
            let prev = last.as_ref().unwrap();
            stats.reused_plan = true;
            stats.budget_limited = prev.limited;
            return &prev.plan;
        }
        let capacity = self.spare;
        let mut remaining = READ_WINDOW;
        let mut queue = BinaryHeap::new();
        let request = |key: Draw, placement: Placement, page: u32| {
            let info = frame.virtual_meshes[&key.1].pages()[page as usize];
            let children = info.children?;
            let mask = feedback.get(&key);
            if mask.is_some_and(|bits| !bits.contains(page)) {
                return None;
            }
            let pixels = match placement {
                Placement::Single { world, cull } => {
                    if mask.is_none() && cull && !frustum.intersects_aabb(info.bounds.transform(world)) {
                        return None;
                    }
                    info.pixel_error(world, camera, height)
                }
                Placement::Group(scale) => scale * info.error,
            };
            (mask.is_some() || pixel_error <= 0. || pixels > pixel_error).then_some((pixels.to_bits(), key, page, children))
        };
        for (&key, &placement) in &self.placements {
            if let Some(item) = request(key, placement, 0) {
                queue.push(item);
            }
        }
        while let Some((_, key, parent, children)) = queue.pop() {
            let asset = &frame.virtual_meshes[&key.1];
            let cost = children
                .iter()
                .filter(|&&k| !self.wanted.contains(&(key.1, k)))
                .map(|&k| Capacity::cost(asset, k))
                .fold(Capacity::default(), |a, b| Capacity {
                    gpu: a.gpu + b.gpu,
                    total: a.total + b.total,
                });
            let mut spare = self.spare;
            if !spare.reserve(cost) {
                stats.budget_limited += 1;
                continue;
            }
            let new_reads = if asset.in_memory() {
                0
            } else {
                children
                    .iter()
                    .filter(|&&id| {
                        let k = (key.1, id);
                        !self.wanted.contains(&k) && !cache.contains(k, asset)
                    })
                    .count()
            };
            if new_reads > remaining {
                stats.deferred_pairs += 1;
                stats.pending_pages += new_reads as u32;
                continue;
            }
            self.spare = spare;
            remaining -= new_reads;
            self.refined.insert((key, parent));
            for id in children {
                if self.wanted.insert((key.1, id)) {
                    self.order.push((key.1, id));
                }
                if let Some(job) = request(key, self.placements[&key], id) {
                    queue.push(job);
                }
            }
        }
        let masks = if cacheable && stats.deferred_pairs == 0 {
            feedback
        } else {
            HashMap::new()
        };
        &last
            .insert(Snapshot {
                capacity,
                masks,
                plan: self,
                limited: stats.budget_limited,
            })
            .plan
    }

    pub fn select(&self, asset: &VirtualMesh, draw: Draw, cache: &Cache, page: u32, out: &mut Vec<u32>) {
        if self.refined.contains(&(draw, page))
            && let Some(children) = asset.pages()[page as usize].children
            && children.iter().all(|&id| cache.ready((draw.1, id)).is_some())
        {
            for id in children {
                self.select(asset, draw, cache, id, out);
            }
        } else {
            out.push(page);
        }
    }
}
