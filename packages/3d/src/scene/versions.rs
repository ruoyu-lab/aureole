//! 每类数据最后一次变化时的场景版本。读者各自保留快照，互不清除更新记录。

use std::collections::HashMap;
use super::{Mat4, NodeId, Scene3D, SceneInner, WorldCache};

/// 场景各类数据最后一次变化的版本。与上次取到的值比较即可判断哪些派生数据需要更新。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SceneVersions {
    /// 场景图、几何绑定、父子关系和可见性
    pub structure: u64,
    /// 节点切换材质。独立于层级、空间索引和材质资源内容。
    pub bindings: u64,
    /// 节点的变形目标权重，独立于拓扑与实例表。
    pub morphs: u64,
    /// 网格、线、点与蒙皮数据
    pub geometry: u64,
    /// 普通节点的世界变换（含父级传播）
    pub transforms: u64,
    /// 独立实例批次的变换与属性
    pub instances: u64,
    /// 材质、贴图及着色器
    pub materials: u64,
    /// 对象选择、悬停和轮廓外观
    pub selection: u64,
    /// 编辑模式、元素选区、标注与辅助显示
    pub overlays: u64,
    /// 光照、环境、预算与自定义通道
    pub environment: u64,
    /// 地面参考网格
    pub grid: u64,
    /// 全局着色模式
    pub shading: u64,
    /// 空间剖切条件
    pub clipping: u64,
}

pub(crate) enum Change {
    Structure,
    Binding(NodeId),
    Morph(NodeId),
    Geometry,
    Transforms,
    Instances,
    Materials,
    Selection,
    #[cfg(feature = "editing")]
    Overlays,
    Environment,
    Grid,
    Shading,
    Clipping,
    All,
}

impl Scene3D {
    /// 一次读取各类变化版本，适合检查应用自定义缓存是否仍可复用。
    pub fn versions(&self) -> SceneVersions {
        self.lock().versions
    }
}

impl SceneInner {
    pub(crate) fn touch(&mut self, change: Change) {
        self.revision += 1;
        let rev = self.revision;
        let v = &mut self.versions;
        match change {
            Change::Structure | Change::All => {
                self.children.take();
                self.dirty_node_transforms.clear();
                self.dirty_bindings.clear();
                self.dirty_morphs.clear();
                v.structure = rev;
                if matches!(change, Change::All) {
                    v.bindings = rev;
                    v.morphs = rev;
                    v.geometry = rev;
                    v.transforms = rev;
                    v.instances = rev;
                    v.materials = rev;
                    v.selection = rev;
                    v.overlays = rev;
                    v.environment = rev;
                    v.grid = rev;
                    v.shading = rev;
                    v.clipping = rev;
                }
            }
            Change::Binding(id) => {
                // 记录变更前的版本。落后读者可直接判断区间是否连续。
                if self.dirty_bindings.len() == 256 {
                    self.dirty_bindings.pop_front();
                }
                self.dirty_bindings.push_back((v.bindings, id));
                v.bindings = rev;
            }
            Change::Morph(id) => {
                if self.dirty_morphs.len() == 256 {
                    self.dirty_morphs.pop_front();
                }
                self.dirty_morphs.push_back((v.morphs, id));
                v.morphs = rev;
            }
            Change::Geometry => v.geometry = rev,
            Change::Transforms => v.transforms = rev,
            Change::Instances => v.instances = rev,
            Change::Materials => v.materials = rev,
            Change::Selection => v.selection = rev,
            #[cfg(feature = "editing")]
            Change::Overlays => v.overlays = rev,
            Change::Environment => v.environment = rev,
            Change::Grid => v.grid = rev,
            Change::Shading => v.shading = rev,
            Change::Clipping => v.clipping = rev,
        }
    }

    /// 调用者先确认结构没有改变。落后超过日志容量的读者改走一次完整捕获。
    pub(crate) fn visit_changed_worlds(&self, since: u64, mut visit: impl FnMut(NodeId, Mat4)) -> bool {
        if self.dirty_node_transforms.front().is_none_or(|&(seq, _)| seq > since + 1) {
            return false;
        }
        let mut cache = WorldCache::sparse(&self.nodes);
        for &(_, id) in self.dirty_node_transforms.iter().rev().take_while(|&&(seq, _)| seq > since) {
            if let Some((world, true)) = cache.get(id) {
                visit(id, world);
            }
        }
        true
    }

    pub(crate) fn mark_node_transform_dirty(&mut self, id: NodeId) {
        self.mark_transforms_dirty(std::iter::once(id));
    }

    // 多个关节同时移动时，每个后代只进一次日志，避免链式骨架的平方开销。
    pub(crate) fn mark_transforms_dirty(&mut self, roots: impl ExactSizeIterator<Item = NodeId>) {
        let children = self.children.get_or_insert_with(|| {
            let mut children = HashMap::<NodeId, Vec<NodeId>>::new();
            for (&id, node) in &self.nodes {
                if let Some(parent) = node.parent {
                    children.entry(parent).or_default().push(id);
                }
            }
            children
        });
        let mut visited = (roots.len() > 1 && !children.is_empty()).then(std::collections::HashSet::new);
        let mut stack = Vec::new();
        for id in roots {
            let mut next = Some(id);
            while let Some(current) = next {
                if visited.as_mut().is_none_or(|set| set.insert(current)) {
                    self.node_transform_seq += 1;
                    if self.dirty_node_transforms.len() == 4096 {
                        self.dirty_node_transforms.pop_front();
                    }
                    self.dirty_node_transforms.push_back((self.node_transform_seq, current));
                    if let Some(ids) = children.get(&current) {
                        stack.extend(ids.iter().copied());
                    }
                }
                next = stack.pop();
            }
        }
    }
}
