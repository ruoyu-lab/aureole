//! Wavefront OBJ 网格导入与导出（搭配 [`super::mtl::MtlLibrary`]）：
//! - 导入支持 `v`、`vt`、`vn`、`f`（三角形与任意多边形三角化、负索引、`v`/`v/vt`/`v//vn`/`v/vt/vn` 全部写法）、
//!   `o`/`g`、`usemtl`、`mtllib`；
//! - 导入结果按每个对象/组生成一个节点，再按材质拆分子网格；
//! - 导出同时写出 `.obj`、`.mtl` 与涉及到的静态 PNG 贴图。

use std::collections::{BTreeMap, HashMap};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use crate::geometry::{MeshData, Vertex3D};
use crate::math::Transform3D;
use crate::scene::{MaterialId, NodeId, Scene3D, TextureId, TextureSource};

use super::mtl::{MtlLibrary, MtlSurface, MtlTextureNames, format_mtl};
use super::{checked_lines, collect_export_meshes, parse_finite_f32, triangulate_polygon};

/// 单个材质子网格
#[derive(Clone, Debug)]
pub struct ObjSubmesh {
    /// 材质名（空字符串表示未指定 `usemtl`）
    pub mat_name: String,
    /// 三角化后的几何网格
    pub mesh: MeshData,
}

/// 单个对象 / 组节点（包含按材质拆分的一个或多个子网格）
#[derive(Clone, Debug)]
pub struct ObjObject {
    /// 对象或组名称
    pub name: String,
    /// 按材质拆分的子网格列表
    pub submeshes: Vec<ObjSubmesh>,
}

/// 纯 CPU 解码后的 OBJ + MTL 资产（`Send + Sync`，可在后台线程解析后实例化到 [`Scene3D`]）
#[derive(Clone, Debug)]
pub struct ObjAsset {
    /// 按出现顺序排列的对象 / 组列表
    pub objects: Vec<ObjObject>,
    /// 关联的 MTL 材质库
    pub mtl: MtlLibrary,
    /// 若从磁盘文件加载则记录路径（供显存预算降级后的按需重载）
    pub(crate) source_path: Option<PathBuf>,
}

/// OBJ + MTL 导出产物
#[derive(Clone, Debug)]
pub struct ObjExport {
    /// `.obj` 文本内容
    pub obj: String,
    /// `.mtl` 文本内容
    pub mtl: String,
    /// 附带导出的静态贴图：`(相对文件名, PNG 字节)`
    pub textures: Vec<(String, Vec<u8>)>,
}

impl ObjExport {
    /// 将 `.obj`、`.mtl` 及贴图写入磁盘（`.mtl` 与贴图放在 `.obj` 同级目录）
    pub fn write(&self, obj_path: impl AsRef<Path>) -> Result<(), String> {
        let obj_path = obj_path.as_ref();
        let stem = obj_path.file_stem().and_then(|s| s.to_str()).filter(|s| !s.is_empty()).unwrap_or("model");
        let dir = obj_path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or_else(|| Path::new("."));
        let mtl_name = format!("{stem}.mtl");

        std::fs::write(obj_path, self.obj.as_bytes()).map_err(|e| format!("写入 `{}` 失败：{e}", obj_path.display()))?;
        if !self.mtl.is_empty() {
            let mtl_path = dir.join(&mtl_name);
            std::fs::write(&mtl_path, self.mtl.as_bytes()).map_err(|e| format!("写入 `{}` 失败：{e}", mtl_path.display()))?;
        }
        for (name, bytes) in &self.textures {
            let tex_path = dir.join(name);
            std::fs::write(&tex_path, bytes).map_err(|e| format!("写入 `{}` 失败：{e}", tex_path.display()))?;
        }
        Ok(())
    }
}

/// 单个 `(对象, 材质)` 桶的增量几何构建器
struct SubmeshBuilder {
    mat_name: String,
    vertices: Vec<Vertex3D>,
    indices: Vec<u32>,
    dedup: HashMap<(usize, Option<usize>, Option<usize>), u32>,
    has_any_normal: bool,
    missing_any_normal: bool,
}

impl SubmeshBuilder {
    fn new(mat_name: String) -> Self {
        Self {
            mat_name,
            vertices: Vec::new(),
            indices: Vec::new(),
            dedup: HashMap::new(),
            has_any_normal: false,
            missing_any_normal: false,
        }
    }

    fn finish(self) -> ObjSubmesh {
        let mut mesh = MeshData::new(self.vertices, self.indices);
        if !self.has_any_normal || self.missing_any_normal {
            mesh.recompute_normals_and_tangents();
        }
        ObjSubmesh { mat_name: self.mat_name, mesh }
    }
}

struct ObjectBuilder {
    name: String,
    submeshes: Vec<SubmeshBuilder>,
    mat_to_sub: HashMap<String, usize>,
}

impl ObjectBuilder {
    fn new(name: String) -> Self {
        Self { name, submeshes: Vec::new(), mat_to_sub: HashMap::new() }
    }

    fn submesh_mut(&mut self, mat_name: &str) -> &mut SubmeshBuilder {
        if let Some(&idx) = self.mat_to_sub.get(mat_name) {
            return &mut self.submeshes[idx];
        }
        let idx = self.submeshes.len();
        self.submeshes.push(SubmeshBuilder::new(mat_name.to_owned()));
        self.mat_to_sub.insert(mat_name.to_owned(), idx);
        &mut self.submeshes[idx]
    }
}

impl ObjAsset {
    /// 从 OBJ 字节流解析（可附带可选 MTL 字节流，不触碰文件系统）
    pub fn from_bytes(obj_bytes: &[u8], mtl_bytes: Option<&[u8]>) -> Result<Self, String> {
        let text = std::str::from_utf8(obj_bytes).map_err(|e| format!("OBJ 文件不是有效的 UTF-8：{e}"))?;
        let mut mtl = match mtl_bytes {
            Some(b) => MtlLibrary::from_bytes(b, None)?,
            None => MtlLibrary::default(),
        };
        parse_obj_str(text, None, &mut mtl)
    }

    /// 从磁盘文件加载 `.obj`（自动解析同目录的 `mtllib` 与贴图，并记录文件路径供流式重载）
    pub fn from_file(path: impl AsRef<Path>) -> Result<Self, String> {
        let path = path.as_ref();
        let bytes = std::fs::read(path).map_err(|e| format!("读取 `{}` 失败：{e}", path.display()))?;
        let text = std::str::from_utf8(&bytes).map_err(|e| format!("OBJ 文件 `{}` 不是有效的 UTF-8：{e}", path.display()))?;
        let mut mtl = MtlLibrary::default();
        let mut asset = parse_obj_str(text, path.parent(), &mut mtl)?;
        asset.source_path = Some(path.to_path_buf());
        Ok(asset)
    }

    /// 将解析好的 OBJ 资产实例化进 [`Scene3D`]：每个对象/组一个节点，按材质拆分子网格，返回新建的根节点
    pub fn instantiate(&self, scene: &Scene3D) -> NodeId {
        let mut mat_ids: HashMap<String, MaterialId> = HashMap::new();
        for (name, surf) in &self.mtl.surfaces {
            mat_ids.insert(name.clone(), register_mtl_surface(scene, surf));
        }

        let root = scene.add_group_node("obj_root", Transform3D::IDENTITY);
        let mut flat_sub_idx = 0usize;
        for obj in &self.objects {
            if obj.submeshes.is_empty() {
                continue;
            }
            if obj.submeshes.len() == 1 {
                let sub = &obj.submeshes[0];
                let idx = flat_sub_idx;
                flat_sub_idx += 1;
                let mesh_id = if let Some(path) = &self.source_path {
                    scene.add_mesh_with_source(
                        sub.mesh.clone(),
                        crate::streaming::MeshFileSource::from_file_format(path.clone(), idx),
                    )
                } else {
                    scene.add_mesh(sub.mesh.clone())
                };
                let mat_id = mat_ids.get(&sub.mat_name).copied().unwrap_or(MaterialId(1));
                let nid = scene.add_mesh_node(&obj.name, mesh_id, mat_id, Transform3D::IDENTITY);
                scene.set_parent(nid, Some(root));
            } else {
                let group = scene.add_group_node(&obj.name, Transform3D::IDENTITY);
                scene.set_parent(group, Some(root));
                for (si, sub) in obj.submeshes.iter().enumerate() {
                    let idx = flat_sub_idx;
                    flat_sub_idx += 1;
                    let mesh_id = if let Some(path) = &self.source_path {
                        scene.add_mesh_with_source(
                            sub.mesh.clone(),
                            crate::streaming::MeshFileSource::from_file_format(path.clone(), idx),
                        )
                    } else {
                        scene.add_mesh(sub.mesh.clone())
                    };
                    let mat_id = mat_ids.get(&sub.mat_name).copied().unwrap_or(MaterialId(1));
                    let sub_name = if sub.mat_name.is_empty() {
                        format!("{}#{si}", obj.name)
                    } else {
                        format!("{}#{}", obj.name, sub.mat_name)
                    };
                    let nid = scene.add_mesh_node(sub_name, mesh_id, mat_id, Transform3D::IDENTITY);
                    scene.set_parent(nid, Some(group));
                }
            }
        }
        root
    }
}

fn register_mtl_surface(scene: &Scene3D, surf: &MtlSurface) -> MaterialId {
    let mut m = surf.mat.clone();
    if let Some(tex) = &surf.base_color_texture {
        m.base_color_texture = Some(scene.add_texture(tex.clone()));
    }
    if let Some(tex) = &surf.metallic_roughness_texture {
        m.metallic_roughness_texture = Some(scene.add_texture(tex.clone()));
    }
    if let Some(tex) = &surf.normal_texture {
        m.normal_texture = Some(scene.add_texture(tex.clone()));
    }
    if let Some(tex) = &surf.emissive_texture {
        m.emissive_texture = Some(scene.add_texture(tex.clone()));
    }
    scene.add_material3d(m)
}

fn parse_obj_str(text: &str, base_dir: Option<&Path>, mtl: &mut MtlLibrary) -> Result<ObjAsset, String> {
    let mut positions: Vec<[f32; 3]> = Vec::new();
    let mut vert_colors: Vec<Option<[f32; 4]>> = Vec::new();
    let mut texcoords: Vec<[f32; 2]> = Vec::new();
    let mut normals: Vec<[f32; 3]> = Vec::new();

    let mut objects: Vec<ObjectBuilder> = Vec::new();
    let mut obj_map: HashMap<String, usize> = HashMap::new();
    let mut current_obj_name = String::from("default");
    let mut current_mat = String::new();
    let mut face_verts: Vec<u32> = Vec::new();
    let mut face_positions: Vec<[f32; 3]> = Vec::new();
    let mut tri_scratch: Vec<u32> = Vec::new();
    let mut has_any_face = false;

    for (line_no, line_res) in checked_lines(text).enumerate() {
        let raw = line_res?;
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut iter = line.split_whitespace();
        let Some(cmd) = iter.next() else { continue };
        let rest = line[cmd.len()..].trim();

        match cmd {
            "v" => {
                let nums: Vec<&str> = iter.collect();
                if nums.len() < 3 {
                    return Err(format!("OBJ 第 {} 行：顶点 `v` 坐标不足 3 个分量", line_no + 1));
                }
                let x = parse_finite_f32(nums[0], &format!("OBJ 第 {} 行 `v`", line_no + 1))?;
                let y = parse_finite_f32(nums[1], &format!("OBJ 第 {} 行 `v`", line_no + 1))?;
                let z = parse_finite_f32(nums[2], &format!("OBJ 第 {} 行 `v`", line_no + 1))?;
                positions.push([x, y, z]);
                // 兼容常见扩展 `v x y z r g b` 顶点颜色
                if nums.len() >= 6 {
                    let r = parse_finite_f32(nums[3], &format!("OBJ 第 {} 行 `v` 颜色", line_no + 1))?;
                    let g = parse_finite_f32(nums[4], &format!("OBJ 第 {} 行 `v` 颜色", line_no + 1))?;
                    let b = parse_finite_f32(nums[5], &format!("OBJ 第 {} 行 `v` 颜色", line_no + 1))?;
                    vert_colors.push(Some([r.clamp(0.0, 1.0), g.clamp(0.0, 1.0), b.clamp(0.0, 1.0), 1.0]));
                } else {
                    vert_colors.push(None);
                }
            }
            "vt" => {
                let u_tok = iter.next().ok_or_else(|| format!("OBJ 第 {} 行：`vt` 缺少 U 分量", line_no + 1))?;
                let u = parse_finite_f32(u_tok, &format!("OBJ 第 {} 行 `vt`", line_no + 1))?;
                let v = match iter.next() {
                    Some(t) => parse_finite_f32(t, &format!("OBJ 第 {} 行 `vt`", line_no + 1))?,
                    None => 0.0,
                };
                // OBJ 的 V=0 在底边，换算为顶边 V=0
                texcoords.push([u, 1.0 - v]);
            }
            "vn" => {
                let nx = parse_finite_f32(
                    iter.next().ok_or_else(|| format!("OBJ 第 {} 行：`vn` 缺少 X", line_no + 1))?,
                    &format!("OBJ 第 {} 行 `vn`", line_no + 1),
                )?;
                let ny = parse_finite_f32(
                    iter.next().ok_or_else(|| format!("OBJ 第 {} 行：`vn` 缺少 Y", line_no + 1))?,
                    &format!("OBJ 第 {} 行 `vn`", line_no + 1),
                )?;
                let nz = parse_finite_f32(
                    iter.next().ok_or_else(|| format!("OBJ 第 {} 行：`vn` 缺少 Z", line_no + 1))?,
                    &format!("OBJ 第 {} 行 `vn`", line_no + 1),
                )?;
                normals.push([nx, ny, nz]);
            }
            "o" | "g" => {
                current_obj_name = if rest.is_empty() { "default".to_owned() } else { rest.to_owned() };
            }
            "usemtl" => {
                current_mat = rest.to_owned();
            }
            "mtllib" => {
                if let Some(dir) = base_dir
                    && !rest.is_empty()
                {
                    let mtl_path = dir.join(rest.replace('\\', "/"));
                    if let Ok(loaded) = MtlLibrary::from_file(&mtl_path) {
                        for (k, v) in loaded.surfaces {
                            mtl.surfaces.insert(k, v);
                        }
                    }
                }
            }
            "f" => {
                let tokens: Vec<&str> = iter.collect();
                if tokens.len() < 3 {
                    return Err(format!("OBJ 第 {} 行：面 `f` 顶点数少于 3", line_no + 1));
                }

                let obj_idx = if let Some(&idx) = obj_map.get(&current_obj_name) {
                    idx
                } else {
                    let idx = objects.len();
                    objects.push(ObjectBuilder::new(current_obj_name.clone()));
                    obj_map.insert(current_obj_name.clone(), idx);
                    idx
                };
                let sub = objects[obj_idx].submesh_mut(&current_mat);

                face_verts.clear();
                face_positions.clear();
                for tok in &tokens {
                    let (pi, ti, ni) = parse_face_vertex(tok, positions.len(), texcoords.len(), normals.len(), line_no + 1)?;
                    if ni.is_some() {
                        sub.has_any_normal = true;
                    } else {
                        sub.missing_any_normal = true;
                    }
                    let key = (pi, ti, ni);
                    let v_idx = if let Some(&existing) = sub.dedup.get(&key) {
                        existing
                    } else {
                        let pos = positions[pi];
                        let uv = ti.map_or([0.0, 0.0], |i| texcoords[i]);
                        let norm = ni.map_or([0.0, 1.0, 0.0], |i| normals[i]);
                        let mut vert = Vertex3D::new(pos, norm, uv);
                        if let Some(c) = vert_colors.get(pi).and_then(|o| *o) {
                            vert.color = c;
                        }
                        let idx = sub.vertices.len() as u32;
                        sub.vertices.push(vert);
                        sub.dedup.insert(key, idx);
                        idx
                    };
                    face_verts.push(v_idx);
                    face_positions.push(positions[pi]);
                }

                tri_scratch.clear();
                triangulate_polygon(&face_positions, &face_verts, &mut tri_scratch);
                sub.indices.extend_from_slice(&tri_scratch);
                has_any_face = true;
            }
            _ => {
                // 忽略 s / l / vp 等其余 OBJ 扩展语句
            }
        }
    }

    if !has_any_face && positions.is_empty() {
        return Err("OBJ 文件不包含任何顶点或面".to_owned());
    }

    let built_objects: Vec<ObjObject> = objects
        .into_iter()
        .map(|ob| ObjObject {
            name: ob.name,
            submeshes: ob.submeshes.into_iter().filter(|s| !s.indices.is_empty()).map(SubmeshBuilder::finish).collect(),
        })
        .filter(|o| !o.submeshes.is_empty())
        .collect();

    Ok(ObjAsset { objects: built_objects, mtl: mtl.clone(), source_path: None })
}

fn parse_face_vertex(
    tok: &str,
    pos_len: usize,
    uv_len: usize,
    norm_len: usize,
    line_no: usize,
) -> Result<(usize, Option<usize>, Option<usize>), String> {
    let mut parts = tok.split('/');
    let p_str = parts.next().ok_or_else(|| format!("OBJ 第 {line_no} 行：面顶点格式无效 `{tok}`"))?;
    let t_str = parts.next();
    let n_str = parts.next();
    if parts.next().is_some() {
        return Err(format!("OBJ 第 {line_no} 行：面顶点斜杠段过多 `{tok}`"));
    }

    let pi = resolve_obj_index(p_str, pos_len, line_no, "位置")?;
    let ti = match t_str {
        Some(s) if !s.is_empty() => Some(resolve_obj_index(s, uv_len, line_no, "贴图坐标")?),
        _ => None,
    };
    let ni = match n_str {
        Some(s) if !s.is_empty() => Some(resolve_obj_index(s, norm_len, line_no, "法线")?),
        _ => None,
    };
    Ok((pi, ti, ni))
}

fn resolve_obj_index(raw: &str, len: usize, line_no: usize, label: &str) -> Result<usize, String> {
    let idx: isize = raw.parse().map_err(|_| format!("OBJ 第 {line_no} 行：{label}索引不是整数 `{raw}`"))?;
    if idx == 0 {
        return Err(format!("OBJ 第 {line_no} 行：OBJ {label}索引不能为 0"));
    }
    let resolved = if idx > 0 {
        (idx as usize).checked_sub(1)
    } else {
        len.checked_add_signed(idx)
    };
    match resolved {
        Some(i) if i < len => Ok(i),
        _ => Err(format!("OBJ 第 {line_no} 行：{label}索引 `{idx}` 越界（当前共 {len} 项）")),
    }
}

/// 将场景（或指定节点子树）导出为 OBJ + MTL + 贴图
pub fn export_obj(scene: &Scene3D, subtree: Option<NodeId>, mtl_filename: Option<&str>) -> Result<ObjExport, String> {
    let items = collect_export_meshes(scene, subtree)?;
    let s = scene.lock();

    let mut obj = String::from("# Aureole OBJ\n");
    let mtl_ref = mtl_filename.unwrap_or("model.mtl");
    let _ = writeln!(obj, "mtllib {mtl_ref}");

    let mut mat_entries: Vec<(String, crate::pbr::Material3D, MtlTextureNames)> = Vec::new();
    let mut mat_names: BTreeMap<MaterialId, String> = BTreeMap::new();
    let mut textures: Vec<(String, Vec<u8>)> = Vec::new();
    let mut tex_files: HashMap<TextureId, String> = HashMap::new();

    let stem = Path::new(mtl_ref).file_stem().and_then(|x| x.to_str()).filter(|x| !x.is_empty()).unwrap_or("model");

    let mut encode_tex_file = |tid: TextureId, suffix: &str| -> Result<Option<String>, String> {
        if let Some(existing) = tex_files.get(&tid) {
            return Ok(Some(existing.clone()));
        }
        let Some(rec) = s.textures.get(&tid) else { return Ok(None) };
        let TextureSource::Static(tex) = &rec.source else { return Ok(None) };
        let png = crate::png::encode_rgba8(tex.width, tex.height, &tex.rgba)?;
        let fname = format!("{stem}_{suffix}_{}.png", textures.len());
        textures.push((fname.clone(), png));
        tex_files.insert(tid, fname.clone());
        Ok(Some(fname))
    };

    let mut v_offset = 1usize;
    let mut vt_offset = 1usize;
    let mut vn_offset = 1usize;

    for (idx, item) in items.iter().enumerate() {
        let obj_name = sanitize_obj_name(&item.name, idx);
        let mat_name = if let Some(existing) = mat_names.get(&item.mat_id) {
            existing.clone()
        } else {
            let name = format!("mat_{}", mat_entries.len());
            if let Some(rec) = s.materials.get(&item.mat_id) {
                let mat = rec.mat.clone();
                let mut tex_names = MtlTextureNames::default();
                if let Some(tid) = mat.base_color_texture {
                    tex_names.map_kd = encode_tex_file(tid, "albedo")?;
                }
                if let Some(tid) = mat.normal_texture {
                    tex_names.map_bump = encode_tex_file(tid, "normal")?;
                }
                if let Some(tid) = mat.metallic_roughness_texture {
                    let fname = encode_tex_file(tid, "mr")?;
                    tex_names.map_pr = fname.clone();
                    tex_names.map_pm = fname;
                }
                if let Some(tid) = mat.emissive_texture {
                    tex_names.map_ke = encode_tex_file(tid, "emissive")?;
                }
                mat_entries.push((name.clone(), mat, tex_names));
            }
            mat_names.insert(item.mat_id, name.clone());
            name
        };

        let _ = writeln!(obj, "\no {obj_name}");
        let _ = writeln!(obj, "usemtl {mat_name}");
        for v in &item.mesh.vertices {
            let _ = writeln!(obj, "v {} {} {}", v.position[0], v.position[1], v.position[2]);
        }
        for v in &item.mesh.vertices {
            let _ = writeln!(obj, "vt {} {}", v.uv[0], 1.0 - v.uv[1]);
        }
        for v in &item.mesh.vertices {
            let _ = writeln!(obj, "vn {} {} {}", v.normal[0], v.normal[1], v.normal[2]);
        }
        for tri in item.mesh.indices.as_chunks::<3>().0 {
            let i0 = tri[0] as usize;
            let i1 = tri[1] as usize;
            let i2 = tri[2] as usize;
            let _ = writeln!(
                obj,
                "f {}/{}/{} {}/{}/{} {}/{}/{}",
                v_offset + i0,
                vt_offset + i0,
                vn_offset + i0,
                v_offset + i1,
                vt_offset + i1,
                vn_offset + i1,
                v_offset + i2,
                vt_offset + i2,
                vn_offset + i2,
            );
        }
        let n = item.mesh.vertices.len();
        v_offset += n;
        vt_offset += n;
        vn_offset += n;
    }

    let mtl = format_mtl(&mat_entries);
    Ok(ObjExport { obj, mtl, textures })
}

fn sanitize_obj_name(raw: &str, fallback_idx: usize) -> String {
    let cleaned: String = raw.chars().map(|c| if c.is_whitespace() { '_' } else { c }).collect();
    if cleaned.is_empty() { format!("object_{fallback_idx}") } else { cleaned }
}
