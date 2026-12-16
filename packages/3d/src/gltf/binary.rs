//! glTF 2.0 二进制访问器读取、URI/Base64 解码与仿射矩阵分解辅助。
//! 由 `gltf` 拆出，隔离底层字节解析与边界检查逻辑。

use std::path::Path;

use crate::math::{Mat4, Quat, Transform3D, Vec3};

pub(super) struct BufferViewDef {
    pub(super) buffer: usize,
    pub(super) byte_offset: usize,
    pub(super) byte_length: usize,
    pub(super) byte_stride: Option<usize>,
}

pub(super) struct AccessorDef {
    pub(super) buffer_view: Option<usize>,
    pub(super) byte_offset: usize,
    pub(super) component_type: u32,
    pub(super) normalized: bool,
    pub(super) count: usize,
    pub(super) kind: String,
}

fn component_size(ct: u32) -> usize {
    match ct {
        5120 | 5121 => 1,
        5122 | 5123 => 2,
        5125 | 5126 => 4,
        _ => 4,
    }
}

fn type_components(kind: &str) -> usize {
    match kind {
        "SCALAR" => 1,
        "VEC2" => 2,
        "VEC3" => 3,
        "VEC4" => 4,
        "MAT2" => 4,
        "MAT3" => 9,
        "MAT4" => 16,
        _ => 1,
    }
}

/// 预留多少个：文件里写的个数不可信（写成 10¹⁴ 时照着预留会直接中止进程），最多按这段数据实际装得下的个数
fn capacity_for(acc: &AccessorDef, slice: &[u8], stride: usize) -> usize {
    acc.count.min(slice.len() / stride.max(1) + 1)
}

fn accessor_slice<'a>(
    accessors: &'a [AccessorDef],
    views: &'a [BufferViewDef],
    buffers: &'a [Vec<u8>],
    idx: usize,
) -> Result<(&'a AccessorDef, &'a [u8], usize), String> {
    let acc = accessors.get(idx).ok_or_else(|| format!("越界的 accessor 下标：{idx}"))?;
    let bvi = acc.buffer_view.ok_or_else(|| format!("accessor {idx} 缺少 bufferView"))?;
    let bv = views.get(bvi).ok_or_else(|| format!("越界的 bufferView 下标：{bvi}"))?;
    let buf = buffers.get(bv.buffer).ok_or_else(|| format!("越界的 buffer 下标：{}", bv.buffer))?;
    let start = bv.byte_offset.saturating_add(acc.byte_offset);
    let end = bv.byte_offset.saturating_add(bv.byte_length).min(buf.len());
    if start > end {
        return Err(format!("accessor {idx} 字节范围越界"));
    }
    let elem_bytes = component_size(acc.component_type) * type_components(&acc.kind);
    let stride = bv.byte_stride.unwrap_or(elem_bytes).max(elem_bytes);
    Ok((acc, &buf[start..end], stride))
}

#[inline]
fn read_component_f32(data: &[u8], offset: usize, component_type: u32, normalized: bool) -> f32 {
    match component_type {
        5126 => f32::from_le_bytes([data[offset], data[offset + 1], data[offset + 2], data[offset + 3]]),
        5121 => {
            let v = f32::from(data[offset]);
            if normalized { v / 255.0 } else { v }
        }
        5120 => {
            let v = f32::from(data[offset] as i8);
            if normalized { (v / 127.0).max(-1.0) } else { v }
        }
        5123 => {
            let v = f32::from(u16::from_le_bytes([data[offset], data[offset + 1]]));
            if normalized { v / 65535.0 } else { v }
        }
        5122 => {
            let v = f32::from(i16::from_le_bytes([data[offset], data[offset + 1]]));
            if normalized { (v / 32767.0).max(-1.0) } else { v }
        }
        5125 => read_u32_le(data, offset) as f32,
        _ => 0.0,
    }
}

#[inline]
fn read_component_u32(data: &[u8], offset: usize, component_type: u32) -> u32 {
    match component_type {
        5121 => u32::from(data[offset]),
        5123 => u32::from(u16::from_le_bytes([data[offset], data[offset + 1]])),
        5125 => read_u32_le(data, offset),
        _ => 0,
    }
}

pub(super) fn read_f32_scalar_accessor(accessors: &[AccessorDef], views: &[BufferViewDef], buffers: &[Vec<u8>], idx: usize) -> Result<Vec<f32>, String> {
    let (acc, slice, stride) = accessor_slice(accessors, views, buffers, idx)?;
    let csize = component_size(acc.component_type);
    let mut out = Vec::with_capacity(capacity_for(acc, slice, stride));
    for i in 0..acc.count {
        let Some(base) = i.checked_mul(stride) else { break };
        if base.checked_add(csize).is_none_or(|end| end > slice.len()) {
            break;
        }
        out.push(read_component_f32(slice, base, acc.component_type, acc.normalized));
    }
    Ok(out)
}

pub(super) fn read_vec2_accessor(accessors: &[AccessorDef], views: &[BufferViewDef], buffers: &[Vec<u8>], idx: usize) -> Result<Vec<[f32; 2]>, String> {
    let (acc, slice, stride) = accessor_slice(accessors, views, buffers, idx)?;
    let csize = component_size(acc.component_type);
    let mut out = Vec::with_capacity(capacity_for(acc, slice, stride));
    for i in 0..acc.count {
        let Some(base) = i.checked_mul(stride) else { break };
        if base.checked_add(csize * 2).is_none_or(|end| end > slice.len()) {
            break;
        }
        out.push([
            read_component_f32(slice, base, acc.component_type, acc.normalized),
            read_component_f32(slice, base + csize, acc.component_type, acc.normalized),
        ]);
    }
    Ok(out)
}

pub(super) fn read_vec3_accessor(accessors: &[AccessorDef], views: &[BufferViewDef], buffers: &[Vec<u8>], idx: usize) -> Result<Vec<[f32; 3]>, String> {
    let (acc, slice, stride) = accessor_slice(accessors, views, buffers, idx)?;
    let csize = component_size(acc.component_type);
    let mut out = Vec::with_capacity(capacity_for(acc, slice, stride));
    for i in 0..acc.count {
        let Some(base) = i.checked_mul(stride) else { break };
        if base.checked_add(csize * 3).is_none_or(|end| end > slice.len()) {
            break;
        }
        out.push([
            read_component_f32(slice, base, acc.component_type, acc.normalized),
            read_component_f32(slice, base + csize, acc.component_type, acc.normalized),
            read_component_f32(slice, base + csize * 2, acc.component_type, acc.normalized),
        ]);
    }
    Ok(out)
}

pub(super) fn read_vec4_accessor(accessors: &[AccessorDef], views: &[BufferViewDef], buffers: &[Vec<u8>], idx: usize) -> Result<Vec<[f32; 4]>, String> {
    let (acc, slice, stride) = accessor_slice(accessors, views, buffers, idx)?;
    let csize = component_size(acc.component_type);
    let mut out = Vec::with_capacity(capacity_for(acc, slice, stride));
    for i in 0..acc.count {
        let Some(base) = i.checked_mul(stride) else { break };
        if base.checked_add(csize * 4).is_none_or(|end| end > slice.len()) {
            break;
        }
        out.push([
            read_component_f32(slice, base, acc.component_type, acc.normalized),
            read_component_f32(slice, base + csize, acc.component_type, acc.normalized),
            read_component_f32(slice, base + csize * 2, acc.component_type, acc.normalized),
            read_component_f32(slice, base + csize * 3, acc.component_type, acc.normalized),
        ]);
    }
    Ok(out)
}

pub(super) fn read_color_accessor(accessors: &[AccessorDef], views: &[BufferViewDef], buffers: &[Vec<u8>], idx: usize) -> Result<Vec<[f32; 4]>, String> {
    let (acc, slice, stride) = accessor_slice(accessors, views, buffers, idx)?;
    let comps = type_components(&acc.kind);
    let csize = component_size(acc.component_type);
    let norm = acc.normalized || acc.component_type != 5126;
    let mut out = Vec::with_capacity(capacity_for(acc, slice, stride));
    for i in 0..acc.count {
        let Some(base) = i.checked_mul(stride) else { break };
        if base.checked_add(csize * comps).is_none_or(|end| end > slice.len()) {
            break;
        }
        let r = read_component_f32(slice, base, acc.component_type, norm);
        let g = if comps >= 2 { read_component_f32(slice, base + csize, acc.component_type, norm) } else { r };
        let b = if comps >= 3 { read_component_f32(slice, base + csize * 2, acc.component_type, norm) } else { r };
        let a = if comps >= 4 { read_component_f32(slice, base + csize * 3, acc.component_type, norm) } else { 1.0 };
        out.push([r, g, b, a]);
    }
    Ok(out)
}

pub(super) fn read_indices_accessor(accessors: &[AccessorDef], views: &[BufferViewDef], buffers: &[Vec<u8>], idx: usize) -> Result<Vec<u32>, String> {
    let (acc, slice, stride) = accessor_slice(accessors, views, buffers, idx)?;
    let csize = component_size(acc.component_type);
    let mut out = Vec::with_capacity(capacity_for(acc, slice, stride));
    for i in 0..acc.count {
        let Some(base) = i.checked_mul(stride) else { break };
        if base.checked_add(csize).is_none_or(|end| end > slice.len()) {
            break;
        }
        out.push(read_component_u32(slice, base, acc.component_type));
    }
    Ok(out)
}

pub(super) fn read_joints_accessor(accessors: &[AccessorDef], views: &[BufferViewDef], buffers: &[Vec<u8>], idx: usize) -> Result<Vec<[u16; 4]>, String> {
    let (acc, slice, stride) = accessor_slice(accessors, views, buffers, idx)?;
    let csize = component_size(acc.component_type);
    let mut out = Vec::with_capacity(capacity_for(acc, slice, stride));
    for i in 0..acc.count {
        let Some(base) = i.checked_mul(stride) else { break };
        if base.checked_add(csize * 4).is_none_or(|end| end > slice.len()) {
            break;
        }
        out.push([
            read_component_u32(slice, base, acc.component_type) as u16,
            read_component_u32(slice, base + csize, acc.component_type) as u16,
            read_component_u32(slice, base + csize * 2, acc.component_type) as u16,
            read_component_u32(slice, base + csize * 3, acc.component_type) as u16,
        ]);
    }
    Ok(out)
}

pub(super) fn read_mat4_accessor(accessors: &[AccessorDef], views: &[BufferViewDef], buffers: &[Vec<u8>], idx: usize) -> Result<Vec<Mat4>, String> {
    let (acc, slice, stride) = accessor_slice(accessors, views, buffers, idx)?;
    let mut out = Vec::with_capacity(capacity_for(acc, slice, stride));
    for i in 0..acc.count {
        let Some(base) = i.checked_mul(stride) else { break };
        if base.checked_add(64).is_none_or(|end| end > slice.len()) {
            break;
        }
        let mut cols = [[0.0_f32; 4]; 4];
        for (c, col) in cols.iter_mut().enumerate() {
            for (r, cell) in col.iter_mut().enumerate() {
                *cell = read_component_f32(slice, base + (c * 4 + r) * 4, acc.component_type, false);
            }
        }
        out.push(Mat4::from_cols(cols));
    }
    Ok(out)
}

pub(super) fn load_uri_bytes(uri: &str, base_dir: Option<&Path>) -> Result<Vec<u8>, String> {
    if let Some(rest) = uri.strip_prefix("data:") {
        let comma = rest.find(',').ok_or_else(|| "无效的 data URI".to_owned())?;
        let payload = &rest[comma + 1..];
        decode_base64(payload)
    } else if let Some(dir) = base_dir {
        let decoded = percent_decode(uri);
        std::fs::read(dir.join(decoded)).map_err(|e| format!("读取外部资源 `{uri}` 失败：{e}"))
    } else {
        Err(format!("缺少基路径，无法解析外部资源 `{uri}`"))
    }
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

pub(super) fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn decode_base64(input: &str) -> Result<Vec<u8>, String> {
    let mut out = Vec::with_capacity((input.len() * 3) / 4);
    let mut buf = 0u32;
    let mut bits = 0u32;
    for b in input.bytes() {
        let val = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            b'=' | b'\r' | b'\n' | b' ' | b'\t' => continue,
            _ => return Err("Base64 包含非法字符".to_owned()),
        };
        buf = (buf << 6) | u32::from(val);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(((buf >> bits) & 0xff) as u8);
        }
    }
    Ok(out)
}

#[inline]
pub(super) fn read_u32_le(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes([bytes[offset], bytes[offset + 1], bytes[offset + 2], bytes[offset + 3]])
}

/// 将任意仿射 4×4 矩阵分解为 `Transform3D`（平移 + 四元数旋转 + 缩放）
pub(super) fn decompose_mat4(m: Mat4) -> Transform3D {
    let translation = Vec3::new(m.cols[3][0], m.cols[3][1], m.cols[3][2]);
    let c0 = Vec3::new(m.cols[0][0], m.cols[0][1], m.cols[0][2]);
    let c1 = Vec3::new(m.cols[1][0], m.cols[1][1], m.cols[1][2]);
    let c2 = Vec3::new(m.cols[2][0], m.cols[2][1], m.cols[2][2]);

    let mut sx = c0.length();
    let sy = c1.length();
    let sz = c2.length();
    if c0.cross(c1).dot(c2) < 0.0 {
        sx = -sx;
    }
    let scale = Vec3::new(sx, sy, sz);
    let r0 = if sx.abs() > 1e-6 { c0 / sx } else { Vec3::X };
    let r1 = if sy.abs() > 1e-6 { c1 / sy } else { Vec3::Y };
    let r2 = if sz.abs() > 1e-6 { c2 / sz } else { Vec3::Z };
    let rotation = quat_from_basis(r0, r1, r2);
    Transform3D { translation, rotation, scale }
}

pub(super) fn quat_from_basis(c0: Vec3, c1: Vec3, c2: Vec3) -> Quat {
    let trace = c0.x + c1.y + c2.z;
    let q = if trace > 0.0 {
        let s = (trace + 1.0).sqrt() * 2.0;
        Quat::from_xyzw((c1.z - c2.y) / s, (c2.x - c0.z) / s, (c0.y - c1.x) / s, 0.25 * s)
    } else if c0.x > c1.y && c0.x > c2.z {
        let s = (1.0 + c0.x - c1.y - c2.z).sqrt() * 2.0;
        Quat::from_xyzw(0.25 * s, (c1.x + c0.y) / s, (c2.x + c0.z) / s, (c1.z - c2.y) / s)
    } else if c1.y > c2.z {
        let s = (1.0 + c1.y - c0.x - c2.z).sqrt() * 2.0;
        Quat::from_xyzw((c1.x + c0.y) / s, 0.25 * s, (c2.y + c1.z) / s, (c2.x - c0.z) / s)
    } else {
        let s = (1.0 + c2.z - c0.x - c1.y).sqrt() * 2.0;
        Quat::from_xyzw((c2.x + c0.z) / s, (c2.y + c1.z) / s, 0.25 * s, (c0.y - c1.x) / s)
    };
    q.normalize()
}
