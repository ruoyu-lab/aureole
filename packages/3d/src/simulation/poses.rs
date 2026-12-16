use std::collections::BTreeMap;

use crate::{DVec3, InstancesId, NodeId, Scene3D, Transform3D, Vec3};

#[derive(Default)]
struct Track {
    previous: Option<Transform3D>,
    current: Transform3D,
}

impl Track {
    fn shift(&mut self, shift: Vec3) {
        if let Some(t) = &mut self.previous {
            t.translation -= shift;
        }
        self.current.translation -= shift;
    }

    fn sample(&mut self, initial: Transform3D, alpha: f32) -> Transform3D {
        let a = *self.previous.get_or_insert(initial);
        let b = self.current;
        if alpha == 1.0 || a == b {
            return b;
        }
        if alpha == 0.0 {
            return a;
        }
        Transform3D {
            translation: a.translation.lerp(b.translation, alpha),
            rotation: if a.rotation == b.rotation { a.rotation } else { a.rotation.slerp(b.rotation, alpha) },
            scale: a.scale.lerp(b.scale, alpha),
        }
    }
}

/// 固定步回调的稀疏输出。按稳定编号合并，重复写取最后一次。求解器自己保管精确状态。
///
/// 节点使用局部坐标，根节点与独立实例相对 [本步原点](super::FixedStep::origin)。
/// 插值期间请保留实例下标。复用槽位或瞬移时用 `snap_*`，避免跨越不连续的运动。
#[derive(Default)]
pub struct SimulationPoses {
    nodes: BTreeMap<NodeId, Track>,
    batches: BTreeMap<InstancesId, BTreeMap<usize, Track>>,
    node_updates: Vec<(NodeId, Transform3D)>,
    instance_updates: Vec<(usize, Transform3D)>,
    origin: DVec3,
}

impl SimulationPoses {
    /// 输出一个节点的局部变换。
    pub fn set_node(&mut self, id: NodeId, pose: Transform3D) {
        self.nodes.entry(id).or_default().current = pose;
    }

    /// 本步直接显示新位置，同时重置这个节点的插值起点。
    pub fn snap_node(&mut self, id: NodeId, pose: Transform3D) {
        self.nodes.insert(id, Track { previous: Some(pose), current: pose });
    }

    /// 只更新独立批次中的指定槽位。
    pub fn set_instance(&mut self, batch: InstancesId, index: usize, pose: Transform3D) {
        self.batches.entry(batch).or_default().entry(index).or_default().current = pose;
    }

    /// 本步直接显示实例的新位置。
    pub fn snap_instance(&mut self, batch: InstancesId, index: usize, pose: Transform3D) {
        self.batches.entry(batch).or_default().insert(index, Track { previous: Some(pose), current: pose });
    }

    pub(super) fn begin_step(&mut self) {
        for track in self.nodes.values_mut().chain(self.batches.values_mut().flat_map(|b| b.values_mut())) {
            track.previous = Some(track.current);
        }
    }

    pub(super) fn rebase(&mut self, scene: &Scene3D) -> DVec3 {
        self.rebase_locked(&scene.lock())
    }

    fn rebase_locked(&mut self, state: &crate::scene::SceneInner) -> DVec3 {
        if state.origin != self.origin {
            let shift = (state.origin - self.origin).as_vec3();
            for (id, track) in &mut self.nodes {
                if state.nodes.get(id).is_some_and(|node| node.parent.is_none()) {
                    track.shift(shift);
                }
            }
            for track in self.batches.values_mut().flat_map(|b| b.values_mut()) {
                track.shift(shift);
            }
            self.origin = state.origin;
        }
        self.origin
    }

    pub(super) fn publish(&mut self, scene: &Scene3D, alpha: f64) -> usize {
        if self.nodes.is_empty() && self.batches.is_empty() {
            return 0;
        }
        let mut missing = 0;
        // runner 内不能等待 batch 的渲染门闩。一次场景写锁原子提交原点、节点和所有批次。
        scene.edit_scene(|state| {
            self.rebase_locked(state);
            sample(&mut self.nodes, &mut self.node_updates, alpha, &mut missing,
                |id| state.nodes.get(&id).map(|node| node.transform));
            state.set_transforms(&self.node_updates);
            self.batches.retain(|&id, tracks| {
                let updates = &mut self.instance_updates;
                sample(tracks, updates, alpha, &mut missing,
                    |i| state.instance_batches.get(&id)?.batch.transforms.get(i).copied());
                // 槽位刚在同一临界区校验过，按 BTreeMap 顺序提交。
                if !updates.is_empty() {
                    state.patch_instances(id, |_| Ok(updates.iter().copied())).expect("已校验的实例批次");
                }
                !tracks.is_empty()
            });
        });
        missing
    }
}

// 不保留场景的变换页引用到写入阶段，避免触发整页复制。停下的目标补交终点后就退出活动集合。
fn sample<K: Copy + Ord>(
    tracks: &mut BTreeMap<K, Track>,
    updates: &mut Vec<(K, Transform3D)>,
    alpha: f64,
    missing: &mut usize,
    read: impl Fn(K) -> Option<Transform3D>,
) {
    updates.clear();
    tracks.retain(|&id, track| {
        let Some(old) = read(id) else {
            *missing += 1;
            return false;
        };
        let value = track.sample(old, alpha as f32);
        if value != old {
            updates.push((id, value));
        }
        alpha < 1.0 && track.previous != Some(track.current)
    });
}
