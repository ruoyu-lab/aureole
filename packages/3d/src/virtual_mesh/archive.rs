//! 目录在前，随后每页一段独立校验的紧凑局部索引。打开时只读取目录与根。
//! 文件整数与浮点均为小端，加载器只在读取字节时锁住可定位的数据源。
use super::*;
use crate::{Vec3, Vertex3D};
use std::io::{Read, Seek, SeekFrom, Write};
use std::sync::Mutex;

const MAGIC: &[u8; 8] = b"AURMESH2";
const ENTRY: u64 = 56;
const INVALID: &str = "虚拟网格目录、索引或顶点无效";

fn checksum(bytes: &[u8]) -> u32 {
    bytes
        .iter()
        .fold(2166136261u32, |h, &b| (h ^ u32::from(b)).wrapping_mul(16777619))
}

fn put(out: &mut Vec<u8>, word: u32) {
    out.extend_from_slice(&word.to_le_bytes());
}
fn take<const N: usize>(data: &mut &[u8]) -> Result<[u8; N], String> {
    let (bytes, tail) = data.split_first_chunk::<N>().ok_or(INVALID)?;
    *data = tail;
    Ok(*bytes)
}
fn word(data: &mut &[u8]) -> Result<u32, String> {
    Ok(u32::from_le_bytes(take(data)?))
}
fn floats<const N: usize>(input: &mut &[u8]) -> Result<[f32; N], String> {
    let mut out = [0.; N];
    for f in &mut out {
        *f = f32::from_bits(word(input)?);
        if !f.is_finite() {
            return Err(INVALID.into());
        }
    }
    Ok(out)
}

fn encode(p: &MeshletPage) -> Vec<u8> {
    let mut out = Vec::new();
    for (&id, v) in p.source_vertices.iter().zip(&p.mesh.vertices) {
        put(&mut out, id);
        for f in v
            .position
            .into_iter()
            .chain(v.normal)
            .chain(v.tangent)
            .chain(v.uv)
            .chain(v.color)
        {
            put(&mut out, f.to_bits());
        }
    }
    for g in p.meshlets.iter() {
        out.push((g.vertices.len() - 1) as u8);
        out.push((g.triangles.len() - 1) as u8);
        for &v in &g.vertices {
            put(&mut out, v);
        }
        out.extend_from_slice(g.triangles.as_flattened());
    }
    out
}

fn decode(info: GeometryPage, mut src: &[u8]) -> Result<Arc<MeshletPage>, String> {
    let mut vertices = Vec::with_capacity(info.vertices as usize);
    let mut source_vertices = Vec::with_capacity(info.vertices as usize);
    for _ in 0..info.vertices {
        source_vertices.push(word(&mut src)?);
        let v = Vertex3D {
            position: floats(&mut src)?,
            normal: floats(&mut src)?,
            tangent: floats(&mut src)?,
            uv: floats(&mut src)?,
            color: floats(&mut src)?,
        };
        let p = Vec3::from(v.position);
        if !info.bounds.intersects(Aabb::new(p, p)) {
            return Err(INVALID.into());
        }
        vertices.push(v);
    }
    let mut indices = Vec::new();
    let mut groups = Vec::new();
    for _ in 0..info.meshlets {
        let [nv, nt] = take(&mut src)?;
        let mut g = Meshlet {
            first_index: indices.len() as u32,
            bounds: Aabb::EMPTY,
            vertices: Vec::new(),
            triangles: Vec::new(),
        };
        for _ in 0..=nv {
            let v = word(&mut src)?;
            let vertex = vertices.get(v as usize).ok_or(INVALID)?;
            g.bounds.include(vertex.position.into());
            g.vertices.push(v);
        }
        for _ in 0..=nt {
            let face = take::<3>(&mut src)?;
            for slot in face {
                indices.push(*g.vertices.get(slot as usize).ok_or(INVALID)?);
            }
            g.triangles.push(face);
        }
        groups.push(g);
    }
    if !src.is_empty() || indices.len() != info.triangles as usize * 3 {
        return Err(INVALID.into());
    }
    let mesh = MeshData {
        vertices,
        indices,
        bounds: info.bounds,
        dynamic: false,
        skin_weights: None,
        morph_targets: Vec::new(),
        custom: Vec::new(),
    };
    Ok(Arc::new(MeshletPage {
        source_vertices: source_vertices.into(),
        mesh: Arc::new(mesh),
        meshlets: groups.into(),
    }))
}

impl VirtualMesh {
    /// 保存可按页定位的资产。适合离线导入，写入时只暂存单页。
    pub fn write_to(&self, mut out: impl Write + Seek) -> Result<(), String> {
        let io = |e: std::io::Error| e.to_string();
        let start = out.stream_position().map_err(io)?;
        out.write_all(MAGIC).map_err(io)?;
        out.write_all(&(self.pages().len() as u32).to_le_bytes()).map_err(io)?;
        out.seek(SeekFrom::Current((4 + ENTRY * self.pages().len() as u64) as i64))
            .map_err(io)?;
        let mut table = Vec::new();
        for (i, info) in self.pages().iter().enumerate() {
            let page = self.read_page(i as u32)?;
            let bytes = encode(&page);
            for f in info
                .bounds
                .min
                .to_array()
                .into_iter()
                .chain(info.bounds.max.to_array())
                .chain([info.error])
            {
                put(&mut table, f.to_bits());
            }
            let [a, b] = info.children.unwrap_or([0; 2]);
            for x in [
                a,
                b,
                info.triangles,
                info.vertices,
                info.meshlets,
                bytes.len() as u32,
                checksum(&bytes),
            ] {
                put(&mut table, x);
            }
            out.write_all(&bytes).map_err(io)?;
        }
        let end = out.stream_position().map_err(io)?;
        out.seek(SeekFrom::Start(start + 12)).map_err(io)?;
        out.write_all(&checksum(&table).to_le_bytes()).map_err(io)?;
        out.write_all(&table).map_err(io)?;
        out.seek(SeekFrom::Start(end)).map_err(io)?;
        Ok(())
    }

    /// 打开磁盘资产，细节页由视口按需读取。
    pub fn open(path: impl AsRef<std::path::Path>) -> Result<Self, String> {
        Self::from_reader(std::fs::File::open(path).map_err(|e| e.to_string())?)
    }

    /// 接入资源包、内存或实现了随机访问的自定义数据源。从当前位置开始解析。
    pub fn from_reader(mut input: impl Read + Seek + Send + 'static) -> Result<Self, String> {
        let io = |e: std::io::Error| e.to_string();
        let start = input.stream_position().map_err(io)?;
        let end = input.seek(SeekFrom::End(0)).map_err(io)?;
        input.seek(SeekFrom::Start(start)).map_err(io)?;
        let mut header = [0; 16];
        input.read_exact(&mut header).map_err(io)?;
        let mut h = header.as_slice();
        if &take::<8>(&mut h)? != MAGIC {
            return Err(INVALID.into());
        }
        let count = word(&mut h)?;
        let mut offset = start.checked_add(16 + u64::from(count) * ENTRY).ok_or(INVALID)?;
        if count == 0 || count > 1 << 20 || offset > end {
            return Err(INVALID.into());
        }
        let mut bytes = vec![0; count as usize * ENTRY as usize];
        input.read_exact(&mut bytes).map_err(io)?;
        if checksum(&bytes) != word(&mut h)? {
            return Err("几何目录校验失败".into());
        }
        let mut table = bytes.as_slice();
        let mut directory = Vec::new();
        let mut chunks = Vec::new();
        let mut depth = vec![0u8; count as usize];
        depth[0] = 1;
        for i in 0..count {
            let bounds = Aabb::new(Vec3::from(floats::<3>(&mut table)?), Vec3::from(floats::<3>(&mut table)?));
            let [error] = floats::<1>(&mut table)?;
            let (a, b) = (word(&mut table)?, word(&mut table)?);
            let level = depth[i as usize];
            if bounds.is_empty() || error < 0. || !(1..=48).contains(&level) {
                return Err(INVALID.into());
            }
            let children = if a == 0 && b == 0 {
                None
            } else {
                for k in [a, b] {
                    if k <= i || k >= count || depth[k as usize] != 0 {
                        return Err(INVALID.into());
                    }
                    depth[k as usize] = level + 1;
                }
                Some([a, b])
            };
            let info = GeometryPage {
                bounds,
                error,
                children,
                triangles: word(&mut table)?,
                vertices: word(&mut table)?,
                meshlets: word(&mut table)?,
            };
            let len = word(&mut table)?;
            let hash = word(&mut table)?;
            if info.vertices == 0
                || info.meshlets == 0
                || info.meshlets > info.triangles
                || u64::from(info.vertices) * 68 + u64::from(info.triangles) * 3 > u64::from(len)
                || len > 64 << 20
                || offset.checked_add(u64::from(len)).is_none_or(|n| n > end)
            {
                return Err(INVALID.into());
            }
            chunks.push((offset, len, hash, info));
            offset += u64::from(len);
            directory.push(info);
        }
        for parent in &directory {
            if let Some(children) = parent.children {
                for id in children {
                    let child = &directory[id as usize];
                    if child.error > parent.error || parent.bounds.union(child.bounds) != parent.bounds {
                        return Err(INVALID.into());
                    }
                }
            }
        }
        let chunk_bytes = std::mem::size_of_val(chunks.as_slice()) as u64;
        let reader = Mutex::new(input);
        let read = move |id: u32| {
            let (at, len, hash, info) = chunks[id as usize];
            let mut data = vec![0; len as usize];
            {
                let mut input = crate::lock(&reader);
                input.seek(SeekFrom::Start(at)).map_err(io)?;
                input.read_exact(&mut data).map_err(io)?;
            }
            if hash != checksum(&data) {
                return Err(format!("几何页 {id} 校验失败"));
            }
            decode(info, &data)
        };
        Ok(Self(Arc::new(Asset {
            extra_cpu_bytes: directory[0].decoded_bytes() - directory[0].bytes() + chunk_bytes,
            source: PageSource::Disk { root: read(0)?, read: Arc::new(read) },
            directory,
            deformation: None,
            original: None,
        })))
    }
}
