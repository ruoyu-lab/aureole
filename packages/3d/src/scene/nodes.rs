//! 场景节点增删、层级关系、变换与属性修改方法。
//! 由 `scene/mod.rs` 拆出，未开启历史记录时全部走单分支无拷贝热路径。

use std::sync::Arc;

use crate::scene::Change;
#[cfg(feature = "editing")]
use crate::history::{SceneOp, TransformDelta};
use crate::lines::{LineStyle, PointStyle};
use crate::math::{DVec3, Mat4, Transform3D, Vec3};

use super::Scene3D;
use super::query::{MAX_DEPTH, WorldCache, compute_skin_palette_inner};
use super::types::{LinesId, LodLevel, MaterialId, MeshId, Node3D, NodeId, PointsId, SkinId};

impl Scene3D {
    fn insert_node_full(
        &self,
        name: String,
        mesh: Option<MeshId>,
        mat: Option<MaterialId>,
        lines: Option<(LinesId, LineStyle)>,
        points: Option<(PointsId, PointStyle)>,
        transform: Transform3D,
    ) -> NodeId {
        self.edit(|s| {
            let id = NodeId(s.alloc_id());
            let node = Node3D {
                name,
                parent: None,
                transform,
                mesh,
                lods: Vec::new(),
                mat,
                visible: true,
                cast_shadows: mesh.is_some(),
                frustum_cull: true,
                collidable: true,
                clippable: true,
                instances: Arc::from([]),
                skin: None,
                morph_weights: Vec::new(),
                lines,
                points,
                anchor: None,
            };
            #[cfg(feature = "editing")]
            if s.history.is_some() {
                s.push_history("添加节点", SceneOp::AddNode { id, node: Box::new(node.clone()) });
            }
            s.nodes.insert(id, node);
            s.touch(Change::Structure);
            id
        })
    }

    /// 添加一个画线的节点（线宽按屏幕像素，离多远都一样粗）
    pub fn add_line_node(&self, name: impl Into<String>, lines: LinesId, style: LineStyle, transform: Transform3D) -> NodeId {
        self.insert_node_full(name.into(), None, None, Some((lines, style)), None, transform)
    }

    /// 添加一个画点的节点（点的大小按屏幕像素）
    pub fn add_point_node(&self, name: impl Into<String>, points: PointsId, style: PointStyle, transform: Transform3D) -> NodeId {
        self.insert_node_full(name.into(), None, None, None, Some((points, style)), transform)
    }

    /// 改线节点的样式
    pub fn set_line_style(&self, id: NodeId, style: LineStyle) {
        self.edit(|s| {
            if let Some((_, current)) = s.nodes.get_mut(&id).and_then(|n| n.lines.as_mut())
                && *current != style
            {
                #[cfg(feature = "editing")]
                if s.history.is_some() {
                    let before = *current;
                    *current = style;
                    s.push_history("修改线样式", SceneOp::SetLineStyle { id, before, after: style });
                    s.touch(Change::Structure);
                    return;
                }
                *current = style;
                s.touch(Change::Structure);
            }
        });
    }

    /// 改点节点的样式
    pub fn set_point_style(&self, id: NodeId, style: PointStyle) {
        self.edit(|s| {
            if let Some((_, current)) = s.nodes.get_mut(&id).and_then(|n| n.points.as_mut())
                && *current != style
            {
                #[cfg(feature = "editing")]
                if s.history.is_some() {
                    let before = *current;
                    *current = style;
                    s.push_history("修改点样式", SceneOp::SetPointStyle { id, before, after: style });
                    s.touch(Change::Structure);
                    return;
                }
                *current = style;
                s.touch(Change::Structure);
            }
        });
    }

    /// 添加一个带网格和材质的渲染节点
    pub fn add_mesh_node(&self, name: impl Into<String>, mesh: MeshId, mat: MaterialId, transform: Transform3D) -> NodeId {
        self.insert_node_full(name.into(), Some(mesh), Some(mat), None, None, transform)
    }

    /// 添加一个纯分组空节点（用于承载子节点层级变换）
    pub fn add_group_node(&self, name: impl Into<String>, transform: Transform3D) -> NodeId {
        self.insert_node_full(name.into(), None, None, None, None, transform)
    }

    /// 改一个节点的一项：值变了才算修改（未开历史时单分支无拷贝）
    #[inline]
    fn set_node_field<T: PartialEq + Clone>(
        &self,
        id: NodeId,
        change: Change,
        value: T,
        field: impl FnOnce(&mut Node3D) -> &mut T,
        #[cfg(feature = "editing")] label: &'static str,
        #[cfg(feature = "editing")] make_op: impl FnOnce(NodeId, T, T) -> SceneOp,
    ) {
        self.edit(|s| {
            if let Some(node) = s.nodes.get_mut(&id) {
                let slot = field(node);
                if *slot != value {
                    #[cfg(feature = "editing")]
                    if s.history.is_some() {
                        let before = slot.clone();
                        *slot = value.clone();
                        s.push_history(label, make_op(id, before, value));
                        s.touch(change);
                        return;
                    }
                    *slot = value;
                    s.touch(change);
                }
            }
        });
    }

    /// 为节点绑定或解除骨骼蒙皮
    pub fn set_node_skin(&self, id: NodeId, skin: Option<SkinId>) {
        self.set_node_field(
            id,
            Change::Structure,
            skin,
            |n| &mut n.skin,
            #[cfg(feature = "editing")]
            "设置蒙皮",
            #[cfg(feature = "editing")]
            |id, before, after| SceneOp::SetNodeSkin { id, before, after },
        );
    }

    /// 更新节点的变形目标权重（渲染时按权重混合顶点并上传 GPU）
    pub fn set_morph_weights(&self, id: NodeId, weights: Vec<f32>) {
        self.set_node_field(
            id,
            Change::Morph(id),
            weights,
            |n| &mut n.morph_weights,
            #[cfg(feature = "editing")]
            "修改变形权重",
            #[cfg(feature = "editing")]
            |id, before, after| SceneOp::SetMorphWeights { id, before, after },
        );
    }

    /// 读取节点当前绑定的主网格编号
    pub fn node_mesh(&self, id: NodeId) -> Option<MeshId> {
        self.lock().nodes.get(&id).and_then(|n| n.mesh)
    }

    /// 读取节点的当前局部变换
    pub fn node_transform(&self, id: NodeId) -> Option<Transform3D> {
        self.lock().nodes.get(&id).map(|n| n.transform)
    }

    /// 读取节点的当前 Morph Targets 权重
    pub fn node_morph_weights(&self, id: NodeId) -> Option<Vec<f32>> {
        self.lock().nodes.get(&id).map(|n| n.morph_weights.clone())
    }

    /// 读取节点名称
    pub fn node_name(&self, id: NodeId) -> Option<String> {
        self.lock().nodes.get(&id).map(|n| n.name.clone())
    }

    /// 读取节点的父级编号
    pub fn node_parent(&self, id: NodeId) -> Option<NodeId> {
        self.lock().nodes.get(&id).and_then(|n| n.parent)
    }

    /// 节点自己和所有祖先都可见时才算看得见（隐藏一个分组，下面的节点一起隐藏）
    pub fn is_node_visible(&self, id: NodeId) -> bool {
        let s = self.lock();
        let mut cur = Some(id);
        let mut depth = 0;
        while let Some(cid) = cur {
            let Some(node) = s.nodes.get(&cid) else { return false };
            if !node.visible {
                return false;
            }
            cur = node.parent;
            depth += 1;
            if depth > MAX_DEPTH {
                break;
            }
        }
        true
    }

    /// 读取节点在世界空间中的原点位置
    pub fn node_world_position(&self, id: NodeId) -> Option<Vec3> {
        let world = self.world_matrix(id)?;
        Some(world.transform_point3(Vec3::ZERO))
    }

    /// 切换节点所绑定的物理材质编号
    pub fn set_node_material3d(&self, id: NodeId, mat: Option<MaterialId>) {
        self.edit(|s| {
            let Some(node) = s.nodes.get_mut(&id) else { return };
            if node.mat == mat {
                return;
            }
            #[cfg(feature = "editing")]
            let before = node.mat;
            node.mat = mat;
            #[cfg(feature = "editing")]
            if s.history.is_some() {
                s.push_history("切换节点材质", SceneOp::SetNodeMat { id, before, after: mat });
            }
            s.touch(Change::Binding(id));
        });
    }

    /// 计算蒙皮网格节点在当前骨架姿态下的蒙皮矩阵调色板（`inv(mesh_world) * joint_world[i] * inverse_bind[i]`）
    pub fn compute_skin_palette(&self, mesh_node: NodeId, skin_id: SkinId) -> Vec<Mat4> {
        let s = self.lock();
        let mut worlds = WorldCache::new(&s.nodes);
        compute_skin_palette_inner(&mut worlds, &s.skins, mesh_node, skin_id)
    }

    /// 设置节点的父级（自动防止循环挂载）
    pub fn set_parent(&self, child: NodeId, parent: Option<NodeId>) {
        self.edit(|s| {
            if let Some(mut p) = parent {
                let mut depth = 0;
                while p != child {
                    match s.nodes.get(&p).and_then(|n| n.parent) {
                        Some(up) => p = up,
                        None => break,
                    }
                    depth += 1;
                    if depth > MAX_DEPTH {
                        return;
                    }
                }
                if p == child {
                    return;
                }
            }
            if let Some(node) = s.nodes.get_mut(&child)
                && node.parent != parent
            {
                #[cfg(feature = "editing")]
                if s.history.is_some() {
                    let before_parent = node.parent;
                    let before_anchor = node.anchor;
                    node.parent = parent;
                    if parent.is_some() {
                        node.anchor = None;
                    }
                    let after_anchor = node.anchor;
                    s.push_history(
                        "调整层级",
                        SceneOp::SetParent { id: child, before_parent, before_anchor, after_parent: parent, after_anchor },
                    );
                    s.touch(Change::Structure);
                    return;
                }
                node.parent = parent;
                // 锚点只对根节点有用：挂到别的节点下面以后平移就是相对父节点的
                if parent.is_some() {
                    node.anchor = None;
                }
                s.touch(Change::Structure);
            }
        });
    }

    /// 更新节点局部变换（有锚点的根节点，锚点跟着新的平移走）
    pub fn set_transform(&self, id: NodeId, transform: Transform3D) {
        self.edit(|s| {
            let origin = s.origin;
            if let Some(node) = s.nodes.get_mut(&id)
                && node.transform != transform
            {
                #[cfg(feature = "editing")]
                if s.history.is_some() {
                    let before_tf = node.transform;
                    let before_anchor = node.anchor;
                    node.transform = transform;
                    if node.anchor.is_some() && node.parent.is_none() {
                        node.anchor = Some(origin + DVec3::from(transform.translation));
                    }
                    let after_anchor = node.anchor;
                    s.push_history(
                        "变换节点",
                        SceneOp::SetTransform { id, before_tf, before_anchor, after_tf: transform, after_anchor },
                    );
                    s.mark_node_transform_dirty(id);
                    s.touch(Change::Transforms);
                    return;
                }
                node.transform = transform;
                if node.anchor.is_some() && node.parent.is_none() {
                    node.anchor = Some(origin + DVec3::from(transform.translation));
                }
                s.mark_node_transform_dirty(id);
                s.touch(Change::Transforms);
            }
        });
    }

    /// 批量更新多个节点的局部变换：只加一次锁、版本号最多递增一次、视口最多重画通知一次
    /// （有锚点的根节点同步更新锚点；适合每帧移动成百上千个物体的场景）
    pub fn set_transforms(&self, updates: &[(NodeId, Transform3D)]) {
        if updates.is_empty() {
            return;
        }
        self.edit(|s| s.set_transforms(updates));
    }

    /// 用双精度世界坐标摆一个根节点：平移由锚点减去场景原点得出，挪原点时精确重算
    pub fn set_node_anchor(&self, id: NodeId, anchor: DVec3) {
        self.edit(|s| {
            let origin = s.origin;
            if let Some(node) = s.nodes.get_mut(&id) {
                #[cfg(feature = "editing")]
                if s.history.is_some() {
                    let before_anchor = node.anchor;
                    let before_tf = node.transform;
                    node.anchor = Some(anchor);
                    if node.parent.is_none() {
                        node.transform.translation = (anchor - origin).as_vec3();
                    }
                    let after_tf = node.transform;
                    s.push_history(
                        "设置节点锚点",
                        SceneOp::SetNodeAnchor { id, before_anchor, before_tf, after_anchor: Some(anchor), after_tf },
                    );
                    s.mark_node_transform_dirty(id);
                    s.touch(Change::Transforms);
                    return;
                }
                node.anchor = Some(anchor);
                if node.parent.is_none() {
                    node.transform.translation = (anchor - origin).as_vec3();
                }
                s.mark_node_transform_dirty(id);
                s.touch(Change::Transforms);
            }
        });
    }

    /// 节点的锚点（没设过是 `None`）
    pub fn node_anchor(&self, id: NodeId) -> Option<DVec3> {
        self.lock().nodes.get(&id).and_then(|n| n.anchor)
    }

    /// 节点原点的双精度世界坐标（有锚点的根节点直接给锚点，不经过单精度）
    pub fn node_world_position_f64(&self, id: NodeId) -> Option<DVec3> {
        {
            let s = self.lock();
            let node = s.nodes.get(&id)?;
            if let (Some(anchor), None) = (node.anchor, node.parent) {
                return Some(anchor);
            }
        }
        let local = self.node_world_position(id)?;
        Some(self.origin() + DVec3::from(local))
    }

    /// 切换节点可见性（隐藏分组时下面的节点一起隐藏）
    pub fn set_visible(&self, id: NodeId, visible: bool) {
        self.set_node_field(
            id,
            Change::Structure,
            visible,
            |n| &mut n.visible,
            #[cfg(feature = "editing")]
            "切换可见性",
            #[cfg(feature = "editing")]
            |id, before, after| SceneOp::SetVisible { id, before, after },
        );
    }

    /// 切换节点是否投射阴影
    pub fn set_cast_shadows(&self, id: NodeId, cast: bool) {
        self.set_node_field(
            id,
            Change::Structure,
            cast,
            |n| &mut n.cast_shadows,
            #[cfg(feature = "editing")]
            "切换投射阴影",
            #[cfg(feature = "editing")]
            |id, before, after| SceneOp::SetCastShadows { id, before, after },
        );
    }

    /// 配置节点的多级距离 LOD（渲染时按节点到相机的距离选用满足 `dist >= min_distance` 的最高一档）
    ///
    /// 传入空列表即可清除 LOD 并回退至主网格；列表会自动按 `min_distance` 升序排序。
    pub fn set_node_lods(&self, id: NodeId, mut lods: Vec<LodLevel>) {
        lods.sort_by(|a, b| a.min_distance.total_cmp(&b.min_distance));
        self.set_node_field(
            id,
            Change::Structure,
            lods,
            |n| &mut n.lods,
            #[cfg(feature = "editing")]
            "修改细节层级",
            #[cfg(feature = "editing")]
            |id, before, after| SceneOp::SetNodeLods { id, before, after },
        );
    }

    /// 设置节点是否参与视锥体剔除（默认 `true`；超大天空罩、特殊变形体可设为 `false`）
    pub fn set_frustum_cull(&self, id: NodeId, enabled: bool) {
        self.set_node_field(
            id,
            Change::Structure,
            enabled,
            |n| &mut n.frustum_cull,
            #[cfg(feature = "editing")]
            "设置视锥剔除",
            #[cfg(feature = "editing")]
            |id, before, after| SceneOp::SetFrustumCull { id, before, after },
        );
    }

    /// 设置节点是否参与球体 / 胶囊体碰撞（默认 `true`；装饰性薄片或不挡漫游的节点可设为 `false`）
    pub fn set_collidable(&self, id: NodeId, collidable: bool) {
        self.set_node_field(
            id,
            Change::Structure,
            collidable,
            |n| &mut n.collidable,
            #[cfg(feature = "editing")]
            "设置碰撞开关",
            #[cfg(feature = "editing")]
            |id, before, after| SceneOp::SetCollidable { id, before, after },
        );
    }

    /// 设置节点是否受场景剖切平面和剖切盒影响（默认 `true`；参考辅助物体、标注等可设为 `false`）
    pub fn set_clippable(&self, id: NodeId, clippable: bool) {
        self.set_node_field(
            id,
            Change::Structure,
            clippable,
            |n| &mut n.clippable,
            #[cfg(feature = "editing")]
            "设置剖切开关",
            #[cfg(feature = "editing")]
            |id, before, after| SceneOp::SetClippable { id, before, after },
        );
    }

    /// 读取节点是否可被剖切（节点不存在时返回 `false`）
    pub fn is_clippable(&self, id: NodeId) -> bool {
        self.lock().nodes.get(&id).is_some_and(|n| n.clippable)
    }

    /// 移除节点；它的子节点挂到它原来的父节点上（世界位置可能跟着变）
    pub fn remove_node(&self, id: NodeId) {
        self.edit(|s| {
            if let Some(removed) = s.nodes.remove(&id) {
                s.touch(Change::Structure);
                if s.hover == Some(id) || s.selection.contains(&id) {
                    s.versions.selection = s.revision;
                }
                #[cfg(feature = "editing")]
                if s.edit_target == Some(id) || s.element_selections.contains_key(&id) {
                    s.versions.overlays = s.revision;
                }
                #[cfg(feature = "editing")]
                if s.history.is_some() {
                    s.finish_remove_node_with_history(id, removed);
                    return;
                }
                for node in s.nodes.values_mut() {
                    if node.parent == Some(id) {
                        node.parent = removed.parent;
                    }
                }
                s.selection.retain(|&sel| sel != id);
                #[cfg(feature = "editing")]
                {
                    s.element_selections.remove(&id);
                    if s.edit_target == Some(id) {
                        s.edit_target = None;
                        s.edit_mode = crate::editing::ElementMode::Object;
                    }
                }
                if s.hover == Some(id) {
                    s.hover = None;
                }
            }
        });
    }
}

impl super::SceneInner {
    pub(crate) fn set_transforms(&mut self, updates: &[(NodeId, Transform3D)]) {
        let origin = self.origin;
        #[cfg(feature = "editing")]
        if self.history.is_some() {
            let mut entries = Vec::with_capacity(updates.len());
            for &(id, transform) in updates {
                if let Some(node) = self.nodes.get_mut(&id)
                    && node.transform != transform
                {
                    let before_tf = node.transform;
                    let before_anchor = node.anchor;
                    node.transform = transform;
                    if node.anchor.is_some() && node.parent.is_none() {
                        node.anchor = Some(origin + DVec3::from(transform.translation));
                    }
                    entries.push(TransformDelta {
                        id,
                        before_tf,
                        before_anchor,
                        after_tf: transform,
                        after_anchor: node.anchor,
                    });
                }
            }
            if !entries.is_empty() {
                self.mark_transforms_dirty(entries.iter().map(|entry| entry.id));
                self.push_history("批量变换", SceneOp::SetTransforms { entries });
                self.touch(Change::Transforms);
            }
            return;
        }
        let mut changed = Vec::new();
        for &(id, transform) in updates {
            if let Some(node) = self.nodes.get_mut(&id)
                && node.transform != transform
            {
                node.transform = transform;
                if node.anchor.is_some() && node.parent.is_none() {
                    node.anchor = Some(origin + DVec3::from(transform.translation));
                }
                changed.push(id);
            }
        }
        if !changed.is_empty() {
            self.mark_transforms_dirty(changed.into_iter());
            self.touch(Change::Transforms);
        }
    }
}
