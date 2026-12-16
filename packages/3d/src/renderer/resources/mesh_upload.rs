//! 等待中的网格只保留原始快照。轮到队首再分配 GPU 缓冲、按预算序列化本帧覆盖的记录。

use std::sync::Arc;

use aureole::gpu::wgpu;

use super::GpuMesh;
use crate::geometry::{CUSTOM_STRIDE, MeshData, SkinVertex, Vertex3D};
use crate::renderer::frame::MeshChange;
use crate::scene::MeshId;

pub(in crate::renderer) struct PendingMeshUpload {
    pub(in crate::renderer) id: MeshId,
    pub(in crate::renderer) version: u64,
    pub(in crate::renderer) write_seq: u64,
    pub(in crate::renderer) wire_source: Option<Arc<MeshData>>,
    data: Arc<MeshData>,
    packable: bool,
    target: Option<GpuMesh>,
    offset: u64,
}

#[derive(Clone, Copy)]
enum Stream {
    Vertex,
    Index,
    Skin,
    Custom,
}

impl Stream {
    fn stride(self) -> u64 {
        match self {
            Self::Vertex => Vertex3D::STRIDE,
            Self::Index => 4,
            Self::Skin => SkinVertex::STRIDE,
            Self::Custom => CUSTOM_STRIDE,
        }
    }

    fn len(self, data: &MeshData) -> u64 {
        let count = match self {
            Self::Vertex => data.vertices.len(),
            Self::Index => data.indices.len(),
            Self::Skin => data.skin_weights.as_ref().map_or(0, Vec::len),
            Self::Custom => if data.custom.is_empty() { 0 } else { data.vertices.len() },
        };
        count as u64 * self.stride()
    }

    // 分片允许停在一条记录中间。最多多打包首尾两条，不要求预算能容纳完整顶点。
    fn pack<'a>(self, data: &MeshData, start: u64, len: u64, scratch: &'a mut Vec<u8>) -> &'a [u8] {
        let stride = self.stride();
        let range = (start / stride) as usize..(start + len).div_ceil(stride) as usize;
        scratch.clear();
        scratch.reserve(range.len() * stride as usize);
        match self {
            Self::Vertex => for v in &data.vertices[range] { v.write_bytes(scratch); },
            Self::Index => for i in &data.indices[range] { scratch.extend_from_slice(&i.to_ne_bytes()); },
            Self::Skin => for s in &data.skin_weights.as_ref().unwrap()[range] { s.write_bytes(scratch); },
            Self::Custom => for i in range {
                for f in data.custom.get(i).copied().unwrap_or_default() {
                    scratch.extend_from_slice(&f.to_ne_bytes());
                }
            },
        }
        let skip = (start % stride) as usize;
        &scratch[skip..skip + len as usize]
    }
}

const STREAMS: [Stream; 4] = [Stream::Vertex, Stream::Index, Stream::Skin, Stream::Custom];

pub(in crate::renderer) fn upload_size(data: &MeshData) -> u64 {
    STREAMS.iter().map(|s| s.len(data)).sum()
}

/// 从分页局部游标继续传输。允许在顶点中间停下，下一帧可在迁移后的新地址续写。
pub(in crate::renderer) fn write_page(
    queue: &wgpu::Queue, target: &wgpu::Buffer, base: u64, data: &MeshData,
    offset: u64, budget: u64, scratch: &mut Vec<u8>,
) -> u64 {
    write_page_chunks(data, offset, budget, scratch, |at, bytes| queue.write_buffer(target, base + at, bytes))
}

fn write_page_chunks(
    data: &MeshData, offset: u64, budget: u64, scratch: &mut Vec<u8>, mut emit: impl FnMut(u64, &[u8]),
) -> u64 {
    let mut cursor = offset;
    let mut stream_base = 0;
    let mut left = budget / 4 * 4;
    for stream in [Stream::Vertex, Stream::Index] {
        if left == 0 { break; }
        let start = cursor - stream_base;
        let size = stream.len(data);
        stream_base += size;
        if start >= size { continue; }
        let len = left.min(size - start);
        emit(cursor, stream.pack(data, start, len, scratch));
        cursor += len;
        left -= len;
    }
    cursor - offset
}

impl PendingMeshUpload {
    pub(in crate::renderer) fn new(change: MeshChange) -> Self {
        Self {
            id: change.id,
            version: change.version,
            write_seq: change.write_seq,
            packable: change.packable
                && !change.data.dynamic
                && change.data.skin_weights.is_none()
                && change.data.morph_targets.is_empty()
                && change.data.custom.is_empty()
                && !change.data.indices.is_empty()
                && !change.data.vertices.is_empty(),
            wire_source: None,
            data: change.data,
            target: None,
            offset: 0,
        }
    }

    pub(in crate::renderer) fn started(&self) -> bool {
        self.target.is_some()
    }

    pub(in crate::renderer) fn remaining_bytes(&self) -> u64 {
        upload_size(&self.data) - self.offset
    }

    fn allocate(&self, device: &wgpu::Device) -> GpuMesh {
        let data = &self.data;
        let buffer = |stream: Stream, label: &str, usage| device.create_buffer(&wgpu::BufferDescriptor {
            label: Some(label), size: stream.len(data).max(stream.stride()),
            usage: usage | wgpu::BufferUsages::COPY_DST, mapped_at_creation: false,
        });
        let vertex = wgpu::BufferUsages::VERTEX;
        GpuMesh {
            vertex_buf: buffer(Stream::Vertex, "scene3d.mesh_vb", super::geometry_usage(device,vertex)),
            index_buf: buffer(Stream::Index, "scene3d.mesh_ib", super::geometry_usage(device,wgpu::BufferUsages::INDEX)),
            skin_buf: data.skin_weights.as_ref().map(|_| buffer(Stream::Skin, "scene3d.mesh_skin_vb", vertex | wgpu::BufferUsages::STORAGE)),
            custom_buf: (Stream::Custom.len(data) > 0).then(|| buffer(Stream::Custom, "scene3d.mesh_custom_vb", vertex)),
            vertex_count: data.vertices.len() as u32, index_count: data.indices.len() as u32,
            page_offset: None, vertex_patch: None, wire_index_buf: None, version: self.version, write_seq: self.write_seq, bounds: data.bounds,
        }
    }

    pub(in crate::renderer) fn step(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, budget: u64, scratch: &mut Vec<u8>) -> u64 {
        if self.target.is_none() {
            self.target = Some(self.allocate(device));
        }
        let mesh = self.target.as_ref().unwrap();
        let mut base = 0;
        let before = self.offset;
        let mut left = budget / 4 * 4;
        for stream in STREAMS {
            if left == 0 {
                break;
            }
            let size = stream.len(&self.data);
            let start = self.offset - base;
            base += size;
            if start >= size {
                continue;
            }
            let buf = match stream {
                Stream::Vertex => &mesh.vertex_buf,
                Stream::Index => &mesh.index_buf,
                Stream::Skin => mesh.skin_buf.as_ref().unwrap(),
                Stream::Custom => mesh.custom_buf.as_ref().unwrap(),
            };
            let len = left.min(size - start);
            queue.write_buffer(buf, start, stream.pack(&self.data, start, len, scratch));
            self.offset += len;
            left -= len;
        }
        self.offset - before
    }

    pub(in crate::renderer) fn finish(self) -> GpuMesh {
        debug_assert_eq!(self.remaining_bytes(), 0);
        self.target.unwrap()
    }
}

// 将突发的小网格按队列顺序打包。每段沿用分页网格的顶点、索引布局，
// 仍能独立编辑、拾取和复制到光追几何池。可逐出资源和计算管线的输入继续单独分配。
pub(in crate::renderer) fn pack_small(
    cx: &aureole::gpu::GpuFrameContext<'_>,
    pending: &mut std::collections::VecDeque<PendingMeshUpload>,
    bytes: &mut Vec<u8>,
    available: u64,
    uploads: &crate::streaming::uploads::FrameUploads,
    mut publish: impl FnMut(MeshId, GpuMesh),
) -> u64 {
    const BLOCK: u64 = 512 << 10;
    let small =
        |job: &PendingMeshUpload| job.packable && !job.started() && job.wire_source.is_none() && job.remaining_bytes() <= 32 << 10;
    if pending.len() < 2
        || !small(&pending[0])
        || !small(&pending[1])
        || pending[0].remaining_bytes() + pending[1].remaining_bytes() > available
    {
        return 0;
    }
    bytes.clear();
    let mut count = 0;
    for job in pending.iter() {
        if !small(job) || bytes.len() as u64 + job.remaining_bytes() > available.min(BLOCK) || !uploads.try_start() {
            break;
        }
        for v in &job.data.vertices {
            v.write_bytes(bytes);
        }
        for i in &job.data.indices {
            bytes.extend_from_slice(&i.to_ne_bytes());
        }
        count += 1;
    }
    if count == 0 {
        return 0;
    }
    let buf = super::create_buffer_init(
        cx.device,
        cx.queue,
        "scene3d.mesh_block",
        bytes,
        wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::INDEX | wgpu::BufferUsages::COPY_SRC,
    );
    let mut offset = 0;
    for job in pending.drain(..count) {
        publish(
            job.id,
            GpuMesh {
                vertex_buf: buf.clone(),
                index_buf: buf.clone(),
                page_offset: Some(offset),
                vertex_count: job.data.vertices.len() as u32,
                index_count: job.data.indices.len() as u32,
                skin_buf: None,
                custom_buf: None,
                wire_index_buf: None,
                vertex_patch: None,
                version: job.version,
                write_seq: job.write_seq,
                bounds: job.data.bounds,
            },
        );
        offset += job.remaining_bytes();
    }
    debug_assert_eq!(offset, bytes.len() as u64);
    offset
}
