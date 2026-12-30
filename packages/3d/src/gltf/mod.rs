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
mod parse;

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
use parse::parse_gltf_document;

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
    let source = path.clone();
    aureole::spawn_blocking(move || GltfAsset::from_file(&source)).await.map_err(|error| GltfError::Io { path, message: error.to_string() })?
}

// ============================================================================
// 二进制 Accessor / URI / 矩阵分解工具
// ============================================================================
