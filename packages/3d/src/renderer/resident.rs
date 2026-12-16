//! 需要显式实例表的通道（运动历史、拾取、超出间接绘制容量的批次等）。
//! 临时实例写在前面，完全可见的独立批次按原始槽序驻留在末尾。
//! 当前矩阵与上一帧矩阵各自追踪已上传的版本，切换视角后可以独立失效。

use aureole::gpu::wgpu;
use crate::{Aabb, InstanceTransforms};
use crate::scene::INSTANCE_BATCH_ID_BIT;
use super::batches::{DrawBatch, FrameBatches, ShadowBatch, write_instance_bytes};
use super::frame::FrameInstanceBatch;
use super::taa::{PREV_INSTANCE_STRIDE, write_prev_instance_bytes};

pub(super) const MIN_SLOTS: usize = 4096;
const DIRECT_RUNS: usize = 64;
const MAX_RUNS: usize = 131072;
const UPLOAD_CHUNK: usize = 32768;

pub(super) struct Batch {
    current: InstanceTransforms,
    previous: Option<InstanceTransforms>,
    pub(super) draw: usize,
    shadow: Option<usize>,
    #[cfg(feature = "animation")]
    palette: super::animation::Palette,
}

impl FrameBatches {
    pub(super) fn add_resident(
        &mut self, source: &FrameInstanceBatch, previous: Option<&InstanceTransforms>,
        draw: DrawBatch, cast_shadows: bool, world_aabb: Option<Aabb>,
        #[cfg(feature = "animation")] palette: super::animation::Palette,
    ) {
        let shadow = cast_shadows.then(|| {
            self.shadow.push(ShadowBatch {
                node: draw.node, mesh: draw.mesh, mat: draw.mat, shader: draw.shader,
                skinned: draw.skinned, has_morph: false, world_aabb,
                first_instance: 0, instance_count: draw.instance_count,
            });
            self.shadow.len() - 1
        });
        self.resident.push(Batch {
            current: source.transforms.clone(), previous: previous.cloned(), draw: self.opaque.len(), shadow,
            #[cfg(feature = "animation")]
            palette,
        });
        self.opaque.push(draw);
    }

    pub(super) fn place_resident(&mut self, mut first: u32) {
        for batch in &self.resident {
            let draw = &mut self.opaque[batch.draw];
            draw.first_instance = first;
            if let Some(i) = batch.shadow { self.shadow[i].first_instance = first; }
            first += draw.instance_count;
        }
    }

    pub(super) fn resident_slots(&self) -> u64 {
        self.resident.iter().map(|batch| batch.current.len() as u64).sum()
    }
}

struct Record {
    node: u32,
    clippable: bool,
    first: u32,
    len: usize,
    sequence: u64,
    #[cfg(feature = "animation")]
    palette: super::animation::Palette,
}

#[derive(Default)]
pub(super) struct Stream<const STRIDE: u64> {
    scatter: super::instance_upload::Scatter<STRIDE, false>,
    records: Vec<Record>,
    scratch: Vec<u8>,
    pub bytes: u64,
}

impl<const STRIDE: u64> Stream<STRIDE> {
    pub fn prepare(&mut self, device: &wgpu::Device) {
        self.scatter.prepare(device);
    }

    pub fn upload(
        &mut self, cx: &mut aureole::gpu::GpuFrameContext<'_>, buffer: &wgpu::Buffer, frame: &FrameBatches, previous: bool, replaced: bool,
    ) {
        self.bytes = 0;
        if replaced { self.records.clear(); }
        self.records.truncate(frame.resident.len());
        if frame.resident.is_empty() { return; }
        debug_assert_eq!(STRIDE, if previous { PREV_INSTANCE_STRIDE } else { super::INSTANCE_STRIDE });
        let mut runs = Vec::new();
        for (i, batch) in frame.resident.iter().enumerate() {
            let draw = &frame.opaque[batch.draw];
            let node = draw.node.0;
            debug_assert_ne!(node & INSTANCE_BATCH_ID_BIT, 0);
            let first = draw.first_instance;
            let clippable = draw.clippable;
            let poses = if previous { batch.previous.as_ref().unwrap_or(&batch.current) } else { &batch.current };
            let len = poses.len();
            let sequence = poses.sequence;
            runs.clear();
            let existing = self.records.get(i).filter(|r| {
                // 前面的蒙皮批次增删可能改变骨骼缓冲偏移，即使实例变换版本相同。
                #[cfg(feature = "animation")]
                if r.palette != batch.palette { return false; }
                r.node == node && r.clippable == clippable && r.first == first && r.len == len && r.sequence <= sequence
            });
            if let Some(old) = existing {
                poses.changes_since(old.sequence, |range| {
                    if runs.len() <= MAX_RUNS { runs.push(range); }
                });
            }
            // 零散变换按槽打包。过密、超出绑定或调度容量时分块连续写入。
            let fragmented = runs.len() > DIRECT_RUNS;
            let scatter = fragmented && runs.len() <= MAX_RUNS && {
                let limits = cx.device.limits();
                let changed = runs.iter().map(|r| r.len()).sum::<usize>();
                changed * 2 < len && buffer.size() <= limits.max_storage_buffer_binding_size
                    && self.scatter.fits(&limits, changed)
            };
            if existing.is_none() || (fragmented && !scatter) {
                runs.clear();
                runs.push(0..len);
            }
            for run in &runs {
                for start in run.clone().step_by(UPLOAD_CHUNK) {
                    self.scratch.clear();
                    let end = run.end.min(start + UPLOAD_CHUNK);
                    for index in start..end {
                        let model = poses[index].to_mat4();
                        #[cfg(feature = "animation")]
                        let skin = batch.palette.index(index, previous);
                        #[cfg(not(feature = "animation"))]
                        let skin = 0;
                        let write = |out: &mut Vec<u8>| {
                            if previous {
                                write_prev_instance_bytes(out, model, skin);
                            } else {
                                write_instance_bytes(out, model, [1.0; 4], 0, skin, node, index as u32 + 1, clippable, 0);
                            }
                        };
                        if scatter {
                            self.scatter.push(first + index as u32, write);
                        } else {
                            write(&mut self.scratch);
                        }
                    }
                    self.bytes += (end - start) as u64 * (STRIDE + if scatter { 4 } else { 0 });
                    if !scatter {
                        cx.queue.write_buffer(buffer, (u64::from(first) + start as u64) * STRIDE, &self.scratch);
                    }
                }
            }
            let record = Record {
                node, clippable, first, len, sequence,
                #[cfg(feature = "animation")]
                palette: batch.palette,
            };
            if i == self.records.len() { self.records.push(record); } else { self.records[i] = record; }
        }
        self.scatter.flush(cx, buffer, None);
    }
}
