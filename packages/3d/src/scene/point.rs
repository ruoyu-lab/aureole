//! 可长期保存的三维点。不依赖相机、编辑器或渲染器。

use crate::{DVec3, Mat4, PickHit, PickItem, Vec3};
use super::SceneQuery;

/// 绝对位置或跟随刚体变换的局部点。实例以槽位标识，应用重排槽位时应同步重绑。
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ScenePoint {
    /// 双精度世界坐标，不随场景原点切换而漂移
    Absolute(DVec3),
    /// 相对节点或实例的局部坐标
    Local {
        /// 所属节点或实例
        item: PickItem,
        /// 局部位置
        position: Vec3,
    },
}

impl PickHit {
    /// 与框选和 GPU 拾取统一的命中标识
    pub fn item(&self) -> PickItem {
        PickItem { node: self.node, instances: self.instances, instance: self.instance }
    }
}

impl SceneQuery {
    /// 取可见网格节点或实例的世界矩阵。下标或目标失效时返回空。
    pub fn item_matrix(&self, item: PickItem) -> Option<Mat4> {
        if let Some(id) = item.instances {
            let index = self.instance_batches.binary_search_by_key(&id, |b| b.id).ok()?;
            return Some(self.instance_batches[index].transforms.get(item.instance?)?.to_mat4());
        }
        let index = self.nodes.binary_search_by_key(&item.node, |n| n.id).ok()?;
        let node = &self.nodes[index];
        match item.instance {
            Some(i) => Some(node.world * node.instances.get(i)?.transform.to_mat4()),
            None => Some(node.world),
        }
    }

    /// 将相对当前原点的世界坐标绑定在可见物体上。变换不可逆时返回空。
    pub fn bind_point(&self, item: PickItem, world: Vec3) -> Option<ScenePoint> {
        let position = self.item_matrix(item)?.inverse()?.transform_point3(world);
        Some(ScenePoint::Local { item, position })
    }

    /// 将当前场景坐标转换为绝对位置。
    pub fn absolute_point(&self, world: Vec3) -> ScenePoint {
        ScenePoint::Absolute(self.origin + DVec3::from(world))
    }

    /// 在当前快照中还原位置，供测量、标注、物体附着点和空间查询使用。
    pub fn resolve_point(&self, point: ScenePoint) -> Option<Vec3> {
        match point {
            ScenePoint::Absolute(p) => Some((p - self.origin).as_vec3()),
            ScenePoint::Local { item, position } => Some(self.item_matrix(item)?.transform_point3(position)),
        }
    }
}
