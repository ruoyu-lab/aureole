//! 按变形目标记录有贡献的连续顶点块。CPU 混合、GPU 上传和层次重拟合共用同一份改动区间。
use super::{GpuMesh, MeshId, wgpu};
use crate::{MeshData, Vertex3D};
use std::ops::Range;

const BLOCK: usize = 64;
// 限制极度碎片化的权重和写入次数。连续混合比数百次独立写入更合适。
const MAX_WRITES: usize = 32;
const STRIDE: u64 = Vertex3D::STRIDE;

fn merge(ranges: &mut Vec<Range<u64>>, len: u64) {
    ranges.sort_unstable_by_key(|r| r.start);
    let mut n = 0;
    for i in 0..ranges.len() {
        if n != 0 && ranges[n - 1].end >= ranges[i].start {
            ranges[n - 1].end = ranges[n - 1].end.max(ranges[i].end);
        } else {
            ranges[n] = ranges[i].clone();
            n += 1;
        }
    }
    ranges.truncate(n);
    if n > MAX_WRITES || ranges.iter().map(|r| r.end - r.start).sum::<u64>() > len / 2 {
        ranges.clear();
        ranges.push(0..len);
    }
}

fn blocks(mesh: &MeshData) -> Vec<Vec<Range<u64>>> {
    let len = mesh.vertices.len();
    mesh.morph_targets
        .iter()
        .map(|target| {
            let mut out: Vec<Range<u64>> = Vec::new();
            for start in (0..len).step_by(BLOCK) {
                let end = len.min(start + BLOCK);
                let affects = |d: &[[f32; 3]]| {
                    d.get(start..end.min(d.len()))
                        .is_some_and(|r| r.iter().any(|v| *v != [0.; 3]))
                };
                if affects(&target.position_deltas) || target.normal_deltas.as_deref().is_some_and(affects) {
                    if let Some(r) = out.last_mut()
                        && r.end == start as u64 * STRIDE
                    {
                        r.end = end as u64 * STRIDE;
                    } else {
                        out.push(start as u64 * STRIDE..end as u64 * STRIDE);
                    }
                }
            }
            merge(&mut out, len as u64 * STRIDE);
            out
        })
        .collect()
}

fn allocate(device: &wgpu::Device, size: u64) -> wgpu::Buffer {
    device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("scene3d.morph_vb"),
        size,
        usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::STORAGE,
        mapped_at_creation: false,
    })
}

pub(crate) struct NodeMorphCache {
    pub mesh_id: MeshId,
    pub mesh_version: u64,
    pub vertex_buf: wgpu::Buffer,
    pub revision: u64,
    pub changed: Vec<Range<u64>>,
    writes: Vec<Range<u64>>,
    contributing: Vec<(usize, f32)>,
    pub retired: bool,
    source_seq: u64,
    weights: Vec<f32>,
    targets: Vec<Vec<Range<u64>>>,
    previous: Option<wgpu::Buffer>,
    same: bool,
    scratch: Vec<u8>,
}

impl NodeMorphCache {
    pub fn new(device: &wgpu::Device, mesh_id: MeshId, gm: &GpuMesh, data: &MeshData) -> Self {
        Self {
            mesh_id,
            mesh_version: gm.version,
            source_seq: gm.write_seq,
            targets: blocks(data),
            vertex_buf: allocate(device, data.vertices.len() as u64 * STRIDE),
            weights: Vec::new(),
            revision: 0,
            changed: Vec::new(),
            writes: Vec::new(),
            contributing: Vec::new(),
            retired: false,
            previous: None,
            same: false,
            scratch: Vec::new(),
        }
    }

    pub fn previous<'a>(&'a self, base: &'a wgpu::Buffer) -> &'a wgpu::Buffer {
        if self.same || self.retired {
            &self.vertex_buf
        } else {
            self.previous.as_ref().unwrap_or(base)
        }
    }

    fn changes(&mut self, gm: &GpuMesh, weights: &[f32]) {
        let len = self.vertex_buf.size();
        let ranges = &mut self.changed;
        ranges.clear();
        let active = |w: &[f32]| w.iter().take(self.targets.len()).any(|v| v.abs() > 1e-5);
        // 从未激活到激活还会归一化所有基础法线。
        if self.revision == 0 || active(&self.weights) != active(weights) {
            ranges.push(0..len);
            return;
        }
        if self.source_seq != gm.write_seq {
            if let Some(change) = &gm.vertex_patch
                && change.previous == self.source_seq
            {
                ranges.extend_from_slice(&change.ranges);
            } else {
                ranges.push(0..len);
                return;
            }
        }
        for (i, affected) in self.targets.iter().enumerate() {
            if self.weights.get(i) != weights.get(i) {
                ranges.extend_from_slice(affected);
            }
        }
        merge(ranges, len);
    }

    pub fn update(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        gm: &GpuMesh,
        data: &MeshData,
        weights: &[f32],
        motion: bool,
    ) -> u64 {
        self.same = self.revision != 0 && self.source_seq == gm.write_seq && self.weights == weights;
        if self.same {
            return 0;
        }
        let len = self.vertex_buf.size();
        self.writes.clear();
        if motion && self.revision != 0 {
            // TAA 的备用缓冲落后两次改动。先存上次区间，再覆盖本次的层次改动表。
            if let Some(prev) = &mut self.previous {
                std::mem::swap(&mut self.vertex_buf, prev);
                self.writes.extend_from_slice(&self.changed);
            } else {
                self.previous = Some(std::mem::replace(&mut self.vertex_buf, allocate(device, len)));
                self.writes.push(0..len);
            }
        } else {
            self.previous = None;
        }
        self.changes(gm, weights);
        let rotating = !self.writes.is_empty();
        self.writes.extend_from_slice(&self.changed);
        if rotating {
            merge(&mut self.writes, len);
        }

        // 限制单个节点的暂存空间。按块排除没有贡献的目标，保持权重求和顺序；
        // 其他区间有活动目标时，这一块即使无增量也要和完整混合一样归一化法线。
        const CHUNK: u64 = 256 << 10;
        let normalize = data.active_morphs(weights).next().is_some();
        let mut written = 0;
        for r in &self.writes {
            let mut start = r.start;
            while start < r.end {
                let end = r.end.min(start + CHUNK);
                self.contributing.clear();
                self.contributing.extend(data.active_morphs(weights).filter(|&(i, _)| {
                    let spans = &self.targets[i];
                    let j = spans.partition_point(|s| s.end <= start);
                    spans.get(j).is_some_and(|s| s.start < end)
                }));
                self.scratch.clear();
                self.scratch.reserve((end - start) as usize);
                data.write_morph_range(
                    &self.contributing,
                    normalize,
                    (start / STRIDE) as usize..(end / STRIDE) as usize,
                    &mut self.scratch,
                );
                queue.write_buffer(&self.vertex_buf, start, &self.scratch);
                written += self.scratch.len() as u64;
                start = end;
            }
        }
        self.source_seq = gm.write_seq;
        self.weights.clear();
        self.weights.extend_from_slice(weights);
        self.revision = self.revision.wrapping_add(1);
        written
    }
}
