//! PLY（文本、二进制小端、二进制大端）网格导入与导出：
//! - 导入支持 `vertex` 的 `x`/`y`/`z`、`nx`/`ny`/`nz`、`s`/`t` 或 `u`/`v`、`red`/`green`/`blue`/`alpha`（0–255 整型或 0–1 浮点），
//!   以及 `face` 的 `vertex_indices`/`vertex_index` 列表与任意多边形三角化；
//! - 未知元素与未知属性按声明类型安全跳过，防越界与超大预分配；
//! - 导出支持文本与二进制小端（带法线、贴图坐标与顶点颜色）。

use std::fmt::Write as _;
use std::path::Path;

use crate::geometry::{MeshData, Vertex3D};
use crate::scene::{NodeId, Scene3D};

use super::{MAX_LINE_LEN, collect_export_meshes, parse_finite_f32, triangulate_polygon};

/// PLY 导出编码格式
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum PlyFormat {
    /// 二进制小端（默认，紧凑且高速）
    #[default]
    BinaryLittleEndian,
    /// 可读文本（ASCII）
    Ascii,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PlyEncoding {
    Ascii,
    BinaryLe,
    BinaryBe,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PlyScalarType {
    I8,
    U8,
    I16,
    U16,
    I32,
    U32,
    F32,
    F64,
}

impl PlyScalarType {
    fn parse(s: &str) -> Option<Self> {
        match s {
            "char" | "int8" => Some(Self::I8),
            "uchar" | "uint8" => Some(Self::U8),
            "short" | "int16" => Some(Self::I16),
            "ushort" | "uint16" => Some(Self::U16),
            "int" | "int32" => Some(Self::I32),
            "uint" | "uint32" => Some(Self::U32),
            "float" | "float32" => Some(Self::F32),
            "double" | "float64" => Some(Self::F64),
            _ => None,
        }
    }

    fn byte_size(self) -> usize {
        match self {
            Self::I8 | Self::U8 => 1,
            Self::I16 | Self::U16 => 2,
            Self::I32 | Self::U32 | Self::F32 => 4,
            Self::F64 => 8,
        }
    }

    fn is_float(self) -> bool {
        matches!(self, Self::F32 | Self::F64)
    }
}

#[derive(Clone, Debug)]
enum PlyPropertyKind {
    Scalar(PlyScalarType),
    List { count_type: PlyScalarType, item_type: PlyScalarType },
}

#[derive(Clone, Debug)]
struct PlyProperty {
    name: String,
    kind: PlyPropertyKind,
}

#[derive(Clone, Debug)]
struct PlyElement {
    name: String,
    count: usize,
    properties: Vec<PlyProperty>,
}

const MAX_HEADER_BYTES: usize = 64 * 1024;
const MAX_ELEMENTS: usize = 64;
const MAX_PROPERTIES: usize = 256;

/// 从 PLY 字节流解析 [`MeshData`]（自动识别文本、二进制小端、二进制大端）
pub fn parse_ply_bytes(bytes: &[u8]) -> Result<MeshData, String> {
    let (encoding, elements, body_offset) = parse_ply_header(bytes)?;
    let body = &bytes[body_offset..];
    match encoding {
        PlyEncoding::Ascii => parse_ply_ascii(body, &elements),
        PlyEncoding::BinaryLe => parse_ply_binary(body, &elements, false),
        PlyEncoding::BinaryBe => parse_ply_binary(body, &elements, true),
    }
}

/// 从磁盘加载 PLY 文件
pub fn load_ply_file(path: impl AsRef<Path>) -> Result<MeshData, String> {
    let path = path.as_ref();
    let bytes = std::fs::read(path).map_err(|e| format!("读取 `{}` 失败：{e}", path.display()))?;
    parse_ply_bytes(&bytes)
}

fn parse_ply_header(bytes: &[u8]) -> Result<(PlyEncoding, Vec<PlyElement>, usize), String> {
    let limit = bytes.len().min(MAX_HEADER_BYTES);
    let mut pos = 0usize;
    let mut encoding: Option<PlyEncoding> = None;
    let mut elements: Vec<PlyElement> = Vec::new();
    let mut line_idx = 0usize;

    let read_line = |p: &mut usize| -> Result<Option<String>, String> {
        if *p >= limit {
            return Ok(None);
        }
        let start = *p;
        let nl = bytes[start..limit].iter().position(|&b| b == b'\n');
        let end = match nl {
            Some(rel) => {
                *p = start + rel + 1;
                start + rel
            }
            None => {
                *p = limit;
                limit
            }
        };
        let mut slice = &bytes[start..end];
        if slice.ends_with(b"\r") {
            slice = &slice[..slice.len() - 1];
        }
        if slice.len() > MAX_LINE_LEN {
            return Err("PLY 头行长度超过上限".to_owned());
        }
        let s = std::str::from_utf8(slice).map_err(|e| format!("PLY 头含无效 UTF-8：{e}"))?;
        Ok(Some(s.to_owned()))
    };

    let Some(first) = read_line(&mut pos)? else {
        return Err("PLY 文件为空".to_owned());
    };
    if first.trim() != "ply" {
        return Err("不是有效的 PLY 文件（缺少 `ply` 魔数行）".to_owned());
    }
    line_idx += 1;

    let mut saw_end_header = false;
    while let Some(line) = read_line(&mut pos)? {
        line_idx += 1;
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let tokens: Vec<&str> = trimmed.split_whitespace().collect();
        match tokens[0] {
            "comment" | "obj_info" => {}
            "format" => {
                if tokens.len() < 3 {
                    return Err(format!("PLY 第 {line_idx} 行：`format` 声明不完整"));
                }
                if encoding.is_some() {
                    return Err(format!("PLY 第 {line_idx} 行：重复的 `format` 声明"));
                }
                encoding = Some(match tokens[1] {
                    "ascii" => PlyEncoding::Ascii,
                    "binary_little_endian" => PlyEncoding::BinaryLe,
                    "binary_big_endian" => PlyEncoding::BinaryBe,
                    other => return Err(format!("不支持的 PLY 格式：`{other}`")),
                });
            }
            "element" => {
                if tokens.len() != 3 {
                    return Err(format!("PLY 第 {line_idx} 行：`element` 声明格式错误"));
                }
                if elements.len() >= MAX_ELEMENTS {
                    return Err("PLY 元素种类过多".to_owned());
                }
                let count: usize = tokens[2].parse().map_err(|_| format!("PLY 第 {line_idx} 行：元素数量无效 `{}`", tokens[2]))?;
                elements.push(PlyElement { name: tokens[1].to_owned(), count, properties: Vec::new() });
            }
            "property" => {
                let cur = elements.last_mut().ok_or_else(|| format!("PLY 第 {line_idx} 行：`property` 出现在 `element` 之前"))?;
                if cur.properties.len() >= MAX_PROPERTIES {
                    return Err("PLY 单个元素属性数量过多".to_owned());
                }
                if tokens.get(1) == Some(&"list") {
                    if tokens.len() != 5 {
                        return Err(format!("PLY 第 {line_idx} 行：`property list` 格式错误"));
                    }
                    let count_type = PlyScalarType::parse(tokens[2])
                        .ok_or_else(|| format!("PLY 第 {line_idx} 行：未知列表长度类型 `{}`", tokens[2]))?;
                    let item_type = PlyScalarType::parse(tokens[3])
                        .ok_or_else(|| format!("PLY 第 {line_idx} 行：未知列表元素类型 `{}`", tokens[3]))?;
                    cur.properties.push(PlyProperty {
                        name: tokens[4].to_owned(),
                        kind: PlyPropertyKind::List { count_type, item_type },
                    });
                } else {
                    if tokens.len() != 3 {
                        return Err(format!("PLY 第 {line_idx} 行：`property` 格式错误"));
                    }
                    let ty = PlyScalarType::parse(tokens[1])
                        .ok_or_else(|| format!("PLY 第 {line_idx} 行：未知属性类型 `{}`", tokens[1]))?;
                    cur.properties.push(PlyProperty { name: tokens[2].to_owned(), kind: PlyPropertyKind::Scalar(ty) });
                }
            }
            "end_header" => {
                saw_end_header = true;
                break;
            }
            other => {
                return Err(format!("PLY 第 {line_idx} 行：未知头关键字 `{other}`"));
            }
        }
    }

    if !saw_end_header {
        return Err("PLY 缺少 `end_header`（或文件头超过 64 KiB 上限）".to_owned());
    }
    let encoding = encoding.ok_or_else(|| "PLY 缺少 `format` 声明".to_owned())?;
    Ok((encoding, elements, pos))
}

#[derive(Default)]
struct VertexBuilder {
    pos: [f32; 3],
    norm: [f32; 3],
    uv: [f32; 2],
    color: [f32; 4],
    has_nx: bool,
    has_ny: bool,
    has_nz: bool,
}

impl VertexBuilder {
    fn new() -> Self {
        Self { pos: [0.0; 3], norm: [0.0, 1.0, 0.0], uv: [0.0; 2], color: [1.0; 4], has_nx: false, has_ny: false, has_nz: false }
    }

    fn apply_scalar(&mut self, name: &str, ty: PlyScalarType, val: f64) {
        let f = val as f32;
        match name {
            "x" => self.pos[0] = f,
            "y" => self.pos[1] = f,
            "z" => self.pos[2] = f,
            "nx" => {
                self.norm[0] = f;
                self.has_nx = true;
            }
            "ny" => {
                self.norm[1] = f;
                self.has_ny = true;
            }
            "nz" => {
                self.norm[2] = f;
                self.has_nz = true;
            }
            "s" | "u" | "texture_u" => self.uv[0] = f,
            "t" | "v" | "texture_v" => self.uv[1] = f,
            "red" | "r" => self.color[0] = normalize_color(val, ty),
            "green" | "g" => self.color[1] = normalize_color(val, ty),
            "blue" | "b" => self.color[2] = normalize_color(val, ty),
            "alpha" | "a" => self.color[3] = normalize_color(val, ty),
            _ => {}
        }
    }
}

fn normalize_color(val: f64, ty: PlyScalarType) -> f32 {
    if ty.is_float() {
        (val as f32).clamp(0.0, 1.0)
    } else if matches!(ty, PlyScalarType::U16) {
        ((val / 65535.0) as f32).clamp(0.0, 1.0)
    } else {
        ((val / 255.0) as f32).clamp(0.0, 1.0)
    }
}

fn is_face_index_prop(name: &str) -> bool {
    name == "vertex_indices" || name == "vertex_index"
}

fn parse_ply_ascii(body: &[u8], elements: &[PlyElement]) -> Result<MeshData, String> {
    let text = std::str::from_utf8(body).map_err(|e| format!("文本 PLY 主体不是有效的 UTF-8：{e}"))?;
    let mut lines = text.split('\n');
    let mut vertices: Vec<Vertex3D> = Vec::new();
    let mut indices: Vec<u32> = Vec::new();
    let mut has_normals = false;
    let mut poly_idx_buf: Vec<u32> = Vec::new();
    let mut poly_pos_buf: Vec<[f32; 3]> = Vec::new();
    let mut tri_scratch: Vec<u32> = Vec::new();

    // 至少每条记录占 2 字节（内容 + 换行），防止恶意超大 count 预分配或长循环
    let max_lines_bound = body.len() / 2 + 1;

    let mut next_non_empty_line = |elem_name: &str| -> Result<&str, String> {
        loop {
            let raw = lines.next().ok_or_else(|| format!("文本 PLY 截断：`{elem_name}` 记录不足"))?;
            let line = raw.strip_suffix('\r').unwrap_or(raw);
            if line.len() > MAX_LINE_LEN {
                return Err("文本 PLY 单行长度超过上限".to_owned());
            }
            let trimmed = line.trim();
            if !trimmed.is_empty() {
                return Ok(trimmed);
            }
        }
    };

    for elem in elements {
        if elem.count > max_lines_bound {
            return Err(format!("文本 PLY `{}` 声明数量 {} 超出文件容量", elem.name, elem.count));
        }
        let cap = elem.count.min(1 << 20);
        if elem.name == "vertex" {
            vertices.reserve(cap);
            for _ in 0..elem.count {
                let line = next_non_empty_line("vertex")?;
                let mut toks = line.split_whitespace();
                let mut vb = VertexBuilder::new();
                for prop in &elem.properties {
                    match prop.kind {
                        PlyPropertyKind::Scalar(ty) => {
                            let tok = toks.next().ok_or_else(|| format!("文本 PLY 顶点缺少属性 `{}`", prop.name))?;
                            let val = parse_ascii_scalar(tok, ty)?;
                            vb.apply_scalar(&prop.name, ty, val);
                        }
                        PlyPropertyKind::List { count_type, item_type } => {
                            let cnt_tok = toks.next().ok_or_else(|| format!("文本 PLY 顶点列表 `{}` 缺少长度", prop.name))?;
                            let cnt = parse_ascii_count(cnt_tok, count_type)?;
                            for _ in 0..cnt {
                                let it = toks.next().ok_or_else(|| format!("文本 PLY 顶点列表 `{}` 数据不足", prop.name))?;
                                let _ = parse_ascii_scalar(it, item_type)?;
                            }
                        }
                    }
                }
                if vb.has_nx && vb.has_ny && vb.has_nz {
                    has_normals = true;
                }
                vertices.push(Vertex3D::new(vb.pos, vb.norm, vb.uv).with_color(vb.color));
            }
        } else if elem.name == "face" {
            indices.reserve(cap.saturating_mul(3).min(3 << 20));
            for _ in 0..elem.count {
                let line = next_non_empty_line("face")?;
                let mut toks = line.split_whitespace();
                for prop in &elem.properties {
                    match prop.kind {
                        PlyPropertyKind::Scalar(ty) => {
                            let tok = toks.next().ok_or_else(|| format!("文本 PLY 面缺少属性 `{}`", prop.name))?;
                            let _ = parse_ascii_scalar(tok, ty)?;
                        }
                        PlyPropertyKind::List { count_type, item_type } => {
                            let cnt_tok = toks.next().ok_or_else(|| format!("文本 PLY 面列表 `{}` 缺少长度", prop.name))?;
                            let cnt = parse_ascii_count(cnt_tok, count_type)?;
                            if is_face_index_prop(&prop.name) {
                                poly_idx_buf.clear();
                                poly_pos_buf.clear();
                                for _ in 0..cnt {
                                    let it = toks.next().ok_or_else(|| "文本 PLY 面索引数量不足".to_owned())?;
                                    let idx = parse_ascii_index(it, item_type, vertices.len())?;
                                    poly_idx_buf.push(idx);
                                    poly_pos_buf.push(vertices[idx as usize].position);
                                }
                                if poly_idx_buf.len() >= 3 {
                                    tri_scratch.clear();
                                    triangulate_polygon(&poly_pos_buf, &poly_idx_buf, &mut tri_scratch);
                                    indices.extend_from_slice(&tri_scratch);
                                }
                            } else {
                                for _ in 0..cnt {
                                    let it = toks.next().ok_or_else(|| format!("文本 PLY 面列表 `{}` 数据不足", prop.name))?;
                                    let _ = parse_ascii_scalar(it, item_type)?;
                                }
                            }
                        }
                    }
                }
            }
        } else {
            // 未知元素：逐条跳过
            for _ in 0..elem.count {
                let line = next_non_empty_line(&elem.name)?;
                let mut toks = line.split_whitespace();
                for prop in &elem.properties {
                    match prop.kind {
                        PlyPropertyKind::Scalar(ty) => {
                            let tok = toks.next().ok_or_else(|| format!("文本 PLY `{}` 缺少属性 `{}`", elem.name, prop.name))?;
                            let _ = parse_ascii_scalar(tok, ty)?;
                        }
                        PlyPropertyKind::List { count_type, item_type } => {
                            let cnt_tok = toks.next().ok_or_else(|| format!("文本 PLY `{}` 列表缺少长度", elem.name))?;
                            let cnt = parse_ascii_count(cnt_tok, count_type)?;
                            for _ in 0..cnt {
                                let it = toks.next().ok_or_else(|| format!("文本 PLY `{}` 列表数据不足", elem.name))?;
                                let _ = parse_ascii_scalar(it, item_type)?;
                            }
                        }
                    }
                }
            }
        }
    }

    finish_ply_mesh(vertices, indices, has_normals)
}

fn parse_ply_binary(body: &[u8], elements: &[PlyElement], big_endian: bool) -> Result<MeshData, String> {
    let mut cursor = 0usize;
    let mut vertices: Vec<Vertex3D> = Vec::new();
    let mut indices: Vec<u32> = Vec::new();
    let mut has_normals = false;
    let mut poly_idx_buf: Vec<u32> = Vec::new();
    let mut poly_pos_buf: Vec<[f32; 3]> = Vec::new();
    let mut tri_scratch: Vec<u32> = Vec::new();

    for elem in elements {
        let min_rec_bytes: usize = elem
            .properties
            .iter()
            .map(|p| match p.kind {
                PlyPropertyKind::Scalar(t) => t.byte_size(),
                PlyPropertyKind::List { count_type, .. } => count_type.byte_size(),
            })
            .sum();
        let remaining = body.len().saturating_sub(cursor);
        let max_records = remaining.checked_div(min_rec_bytes).unwrap_or(0);
        if elem.count > 0 && (min_rec_bytes == 0 || elem.count > max_records) {
            return Err(format!("二进制 PLY 截断：`{}` 声明 {} 条记录，超出剩余 {} 字节", elem.name, elem.count, remaining));
        }

        let cap = elem.count.min(max_records).min(1 << 20);
        if elem.name == "vertex" {
            vertices.reserve(cap);
            for _ in 0..elem.count {
                let mut vb = VertexBuilder::new();
                for prop in &elem.properties {
                    match prop.kind {
                        PlyPropertyKind::Scalar(ty) => {
                            let val = read_bin_scalar(body, &mut cursor, ty, big_endian)?;
                            vb.apply_scalar(&prop.name, ty, val);
                        }
                        PlyPropertyKind::List { count_type, item_type } => {
                            let cnt = read_bin_count(body, &mut cursor, count_type, big_endian)?;
                            skip_bin_items(body, &mut cursor, cnt, item_type)?;
                        }
                    }
                }
                if vb.has_nx && vb.has_ny && vb.has_nz {
                    has_normals = true;
                }
                vertices.push(Vertex3D::new(vb.pos, vb.norm, vb.uv).with_color(vb.color));
            }
        } else if elem.name == "face" {
            indices.reserve(cap.saturating_mul(3).min(3 << 20));
            for _ in 0..elem.count {
                for prop in &elem.properties {
                    match prop.kind {
                        PlyPropertyKind::Scalar(ty) => {
                            let _ = read_bin_scalar(body, &mut cursor, ty, big_endian)?;
                        }
                        PlyPropertyKind::List { count_type, item_type } => {
                            let cnt = read_bin_count(body, &mut cursor, count_type, big_endian)?;
                            let need = cnt.checked_mul(item_type.byte_size()).ok_or_else(|| "PLY 列表字节数溢出".to_owned())?;
                            if body.len().saturating_sub(cursor) < need {
                                return Err("二进制 PLY 面列表越界".to_owned());
                            }
                            if is_face_index_prop(&prop.name) {
                                poly_idx_buf.clear();
                                poly_pos_buf.clear();
                                for _ in 0..cnt {
                                    let idx = read_bin_index(body, &mut cursor, item_type, big_endian, vertices.len())?;
                                    poly_idx_buf.push(idx);
                                    poly_pos_buf.push(vertices[idx as usize].position);
                                }
                                if poly_idx_buf.len() >= 3 {
                                    tri_scratch.clear();
                                    triangulate_polygon(&poly_pos_buf, &poly_idx_buf, &mut tri_scratch);
                                    indices.extend_from_slice(&tri_scratch);
                                }
                            } else {
                                cursor += need;
                            }
                        }
                    }
                }
            }
        } else {
            for _ in 0..elem.count {
                for prop in &elem.properties {
                    match prop.kind {
                        PlyPropertyKind::Scalar(ty) => {
                            let _ = read_bin_scalar(body, &mut cursor, ty, big_endian)?;
                        }
                        PlyPropertyKind::List { count_type, item_type } => {
                            let cnt = read_bin_count(body, &mut cursor, count_type, big_endian)?;
                            skip_bin_items(body, &mut cursor, cnt, item_type)?;
                        }
                    }
                }
            }
        }
    }

    finish_ply_mesh(vertices, indices, has_normals)
}

fn finish_ply_mesh(vertices: Vec<Vertex3D>, indices: Vec<u32>, has_normals: bool) -> Result<MeshData, String> {
    if vertices.is_empty() {
        return Err("PLY 文件不含任何顶点".to_owned());
    }
    let mut mesh = MeshData::new(vertices, indices);
    if !has_normals && !mesh.indices.is_empty() {
        mesh.recompute_normals_and_tangents();
    }
    Ok(mesh)
}

fn parse_ascii_scalar(tok: &str, ty: PlyScalarType) -> Result<f64, String> {
    match ty {
        PlyScalarType::F32 => parse_finite_f32(tok, "PLY 浮点属性").map(f64::from),
        PlyScalarType::F64 => {
            let v: f64 = tok.parse().map_err(|_| format!("PLY 无效浮点数 `{tok}`"))?;
            if !v.is_finite() {
                return Err(format!("PLY 含非有限浮点数 `{tok}`"));
            }
            Ok(v)
        }
        PlyScalarType::I8 | PlyScalarType::I16 | PlyScalarType::I32 => {
            let v: i64 = tok.parse().map_err(|_| format!("PLY 无效整数 `{tok}`"))?;
            Ok(v as f64)
        }
        PlyScalarType::U8 | PlyScalarType::U16 | PlyScalarType::U32 => {
            let v: u64 = tok.parse().map_err(|_| format!("PLY 无效无符号整数 `{tok}`"))?;
            Ok(v as f64)
        }
    }
}

fn parse_ascii_count(tok: &str, ty: PlyScalarType) -> Result<usize, String> {
    if ty.is_float() {
        return Err("PLY 列表长度不能为浮点类型".to_owned());
    }
    let v: i64 = tok.parse().map_err(|_| format!("PLY 无效列表长度 `{tok}`"))?;
    if v < 0 {
        return Err(format!("PLY 列表长度不能为负：{v}"));
    }
    usize::try_from(v).map_err(|_| "PLY 列表长度超出范围".to_owned())
}

fn parse_ascii_index(tok: &str, ty: PlyScalarType, vertex_count: usize) -> Result<u32, String> {
    if ty.is_float() {
        return Err("PLY 顶点索引不能为浮点类型".to_owned());
    }
    let v: i64 = tok.parse().map_err(|_| format!("PLY 无效顶点索引 `{tok}`"))?;
    if v < 0 || (v as usize) >= vertex_count {
        return Err(format!("PLY 顶点索引 {v} 越界（顶点数 {vertex_count}）"));
    }
    Ok(v as u32)
}

fn read_bytes<'a>(data: &'a [u8], cursor: &mut usize, len: usize) -> Result<&'a [u8], String> {
    let end = cursor.checked_add(len).ok_or_else(|| "PLY 字节偏移溢出".to_owned())?;
    if end > data.len() {
        return Err("二进制 PLY 数据截断".to_owned());
    }
    let slice = &data[*cursor..end];
    *cursor = end;
    Ok(slice)
}

fn read_bin_scalar(data: &[u8], cursor: &mut usize, ty: PlyScalarType, be: bool) -> Result<f64, String> {
    let b = read_bytes(data, cursor, ty.byte_size())?;
    let val = match ty {
        PlyScalarType::I8 => f64::from(b[0] as i8),
        PlyScalarType::U8 => f64::from(b[0]),
        PlyScalarType::I16 => f64::from(if be { i16::from_be_bytes([b[0], b[1]]) } else { i16::from_le_bytes([b[0], b[1]]) }),
        PlyScalarType::U16 => f64::from(if be { u16::from_be_bytes([b[0], b[1]]) } else { u16::from_le_bytes([b[0], b[1]]) }),
        PlyScalarType::I32 => f64::from(if be { i32::from_be_bytes([b[0], b[1], b[2], b[3]]) } else { i32::from_le_bytes([b[0], b[1], b[2], b[3]]) }),
        PlyScalarType::U32 => f64::from(if be { u32::from_be_bytes([b[0], b[1], b[2], b[3]]) } else { u32::from_le_bytes([b[0], b[1], b[2], b[3]]) }),
        PlyScalarType::F32 => {
            let v = if be { f32::from_be_bytes([b[0], b[1], b[2], b[3]]) } else { f32::from_le_bytes([b[0], b[1], b[2], b[3]]) };
            if !v.is_finite() {
                return Err("二进制 PLY 含非有限 f32".to_owned());
            }
            f64::from(v)
        }
        PlyScalarType::F64 => {
            let arr = [b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]];
            let v = if be { f64::from_be_bytes(arr) } else { f64::from_le_bytes(arr) };
            if !v.is_finite() {
                return Err("二进制 PLY 含非有限 f64".to_owned());
            }
            v
        }
    };
    Ok(val)
}

fn read_bin_int(data: &[u8], cursor: &mut usize, ty: PlyScalarType, be: bool) -> Result<i64, String> {
    let b = read_bytes(data, cursor, ty.byte_size())?;
    match ty {
        PlyScalarType::I8 => Ok(i64::from(b[0] as i8)),
        PlyScalarType::U8 => Ok(i64::from(b[0])),
        PlyScalarType::I16 => Ok(i64::from(if be { i16::from_be_bytes([b[0], b[1]]) } else { i16::from_le_bytes([b[0], b[1]]) })),
        PlyScalarType::U16 => Ok(i64::from(if be { u16::from_be_bytes([b[0], b[1]]) } else { u16::from_le_bytes([b[0], b[1]]) })),
        PlyScalarType::I32 => Ok(i64::from(if be { i32::from_be_bytes([b[0], b[1], b[2], b[3]]) } else { i32::from_le_bytes([b[0], b[1], b[2], b[3]]) })),
        PlyScalarType::U32 => Ok(i64::from(if be { u32::from_be_bytes([b[0], b[1], b[2], b[3]]) } else { u32::from_le_bytes([b[0], b[1], b[2], b[3]]) })),
        PlyScalarType::F32 | PlyScalarType::F64 => Err("PLY 整型字段不允许为浮点类型".to_owned()),
    }
}

fn read_bin_count(data: &[u8], cursor: &mut usize, ty: PlyScalarType, be: bool) -> Result<usize, String> {
    let v = read_bin_int(data, cursor, ty, be)?;
    if v < 0 {
        return Err(format!("二进制 PLY 列表长度不能为负：{v}"));
    }
    usize::try_from(v).map_err(|_| "二进制 PLY 列表长度超出范围".to_owned())
}

fn read_bin_index(data: &[u8], cursor: &mut usize, ty: PlyScalarType, be: bool, vertex_count: usize) -> Result<u32, String> {
    let v = read_bin_int(data, cursor, ty, be)?;
    if v < 0 || (v as usize) >= vertex_count {
        return Err(format!("二进制 PLY 顶点索引 {v} 越界（顶点数 {vertex_count}）"));
    }
    Ok(v as u32)
}

fn skip_bin_items(data: &[u8], cursor: &mut usize, cnt: usize, item_type: PlyScalarType) -> Result<(), String> {
    let need = cnt.checked_mul(item_type.byte_size()).ok_or_else(|| "PLY 跳过列表字节数溢出".to_owned())?;
    let end = cursor.checked_add(need).ok_or_else(|| "PLY 偏移溢出".to_owned())?;
    if end > data.len() {
        return Err("二进制 PLY 未知列表属性截断".to_owned());
    }
    *cursor = end;
    Ok(())
}

/// 将场景（或指定节点子树）导出为 PLY（文本或二进制小端，带法线、贴图坐标与顶点颜色）
pub fn export_ply(scene: &Scene3D, subtree: Option<NodeId>, format: PlyFormat) -> Result<Vec<u8>, String> {
    let items = collect_export_meshes(scene, subtree)?;
    let mut vertices: Vec<Vertex3D> = Vec::new();
    let mut indices: Vec<u32> = Vec::new();
    for item in &items {
        let base = vertices.len() as u32;
        vertices.extend_from_slice(&item.mesh.vertices);
        for &idx in &item.mesh.indices {
            indices.push(base + idx);
        }
    }
    Ok(encode_ply(&vertices, &indices, format))
}

/// 将单个 [`MeshData`] 导出为 PLY 字节流（带顶点颜色）
pub fn mesh_to_ply(mesh: &MeshData, format: PlyFormat) -> Vec<u8> {
    encode_ply(&mesh.vertices, &mesh.indices, format)
}

fn color_to_u8(c: f32) -> u8 {
    let v = if c.is_finite() { c.clamp(0.0, 1.0) } else { 1.0 };
    (v * 255.0).round() as u8
}

fn encode_ply(vertices: &[Vertex3D], indices: &[u32], format: PlyFormat) -> Vec<u8> {
    let face_count = indices.len() / 3;
    let fmt_line = match format {
        PlyFormat::Ascii => "format ascii 1.0",
        PlyFormat::BinaryLittleEndian => "format binary_little_endian 1.0",
    };
    let header = format!(
        "ply\n{fmt_line}\ncomment Aureole PLY\nelement vertex {}\n\
         property float x\nproperty float y\nproperty float z\n\
         property float nx\nproperty float ny\nproperty float nz\n\
         property float s\nproperty float t\n\
         property uchar red\nproperty uchar green\nproperty uchar blue\nproperty uchar alpha\n\
         element face {face_count}\n\
         property list uchar uint vertex_indices\n\
         end_header\n",
        vertices.len()
    );

    match format {
        PlyFormat::Ascii => {
            let mut out = String::with_capacity(header.len() + vertices.len() * 64 + face_count * 24);
            out.push_str(&header);
            for v in vertices {
                let _ = writeln!(
                    out,
                    "{} {} {} {} {} {} {} {} {} {} {} {}",
                    v.position[0],
                    v.position[1],
                    v.position[2],
                    v.normal[0],
                    v.normal[1],
                    v.normal[2],
                    v.uv[0],
                    v.uv[1],
                    color_to_u8(v.color[0]),
                    color_to_u8(v.color[1]),
                    color_to_u8(v.color[2]),
                    color_to_u8(v.color[3]),
                );
            }
            for tri in indices.as_chunks::<3>().0 {
                let _ = writeln!(out, "3 {} {} {}", tri[0], tri[1], tri[2]);
            }
            out.into_bytes()
        }
        PlyFormat::BinaryLittleEndian => {
            let mut out = Vec::with_capacity(header.len() + vertices.len() * 36 + face_count * 13);
            out.extend_from_slice(header.as_bytes());
            for v in vertices {
                for f in [v.position[0], v.position[1], v.position[2], v.normal[0], v.normal[1], v.normal[2], v.uv[0], v.uv[1]] {
                    let s = if f.is_finite() { f } else { 0.0 };
                    out.extend_from_slice(&s.to_le_bytes());
                }
                out.push(color_to_u8(v.color[0]));
                out.push(color_to_u8(v.color[1]));
                out.push(color_to_u8(v.color[2]));
                out.push(color_to_u8(v.color[3]));
            }
            for tri in indices.as_chunks::<3>().0 {
                out.push(3u8);
                out.extend_from_slice(&tri[0].to_le_bytes());
                out.extend_from_slice(&tri[1].to_le_bytes());
                out.extend_from_slice(&tri[2].to_le_bytes());
            }
            out
        }
    }
}
