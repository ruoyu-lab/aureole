//! STL（文本与二进制）网格导入与导出：
//! - 自动识别文本与二进制格式（即使二进制 80 字节头以 `solid` 开头，也能按 `len == 84 + 50 * 三角形数` 准确判定）；
//! - 导入时支持按位置合并重复顶点，以及按面法线（硬边）或平滑法线输出；
//! - 支持导出二进制与文本 STL。

use std::collections::HashMap;
use std::fmt::Write as _;
use std::path::Path;

use crate::geometry::{MeshData, Vertex3D};
use crate::math::Vec3;
use crate::scene::{NodeId, Scene3D};

use super::{checked_lines, collect_export_meshes, parse_finite_f32};

/// STL 导出格式（二进制或文本）
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum StlFormat {
    /// 紧凑二进制 STL（默认）
    #[default]
    Binary,
    /// 可读文本（ASCII）STL
    Ascii,
}

/// STL 导入选项
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct StlImportOptions {
    /// 是否按位置合并重复顶点（默认 `true`）
    pub merge_vertices: bool,
    /// 是否按共享顶点计算平滑法线；为 `false` 时保留面法线（硬边，默认 `false`）
    pub smooth_normals: bool,
    /// 合并顶点时的坐标量化容差（默认 `1e-5`）
    pub merge_tolerance: f32,
}

impl Default for StlImportOptions {
    fn default() -> Self {
        Self { merge_vertices: true, smooth_normals: false, merge_tolerance: 1e-5 }
    }
}

impl StlImportOptions {
    /// 构造默认 STL 导入选项（合并共面顶点、保留面法线）
    pub fn new() -> Self {
        Self::default()
    }

    /// 设置是否按位置合并顶点
    pub fn with_merge_vertices(mut self, merge: bool) -> Self {
        self.merge_vertices = merge;
        self
    }

    /// 设置是否生成平滑法线（`false` 保留硬边面法线）
    pub fn with_smooth_normals(mut self, smooth: bool) -> Self {
        self.smooth_normals = smooth;
        self
    }

    /// 设置合并顶点的位置容差
    pub fn with_merge_tolerance(mut self, tol: f32) -> Self {
        self.merge_tolerance = tol.max(1e-7);
        self
    }
}

/// 判断字节流是否应按二进制 STL 解析
pub(crate) fn looks_like_binary_stl(bytes: &[u8]) -> bool {
    if bytes.len() < 84 {
        return false;
    }
    let tri_count = u32::from_le_bytes([bytes[80], bytes[81], bytes[82], bytes[83]]) as u64;
    let Some(expected) = tri_count.checked_mul(50).and_then(|n| n.checked_add(84)) else {
        return false;
    };
    if expected != bytes.len() as u64 {
        return false;
    }
    // 若碰巧长度满足 84 + 50*N，同时是干净的 ASCII STL（无 NUL、含 solid/facet/endsolid），则按文本解析
    if looks_like_ascii_stl(bytes) {
        return false;
    }
    true
}

pub(crate) fn looks_like_ascii_stl(bytes: &[u8]) -> bool {
    if bytes.contains(&0) {
        return false;
    }
    let Ok(text) = std::str::from_utf8(bytes) else { return false };
    let trimmed = text.trim_start();
    let starts_solid = trimmed.len() >= 5 && trimmed[..5].eq_ignore_ascii_case("solid");
    if !starts_solid {
        return false;
    }
    // 空 ASCII STL 也至少应含 endsolid
    let has_endsolid = text.lines().any(|l| l.trim_start().to_ascii_lowercase().starts_with("endsolid"));
    let has_facet = text.lines().any(|l| l.trim_start().to_ascii_lowercase().starts_with("facet"));
    has_endsolid && (has_facet || text.lines().count() <= 4)
}

/// 从字节流自动识别文本或二进制 STL 并解析为 [`MeshData`]
pub fn parse_stl_bytes(bytes: &[u8], options: &StlImportOptions) -> Result<MeshData, String> {
    if bytes.is_empty() {
        return Err("STL 文件为空".to_owned());
    }
    let tris = if looks_like_binary_stl(bytes) {
        parse_binary_stl(bytes)?
    } else if looks_like_ascii_stl(bytes) {
        parse_ascii_stl(bytes)?
    } else if bytes.len() >= 84 {
        // 明确报告长度不符或格式错误
        let tri_count = u32::from_le_bytes([bytes[80], bytes[81], bytes[82], bytes[83]]) as u64;
        return Err(format!("STL 格式无法识别或文件截断（声明 {tri_count} 个三角形，实际 {} 字节）", bytes.len()));
    } else {
        return Err("STL 文件过短或不是有效的文本/二进制 STL".to_owned());
    };
    Ok(build_stl_mesh(&tris, options))
}

/// 从磁盘加载 STL 文件
pub fn load_stl_file(path: impl AsRef<Path>, options: &StlImportOptions) -> Result<MeshData, String> {
    let path = path.as_ref();
    let bytes = std::fs::read(path).map_err(|e| format!("读取 `{}` 失败：{e}", path.display()))?;
    parse_stl_bytes(&bytes, options)
}

struct StlTriangle {
    normal: [f32; 3],
    verts: [[f32; 3]; 3],
}

fn parse_binary_stl(bytes: &[u8]) -> Result<Vec<StlTriangle>, String> {
    if bytes.len() < 84 {
        return Err("二进制 STL 不足 84 字节头".to_owned());
    }
    let tri_count = u32::from_le_bytes([bytes[80], bytes[81], bytes[82], bytes[83]]) as usize;
    let max_possible = (bytes.len() - 84) / 50;
    if tri_count > max_possible || 84usize.checked_add(tri_count.saturating_mul(50)) != Some(bytes.len()) {
        return Err(format!("二进制 STL 长度不匹配：声明 {tri_count} 个三角形，实际 {} 字节", bytes.len()));
    }
    let mut tris = Vec::with_capacity(tri_count.min(max_possible).min(1 << 20));
    for i in 0..tri_count {
        let base = 84 + i * 50;
        let read_vec3 = |off: usize| -> Result<[f32; 3], String> {
            let x = f32::from_le_bytes([bytes[off], bytes[off + 1], bytes[off + 2], bytes[off + 3]]);
            let y = f32::from_le_bytes([bytes[off + 4], bytes[off + 5], bytes[off + 6], bytes[off + 7]]);
            let z = f32::from_le_bytes([bytes[off + 8], bytes[off + 9], bytes[off + 10], bytes[off + 11]]);
            if !x.is_finite() || !y.is_finite() || !z.is_finite() {
                return Err(format!("二进制 STL 第 {i} 个三角形含非有限浮点值"));
            }
            Ok([x, y, z])
        };
        let raw_n = read_vec3(base)?;
        let v0 = read_vec3(base + 12)?;
        let v1 = read_vec3(base + 24)?;
        let v2 = read_vec3(base + 36)?;
        let normal = resolve_face_normal(raw_n, v0, v1, v2);
        tris.push(StlTriangle { normal, verts: [v0, v1, v2] });
    }
    Ok(tris)
}

fn parse_ascii_stl(bytes: &[u8]) -> Result<Vec<StlTriangle>, String> {
    let text = std::str::from_utf8(bytes).map_err(|e| format!("文本 STL 不是有效的 UTF-8：{e}"))?;
    let mut tris = Vec::new();
    let mut saw_solid = false;
    let mut saw_endsolid = false;
    let mut in_facet = false;
    let mut in_loop = false;
    let mut cur_normal = [0.0f32; 3];
    let mut cur_verts: Vec<[f32; 3]> = Vec::with_capacity(3);

    for (line_no, line_res) in checked_lines(text).enumerate() {
        let line = line_res?.trim();
        if line.is_empty() {
            continue;
        }
        let mut iter = line.split_whitespace();
        let Some(first) = iter.next() else { continue };
        let kw = first.to_ascii_lowercase();
        match kw.as_str() {
            "solid" => {
                saw_solid = true;
            }
            "facet" => {
                if !saw_solid || in_facet {
                    return Err(format!("文本 STL 第 {} 行：`facet` 位置非法", line_no + 1));
                }
                let next = iter.next().ok_or_else(|| format!("文本 STL 第 {} 行：`facet` 缺少 `normal`", line_no + 1))?;
                if !next.eq_ignore_ascii_case("normal") {
                    return Err(format!("文本 STL 第 {} 行：期望 `normal`，得到 `{next}`", line_no + 1));
                }
                let nx = parse_finite_f32(iter.next().ok_or_else(|| format!("文本 STL 第 {} 行：法线缺少 X", line_no + 1))?, "STL 法线")?;
                let ny = parse_finite_f32(iter.next().ok_or_else(|| format!("文本 STL 第 {} 行：法线缺少 Y", line_no + 1))?, "STL 法线")?;
                let nz = parse_finite_f32(iter.next().ok_or_else(|| format!("文本 STL 第 {} 行：法线缺少 Z", line_no + 1))?, "STL 法线")?;
                cur_normal = [nx, ny, nz];
                cur_verts.clear();
                in_facet = true;
            }
            "outer" => {
                let next = iter.next().ok_or_else(|| format!("文本 STL 第 {} 行：`outer` 缺少 `loop`", line_no + 1))?;
                if !in_facet || in_loop || !next.eq_ignore_ascii_case("loop") {
                    return Err(format!("文本 STL 第 {} 行：`outer loop` 位置非法", line_no + 1));
                }
                in_loop = true;
            }
            "vertex" => {
                if !in_loop {
                    return Err(format!("文本 STL 第 {} 行：`vertex` 不在 `outer loop` 内", line_no + 1));
                }
                let x = parse_finite_f32(iter.next().ok_or_else(|| format!("文本 STL 第 {} 行：顶点缺少 X", line_no + 1))?, "STL 顶点")?;
                let y = parse_finite_f32(iter.next().ok_or_else(|| format!("文本 STL 第 {} 行：顶点缺少 Y", line_no + 1))?, "STL 顶点")?;
                let z = parse_finite_f32(iter.next().ok_or_else(|| format!("文本 STL 第 {} 行：顶点缺少 Z", line_no + 1))?, "STL 顶点")?;
                cur_verts.push([x, y, z]);
            }
            "endloop" => {
                if !in_loop {
                    return Err(format!("文本 STL 第 {} 行：多余的 `endloop`", line_no + 1));
                }
                if cur_verts.len() != 3 {
                    return Err(format!("文本 STL 第 {} 行：三角面顶点数为 {}（应为 3）", line_no + 1, cur_verts.len()));
                }
                in_loop = false;
            }
            "endfacet" => {
                if !in_facet || in_loop || cur_verts.len() != 3 {
                    return Err(format!("文本 STL 第 {} 行：`endfacet` 结构不完整", line_no + 1));
                }
                let n = resolve_face_normal(cur_normal, cur_verts[0], cur_verts[1], cur_verts[2]);
                tris.push(StlTriangle { normal: n, verts: [cur_verts[0], cur_verts[1], cur_verts[2]] });
                in_facet = false;
            }
            "endsolid" => {
                if in_facet || in_loop {
                    return Err(format!("文本 STL 第 {} 行：未闭合的 facet", line_no + 1));
                }
                saw_endsolid = true;
                break;
            }
            other => {
                return Err(format!("文本 STL 第 {} 行：未知关键字 `{other}`", line_no + 1));
            }
        }
    }

    if !saw_solid || !saw_endsolid || in_facet || in_loop {
        return Err("文本 STL 结构未完整闭合".to_owned());
    }
    Ok(tris)
}

fn resolve_face_normal(raw: [f32; 3], v0: [f32; 3], v1: [f32; 3], v2: [f32; 3]) -> [f32; 3] {
    let n = Vec3::from(raw);
    if n.length_squared() > 1e-8 {
        return n.normalize_or_zero().to_array();
    }
    let e1 = Vec3::from(v1) - Vec3::from(v0);
    let e2 = Vec3::from(v2) - Vec3::from(v0);
    let calc = e1.cross(e2).normalize_or_zero();
    if calc.length_squared() > 0.5 { calc.to_array() } else { [0.0, 1.0, 0.0] }
}

fn quantize_coord(v: f32, inv_tol: f64) -> i64 {
    (f64::from(v) * inv_tol).round() as i64
}

fn build_stl_mesh(tris: &[StlTriangle], options: &StlImportOptions) -> MeshData {
    let inv_tol = 1.0 / f64::from(options.merge_tolerance.max(1e-7));
    let mut vertices: Vec<Vertex3D> = Vec::new();
    let mut indices: Vec<u32> = Vec::with_capacity(tris.len() * 3);

    if !options.merge_vertices {
        vertices.reserve(tris.len() * 3);
        for tri in tris {
            let base = vertices.len() as u32;
            for &p in &tri.verts {
                vertices.push(Vertex3D::new(p, tri.normal, [0.0, 0.0]));
            }
            indices.extend_from_slice(&[base, base + 1, base + 2]);
        }
        return MeshData::new(vertices, indices);
    }

    if options.smooth_normals {
        let mut map: HashMap<[i64; 3], u32> = HashMap::new();
        for tri in tris {
            for &p in &tri.verts {
                let key = [quantize_coord(p[0], inv_tol), quantize_coord(p[1], inv_tol), quantize_coord(p[2], inv_tol)];
                let idx = *map.entry(key).or_insert_with(|| {
                    let i = vertices.len() as u32;
                    vertices.push(Vertex3D::new(p, tri.normal, [0.0, 0.0]));
                    i
                });
                indices.push(idx);
            }
        }
        let mut mesh = MeshData::new(vertices, indices);
        mesh.recompute_normals_and_tangents();
        mesh
    } else {
        // 面法线模式：同时按位置与面法线合并，既减少共面重复顶点又保持硬边
        let mut map: HashMap<[i64; 6], u32> = HashMap::new();
        for tri in tris {
            let nq = [
                quantize_coord(tri.normal[0], 1e3),
                quantize_coord(tri.normal[1], 1e3),
                quantize_coord(tri.normal[2], 1e3),
            ];
            for &p in &tri.verts {
                let key = [
                    quantize_coord(p[0], inv_tol),
                    quantize_coord(p[1], inv_tol),
                    quantize_coord(p[2], inv_tol),
                    nq[0],
                    nq[1],
                    nq[2],
                ];
                let idx = *map.entry(key).or_insert_with(|| {
                    let i = vertices.len() as u32;
                    vertices.push(Vertex3D::new(p, tri.normal, [0.0, 0.0]));
                    i
                });
                indices.push(idx);
            }
        }
        MeshData::new(vertices, indices)
    }
}

/// 将场景（或指定节点子树）导出为二进制或文本 STL 字节流
pub fn export_stl(scene: &Scene3D, subtree: Option<NodeId>, format: StlFormat) -> Result<Vec<u8>, String> {
    let items = collect_export_meshes(scene, subtree)?;
    let mut tris: Vec<([f32; 3], [[f32; 3]; 3])> = Vec::new();
    for item in &items {
        for tri in item.mesh.indices.as_chunks::<3>().0 {
            let v0 = item.mesh.vertices[tri[0] as usize].position;
            let v1 = item.mesh.vertices[tri[1] as usize].position;
            let v2 = item.mesh.vertices[tri[2] as usize].position;
            let n = resolve_face_normal([0.0; 3], v0, v1, v2);
            tris.push((n, [v0, v1, v2]));
        }
    }
    match format {
        StlFormat::Binary => Ok(encode_stl_binary(&tris)),
        StlFormat::Ascii => Ok(encode_stl_ascii("aureole_mesh", &tris).into_bytes()),
    }
}

/// 将单个 [`MeshData`] 导出为 STL 字节流
pub fn mesh_to_stl(mesh: &MeshData, format: StlFormat) -> Vec<u8> {
    let mut tris = Vec::with_capacity(mesh.indices.len() / 3);
    for tri in mesh.indices.as_chunks::<3>().0 {
        let (i0, i1, i2) = (tri[0] as usize, tri[1] as usize, tri[2] as usize);
        if i0 < mesh.vertices.len() && i1 < mesh.vertices.len() && i2 < mesh.vertices.len() {
            let v0 = mesh.vertices[i0].position;
            let v1 = mesh.vertices[i1].position;
            let v2 = mesh.vertices[i2].position;
            let n = resolve_face_normal([0.0; 3], v0, v1, v2);
            tris.push((n, [v0, v1, v2]));
        }
    }
    match format {
        StlFormat::Binary => encode_stl_binary(&tris),
        StlFormat::Ascii => encode_stl_ascii("aureole_mesh", &tris).into_bytes(),
    }
}

fn encode_stl_binary(tris: &[([f32; 3], [[f32; 3]; 3])]) -> Vec<u8> {
    let mut out = Vec::with_capacity(84 + tris.len() * 50);
    let mut header = [0u8; 80];
    let label = b"Aureole Binary STL";
    header[..label.len()].copy_from_slice(label);
    out.extend_from_slice(&header);
    out.extend_from_slice(&(tris.len() as u32).to_le_bytes());
    for &(n, [v0, v1, v2]) in tris {
        for vec in [n, v0, v1, v2] {
            for c in vec {
                let f = if c.is_finite() { c } else { 0.0 };
                out.extend_from_slice(&f.to_le_bytes());
            }
        }
        out.extend_from_slice(&0u16.to_le_bytes());
    }
    out
}

fn encode_stl_ascii(name: &str, tris: &[([f32; 3], [[f32; 3]; 3])]) -> String {
    let mut out = String::with_capacity(64 + tris.len() * 180);
    let _ = writeln!(out, "solid {name}");
    for &(n, [v0, v1, v2]) in tris {
        let _ = writeln!(out, "  facet normal {} {} {}", n[0], n[1], n[2]);
        out.push_str("    outer loop\n");
        let _ = writeln!(out, "      vertex {} {} {}", v0[0], v0[1], v0[2]);
        let _ = writeln!(out, "      vertex {} {} {}", v1[0], v1[1], v1[2]);
        let _ = writeln!(out, "      vertex {} {} {}", v2[0], v2[1], v2[2]);
        out.push_str("    endloop\n");
        out.push_str("  endfacet\n");
    }
    let _ = writeln!(out, "endsolid {name}");
    out
}
