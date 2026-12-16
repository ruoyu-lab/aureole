//! 独立实例批次（[`InstancesId`]）管理：
//! 一个实例批次在场景中作为单个对象承载大量同网格同材质的 [`Transform3D`]，支持整批替换、单项增量更新、
//! 可见性、投影、距离细节层级（LOD）、剖切、拾取（带实例下标）以及路径追踪展开。

use std::sync::Arc;

use crate::scene::Change;
#[cfg(feature = "editing")]
use crate::history::SceneOp;
use crate::math::Transform3D;

use super::{InstanceTransforms, Scene3D};
use super::types::{InstanceBatch3D, InstanceData, InstancesId, LodLevel, MaterialId, MeshId, NodeId};

/// 实例更新失败；同次调用的所有变换保持原值。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InstanceError {
    /// 找不到此批次
    MissingBatch(InstancesId),
    /// 下标越界
    OutOfBounds {
        /// 失败的下标
        index: usize,
        /// 批次长度
        len: usize,
    },
}

impl std::fmt::Display for InstanceError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::MissingBatch(id) => write!(f, "找不到实例批次 {id:?}"),
            Self::OutOfBounds { index, len } => write!(f, "实例下标 {index} 超出批次长度 {len}"),
        }
    }
}

impl std::error::Error for InstanceError {}

#[derive(Clone)]
pub(crate) struct InstanceBatchRecord {
    #[cfg(feature = "animation")]
    pub(crate) animation: Option<(u64,crate::GpuAnimation)>,
    pub(crate) batch: InstanceBatch3D,
    /// 分组属性或长度改变时更新。坐标改动使用变换页自己的序号。
    pub(crate) version: u64,
}

impl Scene3D {
    /// 设置普通节点的局部实例列表，每个实例可以有独立颜色。
    pub fn set_node_instances(&self, id: NodeId, instances: Vec<InstanceData>) {
        let instances: Arc<[InstanceData]> = instances.into();
        self.edit(|s| {
            let Some(node) = s.nodes.get_mut(&id) else { return };
            let before = std::mem::replace(&mut node.instances, instances);
            #[cfg(feature = "editing")]
            if s.history.is_some() {
                let after = node.instances.clone();
                s.push_history("修改实例列表", SceneOp::SetInstances { id, before, after });
            }
            #[cfg(not(feature = "editing"))]
            drop(before);
            s.touch(Change::Structure);
        });
    }

    /// 添加一个独立实例批次对象（适合成千上万份同网格同材质的物体，不在场景树里展开为海量节点）。
    ///
    /// 返回 [`InstancesId`]，可整批更新（[`Self::set_instances`]）、单项增量更新（[`Self::set_instance`]），
    /// 并支持可见性、投影、细节层级、剖切、拾取（结果带实例下标）与路径追踪。
    pub fn add_instances(
        &self,
        name: impl Into<String>,
        mesh: MeshId,
        mat: MaterialId,
        transforms: &[Transform3D],
    ) -> InstancesId {
        let name = name.into();
        let transforms = InstanceTransforms::new(transforms);
        self.edit(|s| {
            let id = InstancesId(s.alloc_id());
            let v = s.next_version();
            let batch = InstanceBatch3D {
                name,
                mesh,
                lods: Vec::new(),
                mat,
                visible: true,
                cast_shadows: true,
                frustum_cull: true,
                collidable: true,
                clippable: true,
                transforms,
            };
            s.instance_batches.insert(id, InstanceBatchRecord {
                batch, version: v,
                #[cfg(feature = "animation")]
                animation: None,
            });
            s.touch(Change::Instances);
            id
        })
    }

    /// 整批替换世界变换。同长度替换复用渲染分组。
    pub fn set_instances(&self, id: InstancesId, transforms: impl AsRef<[Transform3D]>) {
        let next = InstanceTransforms::new(transforms.as_ref());
        self.edit(|s| {
            let version = s.next_version();
            let rec = s.instance_batches.get_mut(&id)?;
            if rec.batch.transforms.len() != next.len() {
                rec.version = version;
            }
            let previous = rec.batch.transforms.replace(next);
            s.touch(Change::Instances);
            Some(previous)
        });
    }

    /// 移动一个实例，返回是否发生改动。
    pub fn set_instance(&self, id: InstancesId, index: usize, transform: Transform3D) -> Result<bool, InstanceError> {
        self.set_instance_range(id, index, std::slice::from_ref(&transform))
    }

    /// 一次提交连续变换，越界时整次拒绝。
    pub fn set_instance_range(&self, id: InstancesId, start: usize, values: &[Transform3D]) -> Result<bool, InstanceError> {
        self.patch_instances(id, |len| {
            if start > len || values.len() > len - start {
                return Err(InstanceError::OutOfBounds { index: start.max(len), len });
            }
            Ok((start..).zip(values.iter().copied()))
        })
    }

    /// 一次提交任意顺序的稀疏变换。重复下标取最后一次。整批校验后仅通知一次。
    pub fn update_instances(&self, id: InstancesId, updates: &[(usize, Transform3D)]) -> Result<bool, InstanceError> {
        let mut sorted;
        let unique = if updates.windows(2).all(|w| w[0].0 < w[1].0) {
            updates
        } else {
            sorted = updates.to_vec();
            sorted.reverse();
            sorted.sort_by_key(|pair| pair.0);
            sorted.dedup_by_key(|pair| pair.0);
            &sorted
        };
        self.patch_instances(id, |len| {
            if let Some(&(index, _)) = unique.last() && index >= len {
                return Err(InstanceError::OutOfBounds { index, len });
            }
            Ok(unique.iter().copied())
        })
    }

    fn patch_instances<I: Iterator<Item = (usize, Transform3D)>>(
        &self,
        id: InstancesId,
        validate: impl FnOnce(usize) -> Result<I, InstanceError>,
    ) -> Result<bool, InstanceError> {
        self.edit(|s| s.patch_instances(id, validate))
    }

    /// 移除独立实例批次
    pub fn remove_instances(&self, id: InstancesId) {
        self.edit(|s| {
            if s.instance_batches.remove(&id).is_some() {
                s.touch(Change::Instances);
            }
        });
    }

    /// 设置独立实例批次是否可见
    pub fn set_instances_visible(&self, id: InstancesId, visible: bool) {
        self.edit(|s| {
            let v = s.next_version();
            if let Some(rec) = s.instance_batches.get_mut(&id)
                && rec.batch.visible != visible
            {
                rec.batch.visible = visible;
                rec.version = v;
                s.touch(Change::Instances);
            }
        });
    }

    /// 读取独立实例批次是否可见（不存在时返回 `false`）
    pub fn is_instances_visible(&self, id: InstancesId) -> bool {
        self.lock().instance_batches.get(&id).is_some_and(|r| r.batch.visible)
    }

    /// 设置独立实例批次是否投射阴影
    pub fn set_instances_cast_shadows(&self, id: InstancesId, cast: bool) {
        self.edit(|s| {
            let v = s.next_version();
            if let Some(rec) = s.instance_batches.get_mut(&id)
                && rec.batch.cast_shadows != cast
            {
                rec.batch.cast_shadows = cast;
                rec.version = v;
                s.touch(Change::Instances);
            }
        });
    }

    /// 配置独立实例批次的多级距离细节层次（按每个实例到相机的距离切换对应网格）
    pub fn set_instances_lods(&self, id: InstancesId, mut lods: Vec<LodLevel>) {
        lods.sort_by(|a, b| a.min_distance.total_cmp(&b.min_distance));
        self.edit(|s| {
            let v = s.next_version();
            if let Some(rec) = s.instance_batches.get_mut(&id)
                && rec.batch.lods != lods
            {
                #[cfg(feature = "animation")]
                if !lods.is_empty() {rec.animation=None;}
                rec.batch.lods = lods;
                rec.version = v;
                s.touch(Change::Instances);
            }
        });
    }

    /// 设置独立实例批次是否受场景剖切平面与剖切盒影响（默认 `true`）
    pub fn set_instances_clippable(&self, id: InstancesId, clippable: bool) {
        self.edit(|s| {
            let v = s.next_version();
            if let Some(rec) = s.instance_batches.get_mut(&id)
                && rec.batch.clippable != clippable
            {
                rec.batch.clippable = clippable;
                rec.version = v;
                s.touch(Change::Instances);
            }
        });
    }

    /// 读取独立实例批次是否受剖切影响（不存在时返回 `false`）
    pub fn is_instances_clippable(&self, id: InstancesId) -> bool {
        self.lock().instance_batches.get(&id).is_some_and(|r| r.batch.clippable)
    }

    /// 设置独立实例批次是否参与视锥与遮挡剔除（默认 `true`）
    pub fn set_instances_frustum_cull(&self, id: InstancesId, enabled: bool) {
        self.edit(|s| {
            let v = s.next_version();
            if let Some(rec) = s.instance_batches.get_mut(&id)
                && rec.batch.frustum_cull != enabled
            {
                rec.batch.frustum_cull = enabled;
                rec.version = v;
                s.touch(Change::Instances);
            }
        });
    }

    /// 设置独立实例批次是否参与球体/胶囊体防穿墙碰撞（默认 `true`）
    pub fn set_instances_collidable(&self, id: InstancesId, collidable: bool) {
        self.edit(|s| {
            if let Some(rec) = s.instance_batches.get_mut(&id)
                && rec.batch.collidable != collidable
            {
                rec.batch.collidable = collidable;
                s.touch(Change::Instances);
            }
        });
    }

    /// 切换独立实例批次使用的物理材质
    pub fn set_instances_material3d(&self, id: InstancesId, mat: MaterialId) {
        self.edit(|s| {
            let v = s.next_version();
            if let Some(rec) = s.instance_batches.get_mut(&id)
                && rec.batch.mat != mat
            {
                rec.batch.mat = mat;
                rec.version = v;
                s.touch(Change::Instances);
            }
        });
    }

    /// 查询独立实例批次当前的实例数量（不存在时返回 `0`）
    pub fn instances_len(&self, id: InstancesId) -> usize {
        self.lock().instance_batches.get(&id).map_or(0, |r| r.batch.transforms.len())
    }

    /// 读取独立实例批次当前的变换列表引用
    pub fn instances_transforms(&self, id: InstancesId) -> Option<InstanceTransforms> {
        self.lock().instance_batches.get(&id).map(|r| r.batch.transforms.clone())
    }

    /// 读取独立实例批次名称
    pub fn instances_name(&self, id: InstancesId) -> Option<String> {
        self.lock().instance_batches.get(&id).map(|r| r.batch.name.clone())
    }
}

impl super::SceneInner {
    pub(crate) fn patch_instances<I: Iterator<Item = (usize, Transform3D)>>(
        &mut self,
        id: InstancesId,
        validate: impl FnOnce(usize) -> Result<I, InstanceError>,
    ) -> Result<bool, InstanceError> {
        let rec = self.instance_batches.get_mut(&id).ok_or(InstanceError::MissingBatch(id))?;
        let values = &mut rec.batch.transforms;
        let updates = validate(values.len())?;
        let changed = values.patch(updates);
        if changed {
            self.touch(Change::Instances);
        }
        Ok(changed)
    }
}
