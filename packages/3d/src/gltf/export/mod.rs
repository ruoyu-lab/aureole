//! 纯 Rust 零依赖 glTF 2.0 / GLB 导出器：
//! - 支持导出完整 [`Scene3D`] 或指定节点子树为单个 `.glb` 二进制文件，或拆分为 `.gltf` + `.bin` + PNG 贴图文件；
//! - 导出节点层级与变换（自动按场景原点与双精度锚点换算回精确世界坐标）；
//! - 导出网格（位置、法线、切线、纹理坐标、顶点色、索引、骨骼蒙皮权重与 Morph Targets；自定义顶点数据不导出）；
//! - 导出 PBR 金属-粗糙度材质与贴图（内嵌无损存储块 PNG），并按需写入 `KHR_materials_clearcoat`、
//!   `KHR_materials_transmission`、`KHR_materials_ior`、`KHR_materials_volume`、`KHR_materials_emissive_strength`、
//!   `KHR_materials_unlit` 与 `KHR_texture_transform` 扩展；
//! - 可选导出相机、场景灯光（`KHR_lights_punctual`）以及骨骼蒙皮与关键帧动画剪辑。

mod json;

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::Path;

use crate::animation::{AnimationClip, AnimationOutput, AnimationPlayer, Interpolation};
use crate::camera::{Camera3D, Projection3D};
use crate::geometry::MeshData;
use crate::light::{DirectionalLight, PointLight, SpotLight};
use crate::math::{DVec3, Mat4, Quat, Vec3};
use crate::pbr::Material3D;
use crate::scene::{MaterialId, MeshId, NodeId, Scene3D, SkinId, TextureId, TextureSource, WorldCache};

use super::binary::{decompose_mat4, quat_from_basis};
use super::{GLB_CHUNK_BIN, GLB_CHUNK_JSON, GLB_MAGIC};
use json::{has_uv_transform, has_volume_ext, sanitize_f32};

/// glTF 2.0 导出选项
#[derive(Clone, Debug, Default)]
pub struct GltfExportOptions {
    /// 是否使用 `KHR_lights_punctual` 扩展导出场景灯光（默认 `false`）
    pub include_lights: bool,
    /// 可选随场景一起导出的相机（默认 `None`）
    pub camera: Option<Camera3D>,
    /// 可选随场景一起导出的动画剪辑列表（仅保留目标节点位于本次导出范围内的轨道）
    pub animations: Vec<AnimationClip>,
}

impl GltfExportOptions {
    /// 构造默认导出选项
    pub fn new() -> Self {
        Self::default()
    }

    /// 设置是否导出场景灯光（`KHR_lights_punctual`）
    pub fn with_lights(mut self, include_lights: bool) -> Self {
        self.include_lights = include_lights;
        self
    }

    /// 设置随场景导出的相机
    pub fn with_camera(mut self, camera: Camera3D) -> Self {
        self.camera = Some(camera);
        self
    }

    /// 设置随场景导出的动画剪辑列表
    pub fn with_animations(mut self, animations: Vec<AnimationClip>) -> Self {
        self.animations = animations;
        self
    }

    /// 直接把 [`AnimationPlayer`] 里当前全部动画剪辑加入导出列表
    pub fn with_animation_player(mut self, player: &AnimationPlayer) -> Self {
        self.animations = player.clips();
        self
    }
}

/// 拆分式 `.gltf` 导出产物（JSON 文本、二进制缓冲与各 PNG 贴图文件名/字节）
#[derive(Clone, Debug)]
pub struct GltfSplitFiles {
    /// `.gltf` JSON 文本
    pub gltf_json: String,
    /// `.bin` 二进制几何/动画数据
    pub bin: Vec<u8>,
    /// 外部贴图列表：`(相对文件名, PNG 字节)`
    pub images: Vec<(String, Vec<u8>)>,
}

/// glTF 2.0 导出数据包：既可序列化为单个 `.glb`，也可拆写成 `.gltf` + `.bin` + 贴图文件
#[derive(Clone, Debug)]
pub struct GltfExport {
    doc: ExportDoc,
}

impl GltfExport {
    /// 打包为单个标准 `.glb`（二进制 glTF 2.0，所有贴图以内嵌 PNG 存入 BIN 块）
    pub fn to_glb(&self) -> Vec<u8> {
        let mut bin = self.doc.bin.clone();
        let mut views = self.doc.buffer_views.clone();
        let mut image_entries = Vec::with_capacity(self.doc.images_png.len());
        for png in &self.doc.images_png {
            align4(&mut bin);
            let offset = bin.len();
            bin.extend_from_slice(png);
            let bv_idx = views.len();
            views.push(ExportBufferView { byte_offset: offset, byte_length: png.len(), target: None });
            image_entries.push(ExportImageRef::BufferView(bv_idx));
        }
        align4(&mut bin);

        let json_str = self.doc.serialize_json(&views, &image_entries, if bin.is_empty() { None } else { Some((None, bin.len())) });
        let mut json_bytes = json_str.into_bytes();
        while !json_bytes.len().is_multiple_of(4) {
            json_bytes.push(b' ');
        }

        let has_bin = !bin.is_empty();
        let total_len = 12 + 8 + json_bytes.len() + if has_bin { 8 + bin.len() } else { 0 };
        let mut glb = Vec::with_capacity(total_len);
        glb.extend_from_slice(&GLB_MAGIC.to_le_bytes());
        glb.extend_from_slice(&2u32.to_le_bytes());
        glb.extend_from_slice(&(total_len as u32).to_le_bytes());

        // JSON 块
        glb.extend_from_slice(&(json_bytes.len() as u32).to_le_bytes());
        glb.extend_from_slice(&GLB_CHUNK_JSON.to_le_bytes());
        glb.extend_from_slice(&json_bytes);

        // BIN 块
        if has_bin {
            glb.extend_from_slice(&(bin.len() as u32).to_le_bytes());
            glb.extend_from_slice(&GLB_CHUNK_BIN.to_le_bytes());
            glb.extend_from_slice(&bin);
        }
        glb
    }

    /// 写出单个 `.glb` 文件
    pub fn write_glb(&self, path: impl AsRef<Path>) -> Result<(), String> {
        let path = path.as_ref();
        std::fs::write(path, self.to_glb()).map_err(|e| format!("写入 `{}` 失败：{e}", path.display()))
    }

    /// 生成拆分式 `.gltf` + `.bin` + 外部 PNG 贴图数据
    pub fn to_gltf_files(&self, bin_uri: &str, image_prefix: &str) -> GltfSplitFiles {
        let mut images = Vec::with_capacity(self.doc.images_png.len());
        let mut image_refs = Vec::with_capacity(self.doc.images_png.len());
        for (i, png) in self.doc.images_png.iter().enumerate() {
            let name = format!("{image_prefix}_tex_{i}.png");
            image_refs.push(ExportImageRef::Uri(name.clone()));
            images.push((name, png.clone()));
        }
        let buf_desc = if self.doc.bin.is_empty() { None } else { Some((Some(bin_uri), self.doc.bin.len())) };
        let gltf_json = self.doc.serialize_json(&self.doc.buffer_views, &image_refs, buf_desc);
        GltfSplitFiles { gltf_json, bin: self.doc.bin.clone(), images }
    }

    /// 写出 `.gltf` 与同目录的 `.bin` 及 PNG 贴图文件
    pub fn write_gltf(&self, path: impl AsRef<Path>) -> Result<(), String> {
        let path = path.as_ref();
        let stem = path.file_stem().and_then(|s| s.to_str()).filter(|s| !s.is_empty()).unwrap_or("scene");
        let dir = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or_else(|| Path::new("."));
        let bin_name = format!("{stem}.bin");
        let split = self.to_gltf_files(&bin_name, stem);

        std::fs::write(path, split.gltf_json.as_bytes()).map_err(|e| format!("写入 `{}` 失败：{e}", path.display()))?;
        if !split.bin.is_empty() {
            let bin_path = dir.join(&bin_name);
            std::fs::write(&bin_path, &split.bin).map_err(|e| format!("写入 `{}` 失败：{e}", bin_path.display()))?;
        }
        for (name, bytes) in split.images {
            let img_path = dir.join(&name);
            std::fs::write(&img_path, &bytes).map_err(|e| format!("写入 `{}` 失败：{e}", img_path.display()))?;
        }
        Ok(())
    }

    /// 获取 GLB 形态的 JSON 文本（便于检查导出的文档结构）
    pub fn gltf_json(&self) -> String {
        let mut views = self.doc.buffer_views.clone();
        let mut offset = self.doc.bin.len();
        let mut image_entries = Vec::with_capacity(self.doc.images_png.len());
        for png in &self.doc.images_png {
            offset = (offset + 3) & !3;
            let bv_idx = views.len();
            views.push(ExportBufferView { byte_offset: offset, byte_length: png.len(), target: None });
            image_entries.push(ExportImageRef::BufferView(bv_idx));
            offset += png.len();
        }
        offset = (offset + 3) & !3;
        self.doc.serialize_json(&views, &image_entries, if offset == 0 { None } else { Some((None, offset)) })
    }
}

impl Scene3D {
    /// 将整个场景导出为 glTF 2.0 数据包（可再写成 `.glb` 或 `.gltf` + `.bin` + 贴图）
    pub fn export_gltf(&self, options: &GltfExportOptions) -> Result<GltfExport, String> {
        export_scene_inner(self, None, options)
    }

    /// 仅将指定节点及其整棵子树导出为 glTF 2.0 数据包（节点不存在时返回错误）
    pub fn export_gltf_subtree(&self, root: NodeId, options: &GltfExportOptions) -> Result<GltfExport, String> {
        export_scene_inner(self, Some(root), options)
    }
}

// ============================================================================
// 内部文档数据结构与导出构建
// ============================================================================

#[derive(Clone, Debug)]
struct ExportBufferView {
    byte_offset: usize,
    byte_length: usize,
    target: Option<u32>,
}

#[derive(Clone, Debug)]
struct ExportAccessor {
    buffer_view: usize,
    component_type: u32,
    count: usize,
    kind: &'static str,
    min: Option<Vec<f32>>,
    max: Option<Vec<f32>>,
}

#[derive(Clone, Debug)]
enum ExportImageRef {
    BufferView(usize),
    Uri(String),
}

#[derive(Clone, Debug)]
struct ExportMaterial {
    mat: Material3D,
    base_color_tex: Option<usize>,
    mr_tex: Option<usize>,
    normal_tex: Option<usize>,
    occlusion_tex: Option<usize>,
    emissive_tex: Option<usize>,
}

#[derive(Clone, Debug)]
struct ExportMorphTarget {
    pos_acc: usize,
    norm_acc: Option<usize>,
}

#[derive(Clone, Debug)]
struct ExportMesh {
    name: String,
    pos_acc: usize,
    norm_acc: usize,
    tangent_acc: usize,
    uv_acc: usize,
    color_acc: Option<usize>,
    joints_acc: Option<usize>,
    weights_acc: Option<usize>,
    indices_acc: usize,
    mat_idx: Option<usize>,
    targets: Vec<ExportMorphTarget>,
}

#[derive(Clone, Debug)]
struct ExportNode {
    name: String,
    translation: DVec3,
    rotation: Quat,
    scale: Vec3,
    children: Vec<usize>,
    mesh: Option<usize>,
    skin: Option<usize>,
    weights: Vec<f32>,
    camera: Option<usize>,
    light: Option<usize>,
}

#[derive(Clone, Debug)]
struct ExportSkin {
    joints: Vec<usize>,
    ibm_acc: usize,
}

#[derive(Clone, Debug)]
struct ExportSampler {
    input_acc: usize,
    output_acc: usize,
    interpolation: &'static str,
}

#[derive(Clone, Debug)]
struct ExportChannel {
    sampler: usize,
    target_node: usize,
    path: &'static str,
}

#[derive(Clone, Debug)]
struct ExportAnimation {
    name: String,
    samplers: Vec<ExportSampler>,
    channels: Vec<ExportChannel>,
}

#[derive(Clone, Debug)]
enum ExportLight {
    Directional(DirectionalLight),
    Point(PointLight),
    Spot(SpotLight),
}

#[derive(Clone, Debug)]
struct ExportDoc {
    bin: Vec<u8>,
    buffer_views: Vec<ExportBufferView>,
    accessors: Vec<ExportAccessor>,
    images_png: Vec<Vec<u8>>,
    materials: Vec<ExportMaterial>,
    meshes: Vec<ExportMesh>,
    nodes: Vec<ExportNode>,
    root_nodes: Vec<usize>,
    skins: Vec<ExportSkin>,
    animations: Vec<ExportAnimation>,
    cameras: Vec<Projection3D>,
    lights: Vec<ExportLight>,
    extensions_used: BTreeSet<String>,
}

/// 同一 `MeshId` 复用的几何访问器集合（不同节点挂不同材质时共享顶点缓冲）
#[derive(Clone, Debug)]
struct MeshAccessors {
    pos_acc: usize,
    norm_acc: usize,
    tangent_acc: usize,
    uv_acc: usize,
    color_acc: Option<usize>,
    joints_acc: Option<usize>,
    weights_acc: Option<usize>,
    indices_acc: usize,
    targets: Vec<ExportMorphTarget>,
}

fn align4(buf: &mut Vec<u8>) {
    while !buf.len().is_multiple_of(4) {
        buf.push(0);
    }
}

impl ExportDoc {
    fn new() -> Self {
        Self {
            bin: Vec::new(),
            buffer_views: Vec::new(),
            accessors: Vec::new(),
            images_png: Vec::new(),
            materials: Vec::new(),
            meshes: Vec::new(),
            nodes: Vec::new(),
            root_nodes: Vec::new(),
            skins: Vec::new(),
            animations: Vec::new(),
            cameras: Vec::new(),
            lights: Vec::new(),
            extensions_used: BTreeSet::new(),
        }
    }

    fn push_bytes(&mut self, bytes: &[u8], target: Option<u32>) -> usize {
        align4(&mut self.bin);
        let offset = self.bin.len();
        self.bin.extend_from_slice(bytes);
        let idx = self.buffer_views.len();
        self.buffer_views.push(ExportBufferView { byte_offset: offset, byte_length: bytes.len(), target });
        idx
    }

    fn push_f32_scalar(&mut self, vals: &[f32], include_minmax: bool) -> usize {
        let mut bytes = Vec::with_capacity(vals.len() * 4);
        let mut min_v = f32::INFINITY;
        let mut max_v = f32::NEG_INFINITY;
        for &v in vals {
            let f = sanitize_f32(v);
            bytes.extend_from_slice(&f.to_le_bytes());
            if f < min_v {
                min_v = f;
            }
            if f > max_v {
                max_v = f;
            }
        }
        let bv = self.push_bytes(&bytes, None);
        let (min, max) = if include_minmax && !vals.is_empty() { (Some(vec![min_v]), Some(vec![max_v])) } else { (None, None) };
        let idx = self.accessors.len();
        self.accessors.push(ExportAccessor { buffer_view: bv, component_type: 5126, count: vals.len(), kind: "SCALAR", min, max });
        idx
    }

    fn push_vec2(&mut self, vals: &[[f32; 2]], target: Option<u32>) -> usize {
        let mut bytes = Vec::with_capacity(vals.len() * 8);
        for v in vals {
            bytes.extend_from_slice(&sanitize_f32(v[0]).to_le_bytes());
            bytes.extend_from_slice(&sanitize_f32(v[1]).to_le_bytes());
        }
        let bv = self.push_bytes(&bytes, target);
        let idx = self.accessors.len();
        self.accessors.push(ExportAccessor { buffer_view: bv, component_type: 5126, count: vals.len(), kind: "VEC2", min: None, max: None });
        idx
    }

    fn push_vec3(&mut self, vals: &[[f32; 3]], target: Option<u32>, include_minmax: bool) -> usize {
        let mut bytes = Vec::with_capacity(vals.len() * 12);
        let mut min_v = [f32::INFINITY; 3];
        let mut max_v = [f32::NEG_INFINITY; 3];
        for v in vals {
            for k in 0..3 {
                let f = sanitize_f32(v[k]);
                bytes.extend_from_slice(&f.to_le_bytes());
                if f < min_v[k] {
                    min_v[k] = f;
                }
                if f > max_v[k] {
                    max_v[k] = f;
                }
            }
        }
        let bv = self.push_bytes(&bytes, target);
        let (min, max) = if include_minmax && !vals.is_empty() { (Some(min_v.to_vec()), Some(max_v.to_vec())) } else { (None, None) };
        let idx = self.accessors.len();
        self.accessors.push(ExportAccessor { buffer_view: bv, component_type: 5126, count: vals.len(), kind: "VEC3", min, max });
        idx
    }

    fn push_vec4(&mut self, vals: &[[f32; 4]], target: Option<u32>) -> usize {
        let mut bytes = Vec::with_capacity(vals.len() * 16);
        for v in vals {
            for &c in v {
                bytes.extend_from_slice(&sanitize_f32(c).to_le_bytes());
            }
        }
        let bv = self.push_bytes(&bytes, target);
        let idx = self.accessors.len();
        self.accessors.push(ExportAccessor { buffer_view: bv, component_type: 5126, count: vals.len(), kind: "VEC4", min: None, max: None });
        idx
    }

    fn push_u16_vec4(&mut self, vals: &[[u16; 4]], target: Option<u32>) -> usize {
        let mut bytes = Vec::with_capacity(vals.len() * 8);
        for v in vals {
            for &j in v {
                bytes.extend_from_slice(&j.to_le_bytes());
            }
        }
        let bv = self.push_bytes(&bytes, target);
        let idx = self.accessors.len();
        self.accessors.push(ExportAccessor { buffer_view: bv, component_type: 5123, count: vals.len(), kind: "VEC4", min: None, max: None });
        idx
    }

    fn push_indices(&mut self, indices: &[u32], vertex_count: usize) -> usize {
        if vertex_count < 65535 {
            let mut bytes = Vec::with_capacity(indices.len() * 2);
            for &i in indices {
                bytes.extend_from_slice(&(i as u16).to_le_bytes());
            }
            let bv = self.push_bytes(&bytes, Some(34963));
            let idx = self.accessors.len();
            self.accessors.push(ExportAccessor { buffer_view: bv, component_type: 5123, count: indices.len(), kind: "SCALAR", min: None, max: None });
            idx
        } else {
            let mut bytes = Vec::with_capacity(indices.len() * 4);
            for &i in indices {
                bytes.extend_from_slice(&i.to_le_bytes());
            }
            let bv = self.push_bytes(&bytes, Some(34963));
            let idx = self.accessors.len();
            self.accessors.push(ExportAccessor { buffer_view: bv, component_type: 5125, count: indices.len(), kind: "SCALAR", min: None, max: None });
            idx
        }
    }

    fn push_mat4s(&mut self, mats: &[Mat4]) -> usize {
        let mut bytes = Vec::with_capacity(mats.len() * 64);
        for m in mats {
            for col in m.cols {
                for f in col {
                    bytes.extend_from_slice(&sanitize_f32(f).to_le_bytes());
                }
            }
        }
        let bv = self.push_bytes(&bytes, None);
        let idx = self.accessors.len();
        self.accessors.push(ExportAccessor { buffer_view: bv, component_type: 5126, count: mats.len(), kind: "MAT4", min: None, max: None });
        idx
    }

    fn push_mesh_accessors(&mut self, mesh: &MeshData) -> MeshAccessors {
        let positions: Vec<[f32; 3]> = mesh.vertices.iter().map(|v| v.position).collect();
        let normals: Vec<[f32; 3]> = mesh.vertices.iter().map(|v| v.normal).collect();
        let tangents: Vec<[f32; 4]> = mesh.vertices.iter().map(|v| v.tangent).collect();
        let uvs: Vec<[f32; 2]> = mesh.vertices.iter().map(|v| v.uv).collect();

        let pos_acc = self.push_vec3(&positions, Some(34962), true);
        let norm_acc = self.push_vec3(&normals, Some(34962), false);
        let tangent_acc = self.push_vec4(&tangents, Some(34962));
        let uv_acc = self.push_vec2(&uvs, Some(34962));

        let has_vertex_color = mesh
            .vertices
            .iter()
            .any(|v| (v.color[0] - 1.0).abs() > 1e-5 || (v.color[1] - 1.0).abs() > 1e-5 || (v.color[2] - 1.0).abs() > 1e-5 || (v.color[3] - 1.0).abs() > 1e-5);
        let color_acc = if has_vertex_color {
            let colors: Vec<[f32; 4]> = mesh.vertices.iter().map(|v| v.color).collect();
            Some(self.push_vec4(&colors, Some(34962)))
        } else {
            None
        };

        let (joints_acc, weights_acc) = if let Some(skin_verts) = &mesh.skin_weights {
            if skin_verts.len() == mesh.vertices.len() {
                let joints: Vec<[u16; 4]> = skin_verts.iter().map(|sv| sv.joints).collect();
                let weights: Vec<[f32; 4]> = skin_verts.iter().map(|sv| sv.weights).collect();
                (Some(self.push_u16_vec4(&joints, Some(34962))), Some(self.push_vec4(&weights, Some(34962))))
            } else {
                (None, None)
            }
        } else {
            (None, None)
        };

        let indices_acc = self.push_indices(&mesh.indices, mesh.vertices.len());

        let mut targets = Vec::with_capacity(mesh.morph_targets.len());
        for mt in &mesh.morph_targets {
            if mt.position_deltas.len() == mesh.vertices.len() {
                let dp_acc = self.push_vec3(&mt.position_deltas, Some(34962), true);
                let dn_acc = mt
                    .normal_deltas
                    .as_ref()
                    .filter(|dn| dn.len() == mesh.vertices.len())
                    .map(|dn| self.push_vec3(dn, Some(34962), false));
                targets.push(ExportMorphTarget { pos_acc: dp_acc, norm_acc: dn_acc });
            }
        }

        MeshAccessors { pos_acc, norm_acc, tangent_acc, uv_acc, color_acc, joints_acc, weights_acc, indices_acc, targets }
    }

}

fn export_scene_inner(scene: &Scene3D, subtree: Option<NodeId>, options: &GltfExportOptions) -> Result<GltfExport, String> {
    let s = scene.lock();
    let origin = s.origin;

    // 1. 收集要导出的节点集合（按 BTreeMap 有序排列保证确定性）
    let mut children_map: BTreeMap<NodeId, Vec<NodeId>> = BTreeMap::new();
    for (&nid, node) in &s.nodes {
        if let Some(p) = node.parent
            && s.nodes.contains_key(&p)
        {
            children_map.entry(p).or_default().push(nid);
        }
    }

    let mut selected: BTreeSet<NodeId> = BTreeSet::new();
    if let Some(root_id) = subtree {
        if !s.nodes.contains_key(&root_id) {
            return Err(format!("导出子树失败：节点 {root_id:?} 不存在"));
        }
        let mut stack = vec![root_id];
        while let Some(cur) = stack.pop() {
            if selected.insert(cur)
                && let Some(kids) = children_map.get(&cur)
            {
                for &k in kids {
                    stack.push(k);
                }
            }
        }
        // 若子树里有蒙皮网格，补齐其引用的骨骼节点及骨骼祖先链
        let mut extra = Vec::new();
        for &nid in &selected {
            if let Some(skin_id) = s.nodes.get(&nid).and_then(|n| n.skin)
                && let Some(skin) = s.skins.get(&skin_id)
            {
                for &j in &skin.joints {
                    if s.nodes.contains_key(&j) {
                        extra.push(j);
                    }
                }
            }
        }
        while let Some(cur) = extra.pop() {
            if selected.insert(cur)
                && let Some(p) = s.nodes.get(&cur).and_then(|n| n.parent)
                && s.nodes.contains_key(&p)
                && !selected.contains(&p)
            {
                extra.push(p);
            }
        }
    } else {
        for &nid in s.nodes.keys() {
            selected.insert(nid);
        }
    }

    #[cfg(feature = "editing")]
    let (s, outputs) = scene.export_surfaces(s, &selected)?;
    let mut doc = ExportDoc::new();
    let mut tex_map: HashMap<TextureId, usize> = HashMap::new();
    let mut mat_map: HashMap<MaterialId, usize> = HashMap::new();
    let mut mesh_acc_map: HashMap<MeshId, MeshAccessors> = HashMap::new();
    let mut mesh_prim_map: HashMap<(MeshId, Option<MaterialId>), usize> = HashMap::new();

    // 贴图编码辅助：同一 TextureId 只编码一次 PNG
    let encode_tex = |tid: TextureId, doc: &mut ExportDoc, tex_map: &mut HashMap<TextureId, usize>| -> Result<Option<usize>, String> {
        if let Some(&idx) = tex_map.get(&tid) {
            return Ok(Some(idx));
        }
        let Some(rec) = s.textures.get(&tid) else { return Ok(None) };
        let TextureSource::Static(tex) = &rec.source else { return Ok(None) };
        let png = crate::png::encode_rgba8(tex.width, tex.height, &tex.rgba)?;
        let idx = doc.images_png.len();
        doc.images_png.push(png);
        tex_map.insert(tid, idx);
        Ok(Some(idx))
    };

    // 材质收集辅助
    let collect_mat = |mid: MaterialId,
                       doc: &mut ExportDoc,
                       tex_map: &mut HashMap<TextureId, usize>,
                       mat_map: &mut HashMap<MaterialId, usize>|
     -> Result<Option<usize>, String> {
        if let Some(&idx) = mat_map.get(&mid) {
            return Ok(Some(idx));
        }
        let Some(rec) = s.materials.get(&mid) else { return Ok(None) };
        let mat = rec.mat.clone();
        let base_color_tex = match mat.base_color_texture {
            Some(tid) => encode_tex(tid, doc, tex_map)?,
            None => None,
        };
        let mr_tex = match mat.metallic_roughness_texture {
            Some(tid) => encode_tex(tid, doc, tex_map)?,
            None => None,
        };
        let normal_tex = match mat.normal_texture {
            Some(tid) => encode_tex(tid, doc, tex_map)?,
            None => None,
        };
        let occlusion_tex = match mat.occlusion_texture {
            Some(tid) => encode_tex(tid, doc, tex_map)?,
            None => None,
        };
        let emissive_tex = match mat.emissive_texture {
            Some(tid) => encode_tex(tid, doc, tex_map)?,
            None => None,
        };

        // 记录用到的 glTF 材质扩展
        let max_em = mat.emissive[0].max(mat.emissive[1]).max(mat.emissive[2]);
        if max_em > 1.0 {
            doc.extensions_used.insert("KHR_materials_emissive_strength".to_owned());
        }
        if mat.clearcoat > 0.0 {
            doc.extensions_used.insert("KHR_materials_clearcoat".to_owned());
        }
        if mat.transmission > 0.0 {
            doc.extensions_used.insert("KHR_materials_transmission".to_owned());
        }
        if (mat.ior - 1.5).abs() > 1e-5 {
            doc.extensions_used.insert("KHR_materials_ior".to_owned());
        }
        if has_volume_ext(&mat) {
            doc.extensions_used.insert("KHR_materials_volume".to_owned());
        }
        if mat.unlit {
            doc.extensions_used.insert("KHR_materials_unlit".to_owned());
        }
        if has_uv_transform(&mat) && (base_color_tex.is_some() || emissive_tex.is_some()) {
            doc.extensions_used.insert("KHR_texture_transform".to_owned());
        }

        let idx = doc.materials.len();
        doc.materials.push(ExportMaterial { mat, base_color_tex, mr_tex, normal_tex, occlusion_tex, emissive_tex });
        mat_map.insert(mid, idx);
        Ok(Some(idx))
    };

    // 2. 为每个选中节点分配 glTF 节点编号
    let ordered_nodes: Vec<NodeId> = selected.iter().copied().collect();
    let mut node_to_idx: HashMap<NodeId, usize> = HashMap::with_capacity(ordered_nodes.len());
    for (idx, &nid) in ordered_nodes.iter().enumerate() {
        node_to_idx.insert(nid, idx);
    }

    let mut worlds = WorldCache::new(&s.nodes);
    let mut instance_children: Vec<(usize, Vec<ExportNode>)> = Vec::new();

    for &nid in &ordered_nodes {
        let node = &s.nodes[&nid];
        let is_export_root = node.parent.is_none_or(|p| !selected.contains(&p));

        // 换算变换：导出根节点按场景原点和双精度锚点还原到精确世界坐标，子节点保留局部变换
        let (translation, rotation, scale) = if is_export_root {
            if node.parent.is_none() {
                let t = match node.anchor {
                    Some(anchor) => anchor,
                    None => origin + DVec3::from(node.transform.translation),
                };
                (t, node.transform.rotation, node.transform.scale)
            } else {
                let world_mat = worlds.get(nid).map_or(Mat4::IDENTITY, |(m, _)| m);
                let tf = decompose_mat4(world_mat);
                (origin + DVec3::from(tf.translation), tf.rotation, tf.scale)
            }
        } else {
            (DVec3::from(node.transform.translation), node.transform.rotation, node.transform.scale)
        };

        // 网格与材质（自定义顶点数据不导出）
        let mesh_idx = if let Some(mesh_id) = node.mesh
            && let Some(mesh_rec) = s.meshes.get(&mesh_id)
            && !mesh_rec.data.vertices.is_empty()
        {
            let mat_id = node.mat.unwrap_or(s.default_mat);
            let mat_idx = collect_mat(mat_id, &mut doc, &mut tex_map, &mut mat_map)?;
            let key = (mesh_id, mat_idx.map(|_| mat_id));
            let m_idx = if let Some(&existing) = mesh_prim_map.get(&key) {
                existing
            } else {
                let accs = if let Some(existing_accs) = mesh_acc_map.get(&mesh_id) {
                    existing_accs.clone()
                } else {
                    let data = &mesh_rec.data;
                    #[cfg(feature = "editing")]
                    let data = outputs.get(&mesh_id).unwrap_or(data);
                    let built = doc.push_mesh_accessors(data);
                    mesh_acc_map.insert(mesh_id, built.clone());
                    built
                };
                let idx = doc.meshes.len();
                doc.meshes.push(ExportMesh {
                    name: node.name.clone(),
                    pos_acc: accs.pos_acc,
                    norm_acc: accs.norm_acc,
                    tangent_acc: accs.tangent_acc,
                    uv_acc: accs.uv_acc,
                    color_acc: accs.color_acc,
                    joints_acc: accs.joints_acc,
                    weights_acc: accs.weights_acc,
                    indices_acc: accs.indices_acc,
                    mat_idx,
                    targets: accs.targets,
                });
                mesh_prim_map.insert(key, idx);
                idx
            };
            Some(m_idx)
        } else {
            None
        };

        let mut kids: Vec<usize> = children_map
            .get(&nid)
            .map(|list| list.iter().filter_map(|cid| node_to_idx.get(cid).copied()).collect())
            .unwrap_or_default();
        kids.sort_unstable();

        let cur_idx = doc.nodes.len();
        if !node.instances.is_empty() && mesh_idx.is_some() {
            let mut inst_nodes = Vec::with_capacity(node.instances.len());
            for (ii, inst) in node.instances.iter().enumerate() {
                inst_nodes.push(ExportNode {
                    name: format!("{}#{ii}", node.name),
                    translation: DVec3::from(inst.transform.translation),
                    rotation: inst.transform.rotation,
                    scale: inst.transform.scale,
                    children: Vec::new(),
                    mesh: mesh_idx,
                    skin: None,
                    weights: node.morph_weights.clone(),
                    camera: None,
                    light: None,
                });
            }
            instance_children.push((cur_idx, inst_nodes));
            doc.nodes.push(ExportNode {
                name: node.name.clone(),
                translation,
                rotation,
                scale,
                children: kids,
                mesh: None,
                skin: None,
                weights: Vec::new(),
                camera: None,
                light: None,
            });
        } else {
            doc.nodes.push(ExportNode {
                name: node.name.clone(),
                translation,
                rotation,
                scale,
                children: kids,
                mesh: mesh_idx,
                skin: None,
                weights: node.morph_weights.clone(),
                camera: None,
                light: None,
            });
        }

        if is_export_root {
            doc.root_nodes.push(cur_idx);
        }
    }

    // 挂载实例化展开的子节点
    for (parent_idx, inst_nodes) in instance_children {
        for inst_node in inst_nodes {
            let child_idx = doc.nodes.len();
            doc.nodes.push(inst_node);
            doc.nodes[parent_idx].children.push(child_idx);
        }
    }

    // 3. 导出骨骼蒙皮
    let mut skin_map: HashMap<SkinId, usize> = HashMap::new();
    for (idx, &nid) in ordered_nodes.iter().enumerate() {
        let Some(skin_id) = s.nodes[&nid].skin else { continue };
        let skin_idx = if let Some(&existing) = skin_map.get(&skin_id) {
            existing
        } else {
            let Some(skin) = s.skins.get(&skin_id) else { continue };
            let mut joints = Vec::with_capacity(skin.joints.len());
            let mut ibms = Vec::with_capacity(skin.joints.len());
            for (ji, &joint_nid) in skin.joints.iter().enumerate() {
                let Some(&j_idx) = node_to_idx.get(&joint_nid) else { continue };
                joints.push(j_idx);
                ibms.push(skin.inverse_bind_matrices.get(ji).copied().unwrap_or(Mat4::IDENTITY));
            }
            if joints.is_empty() {
                continue;
            }
            let ibm_acc = doc.push_mat4s(&ibms);
            let si = doc.skins.len();
            doc.skins.push(ExportSkin { joints, ibm_acc });
            skin_map.insert(skin_id, si);
            si
        };
        doc.nodes[idx].skin = Some(skin_idx);
    }

    // 4. 导出动画剪辑
    for clip in &options.animations {
        let mut samplers = Vec::new();
        let mut channels = Vec::new();
        for track in &clip.tracks {
            let Some(&target_node) = node_to_idx.get(&track.target) else { continue };
            if track.times.is_empty() {
                continue;
            }
            let input_acc = doc.push_f32_scalar(&track.times, true);
            let interpolation = match track.interpolation {
                Interpolation::Step => "STEP",
                Interpolation::Linear => "LINEAR",
                Interpolation::CubicSpline => "CUBICSPLINE",
            };
            let (path, output_acc) = match &track.output {
                AnimationOutput::Translations(vals) => {
                    if vals.is_empty() {
                        continue;
                    }
                    let arr: Vec<[f32; 3]> = vals.iter().map(|v| v.to_array()).collect();
                    ("translation", doc.push_vec3(&arr, None, false))
                }
                AnimationOutput::Rotations(vals) => {
                    if vals.is_empty() {
                        continue;
                    }
                    let arr: Vec<[f32; 4]> = vals.iter().map(|q| {
                        let q = q.normalize();
                        [q.x, q.y, q.z, q.w]
                    }).collect();
                    ("rotation", doc.push_vec4(&arr, None))
                }
                AnimationOutput::Scales(vals) => {
                    if vals.is_empty() {
                        continue;
                    }
                    let arr: Vec<[f32; 3]> = vals.iter().map(|v| v.to_array()).collect();
                    ("scale", doc.push_vec3(&arr, None, false))
                }
                AnimationOutput::MorphWeights { values, .. } => {
                    if values.is_empty() {
                        continue;
                    }
                    ("weights", doc.push_f32_scalar(values, false))
                }
            };
            let sampler = samplers.len();
            samplers.push(ExportSampler { input_acc, output_acc, interpolation });
            channels.push(ExportChannel { sampler, target_node, path });
        }
        if !channels.is_empty() {
            doc.animations.push(ExportAnimation { name: clip.name.clone(), samplers, channels });
        }
    }

    // 5. 可选导出相机
    if let Some(cam) = options.camera {
        let cam_idx = doc.cameras.len();
        doc.cameras.push(cam.projection);
        let dir = (cam.target - cam.position).normalize_or_zero();
        let rot = look_rotation_neg_z(dir, cam.up);
        let node_idx = doc.nodes.len();
        doc.nodes.push(ExportNode {
            name: "camera".to_owned(),
            translation: origin + DVec3::from(cam.position),
            rotation: rot,
            scale: Vec3::ONE,
            children: Vec::new(),
            mesh: None,
            skin: None,
            weights: Vec::new(),
            camera: Some(cam_idx),
            light: None,
        });
        doc.root_nodes.push(node_idx);
    }

    // 6. 可选导出灯光（KHR_lights_punctual）
    if options.include_lights {
        if let Some(dir_light) = s.directional_light {
            let light_idx = doc.lights.len();
            doc.lights.push(ExportLight::Directional(dir_light));
            let rot = look_rotation_neg_z(dir_light.direction.normalize_or_zero(), Vec3::Y);
            let node_idx = doc.nodes.len();
            doc.nodes.push(ExportNode {
                name: "directional_light".to_owned(),
                translation: DVec3::ZERO,
                rotation: rot,
                scale: Vec3::ONE,
                children: Vec::new(),
                mesh: None,
                skin: None,
                weights: Vec::new(),
                camera: None,
                light: Some(light_idx),
            });
            doc.root_nodes.push(node_idx);
        }
        for (pi, &pt) in s.point_lights.iter().enumerate() {
            let light_idx = doc.lights.len();
            doc.lights.push(ExportLight::Point(pt));
            let node_idx = doc.nodes.len();
            doc.nodes.push(ExportNode {
                name: format!("point_light_{pi}"),
                translation: origin + DVec3::from(pt.position),
                rotation: Quat::IDENTITY,
                scale: Vec3::ONE,
                children: Vec::new(),
                mesh: None,
                skin: None,
                weights: Vec::new(),
                camera: None,
                light: Some(light_idx),
            });
            doc.root_nodes.push(node_idx);
        }
        for (si, &sp) in s.spot_lights.iter().enumerate() {
            let light_idx = doc.lights.len();
            doc.lights.push(ExportLight::Spot(sp));
            let rot = look_rotation_neg_z(sp.direction.normalize_or_zero(), Vec3::Y);
            let node_idx = doc.nodes.len();
            doc.nodes.push(ExportNode {
                name: format!("spot_light_{si}"),
                translation: origin + DVec3::from(sp.position),
                rotation: rot,
                scale: Vec3::ONE,
                children: Vec::new(),
                mesh: None,
                skin: None,
                weights: Vec::new(),
                camera: None,
                light: Some(light_idx),
            });
            doc.root_nodes.push(node_idx);
        }
        if !doc.lights.is_empty() {
            doc.extensions_used.insert("KHR_lights_punctual".to_owned());
        }
    }

    Ok(GltfExport { doc })
}

fn look_rotation_neg_z(forward: Vec3, up_hint: Vec3) -> Quat {
    let f = if forward.length_squared() > 1e-8 { forward.normalize_or_zero() } else { Vec3::new(0.0, 0.0, -1.0) };
    let z_axis = -f;
    let up = if up_hint.cross(z_axis).length_squared() > 1e-6 {
        up_hint.normalize_or_zero()
    } else if z_axis.y.abs() < 0.99 {
        Vec3::Y
    } else {
        Vec3::X
    };
    let x_axis = up.cross(z_axis).normalize_or_zero();
    let y_axis = z_axis.cross(x_axis).normalize_or_zero();
    quat_from_basis(x_axis, y_axis, z_axis)
}
