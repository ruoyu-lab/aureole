//! 三维模型文件格式导入与导出模块（零第三方依赖）：
//! - [`obj`] + [`mtl`]：Wavefront OBJ 网格与 MTL 材质库（含 PBR 扩展键 `Pr`/`Pm`/`map_Pr`/`map_Pm`）导入与导出；
//! - [`stl`]：STL（自动识别文本与二进制、按位置合并顶点、面法线/平滑法线选项）导入与导出；
//! - [`ply`]：PLY（文本、二进制小端、二进制大端，带顶点颜色与多边形三角化）导入与导出；
//! - 统一场景入口：[`Scene3D::import`]、[`Scene3D::import_bytes`]、[`Scene3D::export`] 与后台解析的 [`Scene3D::import_async`]。

pub mod mtl;
pub mod obj;
pub mod ply;
pub mod stl;

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use crate::geometry::{MeshData, Vertex3D};
use crate::math::{DVec3, Mat4, Transform3D, Vec3};
use crate::scene::{MaterialId, NodeId, Scene3D, WorldCache};

pub use mtl::{MtlLibrary, MtlSurface};
pub use obj::{ObjAsset, ObjExport, ObjObject, ObjSubmesh, export_obj};
pub use ply::{PlyFormat, export_ply, load_ply_file, mesh_to_ply, parse_ply_bytes};
pub use stl::{StlFormat, StlImportOptions, export_stl, load_stl_file, mesh_to_stl, parse_stl_bytes};

/// 文本格式（OBJ / MTL / ASCII STL / PLY）单行字节上限（防止超长恶意单行耗尽内存或卡死）
pub(crate) const MAX_LINE_LEN: usize = 256 * 1024;

/// 支持的三维模型文件格式
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum ModelFormat {
    /// glTF 2.0 二进制封装（`.glb`）
    Glb,
    /// glTF 2.0 JSON 描述（`.gltf`）
    Gltf,
    /// Wavefront OBJ（`.obj`）
    Obj,
    /// STL（自动识别文本与二进制，`.stl`）
    Stl,
    /// PLY（自动识别文本与大/小端二进制，`.ply`）
    Ply,
}

impl ModelFormat {
    /// 按文件扩展名识别格式（不区分大小写）
    pub fn from_extension(path: &Path) -> Option<Self> {
        let ext = path.extension()?.to_str()?.to_ascii_lowercase();
        match ext.as_str() {
            "glb" => Some(Self::Glb),
            "gltf" => Some(Self::Gltf),
            "obj" => Some(Self::Obj),
            "stl" => Some(Self::Stl),
            "ply" => Some(Self::Ply),
            _ => None,
        }
    }

    /// 按文件内容特征自动猜测格式（适合无扩展名的字节流或文件）
    pub fn detect_bytes(bytes: &[u8]) -> Option<Self> {
        if bytes.len() >= 4 && &bytes[0..4] == b"glTF" {
            return Some(Self::Glb);
        }
        if bytes.starts_with(b"ply\n") || bytes.starts_with(b"ply\r\n") {
            return Some(Self::Ply);
        }
        if stl::looks_like_binary_stl(bytes) || stl::looks_like_ascii_stl(bytes) {
            return Some(Self::Stl);
        }
        if let Ok(text) = std::str::from_utf8(bytes) {
            let trimmed = text.trim_start();
            if trimmed.starts_with('{') && trimmed.contains("\"asset\"") {
                return Some(Self::Gltf);
            }
            for line in text.lines().take(64) {
                let l = line.trim_start();
                if l.starts_with("v ")
                    || l.starts_with("vn ")
                    || l.starts_with("vt ")
                    || l.starts_with("f ")
                    || l.starts_with("mtllib ")
                    || l.starts_with("usemtl ")
                    || l.starts_with("o ")
                    || l.starts_with("g ")
                {
                    return Some(Self::Obj);
                }
            }
        }
        None
    }
}

/// 模型导入或导出失败的原因
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FormatError {
    /// 读写文件失败
    Io {
        /// 出错的文件路径
        path: PathBuf,
        /// 系统返回的原因
        message: String,
    },
    /// 无法识别的文件格式，或对应的可选特性未启用
    UnsupportedFormat(String),
    /// 文件内容无效、越界、截断或超出安全限制
    Invalid(String),
}

impl std::fmt::Display for FormatError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io { path, message } => write!(f, "读写 `{}` 失败：{message}", path.display()),
            Self::UnsupportedFormat(msg) => f.write_str(msg),
            Self::Invalid(msg) => f.write_str(msg),
        }
    }
}

impl std::error::Error for FormatError {}

#[cfg(feature = "gltf")]
impl From<crate::gltf::GltfError> for FormatError {
    fn from(err: crate::gltf::GltfError) -> Self {
        match err {
            crate::gltf::GltfError::Io { path, message } => Self::Io { path, message },
            crate::gltf::GltfError::Invalid(message) => Self::Invalid(message),
        }
    }
}

/// 后台线程解析完成的中间资产，回到主线程后再实例化进 [`Scene3D`]
enum ParsedImport {
    #[cfg(feature = "gltf")]
    Gltf(crate::gltf::GltfAsset),
    Obj(ObjAsset),
    SingleMesh {
        name: String,
        mesh: MeshData,
        source_path: Option<PathBuf>,
    },
}

impl ParsedImport {
    fn instantiate(self, scene: &Scene3D) -> NodeId {
        match self {
            #[cfg(feature = "gltf")]
            Self::Gltf(asset) => asset.instantiate(scene).root,
            Self::Obj(asset) => asset.instantiate(scene),
            Self::SingleMesh { name, mesh, source_path } => {
                let mesh_id = if let Some(path) = source_path {
                    scene.add_mesh_with_source(mesh, crate::streaming::MeshFileSource::from_file_format(path, 0))
                } else {
                    scene.add_mesh(mesh)
                };
                scene.add_mesh_node(name, mesh_id, MaterialId(1), Transform3D::IDENTITY)
            }
        }
    }
}

fn parse_bytes_for_import(bytes: &[u8], format: Option<ModelFormat>, base_dir: Option<&Path>, fallback_name: &str) -> Result<ParsedImport, FormatError> {
    let fmt = format
        .or_else(|| ModelFormat::detect_bytes(bytes))
        .ok_or_else(|| FormatError::UnsupportedFormat("无法识别三维模型格式".to_owned()))?;
    match fmt {
        ModelFormat::Glb => {
            #[cfg(feature = "gltf")]
            {
                let asset = if bytes.len() >= 4 && &bytes[0..4] == b"glTF" {
                    crate::gltf::GltfAsset::from_glb_bytes(bytes)?
                } else {
                    crate::gltf::GltfAsset::from_gltf_bytes(bytes, base_dir)?
                };
                Ok(ParsedImport::Gltf(asset))
            }
            #[cfg(not(feature = "gltf"))]
            {
                let _ = base_dir;
                Err(FormatError::UnsupportedFormat("未启用 `gltf` 特性，无法导入 GLB".to_owned()))
            }
        }
        ModelFormat::Gltf => {
            #[cfg(feature = "gltf")]
            {
                let asset = if bytes.len() >= 4 && &bytes[0..4] == b"glTF" {
                    crate::gltf::GltfAsset::from_glb_bytes(bytes)?
                } else {
                    crate::gltf::GltfAsset::from_gltf_bytes(bytes, base_dir)?
                };
                Ok(ParsedImport::Gltf(asset))
            }
            #[cfg(not(feature = "gltf"))]
            {
                let _ = base_dir;
                Err(FormatError::UnsupportedFormat("未启用 `gltf` 特性，无法导入 glTF".to_owned()))
            }
        }
        ModelFormat::Obj => {
            let asset = if let Some(dir) = base_dir {
                // 允许从 base_dir 读取 mtllib
                let text = std::str::from_utf8(bytes).map_err(|e| FormatError::Invalid(format!("OBJ 文件不是有效的 UTF-8：{e}")))?;
                let _ = dir;
                // 若通过文件入口已走 ObjAsset::from_file；此处兜底无外部 mtl
                ObjAsset::from_bytes(text.as_bytes(), None).map_err(FormatError::Invalid)?
            } else {
                ObjAsset::from_bytes(bytes, None).map_err(FormatError::Invalid)?
            };
            Ok(ParsedImport::Obj(asset))
        }
        ModelFormat::Stl => {
            let mesh = parse_stl_bytes(bytes, &StlImportOptions::default()).map_err(FormatError::Invalid)?;
            Ok(ParsedImport::SingleMesh { name: fallback_name.to_owned(), mesh, source_path: None })
        }
        ModelFormat::Ply => {
            let mesh = parse_ply_bytes(bytes).map_err(FormatError::Invalid)?;
            Ok(ParsedImport::SingleMesh { name: fallback_name.to_owned(), mesh, source_path: None })
        }
    }
}

fn parse_file_for_import(path: &Path) -> Result<ParsedImport, FormatError> {
    let bytes = std::fs::read(path).map_err(|e| FormatError::Io { path: path.to_owned(), message: e.to_string() })?;
    let fmt = ModelFormat::from_extension(path)
        .or_else(|| ModelFormat::detect_bytes(&bytes))
        .ok_or_else(|| FormatError::UnsupportedFormat(format!("无法识别模型文件 `{}` 的格式", path.display())))?;
    let stem = path.file_stem().and_then(|s| s.to_str()).filter(|s| !s.is_empty()).unwrap_or("imported");
    match fmt {
        ModelFormat::Glb | ModelFormat::Gltf => {
            #[cfg(feature = "gltf")]
            {
                let asset = crate::gltf::GltfAsset::from_file(path)?;
                Ok(ParsedImport::Gltf(asset))
            }
            #[cfg(not(feature = "gltf"))]
            {
                Err(FormatError::UnsupportedFormat("未启用 `gltf` 特性，无法导入 glTF/GLB".to_owned()))
            }
        }
        ModelFormat::Obj => {
            let asset = ObjAsset::from_file(path).map_err(FormatError::Invalid)?;
            Ok(ParsedImport::Obj(asset))
        }
        ModelFormat::Stl => {
            let mesh = parse_stl_bytes(&bytes, &StlImportOptions::default()).map_err(FormatError::Invalid)?;
            Ok(ParsedImport::SingleMesh { name: stem.to_owned(), mesh, source_path: Some(path.to_path_buf()) })
        }
        ModelFormat::Ply => {
            let mesh = parse_ply_bytes(&bytes).map_err(FormatError::Invalid)?;
            Ok(ParsedImport::SingleMesh { name: stem.to_owned(), mesh, source_path: Some(path.to_path_buf()) })
        }
    }
}

impl Scene3D {
    /// 统一模型导入入口：按文件扩展名或字节特征自动识别 `.glb`/`.gltf`/`.obj`/`.stl`/`.ply`，
    /// 解析并挂载进当前场景，返回新建的根节点编号。
    pub fn import(&self, path: impl AsRef<Path>) -> Result<NodeId, FormatError> {
        let parsed = parse_file_for_import(path.as_ref())?;
        Ok(parsed.instantiate(self))
    }

    /// 从内存字节流导入三维模型：`format` 可传具体 [`ModelFormat`]，也可传 `None` 按内容自动识别。
    pub fn import_bytes(&self, bytes: &[u8], format: impl Into<Option<ModelFormat>>) -> Result<NodeId, FormatError> {
        let parsed = parse_bytes_for_import(bytes, format.into(), None, "imported")?;
        Ok(parsed.instantiate(self))
    }

    /// 在后台阻塞线程池中异步读取并解析三维模型文件，完成后自动回到主线程实例化进场景并调用 `on_done` 回调。
    ///
    /// 不会阻塞 UI 线程与渲染循环；在回调里可直接安全读写界面信号。
    pub fn import_async(
        &self,
        path: impl AsRef<Path>,
        on_done: impl FnOnce(Result<NodeId, FormatError>) + 'static,
    ) -> aureole::LocalTask {
        let path = path.as_ref().to_path_buf();
        let scene = self.clone();
        let task = aureole::spawn_blocking(move || parse_file_for_import(&path));
        aureole::spawn_local(async move {
            if let Ok(result) = task.await {
                on_done(result.map(|parsed| parsed.instantiate(&scene)));
            }
        })
    }

    /// 统一模型导出入口：按目标路径扩展名自动选择格式（`.glb`、`.gltf`、`.obj`、`.stl`、`.ply`）。
    /// `node` 为 `None` 时导出整个场景，传 `Some(node_id)` 或直接传 `node_id` 时仅导出该节点子树。
    pub fn export(&self, path: impl AsRef<Path>, node: impl Into<Option<NodeId>>) -> Result<(), FormatError> {
        let path = path.as_ref();
        let node = node.into();
        let fmt = ModelFormat::from_extension(path)
            .ok_or_else(|| FormatError::UnsupportedFormat(format!("不支持的导出扩展名：`{}`", path.display())))?;

        match fmt {
            ModelFormat::Glb => {
                #[cfg(feature = "gltf")]
                {
                    let opts = crate::gltf::GltfExportOptions::default();
                    let exported = match node {
                        Some(n) => self.export_gltf_subtree(n, &opts),
                        None => self.export_gltf(&opts),
                    }
                    .map_err(FormatError::Invalid)?;
                    exported
                        .write_glb(path)
                        .map_err(|message| FormatError::Io { path: path.to_owned(), message })
                }
                #[cfg(not(feature = "gltf"))]
                {
                    let _ = node;
                    Err(FormatError::UnsupportedFormat("未启用 `gltf` 特性，无法导出 GLB".to_owned()))
                }
            }
            ModelFormat::Gltf => {
                #[cfg(feature = "gltf")]
                {
                    let opts = crate::gltf::GltfExportOptions::default();
                    let exported = match node {
                        Some(n) => self.export_gltf_subtree(n, &opts),
                        None => self.export_gltf(&opts),
                    }
                    .map_err(FormatError::Invalid)?;
                    exported
                        .write_gltf(path)
                        .map_err(|message| FormatError::Io { path: path.to_owned(), message })
                }
                #[cfg(not(feature = "gltf"))]
                {
                    let _ = node;
                    Err(FormatError::UnsupportedFormat("未启用 `gltf` 特性，无法导出 glTF".to_owned()))
                }
            }
            ModelFormat::Obj => {
                let stem = path.file_stem().and_then(|s| s.to_str()).filter(|s| !s.is_empty()).unwrap_or("model");
                let mtl_name = format!("{stem}.mtl");
                let exported = export_obj(self, node, Some(&mtl_name)).map_err(FormatError::Invalid)?;
                exported
                    .write(path)
                    .map_err(|message| FormatError::Io { path: path.to_owned(), message })
            }
            ModelFormat::Stl => {
                let bytes = export_stl(self, node, StlFormat::Binary).map_err(FormatError::Invalid)?;
                std::fs::write(path, bytes).map_err(|e| FormatError::Io { path: path.to_owned(), message: e.to_string() })
            }
            ModelFormat::Ply => {
                let bytes = export_ply(self, node, PlyFormat::BinaryLittleEndian).map_err(FormatError::Invalid)?;
                std::fs::write(path, bytes).map_err(|e| FormatError::Io { path: path.to_owned(), message: e.to_string() })
            }
        }
    }
}

// ============================================================================
// 共享文本安全读取、多边形三角化与场景网格世界变换导出辅助
// ============================================================================

/// 逐行迭代文本并强制限制每行最大字节数（防超长单行攻击）
pub(crate) fn checked_lines(text: &str) -> impl Iterator<Item = Result<&str, String>> {
    text.split('\n').enumerate().map(|(i, raw)| {
        let line = raw.strip_suffix('\r').unwrap_or(raw);
        if line.len() > MAX_LINE_LEN {
            Err(format!("第 {} 行长度超过上限（{} 字节）", i + 1, MAX_LINE_LEN))
        } else {
            Ok(line)
        }
    })
}

pub(crate) fn parse_finite_f32(tok: &str, ctx: &str) -> Result<f32, String> {
    let v: f32 = tok.parse().map_err(|_| format!("{ctx}：无效浮点数 `{tok}`"))?;
    if !v.is_finite() {
        return Err(format!("{ctx}：不允许非有限浮点数 `{tok}`"));
    }
    Ok(v)
}

/// 将任意简单多边形面三角化为逆时针三角形索引序列（支持凹多边形耳切法，超大多边形或退化情形自动回退扇形三角化）
pub(crate) fn triangulate_polygon(positions: &[[f32; 3]], poly: &[u32], out: &mut Vec<u32>) {
    let n = poly.len();
    if n < 3 || positions.len() < n {
        return;
    }
    if n == 3 {
        out.extend_from_slice(&[poly[0], poly[1], poly[2]]);
        return;
    }
    if n > 256 {
        for i in 1..(n - 1) {
            out.extend_from_slice(&[poly[0], poly[i], poly[i + 1]]);
        }
        return;
    }

    // 用 Newell 法求多边形平面法线并投影到 2D
    let mut normal = Vec3::ZERO;
    for i in 0..n {
        let a = Vec3::from(positions[i]);
        let b = Vec3::from(positions[(i + 1) % n]);
        normal.x += (a.y - b.y) * (a.z + b.z);
        normal.y += (a.z - b.z) * (a.x + b.x);
        normal.z += (a.x - b.x) * (a.y + b.y);
    }
    let unit_n = normal.normalize_or_zero();
    if unit_n.length_squared() < 0.5 {
        for i in 1..(n - 1) {
            out.extend_from_slice(&[poly[0], poly[i], poly[i + 1]]);
        }
        return;
    }

    let helper = if unit_n.y.abs() < 0.9 { Vec3::Y } else { Vec3::X };
    let axis_u = helper.cross(unit_n).normalize_or_zero();
    let mut axis_v = unit_n.cross(axis_u).normalize_or_zero();

    let mut pts2d: Vec<[f32; 2]> = positions
        .iter()
        .take(n)
        .map(|&p| {
            let v = Vec3::from(p);
            [v.dot(axis_u), v.dot(axis_v)]
        })
        .collect();

    // 确保 2D 有向面积为正（逆时针）
    let mut area2 = 0.0_f32;
    for i in 0..n {
        let a = pts2d[i];
        let b = pts2d[(i + 1) % n];
        area2 += a[0] * b[1] - b[0] * a[1];
    }
    if area2 < 0.0 {
        axis_v = -axis_v;
        for (dst, &p) in pts2d.iter_mut().zip(positions.iter()) {
            let v = Vec3::from(p);
            *dst = [v.dot(axis_u), v.dot(axis_v)];
        }
    }

    let mut ring: Vec<usize> = (0..n).collect();
    let mut guard = n * n;
    while ring.len() > 3 && guard > 0 {
        guard -= 1;
        let m = ring.len();
        let mut clipped = false;
        for i in 0..m {
            let prev = ring[(i + m - 1) % m];
            let curr = ring[i];
            let next = ring[(i + 1) % m];
            let a = pts2d[prev];
            let b = pts2d[curr];
            let c = pts2d[next];
            if cross2d(a, b, c) <= 1e-8 {
                continue;
            }
            let mut contains_other = false;
            for &k in &ring {
                if k == prev || k == curr || k == next {
                    continue;
                }
                if point_in_tri_2d(pts2d[k], a, b, c) {
                    contains_other = true;
                    break;
                }
            }
            if !contains_other {
                out.extend_from_slice(&[poly[prev], poly[curr], poly[next]]);
                ring.remove(i);
                clipped = true;
                break;
            }
        }
        if !clipped {
            // 退化或自相交多边形：对剩余顶点做安全扇形剖分
            for i in 1..(ring.len() - 1) {
                out.extend_from_slice(&[poly[ring[0]], poly[ring[i]], poly[ring[i + 1]]]);
            }
            return;
        }
    }
    if ring.len() == 3 {
        out.extend_from_slice(&[poly[ring[0]], poly[ring[1]], poly[ring[2]]]);
    }
}

#[inline]
fn cross2d(a: [f32; 2], b: [f32; 2], c: [f32; 2]) -> f32 {
    (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0])
}

#[inline]
fn point_in_tri_2d(p: [f32; 2], a: [f32; 2], b: [f32; 2], c: [f32; 2]) -> bool {
    let c1 = cross2d(a, b, p);
    let c2 = cross2d(b, c, p);
    let c3 = cross2d(c, a, p);
    c1 >= -1e-6 && c2 >= -1e-6 && c3 >= -1e-6
}

/// 已经烘焙到世界空间的网格导出项（供 OBJ / STL / PLY 共用）
pub(crate) struct ExportMeshItem {
    pub(crate) name: String,
    pub(crate) mat_id: MaterialId,
    pub(crate) mesh: MeshData,
}

/// 收集场景（或子树）中全部网格并换算到世界坐标（含场景原点与双精度锚点偏移）
pub(crate) fn collect_export_meshes(scene: &Scene3D, subtree: Option<NodeId>) -> Result<Vec<ExportMeshItem>, String> {
    let s = scene.lock();
    let origin = s.origin;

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
            return Err(format!("导出失败：节点 {root_id:?} 不存在"));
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
    } else {
        for &nid in s.nodes.keys() {
            selected.insert(nid);
        }
    }

    #[cfg(feature = "editing")]
    let (s, outputs) = scene.export_surfaces(s, &selected)?;
    let mut worlds = WorldCache::new(&s.nodes);
    let mut out = Vec::new();
    for nid in selected {
        let Some(node) = s.nodes.get(&nid) else { continue };
        let Some(mesh_id) = node.mesh else { continue };
        let Some(mesh_rec) = s.meshes.get(&mesh_id) else { continue };
        let data = &mesh_rec.data;
        #[cfg(feature = "editing")]
        let data = outputs.get(&mesh_id).unwrap_or(data);
        if data.vertices.is_empty() {
            continue;
        }
        let Some((world, _)) = worlds.get(nid) else { continue };
        let mat_id = node.mat.unwrap_or(s.default_mat);

        // 若是带双精度锚点的根节点，避免先转 f32 再加原点损失精度
        let world_shift = if node.parent.is_none()
            && let Some(anchor) = node.anchor
        {
            anchor - DVec3::from(node.transform.translation)
        } else {
            origin
        };

        if node.instances.is_empty() {
            let baked = transform_mesh(data, world, world_shift);
            out.push(ExportMeshItem { name: node.name.clone(), mat_id, mesh: baked });
        } else {
            for (ii, inst) in node.instances.iter().enumerate() {
                let m = world * inst.transform.to_mat4();
                let mut baked = transform_mesh(data, m, world_shift);
                if inst.color != [1.0, 1.0, 1.0, 1.0] {
                    for v in &mut baked.vertices {
                        for k in 0..4 {
                            v.color[k] *= inst.color[k];
                        }
                    }
                }
                out.push(ExportMeshItem { name: format!("{}#{ii}", node.name), mat_id, mesh: baked });
            }
        }
    }
    Ok(out)
}

fn transform_mesh(src: &MeshData, world: Mat4, origin_shift: DVec3) -> MeshData {
    let c0 = Vec3::new(world.cols[0][0], world.cols[0][1], world.cols[0][2]);
    let c1 = Vec3::new(world.cols[1][0], world.cols[1][1], world.cols[1][2]);
    let c2 = Vec3::new(world.cols[2][0], world.cols[2][1], world.cols[2][2]);
    let det3 = c0.cross(c1).dot(c2);
    let inv_t = world.inverse().map(|inv| {
        [
            Vec3::new(inv.cols[0][0], inv.cols[1][0], inv.cols[2][0]),
            Vec3::new(inv.cols[0][1], inv.cols[1][1], inv.cols[2][1]),
            Vec3::new(inv.cols[0][2], inv.cols[1][2], inv.cols[2][2]),
        ]
    });

    let mut vertices = Vec::with_capacity(src.vertices.len());
    for v in &src.vertices {
        let p_local = world.transform_point3(Vec3::from(v.position));
        let p = (DVec3::from(p_local) + origin_shift).as_vec3().to_array();
        let n_src = Vec3::from(v.normal);
        let n_raw = match inv_t {
            Some([r0, r1, r2]) => Vec3::new(r0.dot(n_src), r1.dot(n_src), r2.dot(n_src)),
            None => c0 * n_src.x + c1 * n_src.y + c2 * n_src.z,
        };
        let n_unit = n_raw.normalize_or_zero();
        let normal = if n_unit.length_squared() > 0.5 { n_unit.to_array() } else { [0.0, 1.0, 0.0] };
        let mut nv = Vertex3D::new(p, normal, v.uv).with_color(v.color);
        nv.tangent = v.tangent;
        vertices.push(nv);
    }

    let mut indices = src.indices.clone();
    if det3 < 0.0 {
        for tri in indices.as_chunks_mut::<3>().0 {
            tri.swap(1, 2);
        }
    }
    MeshData::new(vertices, indices)
}
