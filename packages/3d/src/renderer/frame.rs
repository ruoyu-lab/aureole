//! 每帧从场景取数据：只锁一下，抄出这一帧要画的东西和上一帧以来变了的资源（大块数据只拿引用），
//! 之后剔除、上传、编码都在锁外面做，主线程改场景不用等渲染线程画完。

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use aureole::gpu::UiTextureTarget;

use crate::geometry::MeshData;
use crate::light::{DirectionalLight, Environment3D, GroundGrid, PointLight, SpotLight};
use crate::lines::{LineSet, LineStyle, PointSet, PointStyle};
use crate::math::{DVec3, Mat4};
use crate::pbr::{Material3D, ShadingMode, TextureData};
use crate::scene::{
    InstanceData, LinesId, LodLevel, MaterialId, MeshId, NodeId, PointsId, Scene3D, ShaderId, ShapeRecord, SharedPass, TextureId, TextureSource,
    VertexRangeWrite, WorldCache, compute_skin_palette_inner,
};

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
    pub(crate) instances: Arc<[InstanceData]>,
    /// 有不为零的变形权重、网格又有变形目标时才有（带网格数据，锁外面混合顶点）
    pub(crate) morph: Option<(Vec<f32>, Arc<MeshData>)>,
    /// 绑了骨骼时的蒙皮矩阵（空的是没绑）
    pub(crate) skin_palette: Vec<Mat4>,
}

/// 一个要画的线节点或点节点
pub(crate) struct ShapeDraw<I, S> {
    pub(crate) node: NodeId,
    pub(crate) world: Mat4,
    pub(crate) shape: I,
    pub(crate) style: S,
}

/// 线段集、点集变了（整份重传）
pub(crate) struct ShapeChange<I, T> {
    pub(crate) id: I,
    pub(crate) version: u64,
    pub(crate) data: Arc<T>,
}

pub(crate) struct MeshChange {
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
    pub(crate) nodes: Vec<FrameNode>,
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
    /// 上次看到的各资源版本：只抄变了的
    seen_meshes: HashMap<MeshId, (u64, u64)>,
    seen_textures: HashMap<TextureId, u64>,
    seen_materials: HashMap<MaterialId, u64>,
    seen_shaders: HashMap<ShaderId, u64>,
    seen_lines: HashMap<LinesId, u64>,
    seen_points: HashMap<PointsId, u64>,
}

impl Default for FrameData {
    fn default() -> Self {
        Self {
            revision: 0,
            nodes: Vec::new(),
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
            seen_meshes: HashMap::new(),
            seen_textures: HashMap::new(),
            seen_materials: HashMap::new(),
            seen_shaders: HashMap::new(),
            seen_lines: HashMap::new(),
            seen_points: HashMap::new(),
        }
    }
}

/// 这一帧相对上一帧变了的资源
#[derive(Default)]
pub(crate) struct FrameChanges {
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

impl FrameData {
    /// 取这一帧的场景。`gate` 保证拿不到批量修改到一半的场景；`missing_wire` 是还没建线框下标的网格
    pub(crate) fn capture(&mut self, scene: &Scene3D, missing_wire: impl Fn(MeshId) -> bool) -> FrameChanges {
        let mut changes = FrameChanges::default();
        let _gate = crate::lock(&scene.shared.gate);
        let s = scene.lock();
        if s.revision == self.revision {
            return changes;
        }
        self.revision = s.revision;

        // 资源：只抄版本变了的（大块数据只拿引用）
        for (&id, rec) in &s.meshes {
            let seen = self.seen_meshes.get(&id).copied();
            if seen == Some((rec.version, rec.write_seq)) {
                continue;
            }
            let writes = match seen {
                Some((version, seq)) if version == rec.version => rec.partial_writes.iter().filter(|w| w.seq > seq).cloned().collect(),
                _ => Vec::new(),
            };
            changes.meshes.push(MeshChange { id, version: rec.version, write_seq: rec.write_seq, data: Arc::clone(&rec.data), writes });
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
        self.seen_textures.retain(|id, _| live.textures.contains(id));
        self.seen_materials.retain(|id, _| live.materials.contains(id));
        self.seen_shaders.retain(|id, _| live.shaders.contains(id));
        if s.shading == ShadingMode::WireframeOverlay {
            for (&id, rec) in &s.meshes {
                if missing_wire(id) {
                    changes.wire_sources.push((id, Arc::clone(&rec.data)));
                }
            }
        }
        changes.live = Some(live);

        // 节点：世界矩阵、实际可见性一次算好；蒙皮矩阵在这里算（要读骨骼节点）
        self.nodes.clear();
        self.line_draws.clear();
        self.point_draws.clear();
        let mut worlds = WorldCache::new(&s.nodes);
        for (&id, node) in &s.nodes {
            let has_mesh = node.mesh.is_some() || !node.lods.is_empty();
            if !has_mesh && node.lines.is_none() && node.points.is_none() {
                continue;
            }
            let Some((world, visible)) = worlds.get(id) else { continue };
            if !visible {
                continue;
            }
            if let Some((shape, style)) = node.lines.filter(|(l, _)| s.lines.contains_key(l)) {
                self.line_draws.push(ShapeDraw { node: id, world, shape, style });
            }
            if let Some((shape, style)) = node.points.filter(|(p, _)| s.points.contains_key(p)) {
                self.point_draws.push(ShapeDraw { node: id, world, shape, style });
            }
            if !has_mesh {
                continue;
            }
            let mesh_rec = node.mesh.and_then(|m| s.meshes.get(&m));
            let morph = match mesh_rec {
                Some(rec) if !rec.data.morph_targets.is_empty() && node.morph_weights.iter().any(|w| w.abs() > 1e-5) => {
                    Some((node.morph_weights.clone(), Arc::clone(&rec.data)))
                }
                _ => None,
            };
            let skin_palette = match (node.skin, mesh_rec) {
                (Some(skin), Some(rec)) if rec.data.skin_weights.is_some() => compute_skin_palette_inner(&mut worlds, &s.skins, id, skin),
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
                instances: Arc::clone(&node.instances),
                morph,
                skin_palette,
            });
        }

        self.default_mat = s.default_mat;
        // 环境设置里的 HDR 图是共享的，这里复制不复制像素
        if self.env_version != s.env_version || self.environment != s.environment {
            self.environment = s.environment.clone();
        }
        self.env_version = s.env_version;
        self.directional_light = s.directional_light;
        self.point_lights.clone_from(&s.point_lights);
        self.spot_lights.clone_from(&s.spot_lights);
        self.grid = s.grid;
        self.shading = s.shading;
        self.custom_passes.clone_from(&s.custom_passes);
        self.origin = s.origin;
        changes
    }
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
