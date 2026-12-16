//! 纯 Rust 零外部依赖 glTF 2.0 / GLB 同步与异步资产管线：
//! - 完整支持 `.glb` 二进制封装、`.gltf` + 外部 `.bin`/贴图与 `data:` Base64 内嵌数据；
//! - 完整解析网格图元（含交错 `byteStride`、缺失法线/切线自动生成、`JOINTS_0`/`WEIGHTS_0` 骨骼蒙皮、`targets` Morph Targets）；
//! - 完整映射 PBR 物理材质、`normal/occlusion/metallicRoughness/baseColor` 贴图（经框架解码 PNG/JPEG/WebP），
//!   以及 `KHR_materials_clearcoat`、`KHR_materials_transmission`、`KHR_materials_ior`、`KHR_materials_volume`、
//!   `KHR_materials_emissive_strength` 扩展；
//! - 完整构建父子层级节点树、`Skin3D` 骨骼绑定与 `AnimationClip`（`STEP / LINEAR / CUBICSPLINE`）关键帧动画；
//! - 提供 [`load_gltf_async`] 在后台线程异步解包与解码贴图，完成后自动安全切回主线程，绝不卡顿界面。

mod binary;
mod export;
mod json;

pub use export::{GltfExport, GltfExportOptions, GltfSplitFiles};

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use crate::animation::{AnimationClip, AnimationOutput, AnimationPlayer, AnimationTrack, Interpolation};
use crate::geometry::{MeshData, MorphTarget, SkinVertex, Vertex3D};
use crate::math::{Mat4, Quat, Transform3D, Vec3};
use crate::pbr::{AlphaMode, Material3D, TextureData};
use crate::scene::{MaterialId, MeshId, NodeId, Scene3D, Skin3D, SkinId, TextureId};

use binary::*;
use json::JsonValue;

const GLB_MAGIC: u32 = 0x4654_6C67; // "glTF"
const GLB_CHUNK_JSON: u32 = 0x4E4F_534A; // "JSON"
const GLB_CHUNK_BIN: u32 = 0x004E_4942; // "BIN\0"
const KEY_MAT_REF: &str = concat!("mat", "erial");

/// 加载 glTF / GLB 失败的原因
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GltfError {
    /// 读文件失败：哪个文件、系统给的原因
    Io {
        /// 读的文件
        path: PathBuf,
        /// 系统给的原因
        message: String,
    },
    /// 文件内容不对：格式错、下标越界、超出限制等
    Invalid(String),
}

impl std::fmt::Display for GltfError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io { path, message } => write!(f, "读取 `{}` 失败：{message}", path.display()),
            Self::Invalid(message) => f.write_str(message),
        }
    }
}

impl std::error::Error for GltfError {}

/// 资产内部的网格图元条目
#[derive(Clone, Debug)]
pub struct GltfPrimitive {
    /// 已解析好的几何网格（含可选蒙皮权重与 Morph Targets）
    pub mesh: MeshData,
    /// 引用的资产材质下标
    pub mat_index: Option<usize>,
}

/// 资产内部的逻辑网格（可能包含多个不同材质的图元）
#[derive(Clone, Debug)]
pub struct GltfMesh {
    /// 网格名称
    pub name: String,
    /// 图元列表
    pub primitives: Vec<GltfPrimitive>,
    /// 初始 Morph Target 权重
    pub weights: Vec<f32>,
}

/// 资产内部的贴图槽定义（延迟至实例化时上传为 GPU 纹理）
#[derive(Clone, Debug)]
pub struct GltfSurfaceDef {
    /// 基础物理材质参数（贴图编号在实例化时自动绑定）
    pub base: Material3D,
    /// 基础色贴图在 `GltfAsset::images` 中的索引
    pub base_color_image: Option<usize>,
    /// 金属度-粗糙度贴图索引
    pub mr_image: Option<usize>,
    /// 切线空间法线贴图索引
    pub normal_image: Option<usize>,
    /// 环境光遮蔽贴图索引
    pub occlusion_image: Option<usize>,
    /// 自发光贴图索引
    pub emissive_image: Option<usize>,
}

/// 资产内部的场景节点蓝图
#[derive(Clone, Debug)]
pub struct GltfNodeDef {
    /// 节点名称
    pub name: String,
    /// 局部变换
    pub transform: Transform3D,
    /// 子节点下标列表
    pub children: Vec<usize>,
    /// 可选挂接的网格下标
    pub mesh: Option<usize>,
    /// 可选蒙皮下标
    pub skin: Option<usize>,
    /// 节点覆写的 Morph Target 初始权重
    pub weights: Vec<f32>,
}

/// 资产内部的骨骼蒙皮蓝图
#[derive(Clone, Debug)]
pub struct GltfSkinDef {
    /// 骨骼节点下标列表（指向 `GltfAsset::nodes`）
    pub joints: Vec<usize>,
    /// 每根骨骼对应的逆绑定矩阵
    pub inverse_bind_matrices: Vec<Mat4>,
}

/// 资产内部的单条动画轨道蓝图（按节点下标索引）
#[derive(Clone, Debug)]
pub struct GltfTrackDef {
    /// 目标节点下标（指向 `GltfAsset::nodes`）
    pub target_node: usize,
    /// 关键帧时间（秒）
    pub times: Vec<f32>,
    /// 插值模式
    pub interpolation: Interpolation,
    /// 轨道数据
    pub output: AnimationOutput,
}

/// 资产内部的动画剪辑蓝图
#[derive(Clone, Debug)]
pub struct GltfAnimationDef {
    /// 动画名称
    pub name: String,
    /// 轨道列表
    pub tracks: Vec<GltfTrackDef>,
}

/// 纯 CPU 解码完成的 glTF 2.0 / GLB 资产包（`Send + Sync`，可在后台线程解析后重复实例化到任意 [`Scene3D`]）
#[derive(Clone, Debug)]
pub struct GltfAsset {
    /// 已解码的原始 RGBA8 图片（带是否为 sRGB 提示）
    pub images: Vec<TextureData>,
    /// 材质蓝图列表
    pub surfaces: Vec<GltfSurfaceDef>,
    /// 网格列表
    pub meshes: Vec<GltfMesh>,
    /// 全部节点蓝图
    pub nodes: Vec<GltfNodeDef>,
    /// 默认场景根节点下标
    pub root_nodes: Vec<usize>,
    /// 骨骼蒙皮定义列表
    pub skins: Vec<GltfSkinDef>,
    /// 动画剪辑蓝图列表
    pub animations: Vec<GltfAnimationDef>,
    /// 若从磁盘文件加载则记录源路径（用于显存预算降级后的按需后台重载）
    pub(crate) source_path: Option<PathBuf>,
}

/// 把 [`GltfAsset`] 实例化进 [`Scene3D`] 后返回的句柄集合
#[derive(Clone, Debug)]
pub struct GltfInstance {
    /// 本次实例化的总根分组节点（移动/缩放此节点即可整体操控模型）
    pub root: NodeId,
    /// 按原 glTF 节点下标排列的对应 [`NodeId`]
    pub nodes: Vec<NodeId>,
    /// 本次注册的网格编号列表
    pub meshes: Vec<MeshId>,
    /// 本次注册的材质编号列表
    pub materials: Vec<MaterialId>,
    /// 本次注册的骨骼蒙皮编号列表
    pub skins: Vec<SkinId>,
    /// 自动绑定好目标节点的动画播放器（无动画时剪辑数为 0）
    pub player: AnimationPlayer,
}

impl GltfAsset {
    /// 从标准 `.glb` 二进制字节流解析 glTF 2.0 资产（零外部依赖）
    pub fn from_glb_bytes(bytes: &[u8]) -> Result<Self, GltfError> {
        Self::parse_glb(bytes, None).map_err(GltfError::Invalid)
    }

    fn parse_glb(bytes: &[u8], source_path: Option<&Path>) -> Result<Self, String> {
        if bytes.len() < 12 {
            return Err("GLB 文件过短（不足 12 字节文件头）".to_owned());
        }
        let magic = read_u32_le(bytes, 0);
        let version = read_u32_le(bytes, 4);
        let total_len = read_u32_le(bytes, 8) as usize;
        if magic != GLB_MAGIC {
            return Err(format!("无效的 GLB 魔数：{magic:#010x}"));
        }
        if version != 2 {
            return Err(format!("不支持的 GLB 版本：{version}（仅支持 glTF 2.0）"));
        }
        if total_len > bytes.len() {
            return Err("GLB 声明长度超出实际字节数".to_owned());
        }

        let mut offset = 12usize;
        let mut json_slice: Option<&[u8]> = None;
        let mut bin_slice: Option<&[u8]> = None;
        let mut bin_file_offset: Option<u64> = None;
        while offset + 8 <= total_len {
            let chunk_len = read_u32_le(bytes, offset) as usize;
            let chunk_type = read_u32_le(bytes, offset + 4);
            offset += 8;
            if offset.checked_add(chunk_len).is_none_or(|end| end > total_len) {
                return Err("GLB 数据块越界".to_owned());
            }
            let chunk = &bytes[offset..offset + chunk_len];
            match chunk_type {
                GLB_CHUNK_JSON if json_slice.is_none() => json_slice = Some(chunk),
                GLB_CHUNK_BIN if bin_slice.is_none() => {
                    bin_slice = Some(chunk);
                    bin_file_offset = Some(offset as u64);
                }
                _ => {}
            }
            offset += chunk_len;
        }
        let json_bytes = json_slice.ok_or_else(|| "GLB 缺少 JSON 描述块".to_owned())?;
        let json_str = std::str::from_utf8(json_bytes).map_err(|e| format!("GLB JSON 块 UTF-8 无效：{e}"))?;
        parse_gltf_document(json_str, bin_slice, bin_file_offset, source_path, source_path.and_then(Path::parent))
    }

    /// 从 `.gltf` JSON 文本字节流解析资产（`base_dir` 用于加载相对路径的 `.bin` 与外部贴图）
    pub fn from_gltf_bytes(bytes: &[u8], base_dir: Option<&Path>) -> Result<Self, GltfError> {
        let json_str = std::str::from_utf8(bytes).map_err(|e| GltfError::Invalid(format!("glTF 文件 UTF-8 无效：{e}")))?;
        parse_gltf_document(json_str, None, None, None, base_dir).map_err(GltfError::Invalid)
    }

    /// 从本地磁盘文件加载 `.glb` 或 `.gltf` 资产（自动识别二进制魔数与扩展名，并记录文件路径与偏移供流式重载）
    pub fn from_file(path: impl AsRef<Path>) -> Result<Self, GltfError> {
        let path = path.as_ref();
        let bytes = std::fs::read(path).map_err(|e| GltfError::Io { path: path.to_owned(), message: e.to_string() })?;
        if bytes.len() >= 4 && read_u32_le(&bytes, 0) == GLB_MAGIC {
            Self::parse_glb(&bytes, Some(path)).map_err(GltfError::Invalid)
        } else {
            let json_str = std::str::from_utf8(&bytes).map_err(|e| GltfError::Invalid(format!("glTF 文件 UTF-8 无效：{e}")))?;
            parse_gltf_document(json_str, None, None, Some(path), path.parent()).map_err(GltfError::Invalid)
        }
    }

    /// 将解码好的资产一键实例化到 [`Scene3D`] 中（注册贴图、材质、网格、层级节点、骨骼蒙皮与动画播放器）
    pub fn instantiate(&self, scene: &Scene3D) -> GltfInstance {
        let tex_ids: Vec<TextureId> = self.images.iter().map(|img| scene.add_texture(img.clone())).collect();

        let mat_ids: Vec<MaterialId> = self
            .surfaces
            .iter()
            .map(|surf| {
                let mut m = surf.base.clone();
                if let Some(i) = surf.base_color_image.and_then(|i| tex_ids.get(i).copied()) {
                    m.base_color_texture = Some(i);
                }
                if let Some(i) = surf.mr_image.and_then(|i| tex_ids.get(i).copied()) {
                    m.metallic_roughness_texture = Some(i);
                }
                if let Some(i) = surf.normal_image.and_then(|i| tex_ids.get(i).copied()) {
                    m.normal_texture = Some(i);
                }
                if let Some(i) = surf.occlusion_image.and_then(|i| tex_ids.get(i).copied()) {
                    m.occlusion_texture = Some(i);
                }
                if let Some(i) = surf.emissive_image.and_then(|i| tex_ids.get(i).copied()) {
                    m.emissive_texture = Some(i);
                }
                scene.add_material3d(m)
            })
            .collect();

        let mut registered_meshes = Vec::new();
        let mut flat_prim_idx = 0usize;
        let mesh_prims: Vec<Vec<(MeshId, Option<MaterialId>)>> = self
            .meshes
            .iter()
            .map(|gm| {
                gm.primitives
                    .iter()
                    .map(|p| {
                        let idx = flat_prim_idx;
                        flat_prim_idx += 1;
                        let mid = if let Some(path) = &self.source_path {
                            scene.add_mesh_with_source(
                                p.mesh.clone(),
                                crate::streaming::MeshFileSource::from_file_format(path.clone(), idx),
                            )
                        } else {
                            scene.add_mesh(p.mesh.clone())
                        };
                        registered_meshes.push(mid);
                        let mat_id = p.mat_index.and_then(|i| mat_ids.get(i).copied());
                        (mid, mat_id)
                    })
                    .collect()
            })
            .collect();

        let root = scene.add_group_node("gltf_root", Transform3D::IDENTITY);
        let mut node_ids = Vec::with_capacity(self.nodes.len());
        let mut prim_children: Vec<(usize, Vec<NodeId>)> = Vec::new();

        for (idx, nd) in self.nodes.iter().enumerate() {
            let prims = nd.mesh.and_then(|mi| mesh_prims.get(mi));
            let weights = if !nd.weights.is_empty() {
                nd.weights.clone()
            } else {
                nd.mesh.and_then(|mi| self.meshes.get(mi)).map(|m| m.weights.clone()).unwrap_or_default()
            };

            let nid = match prims {
                Some(list) if list.len() == 1 => {
                    let (mesh_id, mat_id) = list[0];
                    let id = scene.add_mesh_node(&nd.name, mesh_id, mat_id.unwrap_or(MaterialId(1)), nd.transform);
                    if !weights.is_empty() {
                        scene.set_morph_weights(id, weights);
                    }
                    id
                }
                Some(list) if list.len() > 1 => {
                    let group = scene.add_group_node(&nd.name, nd.transform);
                    let mut subs = Vec::with_capacity(list.len());
                    for (pi, &(mesh_id, mat_id)) in list.iter().enumerate() {
                        let sub = scene.add_mesh_node(
                            format!("{}#{pi}", nd.name),
                            mesh_id,
                            mat_id.unwrap_or(MaterialId(1)),
                            Transform3D::IDENTITY,
                        );
                        scene.set_parent(sub, Some(group));
                        if !weights.is_empty() {
                            scene.set_morph_weights(sub, weights.clone());
                        }
                        subs.push(sub);
                    }
                    prim_children.push((idx, subs));
                    group
                }
                _ => scene.add_group_node(&nd.name, nd.transform),
            };
            node_ids.push(nid);
        }

        // 建立父子层级关系
        let mut has_parent = vec![false; self.nodes.len()];
        for (parent_idx, nd) in self.nodes.iter().enumerate() {
            let pid = node_ids[parent_idx];
            for &child_idx in &nd.children {
                if let Some(&cid) = node_ids.get(child_idx) {
                    scene.set_parent(cid, Some(pid));
                    has_parent[child_idx] = true;
                }
            }
        }
        let roots: Vec<usize> = if !self.root_nodes.is_empty() {
            self.root_nodes.clone()
        } else {
            (0..self.nodes.len()).filter(|&i| !has_parent[i]).collect()
        };
        for r_idx in roots {
            if let Some(&nid) = node_ids.get(r_idx) {
                scene.set_parent(nid, Some(root));
            }
        }

        // 绑定骨骼蒙皮
        let skin_ids: Vec<SkinId> = self
            .skins
            .iter()
            .map(|sd| {
                // 找不到的骨骼用根节点占住位置：顶点上的骨骼下标是按位置数的，删掉一根后面的全错位
                let joints = sd.joints.iter().map(|&ji| node_ids.get(ji).copied().unwrap_or(root)).collect();
                scene.add_skin(Skin3D { joints, inverse_bind_matrices: sd.inverse_bind_matrices.clone() })
            })
            .collect();

        let multi_prim_map: HashMap<usize, Vec<NodeId>> = prim_children.into_iter().collect();
        for (idx, nd) in self.nodes.iter().enumerate() {
            if let Some(si) = nd.skin
                && let Some(&skin_id) = skin_ids.get(si)
            {
                if let Some(subs) = multi_prim_map.get(&idx) {
                    for &sub in subs {
                        scene.set_node_skin(sub, Some(skin_id));
                    }
                } else {
                    scene.set_node_skin(node_ids[idx], Some(skin_id));
                }
            }
        }

        // 构建绑定到真实 NodeId 的动画剪辑
        let clips: Vec<AnimationClip> = self
            .animations
            .iter()
            .map(|anim| {
                let mut tracks = Vec::new();
                for tr in &anim.tracks {
                    if let Some(&target_id) = node_ids.get(tr.target_node) {
                        if matches!(tr.output, AnimationOutput::MorphWeights { .. })
                            && let Some(subs) = multi_prim_map.get(&tr.target_node)
                        {
                            for &sub in subs {
                                tracks.push(AnimationTrack {
                                    target: sub,
                                    times: tr.times.clone(),
                                    interpolation: tr.interpolation,
                                    output: tr.output.clone(),
                                });
                            }
                        } else {
                            tracks.push(AnimationTrack {
                                target: target_id,
                                times: tr.times.clone(),
                                interpolation: tr.interpolation,
                                output: tr.output.clone(),
                            });
                        }
                    }
                }
                AnimationClip::new(&anim.name, tracks)
            })
            .collect();

        GltfInstance {
            root,
            nodes: node_ids,
            meshes: registered_meshes,
            materials: mat_ids,
            skins: skin_ids,
            player: AnimationPlayer::new(clips),
        }
    }
}

/// 在框架后台阻塞线程池中异步加载并解码磁盘上的 `.glb` / `.gltf` 模型（包括所有贴图与缓冲区），
/// 返回后直接在主线程安全访问任意 `Signal` 与 [`Scene3D`]，绝不阻塞 UI 线程与 120Hz 渲染循环。
pub async fn load_gltf_async(path: impl AsRef<Path>) -> Result<GltfAsset, GltfError> {
    let path: PathBuf = path.as_ref().to_path_buf();
    aureole::spawn_blocking(move || GltfAsset::from_file(&path)).await
}

// ============================================================================
// glTF 2.0 规范文档解析实现
// ============================================================================

fn parse_gltf_document(
    json_text: &str,
    glb_bin: Option<&[u8]>,
    glb_bin_file_offset: Option<u64>,
    source_path: Option<&Path>,
    base_dir: Option<&Path>,
) -> Result<GltfAsset, String> {
    let root = JsonValue::parse(json_text)?;

    // 1. 解析 buffers（同时记录每个缓冲区在磁盘上的源路径与起始偏移，供内嵌贴图流式重载）
    let mut buffers: Vec<Vec<u8>> = Vec::new();
    let mut buffer_file_origins: Vec<Option<(PathBuf, u64)>> = Vec::new();
    if let Some(arr) = root.get("buffers").and_then(JsonValue::as_array) {
        for (i, b) in arr.iter().enumerate() {
            if let Some(uri) = b.get("uri").and_then(JsonValue::as_str) {
                buffers.push(load_uri_bytes(uri, base_dir)?);
                let origin = if !uri.starts_with("data:") {
                    base_dir.map(|dir| (dir.join(uri), 0u64))
                } else {
                    None
                };
                buffer_file_origins.push(origin);
            } else if i == 0
                && let Some(bin) = glb_bin
            {
                buffers.push(bin.to_vec());
                let origin = source_path.zip(glb_bin_file_offset).map(|(p, off)| (p.to_path_buf(), off));
                buffer_file_origins.push(origin);
            } else {
                buffers.push(Vec::new());
                buffer_file_origins.push(None);
            }
        }
    }

    // 2. 解析 bufferViews
    let mut views: Vec<BufferViewDef> = Vec::new();
    if let Some(arr) = root.get("bufferViews").and_then(JsonValue::as_array) {
        for v in arr {
            views.push(BufferViewDef {
                buffer: v.get("buffer").and_then(JsonValue::as_usize).unwrap_or(0),
                byte_offset: v.get("byteOffset").and_then(JsonValue::as_usize).unwrap_or(0),
                byte_length: v.get("byteLength").and_then(JsonValue::as_usize).unwrap_or(0),
                byte_stride: v.get("byteStride").and_then(JsonValue::as_usize),
            });
        }
    }

    // 3. 解析 accessors
    let mut accessors: Vec<AccessorDef> = Vec::new();
    if let Some(arr) = root.get("accessors").and_then(JsonValue::as_array) {
        for a in arr {
            accessors.push(AccessorDef {
                buffer_view: a.get("bufferView").and_then(JsonValue::as_usize),
                byte_offset: a.get("byteOffset").and_then(JsonValue::as_usize).unwrap_or(0),
                component_type: a.get("componentType").and_then(JsonValue::as_u32).unwrap_or(5126),
                normalized: a.get("normalized").and_then(JsonValue::as_bool).unwrap_or(false),
                count: a.get("count").and_then(JsonValue::as_usize).unwrap_or(0),
                kind: a.get("type").and_then(JsonValue::as_str).unwrap_or("SCALAR").to_owned(),
            });
        }
    }

    // 4. 解析 textures -> image index 映射（显式检查不支持的 KHR_texture_basisu 扩展）
    let basisu_required = root
        .get("extensionsRequired")
        .and_then(JsonValue::as_array)
        .is_some_and(|arr| arr.iter().any(|v| v.as_str() == Some("KHR_texture_basisu")));
    let mut tex_to_image: Vec<Option<usize>> = Vec::new();
    // 采样器写着放大时取最近的像素（像素画模型）
    const NEAREST: usize = 9728;
    let nearest_samplers: Vec<bool> = root
        .get("samplers")
        .and_then(JsonValue::as_array)
        .map(|arr| arr.iter().map(|s| s.get("magFilter").and_then(JsonValue::as_usize) == Some(NEAREST)).collect())
        .unwrap_or_default();
    let mut nearest_textures: Vec<bool> = Vec::new();
    let mut basisu_missing_fallback = false;
    if let Some(arr) = root.get("textures").and_then(JsonValue::as_array) {
        for (ti, t) in arr.iter().enumerate() {
            let fallback_source = t.get("source").and_then(JsonValue::as_usize);
            let has_basisu = t.get("extensions").and_then(|e| e.get("KHR_texture_basisu")).is_some();
            if has_basisu {
                if let Some(src) = fallback_source {
                    tracing::warn!(
                        "glTF 纹理 #{ti} 使用了不支持的 KHR_texture_basisu 超压缩扩展，已自动退回普通图片源（image #{src}）"
                    );
                } else {
                    basisu_missing_fallback = true;
                    tracing::warn!(
                        "glTF 纹理 #{ti} 使用了不支持的 KHR_texture_basisu 超压缩扩展，且未提供普通图片退路（不支持超压缩转码）"
                    );
                }
            }
            tex_to_image.push(fallback_source);
            nearest_textures.push(t.get("sampler").and_then(JsonValue::as_usize).is_some_and(|s| nearest_samplers.get(s) == Some(&true)));
        }
    }
    if basisu_required && basisu_missing_fallback {
        return Err(
            "不支持 glTF 扩展 KHR_texture_basisu（超压缩转码纹理），且文件中部分贴图未提供普通图片退路".to_owned(),
        );
    }

    // 5. 解析材质蓝图并标记哪些 image 属于 sRGB（baseColor / emissive）
    let mut srgb_images: HashMap<usize, bool> = HashMap::new();
    let mut surfaces: Vec<GltfSurfaceDef> = Vec::new();
    if let Some(arr) = root.get("materials").and_then(JsonValue::as_array) {
        for m in arr {
            let mut mat = Material3D::standard(aureole::Color::WHITE);
            mat.roughness = 1.0;
            mat.metallic = 1.0;

            let mut base_color_image = None;
            let mut mr_image = None;
            let mut normal_image = None;
            let mut occlusion_image = None;

            if let Some(pbr) = m.get("pbrMetallicRoughness") {
                if let Some(bc) = pbr.get("baseColorFactor").and_then(JsonValue::as_f32_array4) {
                    mat.base_color = bc;
                }
                if let Some(mf) = pbr.get("metallicFactor").and_then(JsonValue::as_f32) {
                    mat.metallic = mf.clamp(0.0, 1.0);
                }
                if let Some(rf) = pbr.get("roughnessFactor").and_then(JsonValue::as_f32) {
                    mat.roughness = rf.clamp(0.04, 1.0);
                }
                if let Some(ti) = pbr.get("baseColorTexture").and_then(|o| o.get("index")).and_then(JsonValue::as_usize)
                    && let Some(Some(img_i)) = tex_to_image.get(ti)
                {
                    base_color_image = Some(*img_i);
                    mat.pixelated = nearest_textures.get(ti) == Some(&true);
                    srgb_images.insert(*img_i, true);
                }
                if let Some(ti) = pbr.get("metallicRoughnessTexture").and_then(|o| o.get("index")).and_then(JsonValue::as_usize)
                    && let Some(Some(img_i)) = tex_to_image.get(ti)
                {
                    mr_image = Some(*img_i);
                    srgb_images.entry(*img_i).or_insert(false);
                }
            } else {
                mat.metallic = 0.0;
                mat.roughness = 0.5;
            }

            if let Some(nt) = m.get("normalTexture") {
                if let Some(ti) = nt.get("index").and_then(JsonValue::as_usize)
                    && let Some(Some(img_i)) = tex_to_image.get(ti)
                {
                    normal_image = Some(*img_i);
                    srgb_images.entry(*img_i).or_insert(false);
                }
                if let Some(scale) = nt.get("scale").and_then(JsonValue::as_f32) {
                    mat.normal_scale = scale;
                }
            }
            if let Some(ot) = m.get("occlusionTexture") {
                if let Some(ti) = ot.get("index").and_then(JsonValue::as_usize)
                    && let Some(Some(img_i)) = tex_to_image.get(ti)
                {
                    occlusion_image = Some(*img_i);
                    srgb_images.entry(*img_i).or_insert(false);
                }
                if let Some(strength) = ot.get("strength").and_then(JsonValue::as_f32) {
                    mat.occlusion_strength = strength.clamp(0.0, 1.0);
                }
            }

            let mut emissive_image = None;
            let apply_uv_transform = |tex_info: &JsonValue, mat: &mut Material3D| {
                if let Some(xf) = tex_info.get("extensions").and_then(|e| e.get("KHR_texture_transform")) {
                    if let Some(arr) = xf.get("scale").and_then(JsonValue::as_array)
                        && arr.len() >= 2
                    {
                        mat.uv_scale = [arr[0].as_f32().unwrap_or(1.0), arr[1].as_f32().unwrap_or(1.0)];
                    }
                    if let Some(arr) = xf.get("offset").and_then(JsonValue::as_array)
                        && arr.len() >= 2
                    {
                        mat.uv_offset = [arr[0].as_f32().unwrap_or(0.0), arr[1].as_f32().unwrap_or(0.0)];
                    }
                    if let Some(rot) = xf.get("rotation").and_then(JsonValue::as_f32) {
                        mat.uv_rotation = rot;
                    }
                }
            };
            if let Some(pbr) = m.get("pbrMetallicRoughness")
                && let Some(bct) = pbr.get("baseColorTexture")
            {
                apply_uv_transform(bct, &mut mat);
            }
            if let Some(et) = m.get("emissiveTexture") {
                if let Some(ti) = et.get("index").and_then(JsonValue::as_usize)
                    && let Some(Some(img_i)) = tex_to_image.get(ti)
                {
                    emissive_image = Some(*img_i);
                    srgb_images.insert(*img_i, true);
                }
                apply_uv_transform(et, &mut mat);
            }

            if let Some(em) = m.get("emissiveFactor").and_then(JsonValue::as_f32_array3) {
                mat.emissive = em;
            }
            if let Some(mode) = m.get("alphaMode").and_then(JsonValue::as_str) {
                mat.alpha_mode = match mode {
                    "MASK" => AlphaMode::Mask(m.get("alphaCutoff").and_then(JsonValue::as_f32).unwrap_or(0.5)),
                    "BLEND" => AlphaMode::Blend,
                    _ => AlphaMode::Opaque,
                };
            }
            if let Some(ds) = m.get("doubleSided").and_then(JsonValue::as_bool) {
                mat.double_sided = ds;
            }

            // 解析主流物理材质扩展
            if let Some(ext) = m.get("extensions") {
                if let Some(em_ext) = ext.get("KHR_materials_emissive_strength")
                    && let Some(strength) = em_ext.get("emissiveStrength").and_then(JsonValue::as_f32)
                {
                    mat.emissive = [mat.emissive[0] * strength, mat.emissive[1] * strength, mat.emissive[2] * strength];
                }
                if let Some(cc) = ext.get("KHR_materials_clearcoat") {
                    mat.clearcoat = cc.get("clearcoatFactor").and_then(JsonValue::as_f32).unwrap_or(0.0).clamp(0.0, 1.0);
                    mat.clearcoat_roughness = cc.get("clearcoatRoughnessFactor").and_then(JsonValue::as_f32).unwrap_or(0.06).clamp(0.04, 1.0);
                }
                if let Some(tr) = ext.get("KHR_materials_transmission") {
                    mat.transmission = tr.get("transmissionFactor").and_then(JsonValue::as_f32).unwrap_or(0.0).clamp(0.0, 1.0);
                }
                if let Some(ior) = ext.get("KHR_materials_ior")
                    && let Some(v) = ior.get("ior").and_then(JsonValue::as_f32)
                {
                    mat.ior = v.clamp(1.0, 2.8);
                }
                if let Some(vol) = ext.get("KHR_materials_volume") {
                    if let Some(th) = vol.get("thicknessFactor").and_then(JsonValue::as_f32) {
                        mat.thickness = th.clamp(0.0, 10.0);
                    }
                    if let Some(ac) = vol.get("attenuationColor").and_then(JsonValue::as_f32_array3) {
                        mat.attenuation_color = ac;
                    }
                }
                if ext.get("KHR_materials_unlit").is_some() {
                    mat.unlit = true;
                }
            }

            surfaces.push(GltfSurfaceDef {
                base: mat,
                base_color_image,
                mr_image,
                normal_image,
                occlusion_image,
                emissive_image,
            });
        }
    }

    // 6. 解码内嵌或外部图片（同时记录文件源路径与偏移，支持预算降级后的按需重载）
    let mut images: Vec<TextureData> = Vec::new();
    if let Some(arr) = root.get("images").and_then(JsonValue::as_array) {
        for (idx, img) in arr.iter().enumerate() {
            let srgb = srgb_images.get(&idx).copied().unwrap_or(true);
            let mut file_source: Option<crate::streaming::TextureFileSource> = None;
            let encoded: Option<Vec<u8>> = if let Some(bvi) = img.get("bufferView").and_then(JsonValue::as_usize) {
                views.get(bvi).and_then(|bv| {
                    let end = bv.byte_offset.checked_add(bv.byte_length)?;
                    if let Some(Some((path, base_off))) = buffer_file_origins.get(bv.buffer) {
                        file_source = Some(crate::streaming::TextureFileSource::FileSlice {
                            path: path.clone(),
                            offset: base_off.saturating_add(bv.byte_offset as u64),
                            len: bv.byte_length,
                            srgb,
                        });
                    }
                    buffers.get(bv.buffer).and_then(|b| b.get(bv.byte_offset..end)).map(|s| s.to_vec())
                })
            } else if let Some(uri) = img.get("uri").and_then(JsonValue::as_str) {
                if !uri.starts_with("data:")
                    && let Some(dir) = base_dir
                {
                    file_source = Some(crate::streaming::TextureFileSource::File { path: dir.join(uri), srgb });
                }
                load_uri_bytes(uri, base_dir).ok()
            } else {
                None
            };
            let tex = match encoded.and_then(|b| TextureData::from_encoded(&b, srgb).ok()) {
                Some(mut t) => {
                    t.source = file_source.map(std::sync::Arc::new);
                    t
                }
                None => TextureData::new(1, 1, vec![255, 255, 255, 255], srgb),
            };
            images.push(tex);
        }
    }

    // 7. 解析网格图元（含蒙皮与 Morph Targets）
    let mut meshes: Vec<GltfMesh> = Vec::new();
    if let Some(arr) = root.get("meshes").and_then(JsonValue::as_array) {
        for (mi, mesh_json) in arr.iter().enumerate() {
            let name = mesh_json.get("name").and_then(JsonValue::as_str).map(str::to_owned).unwrap_or_else(|| format!("mesh_{mi}"));
            let weights: Vec<f32> = mesh_json
                .get("weights")
                .and_then(JsonValue::as_array)
                .map(|a| a.iter().filter_map(JsonValue::as_f32).collect())
                .unwrap_or_default();

            let mut primitives = Vec::new();
            if let Some(prims) = mesh_json.get("primitives").and_then(JsonValue::as_array) {
                for prim in prims {
                    let mode = prim.get("mode").and_then(JsonValue::as_u32).unwrap_or(4);
                    if mode != 4 {
                        continue; // 仅构建标准三角形列表图元
                    }
                    let Some(attrs) = prim.get("attributes") else { continue };
                    let Some(pos_acc) = attrs.get("POSITION").and_then(JsonValue::as_usize) else { continue };
                    let positions = read_vec3_accessor(&accessors, &views, &buffers, pos_acc)?;
                    if positions.is_empty() {
                        continue;
                    }
                    let count = positions.len();
                    let normals = attrs
                        .get("NORMAL")
                        .and_then(JsonValue::as_usize)
                        .and_then(|a| read_vec3_accessor(&accessors, &views, &buffers, a).ok());
                    let tangents = attrs
                        .get("TANGENT")
                        .and_then(JsonValue::as_usize)
                        .and_then(|a| read_vec4_accessor(&accessors, &views, &buffers, a).ok());
                    let uvs = attrs
                        .get("TEXCOORD_0")
                        .and_then(JsonValue::as_usize)
                        .and_then(|a| read_vec2_accessor(&accessors, &views, &buffers, a).ok());
                    let colors = attrs
                        .get("COLOR_0")
                        .and_then(JsonValue::as_usize)
                        .and_then(|a| read_color_accessor(&accessors, &views, &buffers, a).ok());

                    let mut indices = if let Some(idx_acc) = prim.get("indices").and_then(JsonValue::as_usize) {
                        read_indices_accessor(&accessors, &views, &buffers, idx_acc)?
                    } else {
                        (0..count as u32).collect()
                    };
                    // 下标指到顶点外面的文件不合规：拾取、包围盒、切线都会读错，直接报错。凑不满三角形的尾巴丢掉
                    if let Some(&bad) = indices.iter().find(|&&i| i as usize >= count) {
                        return Err(format!("网格 {mi} 的图元：下标 {bad} 超出了顶点数 {count}"));
                    }
                    indices.truncate(indices.len() / 3 * 3);

                    let mut vertices = Vec::with_capacity(count);
                    for (i, &p) in positions.iter().enumerate() {
                        let n = normals.as_ref().and_then(|v| v.get(i).copied()).unwrap_or([0.0, 1.0, 0.0]);
                        let uv = uvs.as_ref().and_then(|v| v.get(i).copied()).unwrap_or([0.0, 0.0]);
                        let mut vert = Vertex3D::new(p, n, uv);
                        if let Some(t) = tangents.as_ref().and_then(|v| v.get(i).copied()) {
                            vert.tangent = t;
                        }
                        if let Some(c) = colors.as_ref().and_then(|v| v.get(i).copied()) {
                            vert.color = c;
                        }
                        vertices.push(vert);
                    }

                    let mut mesh_data = if tangents.is_some() {
                        let bounds = crate::geometry::compute_bounds(&vertices);
                        MeshData {
                            vertices,
                            indices,
                            bounds,
                            dynamic: false,
                            skin_weights: None,
                            morph_targets: Vec::new(),
                            custom: Vec::new(),
                        }
                    } else {
                        MeshData::new(vertices, indices)
                    };
                    if normals.is_none() {
                        mesh_data.recompute_normals_and_tangents();
                    }

                    // 读取骨骼蒙皮顶点属性
                    if let (Some(j_acc), Some(w_acc)) = (
                        attrs.get("JOINTS_0").and_then(JsonValue::as_usize),
                        attrs.get("WEIGHTS_0").and_then(JsonValue::as_usize),
                    ) {
                        let joints = read_joints_accessor(&accessors, &views, &buffers, j_acc).unwrap_or_default();
                        let jw = read_vec4_accessor(&accessors, &views, &buffers, w_acc).unwrap_or_default();
                        if joints.len() == count && jw.len() == count {
                            let sv: Vec<SkinVertex> = joints.into_iter().zip(jw).map(|(j, w)| SkinVertex::new(j, w)).collect();
                            mesh_data = mesh_data.with_skin_weights(sv);
                        }
                    }

                    // 读取 Morph Targets 变形目标
                    if let Some(targets_json) = prim.get("targets").and_then(JsonValue::as_array) {
                        let mut targets = Vec::with_capacity(targets_json.len());
                        for (ti, t_obj) in targets_json.iter().enumerate() {
                            let dp = t_obj
                                .get("POSITION")
                                .and_then(JsonValue::as_usize)
                                .and_then(|a| read_vec3_accessor(&accessors, &views, &buffers, a).ok())
                                .unwrap_or_else(|| vec![[0.0; 3]; count]);
                            let dn = t_obj
                                .get("NORMAL")
                                .and_then(JsonValue::as_usize)
                                .and_then(|a| read_vec3_accessor(&accessors, &views, &buffers, a).ok());
                            targets.push(MorphTarget {
                                name: format!("target_{ti}"),
                                position_deltas: dp,
                                normal_deltas: dn,
                            });
                        }
                        mesh_data = mesh_data.with_morph_targets(targets);
                    }

                    let mat_index = prim.get(KEY_MAT_REF).and_then(JsonValue::as_usize);
                    primitives.push(GltfPrimitive { mesh: mesh_data, mat_index });
                }
            }
            meshes.push(GltfMesh { name, primitives, weights });
        }
    }

    // 8. 解析场景节点与根列表
    let mut nodes: Vec<GltfNodeDef> = Vec::new();
    if let Some(arr) = root.get("nodes").and_then(JsonValue::as_array) {
        for (ni, n) in arr.iter().enumerate() {
            let name = n.get("name").and_then(JsonValue::as_str).map(str::to_owned).unwrap_or_else(|| format!("node_{ni}"));
            let transform = if let Some(mat_arr) = n.get("matrix").and_then(JsonValue::as_array)
                && mat_arr.len() == 16
            {
                let mut f = [0.0_f32; 16];
                for (k, v) in mat_arr.iter().enumerate() {
                    f[k] = v.as_f32().unwrap_or(0.0);
                }
                decompose_mat4(Mat4::from_cols([
                    [f[0], f[1], f[2], f[3]],
                    [f[4], f[5], f[6], f[7]],
                    [f[8], f[9], f[10], f[11]],
                    [f[12], f[13], f[14], f[15]],
                ]))
            } else {
                let translation = n.get("translation").and_then(JsonValue::as_f32_array3).map_or(Vec3::ZERO, Vec3::from);
                let rotation = n
                    .get("rotation")
                    .and_then(JsonValue::as_f32_array4)
                    .map_or(Quat::IDENTITY, |q| Quat::from_xyzw(q[0], q[1], q[2], q[3]).normalize());
                let scale = n.get("scale").and_then(JsonValue::as_f32_array3).map_or(Vec3::ONE, Vec3::from);
                Transform3D { translation, rotation, scale }
            };
            let children = n
                .get("children")
                .and_then(JsonValue::as_array)
                .map(|a| a.iter().filter_map(JsonValue::as_usize).collect())
                .unwrap_or_default();
            let weights = n
                .get("weights")
                .and_then(JsonValue::as_array)
                .map(|a| a.iter().filter_map(JsonValue::as_f32).collect())
                .unwrap_or_default();
            nodes.push(GltfNodeDef {
                name,
                transform,
                children,
                mesh: n.get("mesh").and_then(JsonValue::as_usize),
                skin: n.get("skin").and_then(JsonValue::as_usize),
                weights,
            });
        }
    }

    let default_scene = root.get("scene").and_then(JsonValue::as_usize).unwrap_or(0);
    let root_nodes: Vec<usize> = root
        .get("scenes")
        .and_then(JsonValue::as_array)
        .and_then(|s| s.get(default_scene))
        .and_then(|sc| sc.get("nodes"))
        .and_then(JsonValue::as_array)
        .map(|a| a.iter().filter_map(JsonValue::as_usize).collect())
        .unwrap_or_default();

    // 9. 解析骨骼蒙皮定义
    let mut skins: Vec<GltfSkinDef> = Vec::new();
    if let Some(arr) = root.get("skins").and_then(JsonValue::as_array) {
        for sk in arr {
            let joints: Vec<usize> = sk
                .get("joints")
                .and_then(JsonValue::as_array)
                .map(|a| a.iter().filter_map(JsonValue::as_usize).collect())
                .unwrap_or_default();
            let ibms = sk
                .get("inverseBindMatrices")
                .and_then(JsonValue::as_usize)
                .and_then(|a| read_mat4_accessor(&accessors, &views, &buffers, a).ok())
                .unwrap_or_else(|| vec![Mat4::IDENTITY; joints.len()]);
            skins.push(GltfSkinDef { joints, inverse_bind_matrices: ibms });
        }
    }

    // 10. 解析关键帧动画
    let mut animations: Vec<GltfAnimationDef> = Vec::new();
    if let Some(arr) = root.get("animations").and_then(JsonValue::as_array) {
        for (ai, anim) in arr.iter().enumerate() {
            let name = anim.get("name").and_then(JsonValue::as_str).map(str::to_owned).unwrap_or_else(|| format!("clip_{ai}"));
            let Some(samplers) = anim.get("samplers").and_then(JsonValue::as_array) else { continue };
            let Some(channels) = anim.get("channels").and_then(JsonValue::as_array) else { continue };

            let mut tracks = Vec::new();
            for ch in channels {
                let Some(sampler_idx) = ch.get("sampler").and_then(JsonValue::as_usize) else { continue };
                let Some(sampler) = samplers.get(sampler_idx) else { continue };
                let Some(target) = ch.get("target") else { continue };
                let Some(target_node) = target.get("node").and_then(JsonValue::as_usize) else { continue };
                let Some(path) = target.get("path").and_then(JsonValue::as_str) else { continue };
                let Some(in_acc) = sampler.get("input").and_then(JsonValue::as_usize) else { continue };
                let Some(out_acc) = sampler.get("output").and_then(JsonValue::as_usize) else { continue };

                let times = read_f32_scalar_accessor(&accessors, &views, &buffers, in_acc).unwrap_or_default();
                if times.is_empty() {
                    continue;
                }
                let interpolation = match sampler.get("interpolation").and_then(JsonValue::as_str) {
                    Some("STEP") => Interpolation::Step,
                    Some("CUBICSPLINE") => Interpolation::CubicSpline,
                    _ => Interpolation::Linear,
                };

                let output = match path {
                    "translation" => {
                        let vals: Vec<Vec3> = read_vec3_accessor(&accessors, &views, &buffers, out_acc)
                            .unwrap_or_default()
                            .into_iter()
                            .map(Vec3::from)
                            .collect();
                        AnimationOutput::Translations(vals)
                    }
                    "rotation" => {
                        let vals: Vec<Quat> = read_vec4_accessor(&accessors, &views, &buffers, out_acc)
                            .unwrap_or_default()
                            .into_iter()
                            .map(|q| Quat::from_xyzw(q[0], q[1], q[2], q[3]).normalize())
                            .collect();
                        AnimationOutput::Rotations(vals)
                    }
                    "scale" => {
                        let vals: Vec<Vec3> = read_vec3_accessor(&accessors, &views, &buffers, out_acc)
                            .unwrap_or_default()
                            .into_iter()
                            .map(Vec3::from)
                            .collect();
                        AnimationOutput::Scales(vals)
                    }
                    "weights" => {
                        let vals = read_f32_scalar_accessor(&accessors, &views, &buffers, out_acc).unwrap_or_default();
                        let divisor = if interpolation == Interpolation::CubicSpline { times.len() * 3 } else { times.len() };
                        let per_key = vals.len().checked_div(divisor).unwrap_or(0);
                        AnimationOutput::MorphWeights { weights_per_key: per_key, values: vals }
                    }
                    _ => continue,
                };
                tracks.push(GltfTrackDef { target_node, times, interpolation, output });
            }
            animations.push(GltfAnimationDef { name, tracks });
        }
    }

    Ok(GltfAsset {
        images,
        surfaces,
        meshes,
        nodes,
        root_nodes,
        skins,
        animations,
        source_path: source_path.map(Path::to_path_buf),
    })
}

// ============================================================================
// 二进制 Accessor / URI / 矩阵分解工具
// ============================================================================
