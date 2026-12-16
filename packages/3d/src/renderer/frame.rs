//! 每帧从场景取数据：只锁一下，抄出这一帧要画的东西和上一帧以来变了的资源（大块数据只拿引用），
//! 之后剔除、上传、编码都在锁外面做，主线程改场景不用等渲染线程画完。

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use aureole::gpu::UiTextureTarget;

use crate::geometry::MeshData;
#[cfg(feature = "editing")]
use crate::editing::{EditCageStyle, EditMesh, ElementSelection, cage::{CageSlots, CageWrite, face_fill}};
use crate::light::{DirectionalLight, Environment3D, GroundGrid, PointLight, SpotLight};
#[cfg(feature = "editing")]
use crate::lines::DepthMode;
use crate::lines::{LineSet, LineStyle, PointSet, PointStyle};
use crate::math::{DVec3, Mat4};
#[cfg(feature = "editing")]
use crate::pbr::AlphaMode;
use crate::pbr::{Material3D, ShadingMode, TextureData};
use crate::scene::{
    InstanceData, InstancesId, LinesId, LodLevel, MaterialId, MeshId, NodeId, PointsId, ResolvedClipPlane, Scene3D, SceneInner,
    SceneVersions, SelectionStyle, ShaderId, ShapeRecord, SharedPass, TextureId, TextureSource, VertexRangeWrite, ViewOptions3D,
    WorldCache, compute_skin_palette_inner,
};

/// 悬停节点的轮廓遮罩标记位（`1..=0x7FFF` 为各选中子树编号，`0x8000` 为悬停）
pub(crate) const HOVER_OUTLINE_TAG: u16 = 0x8000;

/// 内部保留资源编号起始值（编辑笼子与瞬态辅助线/点使用，不与用户资源冲突、不进 `SharedGpu` 统计）
#[cfg(feature = "editing")]
pub(crate) const INTERNAL_RESOURCE_BASE: u32 = 0xFFFF_0000;
#[cfg(feature = "editing")]
pub(crate) const CAGE_EDGES_ID: LinesId = LinesId(0xFFFF_F001);
#[cfg(feature = "editing")]
const CAGE_SEL_EDGES_ID: LinesId = LinesId(0xFFFF_F002);
#[cfg(feature = "editing")]
pub(crate) const CAGE_VERTS_ID: PointsId = PointsId(0xFFFF_F003);
#[cfg(feature = "editing")]
const CAGE_SEL_VERTS_ID: PointsId = PointsId(0xFFFF_F004);
#[cfg(feature = "editing")]
const CAGE_FACES_MESH_ID: MeshId = MeshId(0xFFFF_F005);
#[cfg(feature = "editing")]
const CAGE_FACES_MAT_ID: MaterialId = MaterialId(0xFFFF_F006);
#[cfg(feature = "editing")]
const CAGE_NODE_ID: NodeId = NodeId(0xFFFF_F007);

#[cfg(feature = "editing")]
#[derive(Default)]
struct EditingCapture {
    cage: Option<EditCageInput>,
    overlay_lines: Vec<(u32, u64, Arc<LineSet>, LineStyle)>,
    overlay_points: Vec<(u32, u64, Arc<PointSet>, PointStyle)>,
}

#[cfg(feature = "editing")]
#[derive(Clone, PartialEq)]
struct EditCageCacheKey {
    node: NodeId,
    mesh: MeshId,
    mesh_key: (u64, u64),
    selection: ElementSelection,
    style: EditCageStyle,
}

#[cfg(feature = "editing")]
struct EditCageCache {
    key: EditCageCacheKey,
    slots: CageSlots,
    has_edges: bool,
    has_sel_edges: bool,
    has_verts: bool,
    has_sel_verts: bool,
    has_faces: bool,
}

/// 一个要画的网格节点（世界矩阵、实际可见性已经算好）
pub(crate) struct FrameNode {
    pub(crate) id: NodeId,
    pub(crate) world: Mat4,
    /// 主网格；有 LOD 时按相机距离在锁外面挑
    pub(crate) mesh: Option<MeshId>,
    pub(crate) lods: Vec<LodLevel>,
    pub(crate) mat: MaterialId,
    pub(crate) cast_shadows: bool,
    pub(crate) frustum_cull: bool,
    pub(crate) clippable: bool,
    /// 轮廓遮罩编号：`0` 不描边，`1..=0x7FFF` 选中子树组号，`0x8000` 悬停
    pub(crate) outline_tag: u16,
    pub(crate) instances: Arc<[InstanceData]>,
    /// 有不为零的变形权重、网格又有变形目标时才有（带网格数据，锁外面混合顶点）
    pub(crate) morph: Option<(Vec<f32>, Arc<MeshData>)>,
    /// 绑了骨骼时的蒙皮矩阵（空的是没绑）
    pub(crate) skin_palette: Vec<Mat4>,
}

/// 一个要画的独立实例批次（[`Scene3D::add_instances`]）
pub(crate) struct FrameInstanceBatch {
    #[cfg(feature = "animation")]
    pub(crate) animation: Option<crate::GpuAnimation>,
    pub(crate) id: InstancesId,
    pub(crate) mesh: MeshId,
    pub(crate) lods: Vec<LodLevel>,
    pub(crate) mat: MaterialId,
    pub(crate) cast_shadows: bool,
    pub(crate) frustum_cull: bool,
    pub(crate) clippable: bool,
    pub(crate) transforms: crate::scene::InstanceTransforms,
    pub(crate) version: u64,
    pub(crate) edit_seq: u64,
}

/// 一个要画的线节点或点节点
pub(crate) struct ShapeDraw<I, S> {
    pub(crate) node: NodeId,
    pub(crate) world: Mat4,
    pub(crate) shape: I,
    pub(crate) style: S,
    pub(crate) clippable: bool,
}

/// 线段集、点集变了（整份重传）
pub(crate) struct ShapeChange<I, T> {
    pub(crate) id: I,
    pub(crate) version: u64,
    pub(crate) data: Arc<T>,
}

pub(crate) struct MeshChange {
    pub(crate) packable: bool,
    pub(crate) id: MeshId,
    pub(crate) version: u64,
    pub(crate) write_seq: u64,
    pub(crate) data: Arc<MeshData>,
    /// 上次看到以后新加的局部顶点写入（整体换了网格时是空的）
    pub(crate) writes: Vec<VertexRangeWrite>,
}

pub(crate) struct TextureChange {
    pub(crate) id: TextureId,
    pub(crate) version: u64,
    pub(crate) data: TextureData,
}

pub(crate) struct MaterialChange {
    pub(crate) id: MaterialId,
    pub(crate) mat: Material3D,
}

/// 自定义着色器新加或换了代码
pub(crate) struct ShaderChange {
    pub(crate) id: ShaderId,
    pub(crate) version: u64,
    pub(crate) source: Arc<str>,
}

/// 跨帧留着的场景数据：场景版本没变时整份复用，转相机的帧只读一次版本号
pub(crate) struct FrameData {
    pub(crate) revision: u64,
    pub(crate) versions: SceneVersions,
    view: ViewOptions3D,
    view_revision: u64,
    /// 只有普通节点开始或结束变形才会改变 GPU 间接绘制资格。
    pub(crate) morph_layout: u64,
    pub(crate) node_transform_seq: u64,
    pub(crate) dirty_node_transforms: Vec<(u64, NodeId)>,
    pub(crate) dirty_bindings: Vec<(u64, NodeId)>,
    pub(crate) virtual_meshes: HashMap<MeshId, crate::VirtualMesh>,
    pub(crate) virtual_versions: HashMap<MeshId, u64>,
    pub(crate) hierarchies: HashMap<MeshId, (u64, Arc<crate::virtual_mesh::Hierarchy>)>,
    pub(crate) nodes: Vec<FrameNode>,
    // 骨骼或网格的世界矩阵变化时，只重算依赖它的调色板。
    skin_users: HashMap<NodeId, Vec<usize>>,
    dirty_skins: Vec<usize>,
    pub(crate) instance_batches: Vec<FrameInstanceBatch>,
    pub(crate) line_draws: Vec<ShapeDraw<LinesId, LineStyle>>,
    pub(crate) point_draws: Vec<ShapeDraw<PointsId, PointStyle>>,
    pub(crate) default_mat: MaterialId,
    pub(crate) environment: Environment3D,
    pub(crate) env_version: u64,
    pub(crate) directional_light: Option<DirectionalLight>,
    pub(crate) point_lights: Vec<PointLight>,
    pub(crate) spot_lights: Vec<SpotLight>,
    pub(crate) grid: GroundGrid,
    pub(crate) shading: ShadingMode,
    pub(crate) custom_passes: Vec<SharedPass>,
    pub(crate) ui_textures: Vec<(TextureId, UiTextureTarget)>,
    /// 场景原点（网格对齐世界用）
    pub(crate) origin: DVec3,
    /// 已解析归一化的剖切平面列表（用户剖切平面 + 可选剖切盒六面）
    pub(crate) clip_planes: Vec<ResolvedClipPlane>,
    /// 本帧是否存在需要描边的可见节点（为 `false` 时完全跳过轮廓通道、不建渲染目标）
    pub(crate) has_outline: bool,
    /// 当前选中与悬停轮廓样式
    pub(crate) selection_style: SelectionStyle,
    /// 路径追踪启用时保留的 CPU 网格数据引用（仅在路径追踪模式下填充，光栅模式为空以避免触发 `Arc::make_mut` 拷贝）
    #[cfg(feature = "raytracing")]
    pub(crate) mesh_data: HashMap<MeshId, (u64, u64, Arc<MeshData>)>,
    #[cfg(feature = "raytracing")]
    has_cpu_meshes: bool,
    /// 当前有效自定义着色器源码与是否定义了 `vertex` 阶段（供路径追踪变形通道与加速结构使用）
    pub(crate) shaders: HashMap<ShaderId, (u64, Arc<str>, bool)>,
    /// 上次看到的各资源版本：只抄变了的
    seen_meshes: HashMap<MeshId, (u64, u64)>,
    seen_textures: HashMap<TextureId, u64>,
    seen_materials: HashMap<MaterialId, u64>,
    seen_shaders: HashMap<ShaderId, u64>,
    seen_lines: HashMap<LinesId, u64>,
    seen_points: HashMap<PointsId, u64>,
    #[cfg(feature = "editing")]
    cage_cache: Option<EditCageCache>,
    #[cfg(feature = "editing")]
    cage_version: u64,
    #[cfg(feature = "editing")]
    seen_overlay_lines: HashMap<u32, u64>,
    #[cfg(feature = "editing")]
    seen_overlay_points: HashMap<u32, u64>,
}

impl Default for FrameData {
    fn default() -> Self {
        Self {
            revision: 0,
            versions: SceneVersions::default(),
            view: ViewOptions3D::default(),
            view_revision: 0,
            morph_layout: 0,
            node_transform_seq: 0,
            dirty_node_transforms: Vec::new(),
            dirty_bindings: Vec::new(),
            virtual_meshes: HashMap::new(),
            virtual_versions: HashMap::new(),
            hierarchies: HashMap::new(),
            nodes: Vec::new(),
            skin_users: HashMap::new(),
            dirty_skins: Vec::new(),
            instance_batches: Vec::new(),
            line_draws: Vec::new(),
            point_draws: Vec::new(),
            default_mat: MaterialId(1),
            environment: Environment3D::default(),
            env_version: 0,
            directional_light: None,
            point_lights: Vec::new(),
            spot_lights: Vec::new(),
            grid: GroundGrid::default(),
            shading: ShadingMode::default(),
            custom_passes: Vec::new(),
            ui_textures: Vec::new(),
            origin: DVec3::ZERO,
            clip_planes: Vec::new(),
            has_outline: false,
            selection_style: SelectionStyle::default(),
            #[cfg(feature = "raytracing")]
            mesh_data: HashMap::new(),
            #[cfg(feature = "raytracing")]
            has_cpu_meshes: false,
            shaders: HashMap::new(),
            seen_meshes: HashMap::new(),
            seen_textures: HashMap::new(),
            seen_materials: HashMap::new(),
            seen_shaders: HashMap::new(),
            seen_lines: HashMap::new(),
            seen_points: HashMap::new(),
            #[cfg(feature = "editing")]
            cage_cache: None,
            #[cfg(feature = "editing")]
            cage_version: 1,
            #[cfg(feature = "editing")]
            seen_overlay_lines: HashMap::new(),
            #[cfg(feature = "editing")]
            seen_overlay_points: HashMap::new(),
        }
    }
}

/// 这一帧相对上一帧变了的资源
#[derive(Default)]
pub(crate) struct FrameChanges {
    /// 共享表使用源场景的版本，不受各视口本地修改次数影响。
    pub(crate) resource_revision: u64,
    #[cfg(feature = "editing")]
    pub(crate) cage_writes: Vec<CageWrite>,
    pub(crate) meshes: Vec<MeshChange>,
    pub(crate) textures: Vec<TextureChange>,
    pub(crate) materials: Vec<MaterialChange>,
    pub(crate) shaders: Vec<ShaderChange>,
    pub(crate) lines: Vec<ShapeChange<LinesId, LineSet>>,
    pub(crate) points: Vec<ShapeChange<PointsId, PointSet>>,
    /// 场景改过时还在的资源（用来放掉删了的）；没改过时是 `None`
    pub(crate) live: Option<LiveIds>,
    /// 要线框而还没建线框下标的网格（换到线框模式时一次性给）
    pub(crate) wire_sources: Vec<(MeshId, Arc<MeshData>)>,
}

pub(crate) struct LiveIds {
    pub(crate) meshes: HashSet<MeshId>,
    pub(crate) textures: HashSet<TextureId>,
    pub(crate) materials: HashSet<MaterialId>,
    pub(crate) shaders: HashSet<ShaderId>,
    pub(crate) lines: HashSet<LinesId>,
    pub(crate) points: HashSet<PointsId>,
}

fn selected_roots(s: &SceneInner) -> HashMap<NodeId, u16> {
    s.selection.iter().enumerate().map(|(i, &nid)| (nid, ((i % 32767) + 1) as u16)).collect()
}

impl FrameData {
    /// 当本帧在捕获后才发现需要硬件混合光追且尚未持有 CPU 网格引用时补采一次
    #[cfg(feature = "raytracing")]
    pub(crate) fn ensure_cpu_meshes(&mut self, scene: &Scene3D) {
        if self.has_cpu_meshes {
            return;
        }
        let _gate = crate::lock(&scene.shared.gate);
        let s = scene.lock();
        self.mesh_data = s.meshes.iter().map(|(&id, rec)| (id, (rec.version, rec.write_seq, Arc::clone(&rec.data)))).collect();
        self.has_cpu_meshes = true;
    }

    /// 取这一帧的场景。`gate` 保证拿不到批量修改到一半的场景；`missing_wire` 是还没建线框下标的网格；
    /// `keep_cpu_meshes` 为真（路径追踪启用）时顺带保留各网格的 `Arc<MeshData>` 供几何池同步，避免后续再锁场景
    pub(crate) fn capture(&mut self, scene: &Scene3D, missing_wire: impl Fn(MeshId) -> bool, keep_cpu_meshes: bool) -> FrameChanges {
        let mut changes = FrameChanges::default();
        let gate = crate::lock(&scene.shared.gate);
        let s = scene.lock();
        let state = crate::lock(&scene.view_state);
        let revision = s.revision + state.revision;
        if self.revision == revision {
            #[cfg(feature = "raytracing")]
            if keep_cpu_meshes && !self.has_cpu_meshes {
                self.mesh_data = s.meshes.iter().map(|(&id, rec)| (id, (rec.version, rec.write_seq, Arc::clone(&rec.data)))).collect();
                self.has_cpu_meshes = true;
            } else if !keep_cpu_meshes && self.has_cpu_meshes {
                self.mesh_data.clear();
                self.has_cpu_meshes = false;
            }
            return changes;
        }
        let view_changed = self.view_revision != state.revision || self.revision == 0;
        if view_changed || self.origin != s.origin {
            self.view = state.at(s.origin);
            self.view_revision = state.revision;
        }
        drop(state);
        let versions = self.view.relevant(s.versions);
        self.revision = revision;
        if !view_changed && self.capture_delta(&s, versions, keep_cpu_meshes) {
            self.versions = versions;
            return changes;
        }
        if self.versions.morphs != versions.morphs {
            self.morph_layout = versions.morphs;
        }
        self.versions = versions;
        changes.resource_revision = s.revision;
        self.capture_core(&s, &mut changes, &missing_wire, keep_cpu_meshes);
        #[cfg(feature = "editing")]
        let editing = self.view.show_overlays.then(|| self.capture_editing(&s));
        drop(s);
        drop(gate);
        #[cfg(feature = "editing")]
        self.finish_editing_overlays(&mut changes, editing.unwrap_or_default());
        changes
    }

    #[cfg(feature = "editing")]
    fn capture_editing(&self, s: &SceneInner) -> EditingCapture {
        let cage_input = s.edit_target.and_then(|target_id| {
            if !s.edit_mode.is_edit_mode() {
                return None;
            }
            let node = s.nodes.get(&target_id)?;
            let mesh_id = node.mesh?;
            let rec = s.meshes.get(&mesh_id)?;
            let (world, visible) = if node.parent.is_none() {
                (node.transform.to_mat4(), node.visible)
            } else {
                WorldCache::new(&s.nodes).get(target_id)?
            };
            if !visible {
                return None;
            }
            Some(EditCageInput {
                node: target_id,
                mesh: mesh_id,
                mesh_key: rec.geometry_key(),
                moved: self.cage_cache.as_ref()
                    .filter(|c| c.key.mesh == mesh_id && c.key.mesh_key.0 == rec.version)
                    .and_then(|c| rec.deformation.since(c.key.mesh_key.1, rec.vertex_seq)),
                world,
                clippable: node.clippable,
                edit_mesh: rec.edit_mesh.as_ref().map(|src| Arc::clone(&src.mesh)),
                raw_mesh: Arc::clone(&rec.data),
                faces: rec.edit_mesh.as_ref().and_then(|src| src.faces.clone()),
                selection: {
                    let mut selection = s.element_selections.get(&target_id).cloned().unwrap_or_default();
                    if s.edit_cage_style.density_fade {
                        use crate::editing::ElementHitKind;
                        match s.edit_candidate {
                            Some(ElementHitKind::Vertex(v)) => { selection.vertices.insert(v); }
                            Some(ElementHitKind::Edge(e)) => { selection.edges.insert(e); }
                            _ => {}
                        }
                    }
                    selection
                },
                style: s.edit_cage_style,
            })
        });
        let ov_lines = s
            .overlay_lines
            .iter()
            .map(|(&slot, (ver, data, style))| (slot, *ver, Arc::clone(data), *style))
            .collect();
        let ov_points = s
            .overlay_points
            .iter()
            .map(|(&slot, (ver, data, style))| (slot, *ver, Arc::clone(data), *style))
            .collect();
        EditingCapture { cage: cage_input, overlay_lines: ov_lines, overlay_points: ov_points }
    }

    /// 几何和材质都没动时不扫描资源表。节点日志不完整、蒙皮或辅助几何受影响时重新求值。
    fn capture_delta(&mut self, s: &SceneInner, next: SceneVersions, keep_cpu_meshes: bool) -> bool {
        let old = self.versions;
        if old.structure != next.structure || old.geometry != next.geometry || old.materials != next.materials
            || old.overlays != next.overlays || self.shading != self.view.shading.unwrap_or(s.shading)
        {
            return false;
        }
        #[cfg(feature = "raytracing")]
        if self.has_cpu_meshes != keep_cpu_meshes {
            return false;
        }
        #[cfg(not(feature = "raytracing"))]
        let _ = keep_cpu_meshes;
        if old.morphs != next.morphs {
            self.capture_morphs(s, old.morphs);
        }
        if old.bindings != next.bindings {
            if s.dirty_bindings.front().is_none_or(|&(prev, _)| prev > old.bindings) {
                return false;
            }
            for &(_, id) in s.dirty_bindings.iter().rev().take_while(|&&(prev, _)| prev >= old.bindings) {
                if let Ok(i) = self.nodes.binary_search_by_key(&id, |n| n.id) {
                    self.nodes[i].mat = s.nodes[&id].mat.filter(|m| s.materials.contains_key(m)).unwrap_or(s.default_mat);
                }
            }
            self.capture_binding_log(s);
        }
        if old.transforms != next.transforms {
            if !self.line_draws.is_empty() || !self.point_draws.is_empty() {
                return false;
            }
            #[cfg(feature = "editing")]
            if self.cage_cache.is_some() {
                return false;
            }
            if !s.visit_changed_worlds(self.node_transform_seq, |id, world| {
                if let Ok(index) = self.nodes.binary_search_by_key(&id, |n| n.id) {
                    self.nodes[index].world = world;
                }
            }) {
                return false;
            }
            if !self.skin_users.is_empty() {
                self.dirty_skins.clear();
                for &(_, id) in s.dirty_node_transforms.iter().rev().take_while(|&&(seq, _)| seq > self.node_transform_seq) {
                    if let Some(users) = self.skin_users.get(&id) {
                        self.dirty_skins.extend_from_slice(users);
                    }
                }
                self.dirty_skins.sort_unstable();
                self.dirty_skins.dedup();
                let mut worlds = WorldCache::sparse(&s.nodes);
                for &index in &self.dirty_skins {
                    let node = &mut self.nodes[index];
                    if let Some(skin) = s.nodes[&node.id].skin {
                        node.skin_palette = compute_skin_palette_inner(&mut worlds, &s.skins, node.id, skin);
                    }
                }
            }
            self.capture_transform_log(s);
        }
        if next.instances != old.instances {
            self.capture_instances(s);
        }
        if old.selection != next.selection {
            let roots = selected_roots(s);
            self.has_outline = false;
            self.selection_style = s.selection_style;
            for node in &mut self.nodes {
                node.outline_tag = if roots.is_empty() && s.hover.is_none() {
                    0
                } else {
                    resolve_outline_tag(&s.nodes, node.id, &roots, s.hover)
                };
                self.has_outline |= node.outline_tag != 0;
            }
        }
        if next.environment != old.environment || next.clipping != old.clipping || next.grid != old.grid {
            self.capture_environment(s);
        }
        true
    }

    fn capture_morphs(&mut self, s: &SceneInner, since: u64) {
        // 多视口各自消费历史。落后超过窗口时只重读变形状态，无需重建整个场景。
        let mut update = |node: &mut FrameNode| {
            let Some(mesh) = node.mesh else { return };
            let Some(rec) = s.meshes.get(&mesh) else { return };
            let weights = &s.nodes[&node.id].morph_weights;
            let active = !rec.data.morph_targets.is_empty() && rec.data.active_morphs(weights).next().is_some();
            if active != node.morph.is_some() && rec.hierarchy.is_none() && node.skin_palette.is_empty() {
                self.morph_layout = s.versions.morphs;
            }
            if !active {
                node.morph = None;
            } else if let Some((previous, _)) = &mut node.morph {
                previous.clone_from(weights);
            } else {
                node.morph = Some((weights.clone(), Arc::clone(&rec.data)));
            }
        };
        if s.dirty_morphs.front().is_none_or(|&(prev, _)| prev > since) {
            self.nodes.iter_mut().for_each(update);
        } else {
            for &(_, id) in s.dirty_morphs.iter().rev().take_while(|&&(prev, _)| prev >= since) {
                if let Ok(i) = self.nodes.binary_search_by_key(&id, |n| n.id) {
                    update(&mut self.nodes[i]);
                }
            }
        }
    }

    fn capture_binding_log(&mut self, s: &SceneInner) {
        self.dirty_bindings.clear();
        self.dirty_bindings.extend(s.dirty_bindings.iter().copied());
    }

    fn capture_transform_log(&mut self, s: &SceneInner) {
        self.node_transform_seq = s.node_transform_seq;
        self.dirty_node_transforms.clear();
        self.dirty_node_transforms.extend(s.dirty_node_transforms.iter().copied());
    }

    fn capture_core(
        &mut self,
        s: &crate::scene::SceneInner,
        changes: &mut FrameChanges,
        missing_wire: &impl Fn(MeshId) -> bool,
        keep_cpu_meshes: bool,
    ) {
        self.capture_transform_log(s);
        self.capture_binding_log(s);

        self.virtual_meshes.clear();
        self.virtual_versions.clear();
        self.hierarchies.clear();
        // 资源：只抄版本变了的（大块数据只拿引用）
        for (&id, rec) in &s.meshes {
            if let Some(mesh) = &rec.virtual_mesh {
                self.virtual_meshes.insert(id, mesh.clone());
                self.virtual_versions.insert(id, rec.version);
            }
            if let Some(tree) = &rec.hierarchy { self.hierarchies.insert(id, (rec.version, tree.clone())); }
            let seen = self.seen_meshes.get(&id).copied();
            if seen == Some((rec.version, rec.write_seq)) {
                continue;
            }
            let writes = match seen {
                Some((version, seq)) if version == rec.version => rec.partial_writes.iter().filter(|w| w.seq > seq).cloned().collect(),
                _ => Vec::new(),
            };
            changes.meshes.push(MeshChange {
                packable: rec.source.is_none() && rec.virtual_mesh.is_none() && rec.hierarchy.is_none(),
                id,
                version: rec.version,
                write_seq: rec.write_seq,
                data: Arc::clone(rec.raster_data()),
                writes,
            });
            self.seen_meshes.insert(id, (rec.version, rec.write_seq));
        }
        self.ui_textures.clear();
        for (&id, rec) in &s.textures {
            match &rec.source {
                TextureSource::Static(data) => {
                    if self.seen_textures.get(&id) != Some(&rec.version) {
                        changes.textures.push(TextureChange { id, version: rec.version, data: data.clone() });
                        self.seen_textures.insert(id, rec.version);
                    }
                }
                TextureSource::Ui(target) => self.ui_textures.push((id, target.clone())),
            }
        }
        for (&id, rec) in &s.materials {
            if self.seen_materials.get(&id) != Some(&rec.version) {
                changes.materials.push(MaterialChange { id, mat: rec.mat.clone() });
                self.seen_materials.insert(id, rec.version);
            }
        }
        for (&id, rec) in &s.shaders {
            if self.seen_shaders.insert(id, rec.version) != Some(rec.version) {
                let (has_vertex, _) = crate::shader::shader_entry_points(&rec.source);
                self.shaders.insert(id, (rec.version, Arc::clone(&rec.source), has_vertex));
                changes.shaders.push(ShaderChange { id, version: rec.version, source: Arc::clone(&rec.source) });
            }
        }
        changes.lines = changed_shapes(&s.lines, &mut self.seen_lines);
        changes.points = changed_shapes(&s.points, &mut self.seen_points);
        let live = LiveIds {
            meshes: s.meshes.keys().copied().collect(),
            textures: s.textures.keys().copied().collect(),
            materials: s.materials.keys().copied().collect(),
            shaders: s.shaders.keys().copied().collect(),
            lines: s.lines.keys().copied().collect(),
            points: s.points.keys().copied().collect(),
        };
        self.seen_meshes.retain(|id, _| live.meshes.contains(id));
        #[cfg(feature = "raytracing")]
        if keep_cpu_meshes {
            if !self.has_cpu_meshes {
                self.mesh_data = s.meshes.iter().map(|(&id, rec)| (id, (rec.version, rec.write_seq, Arc::clone(&rec.data)))).collect();
                self.has_cpu_meshes = true;
            } else {
                for c in &changes.meshes {
                    self.mesh_data.insert(c.id, (c.version, c.write_seq, Arc::clone(&s.meshes[&c.id].data)));
                }
                self.mesh_data.retain(|id, _| live.meshes.contains(id));
            }
        } else if self.has_cpu_meshes {
            self.mesh_data.clear();
            self.has_cpu_meshes = false;
        }
        #[cfg(not(feature = "raytracing"))]
        let _ = keep_cpu_meshes;
        self.seen_textures.retain(|id, _| live.textures.contains(id));
        self.seen_materials.retain(|id, _| live.materials.contains(id));
        self.seen_shaders.retain(|id, _| live.shaders.contains(id));
        self.shaders.retain(|id, _| live.shaders.contains(id));
        if self.view.shading.unwrap_or(s.shading) == ShadingMode::WireframeOverlay {
            for (&id, rec) in &s.meshes {
                if missing_wire(id) {
                    changes.wire_sources.push((id, Arc::clone(rec.raster_data())));
                }
            }
        }
        changes.live = Some(live);

        // 节点：世界矩阵、实际可见性一次算好；蒙皮矩阵在这里算（要读骨骼节点）
        self.nodes.clear();
        self.skin_users.clear();
        self.line_draws.clear();
        self.point_draws.clear();
        let has_sel_or_hover = self.view.show_selection && (!s.selection.is_empty() || s.hover.is_some());
        let selected_roots = if has_sel_or_hover { selected_roots(s) } else { HashMap::new() };
        let mut any_outline = false;
        // 仅在出现子节点或骨骼蒙皮时才延迟初始化 WorldCache，全根节点场景免去每帧 HashMap 分配与插入
        let mut worlds: Option<WorldCache<'_>> = None;
        for (&id, node) in &s.nodes {
            let has_mesh = node.mesh.is_some() || !node.lods.is_empty();
            if !has_mesh && node.lines.is_none() && node.points.is_none() {
                continue;
            }
            let (world, visible) = if node.parent.is_none() {
                if !node.visible {
                    continue;
                }
                (node.transform.to_mat4(), true)
            } else {
                let cache = worlds.get_or_insert_with(|| WorldCache::new(&s.nodes));
                let Some(pair) = cache.get(id) else { continue };
                pair
            };
            if !visible {
                continue;
            }
            if let Some((shape, style)) = node.lines.filter(|(l, _)| s.lines.contains_key(l)) {
                self.line_draws.push(ShapeDraw { node: id, world, shape, style, clippable: node.clippable });
            }
            if let Some((shape, style)) = node.points.filter(|(p, _)| s.points.contains_key(p)) {
                self.point_draws.push(ShapeDraw { node: id, world, shape, style, clippable: node.clippable });
            }
            if !has_mesh {
                continue;
            }
            let outline_tag = if has_sel_or_hover {
                resolve_outline_tag(&s.nodes, id, &selected_roots, s.hover)
            } else {
                0
            };
            if outline_tag != 0 {
                any_outline = true;
            }
            let mesh_rec = node.mesh.and_then(|m| s.meshes.get(&m));
            let morph = match mesh_rec {
                Some(rec) if rec.data.active_morphs(&node.morph_weights).next().is_some() => {
                    Some((node.morph_weights.clone(), Arc::clone(&rec.data)))
                }
                _ => None,
            };
            let skin_palette = match (node.skin, mesh_rec) {
                (Some(skin), Some(rec)) if rec.data.skin_weights.is_some() => {
                    let cache = worlds.get_or_insert_with(|| WorldCache::new(&s.nodes));
                    if let Some(skeleton) = s.skins.get(&skin) {
                        for key in std::iter::once(&id).chain(&skeleton.joints) {
                            self.skin_users.entry(*key).or_default().push(self.nodes.len());
                        }
                    }
                    compute_skin_palette_inner(cache, &s.skins, id, skin)
                }
                _ => Vec::new(),
            };
            self.nodes.push(FrameNode {
                id,
                world,
                mesh: node.mesh,
                lods: node.lods.clone(),
                mat: node.mat.filter(|m| s.materials.contains_key(m)).unwrap_or(s.default_mat),
                cast_shadows: node.cast_shadows,
                frustum_cull: node.frustum_cull,
                clippable: node.clippable,
                outline_tag,
                instances: Arc::clone(&node.instances),
                morph,
                skin_palette,
            });
        }
        self.has_outline = any_outline;
        self.selection_style = s.selection_style;

        self.capture_instances(s);
        self.capture_environment(s);
    }

    fn capture_instances(&mut self, s: &SceneInner) {
        self.instance_batches.clear();
        for (&id, rec) in &s.instance_batches {
            if !rec.batch.visible || rec.batch.transforms.is_empty() {
                continue;
            }
            let mat = if s.materials.contains_key(&rec.batch.mat) { rec.batch.mat } else { s.default_mat };
            self.instance_batches.push(FrameInstanceBatch {
                #[cfg(feature = "animation")]
                animation:rec.animation.as_ref().and_then(|(version,a)|{
                    (s.meshes.get(&rec.batch.mesh)?.version==*version).then(||a.clone())
                }),
                id,
                mesh: rec.batch.mesh,
                lods: rec.batch.lods.clone(),
                mat,
                cast_shadows: rec.batch.cast_shadows,
                frustum_cull: rec.batch.frustum_cull,
                clippable: rec.batch.clippable,
                transforms: rec.batch.transforms.clone(),
                version: rec.version,
                edit_seq: rec.batch.transforms.sequence,
            });
        }
    }

    fn capture_environment(&mut self, s: &SceneInner) {
        self.default_mat = s.default_mat;
        // 环境设置里的 HDR 图是共享的，这里复制不复制像素
        if self.env_version != s.env_version || self.environment != s.environment {
            self.environment = s.environment.clone();
        }
        self.env_version = s.env_version;
        self.directional_light = s.directional_light;
        self.point_lights.clone_from(&s.point_lights);
        self.spot_lights.clone_from(&s.spot_lights);
        self.grid = self.view.grid.unwrap_or(s.grid);
        self.shading = self.view.shading.unwrap_or(s.shading);
        self.custom_passes.clone_from(&s.custom_passes);
        self.origin = s.origin;
        self.clip_planes = match &self.view.clipping {
            Some(clip) => clip.resolve(),
            None => ResolvedClipPlane::resolve(&s.clip_planes, s.clip_box),
        };
    }

    /// 第 0 位为密度简化，第 1 位为完整笼子，第 2 位留给多重采样，第 3 位为对比描边。
    #[cfg(feature = "editing")]
    pub(crate) fn cage_flags(&self) -> u32 {
        let Some(cage) = &self.cage_cache else { return 0 };
        let style = cage.key.style;
        let density = if style.density_fade { 1 } else { 2 };
        density | (u32::from(style.contrast_outline) << 3)
    }

    #[cfg(feature = "editing")]
    fn finish_editing_overlays(&mut self, changes: &mut FrameChanges, cap: EditingCapture) {
        let EditingCapture { cage: cage_input, overlay_lines: ov_lines, overlay_points: ov_points } = cap;
        // 1. 瞬态辅助线/点（吸附标记、测量线等）
        let mut live_ov_lines = HashSet::with_capacity(ov_lines.len());
        for (slot, ver, data, style) in ov_lines {
            live_ov_lines.insert(slot);
            let id = LinesId(INTERNAL_RESOURCE_BASE.wrapping_add(slot));
            if let Some(live) = changes.live.as_mut() {
                live.lines.insert(id);
            }
            if self.seen_overlay_lines.insert(slot, ver) != Some(ver) {
                changes.lines.push(ShapeChange { id, version: ver, data });
            }
            self.line_draws.push(ShapeDraw {
                node: NodeId(INTERNAL_RESOURCE_BASE.wrapping_add(slot)),
                world: Mat4::IDENTITY,
                shape: id,
                style,
                clippable: false,
            });
        }
        self.seen_overlay_lines.retain(|slot, _| live_ov_lines.contains(slot));

        let mut live_ov_points = HashSet::with_capacity(ov_points.len());
        for (slot, ver, data, style) in ov_points {
            live_ov_points.insert(slot);
            let id = PointsId(INTERNAL_RESOURCE_BASE.wrapping_add(slot));
            if let Some(live) = changes.live.as_mut() {
                live.points.insert(id);
            }
            if self.seen_overlay_points.insert(slot, ver) != Some(ver) {
                changes.points.push(ShapeChange { id, version: ver, data });
            }
            self.point_draws.push(ShapeDraw {
                node: NodeId(INTERNAL_RESOURCE_BASE.wrapping_add(slot)),
                world: Mat4::IDENTITY,
                shape: id,
                style,
                clippable: false,
            });
        }
        self.seen_overlay_points.retain(|slot, _| live_ov_points.contains(slot));

        // 2. 编辑笼子：未进入编辑模式时立即释放缓存与 GPU 缓冲（零开销）
        let Some(input) = cage_input else {
            self.cage_cache = None;
            return;
        };

        let key = EditCageCacheKey {
            node: input.node,
            mesh: input.mesh,
            mesh_key: input.mesh_key,
            selection: input.selection,
            style: EditCageStyle { contrast_outline: input.style.contrast_outline && input.faces.is_some(), ..input.style },
        };
        let cached = self.cage_cache.as_ref().filter(|_| input.moved.is_some());
        let moved = input.moved.unwrap_or_default();
        let selection_changed = !moved.is_empty() || cached.is_none_or(|c| c.key.selection != key.selection);
        let faces_changed = !moved.is_empty() || cached.is_none_or(|c| c.key.selection.faces != key.selection.faces);
        let face_color_changed = cached.is_none_or(|c| c.key.style.selected_face_color != key.style.selected_face_color);
        if !key.selection.faces.is_empty() && (faces_changed || face_color_changed) {
            let mat = Material3D {
                base_color: key.style.selected_face_color,
                unlit: true,
                alpha_mode: AlphaMode::Blend,
                double_sided: true,
                ..Material3D::default()
            };
            changes.materials.push(MaterialChange { id: CAGE_FACES_MAT_ID, mat });
        }
        let reuse = cached.is_some();
        if selection_changed {
            let em = input.edit_mesh.unwrap_or_else(|| Arc::new(EditMesh::from_mesh(&input.raw_mesh)));
            let previous = self.cage_cache.take().filter(|_| reuse);
            let mut has_faces = previous.as_ref().is_some_and(|c| c.has_faces);
            let (mut slots, selection) = previous.map_or_else(Default::default, |c| (c.slots, Some(c.key.selection)));
            let geom = slots.update(&em, selection.as_ref(), &key.selection, &moved);
            changes.cage_writes = geom.writes;
            self.cage_version = self.cage_version.wrapping_add(1);
            let ver = self.cage_version;
            let has_edges = em.edge_count() != 0;
            let has_verts = em.vertex_count() != 0;
            let has_sel_edges = !geom.lines.segments.is_empty();
            let has_sel_verts = !geom.points.positions.is_empty();
            if let Some((edges, points)) = geom.base {
                if has_edges {
                    changes.lines.push(ShapeChange { id: CAGE_EDGES_ID, version: ver, data: Arc::new(edges) });
                }
                if has_verts {
                    changes.points.push(ShapeChange { id: CAGE_VERTS_ID, version: ver, data: Arc::new(points) });
                }
            }
            if has_sel_edges {
                changes.lines.push(ShapeChange { id: CAGE_SEL_EDGES_ID, version: ver, data: Arc::new(geom.lines) });
            }
            if has_sel_verts {
                changes.points.push(ShapeChange { id: CAGE_SEL_VERTS_ID, version: ver, data: Arc::new(geom.points) });
            }
            if faces_changed {
                let fill = face_fill(&em, &key.selection, &input.raw_mesh, input.faces.as_deref());
                has_faces = fill.is_some();
                if let Some(data) = fill {
                    changes.meshes.push(MeshChange {
                        packable: false,
                        id: CAGE_FACES_MESH_ID,
                        version: ver,
                        write_seq: 0,
                        data: Arc::new(data),
                        writes: Vec::new(),
                    });
                }
            }
            self.cage_cache = Some(EditCageCache { key, slots, has_edges, has_sel_edges, has_verts, has_sel_verts, has_faces });
        } else if let Some(cache) = &mut self.cage_cache {
            cache.key = key;
        }

        if let Some(cache) = &self.cage_cache {
            let depth = if cache.key.style.xray { DepthMode::OnTop } else { DepthMode::Test };
            if cache.has_edges {
                if let Some(l) = changes.live.as_mut() {
                    l.lines.insert(CAGE_EDGES_ID);
                }
                let style = LineStyle {
                    width: cache.key.style.edge_width.max(0.5),
                    color: cache.key.style.edge_color,
                    depth,
                    dash: None,
                    depth_bias: 3e-4,
                };
                self.line_draws.push(ShapeDraw {
                    node: CAGE_NODE_ID,
                    world: input.world,
                    shape: CAGE_EDGES_ID,
                    style,
                    clippable: input.clippable,
                });
            }
            if cache.has_sel_edges {
                if let Some(l) = changes.live.as_mut() {
                    l.lines.insert(CAGE_SEL_EDGES_ID);
                }
                let style = LineStyle {
                    width: cache.key.style.selected_edge_width.max(0.5),
                    color: cache.key.style.selected_edge_color,
                    depth,
                    dash: None,
                    depth_bias: 6e-4,
                };
                self.line_draws.push(ShapeDraw {
                    node: CAGE_NODE_ID,
                    world: input.world,
                    shape: CAGE_SEL_EDGES_ID,
                    style,
                    clippable: input.clippable,
                });
            }
            if cache.has_verts {
                if let Some(l) = changes.live.as_mut() {
                    l.points.insert(CAGE_VERTS_ID);
                }
                let style = PointStyle {
                    size: cache.key.style.vertex_size.max(1.0),
                    color: cache.key.style.vertex_color,
                    round: false,
                    depth,
                };
                self.point_draws.push(ShapeDraw {
                    node: CAGE_NODE_ID,
                    world: input.world,
                    shape: CAGE_VERTS_ID,
                    style,
                    clippable: input.clippable,
                });
            }
            if cache.has_sel_verts {
                if let Some(l) = changes.live.as_mut() {
                    l.points.insert(CAGE_SEL_VERTS_ID);
                }
                let style = PointStyle {
                    size: cache.key.style.selected_vertex_size.max(1.0),
                    color: cache.key.style.selected_vertex_color,
                    round: false,
                    depth,
                };
                self.point_draws.push(ShapeDraw {
                    node: CAGE_NODE_ID,
                    world: input.world,
                    shape: CAGE_SEL_VERTS_ID,
                    style,
                    clippable: input.clippable,
                });
            }
            if cache.has_faces {
                if let Some(l) = changes.live.as_mut() {
                    l.meshes.insert(CAGE_FACES_MESH_ID);
                    l.materials.insert(CAGE_FACES_MAT_ID);
                }
                self.nodes.push(FrameNode {
                    id: CAGE_NODE_ID,
                    world: input.world,
                    mesh: Some(CAGE_FACES_MESH_ID),
                    lods: Vec::new(),
                    mat: CAGE_FACES_MAT_ID,
                    cast_shadows: false,
                    frustum_cull: false,
                    clippable: input.clippable,
                    outline_tag: 0,
                    instances: Arc::from([]),
                    morph: None,
                    skin_palette: Vec::new(),
                });
            }

        }
    }
}

#[cfg(feature = "editing")]
struct EditCageInput {
    moved: Option<std::collections::BTreeSet<crate::editing::VertId>>,
    node: NodeId,
    mesh: MeshId,
    mesh_key: (u64, u64),
    world: Mat4,
    clippable: bool,
    edit_mesh: Option<Arc<EditMesh>>,
    raw_mesh: Arc<MeshData>,
    faces: Option<Arc<crate::editing::FaceMap>>,
    selection: ElementSelection,
    style: EditCageStyle,
}

/// 沿父链判断节点及其祖先是否被选中或悬停（选中优先于悬停，同一选中子树共享组编号）
fn resolve_outline_tag(
    nodes: &std::collections::BTreeMap<NodeId, crate::scene::Node3D>,
    id: NodeId,
    selected_roots: &HashMap<NodeId, u16>,
    hover: Option<NodeId>,
) -> u16 {
    let mut cur = Some(id);
    let mut hovered = false;
    let mut depth = 0usize;
    while let Some(nid) = cur {
        if let Some(&tag) = selected_roots.get(&nid) {
            return tag;
        }
        if hover == Some(nid) {
            hovered = true;
        }
        cur = nodes.get(&nid).and_then(|n| n.parent);
        depth += 1;
        if depth > 1024 {
            break;
        }
    }
    if hovered { HOVER_OUTLINE_TAG } else { 0 }
}

/// 版本变了的线段集或点集（只拿引用），顺便更新“看到过的版本”、去掉删了的
fn changed_shapes<I: Copy + Ord + std::hash::Hash, T>(records: &std::collections::BTreeMap<I, ShapeRecord<T>>, seen: &mut HashMap<I, u64>) -> Vec<ShapeChange<I, T>> {
    seen.retain(|id, _| records.contains_key(id));
    let mut changes = Vec::new();
    for (&id, rec) in records {
        if seen.insert(id, rec.version) != Some(rec.version) {
            changes.push(ShapeChange { id, version: rec.version, data: Arc::clone(&rec.data) });
        }
    }
    changes
}
