//! 可逆场景操作枚举（[`SceneOp`]）、内存字节估算、撤销/重做重放与连续合并压缩逻辑。

use std::sync::Arc;

use crate::editing::deform::VertexPatch;
use crate::editing::{EditSource, ElementMode, ElementSelection};
use crate::geometry::{MeshData, Vertex3D};
use crate::light::{DirectionalLight, Environment3D, GroundGrid, PointLight, SpotLight};
use crate::lines::{LineSet, LineStyle, PointSet, PointStyle};
use crate::math::{DVec3, Transform3D, Vec3};
use crate::pbr::{Material3D, ShadingMode};
use crate::scene::{
    ClipBox, ClipPlane, InstanceData, LinesId, LodLevel, MaterialId, MaterialRecord, MeshId, MeshRecord, MeshStream, Node3D, NodeId,
    PointsId, SceneInner, SelectionStyle, ShaderId, ShaderRecord, ShapeRecord, Skin3D, SkinId, TextureId, TextureRecord,
    TextureSource,
};

/// 单条节点的变换前后快照（供批量变换历史记录使用）
#[derive(Clone, Copy)]
pub(crate) struct TransformDelta {
    pub(crate) id: NodeId,
    pub(crate) before_tf: Transform3D,
    pub(crate) before_anchor: Option<DVec3>,
    pub(crate) after_tf: Transform3D,
    pub(crate) after_anchor: Option<DVec3>,
}

/// 锁外恢复派生网格，同时重建匹配这次精度的来源表。
pub(super) struct Rebuild {
    source: EditSource,
    bake: bool,
}

pub(super) type Rebuilt = (Rebuild, (EditSource, Arc<MeshData>));

impl Rebuild {
    pub(super) fn run(&self) -> (EditSource, Arc<MeshData>) {
        let input = self.source.clone();
        let result = if self.bake { input.bake(|| false) } else { input.interactive() };
        result.expect("历史只记录已成功求值的输入")
    }
}

/// 单条可逆场景操作
#[derive(Clone)]
pub(crate) enum SceneOp {
    AddMesh {
        id: MeshId,
        stream: Option<MeshStream>,
        data: Arc<MeshData>,
        edit_mesh: Option<EditSource>,
    },
    MoveVertices { id: MeshId, before: VertexPatch, after: VertexPatch },
    ReplaceMesh {
        id: MeshId,
        before_stream: Option<MeshStream>,
        before_data: Option<Arc<MeshData>>,
        before_edit: Option<EditSource>,
        after_data: Option<Arc<MeshData>>,
        after_edit: Option<EditSource>,
        bake: bool,
    },
    RemoveMesh {
        id: MeshId,
        stream: Option<MeshStream>,
        data: Arc<MeshData>,
        edit_mesh: Option<EditSource>,
    },
    UpdateMeshVertices {
        id: MeshId,
        first_vertex: usize,
        before: Vec<Vertex3D>,
        after: Vec<Vertex3D>,
        before_edit: Option<EditSource>,
    },
    UpdateMeshCustom {
        id: MeshId,
        first_vertex: usize,
        before_len: usize,
        before: Vec<[f32; 4]>,
        after: Vec<[f32; 4]>,
    },
    AddTexture {
        id: TextureId,
        source: TextureSource,
    },
    RemoveTexture {
        id: TextureId,
        source: TextureSource,
    },
    AddMaterial {
        id: MaterialId,
        mat: Material3D,
    },
    UpdateMaterial {
        id: MaterialId,
        before: Material3D,
        after: Material3D,
    },
    RemoveMaterial {
        id: MaterialId,
        mat: Material3D,
    },
    AddShader {
        id: ShaderId,
        source: Arc<str>,
    },
    ReplaceShader {
        id: ShaderId,
        before: Arc<str>,
        after: Arc<str>,
    },
    RemoveShader {
        id: ShaderId,
        source: Arc<str>,
    },
    AddLines {
        id: LinesId,
        data: Arc<LineSet>,
    },
    ReplaceLines {
        id: LinesId,
        before: Arc<LineSet>,
        after: Arc<LineSet>,
    },
    RemoveLines {
        id: LinesId,
        data: Arc<LineSet>,
    },
    AddPoints {
        id: PointsId,
        data: Arc<PointSet>,
    },
    ReplacePoints {
        id: PointsId,
        before: Arc<PointSet>,
        after: Arc<PointSet>,
    },
    RemovePoints {
        id: PointsId,
        data: Arc<PointSet>,
    },
    AddSkin {
        id: SkinId,
        skin: Skin3D,
    },
    AddNode {
        id: NodeId,
        node: Box<Node3D>,
    },
    RemoveNode {
        id: NodeId,
        node: Box<Node3D>,
        reparented_children: Vec<NodeId>,
        before_selection: Vec<NodeId>,
        before_element_selection: Option<ElementSelection>,
    },
    SetTransform {
        id: NodeId,
        before_tf: Transform3D,
        before_anchor: Option<DVec3>,
        after_tf: Transform3D,
        after_anchor: Option<DVec3>,
    },
    SetTransforms {
        entries: Vec<TransformDelta>,
    },
    SetParent {
        id: NodeId,
        before_parent: Option<NodeId>,
        before_anchor: Option<DVec3>,
        after_parent: Option<NodeId>,
        after_anchor: Option<DVec3>,
    },
    SetNodeAnchor {
        id: NodeId,
        before_anchor: Option<DVec3>,
        before_tf: Transform3D,
        after_anchor: Option<DVec3>,
        after_tf: Transform3D,
    },
    SetNodeMat {
        id: NodeId,
        before: Option<MaterialId>,
        after: Option<MaterialId>,
    },
    SetNodeSkin {
        id: NodeId,
        before: Option<SkinId>,
        after: Option<SkinId>,
    },
    SetMorphWeights {
        id: NodeId,
        before: Vec<f32>,
        after: Vec<f32>,
    },
    SetVisible {
        id: NodeId,
        before: bool,
        after: bool,
    },
    SetCastShadows {
        id: NodeId,
        before: bool,
        after: bool,
    },
    SetNodeLods {
        id: NodeId,
        before: Vec<LodLevel>,
        after: Vec<LodLevel>,
    },
    SetFrustumCull {
        id: NodeId,
        before: bool,
        after: bool,
    },
    SetCollidable {
        id: NodeId,
        before: bool,
        after: bool,
    },
    SetClippable {
        id: NodeId,
        before: bool,
        after: bool,
    },
    SetInstances {
        id: NodeId,
        before: Arc<[InstanceData]>,
        after: Arc<[InstanceData]>,
    },
    SetLineStyle {
        id: NodeId,
        before: LineStyle,
        after: LineStyle,
    },
    SetPointStyle {
        id: NodeId,
        before: PointStyle,
        after: PointStyle,
    },
    SetOrigin {
        before_origin: DVec3,
        after_origin: DVec3,
        before_nodes: Vec<(NodeId, Vec3)>,
        after_nodes: Vec<(NodeId, Vec3)>,
        before_points: Vec<Vec3>,
        after_points: Vec<Vec3>,
        before_spots: Vec<Vec3>,
        after_spots: Vec<Vec3>,
        before_clips: Vec<ClipPlane>,
        after_clips: Vec<ClipPlane>,
        before_box: Option<ClipBox>,
        after_box: Option<ClipBox>,
    },
    SetAutoOrigin {
        before: Option<f32>,
        after: Option<f32>,
    },
    SetClipPlanes {
        before: Vec<ClipPlane>,
        after: Vec<ClipPlane>,
    },
    SetClipBox {
        before: Option<ClipBox>,
        after: Option<ClipBox>,
    },
    SetSelection {
        before: Vec<NodeId>,
        after: Vec<NodeId>,
    },
    SetElementSelection {
        node: NodeId,
        before: ElementSelection,
        after: ElementSelection,
    },
    SetSelectionStyle {
        before: SelectionStyle,
        after: SelectionStyle,
    },
    SetEnvironment {
        before: Box<Environment3D>,
        after: Box<Environment3D>,
        rebuild_env: bool,
    },
    SetDirectionalLight {
        before: Option<DirectionalLight>,
        after: Option<DirectionalLight>,
    },
    SetPointLights {
        before: Vec<PointLight>,
        after: Vec<PointLight>,
    },
    SetSpotLights {
        before: Vec<SpotLight>,
        after: Vec<SpotLight>,
    },
    SetGrid {
        before: GroundGrid,
        after: GroundGrid,
    },
    SetShadingMode {
        before: ShadingMode,
        after: ShadingMode,
    },
}

fn mesh_data_bytes(m: &MeshData) -> usize {
    m.vertices.len() * std::mem::size_of::<Vertex3D>()
        + m.indices.len() * std::mem::size_of::<u32>()
        + m.custom.len() * 16
        + m.skin_weights.as_ref().map_or(0, |w| w.len() * 24)
        + m.morph_targets.iter().map(|t| t.position_deltas.len() * 12).sum::<usize>()
}

fn opt_mesh_bytes(data: &Option<Arc<MeshData>>, edit: &Option<EditSource>) -> usize {
    data.as_ref().map_or(0, |d| mesh_data_bytes(d)) + edit.as_ref().map_or(0, EditSource::estimated_bytes)
}

fn texture_source_bytes(s: &TextureSource) -> usize {
    match s {
        TextureSource::Static(d) => d.rgba.len(),
        TextureSource::Ui(_) => 64,
    }
}

fn lines_bytes(l: &LineSet) -> usize {
    l.positions.len() * 12 + l.colors.len() * 16 + l.segments.len() * 8
}

fn points_bytes(p: &PointSet) -> usize {
    p.positions.len() * 12 + p.colors.len() * 16
}

impl SceneOp {
    pub(crate) fn estimated_bytes(&self) -> usize {
        let base = std::mem::size_of::<Self>();
        let extra = match self {
            Self::AddMesh { data, edit_mesh, .. } | Self::RemoveMesh { data, edit_mesh, .. } => {
                mesh_data_bytes(data) + edit_mesh.as_ref().map_or(0, EditSource::estimated_bytes)
            }
            Self::MoveVertices { before, after, .. } => before.estimated_bytes() + after.estimated_bytes(),
            Self::ReplaceMesh { before_data, before_edit, after_data, after_edit, .. } => {
                opt_mesh_bytes(before_data, before_edit) + opt_mesh_bytes(after_data, after_edit)
            }
            Self::UpdateMeshVertices { before, after, before_edit, .. } => {
                (before.len() + after.len()) * std::mem::size_of::<Vertex3D>()
                    + before_edit.as_ref().map_or(0, EditSource::estimated_bytes)
            }
            Self::UpdateMeshCustom { before, after, .. } => (before.len() + after.len()) * 16,
            Self::AddTexture { source, .. } | Self::RemoveTexture { source, .. } => texture_source_bytes(source),
            Self::AddShader { source, .. } | Self::RemoveShader { source, .. } => source.len(),
            Self::ReplaceShader { before, after, .. } => before.len() + after.len(),
            Self::AddLines { data, .. } | Self::RemoveLines { data, .. } => lines_bytes(data),
            Self::ReplaceLines { before, after, .. } => lines_bytes(before) + lines_bytes(after),
            Self::AddPoints { data, .. } | Self::RemovePoints { data, .. } => points_bytes(data),
            Self::ReplacePoints { before, after, .. } => points_bytes(before) + points_bytes(after),
            Self::AddSkin { skin, .. } => skin.joints.len() * 4 + skin.inverse_bind_matrices.len() * 64,
            Self::AddNode { node, .. } => {
                node.name.len() + node.instances.len() * std::mem::size_of::<InstanceData>() + node.morph_weights.len() * 4
            }
            Self::RemoveNode { node, reparented_children, before_selection, before_element_selection, .. } => {
                node.name.len()
                    + node.instances.len() * std::mem::size_of::<InstanceData>()
                    + reparented_children.len() * 4
                    + before_selection.len() * 4
                    + before_element_selection.as_ref().map_or(0, ElementSelection::estimated_bytes)
            }
            Self::SetTransforms { entries } => entries.len() * 144,
            Self::SetMorphWeights { before, after, .. } => (before.len() + after.len()) * 4,
            Self::SetNodeLods { before, after, .. } => (before.len() + after.len()) * std::mem::size_of::<LodLevel>(),
            Self::SetInstances { before, after, .. } => (before.len() + after.len()) * std::mem::size_of::<InstanceData>(),
            Self::SetOrigin {
                before_nodes,
                after_nodes,
                before_points,
                after_points,
                before_spots,
                after_spots,
                before_clips,
                after_clips,
                ..
            } => {
                (before_nodes.len() + after_nodes.len()) * 16
                    + (before_points.len() + after_points.len() + before_spots.len() + after_spots.len()) * 12
                    + (before_clips.len() + after_clips.len()) * std::mem::size_of::<ClipPlane>()
            }
            Self::SetClipPlanes { before, after } => (before.len() + after.len()) * std::mem::size_of::<ClipPlane>(),
            Self::SetSelection { before, after } => (before.len() + after.len()) * 4,
            Self::SetElementSelection { before, after, .. } => before.estimated_bytes() + after.estimated_bytes(),
            Self::SetPointLights { before, after } => (before.len() + after.len()) * std::mem::size_of::<PointLight>(),
            Self::SetSpotLights { before, after } => (before.len() + after.len()) * std::mem::size_of::<SpotLight>(),
            Self::SetEnvironment { before, after, .. } => {
                2 * std::mem::size_of::<Environment3D>()
                    + before.hdr.as_ref().map_or(0, |h| h.rgba.len() * 4)
                    + after.hdr.as_ref().map_or(0, |h| h.rgba.len() * 4)
            }
            _ => 0,
        };
        base + extra
    }

    /// 若该操作在大网格重放时需要从 `EditMesh` 重建 `MeshData`，返回待构建的引用，供调用方在锁外完成三角化
    pub(super) fn pending_mesh_rebuild(&self, undo: bool) -> Option<Rebuild> {
        if let Self::ReplaceMesh { before_data, before_edit, after_data, after_edit, bake, .. } = self {
            let (target_data, target_edit) = if undo { (before_data, before_edit) } else { (after_data, after_edit) };
            if target_data.is_none()
                && let Some(source) = target_edit
            {
                return Some(Rebuild { source: source.clone(), bake: *bake && !undo });
            }
        }
        None
    }

    /// 重放单条操作（`undo == true` 执行逆操作，`undo == false` 执行正操作）
    pub(super) fn apply(&self, s: &mut SceneInner, undo: bool, prebuilt: &[Rebuilt]) {
        match self {
            // 资源：增加的逆操作是删掉，删掉的逆操作是放回去
            Self::AddMesh { id, data, edit_mesh, stream } => put_mesh(s, *id, !undo, data, edit_mesh.as_ref(), stream.as_ref()),
            Self::RemoveMesh { id, data, edit_mesh, stream } => put_mesh(s, *id, undo, data, edit_mesh.as_ref(), stream.as_ref()),
            Self::MoveVertices { id, before, after } => {
                if let Some(rec) = s.meshes.get_mut(id) {
                    pick(undo, before, after).apply(rec);
                }
            }
            Self::ReplaceMesh { .. } => self.replace_mesh(s, undo, prebuilt),
            Self::UpdateMeshVertices { .. } => self.update_mesh_vertices(s, undo),
            Self::UpdateMeshCustom { .. } => self.update_mesh_custom(s, undo),
            Self::AddTexture { id, source } => put_texture(s, *id, !undo, source),
            Self::RemoveTexture { id, source } => put_texture(s, *id, undo, source),
            Self::AddMaterial { id, mat } => put_mat(s, *id, !undo, mat),
            Self::RemoveMaterial { id, mat } => put_mat(s, *id, undo, mat),
            Self::UpdateMaterial { id, before, after } => {
                let v = s.next_version();
                if let Some(rec) = s.materials.get_mut(id) {
                    rec.mat = pick(undo, before, after).clone();
                    rec.version = v;
                }
            }
            Self::AddShader { id, source } => put_shader(s, *id, !undo, source),
            Self::RemoveShader { id, source } => put_shader(s, *id, undo, source),
            Self::ReplaceShader { id, before, after } => {
                let v = s.next_version();
                if let Some(rec) = s.shaders.get_mut(id) {
                    rec.source = Arc::clone(pick(undo, before, after));
                    rec.version = v;
                    rec.gpu_error = None;
                }
            }
            Self::AddLines { id, data } => put_lines(s, *id, !undo, data),
            Self::RemoveLines { id, data } => put_lines(s, *id, undo, data),
            Self::ReplaceLines { id, before, after } => {
                let v = s.next_version();
                if let Some(rec) = s.lines.get_mut(id) {
                    rec.data = Arc::clone(pick(undo, before, after));
                    rec.version = v;
                }
            }
            Self::AddPoints { id, data } => put_points(s, *id, !undo, data),
            Self::RemovePoints { id, data } => put_points(s, *id, undo, data),
            Self::ReplacePoints { id, before, after } => {
                let v = s.next_version();
                if let Some(rec) = s.points.get_mut(id) {
                    rec.data = Arc::clone(pick(undo, before, after));
                    rec.version = v;
                }
            }
            Self::AddSkin { id, skin } => {
                if undo {
                    s.skins.remove(id);
                } else {
                    s.skins.insert(*id, skin.clone());
                }
            }
            Self::AddNode { id, node } => {
                if undo {
                    s.nodes.remove(id);
                    s.selection.retain(|&sel| sel != *id);
                    if s.hover == Some(*id) {
                        s.hover = None;
                    }
                } else {
                    s.nodes.insert(*id, (**node).clone());
                }
            }
            Self::RemoveNode { .. } => self.remove_node(s, undo),

            // 节点的属性
            Self::SetTransform { id, before_tf, before_anchor, after_tf, after_anchor }
            | Self::SetNodeAnchor { id, before_anchor, before_tf, after_anchor, after_tf } => edit_node(s, id, |node| {
                node.transform = *pick(undo, before_tf, after_tf);
                node.anchor = *pick(undo, before_anchor, after_anchor);
            }),
            Self::SetTransforms { entries } => {
                if undo {
                    for d in entries.iter().rev() {
                        if let Some(node) = s.nodes.get_mut(&d.id) {
                            node.transform = d.before_tf;
                            node.anchor = d.before_anchor;
                        }
                    }
                } else {
                    for d in entries {
                        if let Some(node) = s.nodes.get_mut(&d.id) {
                            node.transform = d.after_tf;
                            node.anchor = d.after_anchor;
                        }
                    }
                }
            }
            Self::SetParent { id, before_parent, before_anchor, after_parent, after_anchor } => edit_node(s, id, |node| {
                node.parent = *pick(undo, before_parent, after_parent);
                node.anchor = *pick(undo, before_anchor, after_anchor);
            }),
            Self::SetNodeMat { id, before, after } => edit_node(s, id, |node| node.mat = *pick(undo, before, after)),
            Self::SetNodeSkin { id, before, after } => edit_node(s, id, |node| node.skin = *pick(undo, before, after)),
            Self::SetMorphWeights { id, before, after } => edit_node(s, id, |node| node.morph_weights = pick(undo, before, after).clone()),
            Self::SetVisible { id, before, after } => edit_node(s, id, |node| node.visible = *pick(undo, before, after)),
            Self::SetCastShadows { id, before, after } => edit_node(s, id, |node| node.cast_shadows = *pick(undo, before, after)),
            Self::SetNodeLods { id, before, after } => edit_node(s, id, |node| node.lods = pick(undo, before, after).clone()),
            Self::SetFrustumCull { id, before, after } => edit_node(s, id, |node| node.frustum_cull = *pick(undo, before, after)),
            Self::SetCollidable { id, before, after } => edit_node(s, id, |node| node.collidable = *pick(undo, before, after)),
            Self::SetClippable { id, before, after } => edit_node(s, id, |node| node.clippable = *pick(undo, before, after)),
            Self::SetInstances { id, before, after } => edit_node(s, id, |node| node.instances = Arc::clone(pick(undo, before, after))),
            Self::SetLineStyle { id, before, after } => {
                if let Some((_, cur)) = s.nodes.get_mut(id).and_then(|n| n.lines.as_mut()) {
                    *cur = *pick(undo, before, after);
                }
            }
            Self::SetPointStyle { id, before, after } => {
                if let Some((_, cur)) = s.nodes.get_mut(id).and_then(|n| n.points.as_mut()) {
                    *cur = *pick(undo, before, after);
                }
            }

            // 场景自己的
            Self::SetOrigin { .. } => self.set_origin(s, undo),
            Self::SetAutoOrigin { before, after } => s.auto_origin = *pick(undo, before, after),
            Self::SetClipPlanes { before, after } => s.clip_planes = pick(undo, before, after).clone(),
            Self::SetClipBox { before, after } => s.clip_box = *pick(undo, before, after),
            Self::SetSelection { before, after } => s.selection = pick(undo, before, after).clone(),
            Self::SetElementSelection { node, before, after } => {
                let target = pick(undo, before, after);
                if target.is_empty() {
                    s.element_selections.remove(node);
                } else {
                    s.element_selections.insert(*node, target.clone());
                }
            }
            Self::SetSelectionStyle { before, after } => s.selection_style = *pick(undo, before, after),
            Self::SetEnvironment { before, after, rebuild_env } => {
                s.environment = (**pick(undo, before, after)).clone();
                if *rebuild_env {
                    s.env_version += 1;
                }
            }
            Self::SetDirectionalLight { before, after } => s.directional_light = *pick(undo, before, after),
            Self::SetPointLights { before, after } => s.point_lights = pick(undo, before, after).clone(),
            Self::SetSpotLights { before, after } => s.spot_lights = pick(undo, before, after).clone(),
            Self::SetGrid { before, after } => s.grid = *pick(undo, before, after),
            Self::SetShadingMode { before, after } => s.shading = *pick(undo, before, after),
        }
    }

    /// 换掉整个网格；大网格没存三角数据，用锁外先算好的，没有才当场从 `EditMesh` 重建
    fn replace_mesh(&self, s: &mut SceneInner, undo: bool, prebuilt: &[Rebuilt]) {
        let Self::ReplaceMesh { id, before_stream, before_data, before_edit, after_data, after_edit, bake } = self else { return };
        let (target_data, target_edit) = if undo { (before_data, before_edit) } else { (after_data, after_edit) };
        let resolved = match target_data {
            Some(d) => Some((target_edit.clone(), Arc::clone(d))),
            None => target_edit.as_ref().map(|source| {
                let bake = *bake && !undo;
                let (edit, data) = prebuilt.iter().find(|(r, _)| r.bake == bake && r.source.same_as(source))
                    .map(|(_, result)| result.clone())
                    .unwrap_or_else(|| Rebuild { source: source.clone(), bake }.run());
                (Some(edit), data)
            }),
        };
        if let Some((edit, data)) = resolved {
            let v = s.next_version();
            if let Some(rec) = s.meshes.get_mut(id) {
                rec.data = data;
                rec.restore_stream(if undo { before_stream.as_ref() } else { None });
                rec.version = v;
                rec.partial_writes.clear();
                rec.bvh = None;
                rec.edit_bvh = None;
                rec.evaluation = 0;
                rec.deformation = Default::default();
                rec.edit_mesh = edit;
            }
        }
    }

    /// 改回或重做一段顶点
    fn update_mesh_vertices(&self, s: &mut SceneInner, undo: bool) {
        let Self::UpdateMeshVertices { id, first_vertex, before, after, before_edit } = self else { return };
        let slice = if undo { before } else { after };
        let v = s.next_version();
        if let Some(rec) = s.meshes.get_mut(id) {
            let end = first_vertex.saturating_add(slice.len());
            if end <= rec.data.vertices.len() {
                rec.patch_vertices(*first_vertex, slice);
                rec.edit_bvh = None;
                rec.version = v;
                rec.partial_writes.clear();
                rec.evaluation = 0;
                rec.deformation = Default::default();
                rec.edit_mesh = if undo { before_edit.clone() } else { None };
            }
        }
    }

    /// 改回或重做一段自定义顶点数据；撤销时恢复到原来的长度
    fn update_mesh_custom(&self, s: &mut SceneInner, undo: bool) {
        let Self::UpdateMeshCustom { id, first_vertex, before_len, before, after } = self else { return };
        let v = s.next_version();
        if let Some(rec) = s.meshes.get_mut(id) {
            let data = Arc::make_mut(&mut rec.data);
            if undo {
                let end = first_vertex.saturating_add(before.len());
                if data.custom.len() < end {
                    data.custom.resize(end, [0.0; 4]);
                }
                data.custom[*first_vertex..end].copy_from_slice(before);
                data.custom.truncate(*before_len);
            } else {
                let end = first_vertex.saturating_add(after.len());
                if data.custom.len() < end {
                    data.custom.resize(end, [0.0; 4]);
                }
                data.custom[*first_vertex..end].copy_from_slice(after);
            }
            rec.version = v;
            rec.partial_writes.clear();
        }
    }

    /// 删掉节点，孩子接到它的父节点上；撤销时连同孩子、选中一起还原
    fn remove_node(&self, s: &mut SceneInner, undo: bool) {
        let Self::RemoveNode { id, node, reparented_children, before_selection, before_element_selection } = self else { return };
        if undo {
            s.nodes.insert(*id, (**node).clone());
            for &cid in reparented_children {
                if let Some(child) = s.nodes.get_mut(&cid) {
                    child.parent = Some(*id);
                }
            }
            s.selection = before_selection.clone();
            if let Some(es) = before_element_selection {
                s.element_selections.insert(*id, es.clone());
            }
        } else {
            s.nodes.remove(id);
            for &cid in reparented_children {
                if let Some(child) = s.nodes.get_mut(&cid) {
                    child.parent = node.parent;
                }
            }
            s.selection.retain(|&sel| sel != *id);
            s.element_selections.remove(id);
            if s.edit_target == Some(*id) {
                s.edit_target = None;
                s.edit_mode = ElementMode::Object;
            }
            if s.hover == Some(*id) {
                s.hover = None;
            }
        }
    }

    /// 换场景原点，跟着平移过的东西一起换
    fn set_origin(&self, s: &mut SceneInner, undo: bool) {
        let Self::SetOrigin {
        before_origin,
        after_origin,
        before_nodes,
        after_nodes,
        before_points,
        after_points,
        before_spots,
        after_spots,
        before_clips,
        after_clips,
        before_box,
        after_box,
    } = self else { return };
        let origin = if undo { *before_origin } else { *after_origin };
        let shift = (origin - s.origin).as_vec3();
        for rec in s.instance_batches.values_mut() {
            rec.batch.transforms.shift(shift);
        }
        s.origin = origin;
        let nodes = if undo { before_nodes } else { after_nodes };
        for &(nid, pos) in nodes {
            if let Some(n) = s.nodes.get_mut(&nid) {
                n.transform.translation = pos;
            }
        }
        let pts = if undo { before_points } else { after_points };
        for (l, &p) in s.point_lights.iter_mut().zip(pts) {
            l.position = p;
        }
        let spts = if undo { before_spots } else { after_spots };
        for (l, &p) in s.spot_lights.iter_mut().zip(spts) {
            l.position = p;
        }
        s.clip_planes = if undo { before_clips.clone() } else { after_clips.clone() };
        s.clip_box = if undo { *before_box } else { *after_box };
    }
}

fn pick<'t, T>(undo: bool, before: &'t T, after: &'t T) -> &'t T {
    if undo { before } else { after }
}

fn edit_node(s: &mut SceneInner, id: &NodeId, edit: impl FnOnce(&mut Node3D)) {
    if let Some(node) = s.nodes.get_mut(id) {
        edit(node);
    }
}

fn put_mesh(s: &mut SceneInner, id: MeshId, present: bool, data: &Arc<MeshData>, edit_mesh: Option<&EditSource>, stream: Option<&MeshStream>) {
    if present {
        let v = s.next_version();
        let mut rec = MeshRecord::from_parts(Arc::clone(data), v, edit_mesh.cloned());
        rec.restore_stream(stream);
        s.meshes.insert(id, rec);
    } else {
        s.meshes.remove(&id);
    }
}

fn put_texture(s: &mut SceneInner, id: TextureId, present: bool, source: &TextureSource) {
    if present {
        let v = s.next_version();
        s.textures.insert(id, TextureRecord::from_source(source.clone(), v));
    } else {
        s.textures.remove(&id);
    }
}

fn put_mat(s: &mut SceneInner, id: MaterialId, present: bool, mat: &Material3D) {
    if present {
        let v = s.next_version();
        s.materials.insert(id, MaterialRecord { mat: mat.clone(), version: v });
    } else {
        s.materials.remove(&id);
    }
}

fn put_shader(s: &mut SceneInner, id: ShaderId, present: bool, source: &Arc<str>) {
    if present {
        let v = s.next_version();
        s.shaders.insert(id, ShaderRecord { source: Arc::clone(source), version: v, gpu_error: None });
    } else {
        s.shaders.remove(&id);
    }
}

fn put_lines(s: &mut SceneInner, id: LinesId, present: bool, data: &Arc<LineSet>) {
    if present {
        let v = s.next_version();
        s.lines.insert(id, ShapeRecord { data: Arc::clone(data), version: v });
    } else {
        s.lines.remove(&id);
    }
}

fn put_points(s: &mut SceneInner, id: PointsId, present: bool, data: &Arc<PointSet>) {
    if present {
        let v = s.next_version();
        s.points.insert(id, ShapeRecord { data: Arc::clone(data), version: v });
    } else {
        s.points.remove(&id);
    }
}

/// 将连续针对同一目标的幂等属性改动合并，避免手柄拖动等高频帧产生大量冗余记录
pub(crate) fn coalesce_or_push(ops: &mut Vec<SceneOp>, op: SceneOp) {
    match (ops.last_mut(), op) {
        (
            Some(SceneOp::SetTransform { id: prev_id, before_tf, before_anchor, after_tf, after_anchor }),
            SceneOp::SetTransform { id, after_tf: new_tf, after_anchor: new_anchor, .. },
        ) if *prev_id == id => {
            *after_tf = new_tf;
            *after_anchor = new_anchor;
            if before_tf == after_tf && before_anchor == after_anchor {
                ops.pop();
            }
        }
        (
            Some(SceneOp::SetVisible { id: prev_id, before, after }),
            SceneOp::SetVisible { id, after: new_v, .. },
        ) if *prev_id == id => {
            *after = new_v;
            if before == after {
                ops.pop();
            }
        }
        (
            Some(SceneOp::UpdateMaterial { id: prev_id, before, after }),
            SceneOp::UpdateMaterial { id, after: new_m, .. },
        ) if *prev_id == id => {
            *after = new_m;
            if before == after {
                ops.pop();
            }
        }
        (
            Some(SceneOp::SetSelection { before, after }),
            SceneOp::SetSelection { after: new_sel, .. },
        ) => {
            *after = new_sel;
            if before == after {
                ops.pop();
            }
        }
        (
            Some(SceneOp::SetElementSelection { node: prev_node, before, after }),
            SceneOp::SetElementSelection { node, after: new_sel, .. },
        ) if *prev_node == node => {
            *after = new_sel;
            if before == after {
                ops.pop();
            }
        }
        (
            Some(SceneOp::MoveVertices { id: prev_id, after, .. }),
            SceneOp::MoveVertices { id, after: new, .. },
        ) if *prev_id == id && after.same_region(&new) => {
            *after = new;
        }
        (
            Some(SceneOp::ReplaceMesh { id: prev_id, after_data, after_edit, bake, .. }),
            SceneOp::ReplaceMesh { id, after_data: new_data, after_edit: new_edit, bake: new_bake, .. },
        ) if *prev_id == id => {
            *after_data = new_data;
            *after_edit = new_edit;
            *bake = new_bake;
        }
        (_, op) => ops.push(op),
    }
}
