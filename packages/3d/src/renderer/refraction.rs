//! 按可见玻璃的前缘深度分层。每层复用同一张背景快照，按层合并同一批内的实例。

mod depths;
pub(crate) use depths::{Depths, capacity};

/// 屏幕空间折射的分层方式。层数由视口的折射预算控制。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RefractionMode {
    /// 以实例前缘划分深度区间，适合互不相交的玻璃。
    #[default]
    Batches,
    /// 逐采样点保留最近的若干层并由远及近着色。存储上限 128 MiB，
    /// 不支持片元写入或不足两层时按实例分层。
    PerPixel,
}

use super::{INSTANCE_STRIDE, QualityTier, batches::FrameBatches, taa::PREV_INSTANCE_STRIDE};

pub(crate) const DEFAULT_LAYERS: u8 = 4;
const MAX_LAYERS: usize = 8;

pub(super) fn budget(requested: u8, tier: QualityTier) -> usize {
    let cap = match tier {
        QualityTier::Economy => 1,
        QualityTier::Balanced => 2,
        QualityTier::High => MAX_LAYERS,
    };
    usize::from(requested).clamp(1, cap)
}

pub(super) fn partition(frame: &mut FrameBatches, depths: &[f32], limit: usize) {
    if frame.transmission.is_empty() {
        return;
    }
    if limit == 1 || depths.len() <= 1 {
        frame.transmission_ends.push(frame.transmission.len());
        return;
    }

    // 对不同深度的分位点切分。同平面的实例始终共用一次拷贝。
    let mut planes = depths.to_vec();
    planes.sort_unstable_by(|a, b| b.total_cmp(a));
    planes.dedup_by(|a, b| (*a - *b).abs() <= 1e-5 * b.abs().max(1.0));
    let layers = limit.min(planes.len());
    if layers == 1 {
        frame.transmission_ends.push(frame.transmission.len());
        return;
    }
    let cuts: Vec<_> = (1..layers).map(|i| {
        let k = planes.len() * i / layers;
        planes[k - 1] * 0.5 + planes[k] * 0.5
    }).collect();
    let mut groups: [Vec<_>; MAX_LAYERS] = Default::default();
    let mut scratch = Vec::new();
    let mut slots = Vec::new();
    let mut cursor = 0;
    for batch in frame.transmission.drain(..) {
        let count = batch.instance_count as usize;
        let start = batch.first_instance as usize;
        let range = &depths[cursor..cursor + count];
        cursor += count;
        let mut counts = [0; MAX_LAYERS];
        slots.clear();
        for depth in range {
            let layer = cuts.partition_point(|cut| cut > depth);
            counts[layer] += 1;
            slots.push(layer);
        }
        let mut offsets = [0; MAX_LAYERS];
        let mut used = 0;
        for (i, &n) in counts[..layers].iter().enumerate() {
            if n != 0 {
                offsets[i] = used;
                groups[i].push(super::batches::DrawBatch { first_instance: (start + used) as u32, instance_count: n as u32, ..batch });
                used += n;
            }
        }
        if !counts.contains(&count) {
            for index in &mut slots {
                let next = &mut offsets[*index];
                *index = *next;
                *next += 1;
            }
            // 保持物体编号、拾取编号和上一帧运动矩阵一一对应，不改动外部场景的槽位。
            reorder(&mut frame.instance_bytes, start, INSTANCE_STRIDE as usize, &slots, &mut scratch);
            if !frame.prev_instance_bytes.is_empty() {
                reorder(&mut frame.prev_instance_bytes, start, PREV_INSTANCE_STRIDE as usize, &slots, &mut scratch);
            }
        }
    }
    for mut group in groups {
        if !group.is_empty() {
            frame.transmission.append(&mut group);
            frame.transmission_ends.push(frame.transmission.len());
        }
    }
}

fn reorder(bytes: &mut [u8], start: usize, stride: usize, slots: &[usize], scratch: &mut Vec<u8>) {
    let batch = &mut bytes[start * stride..(start + slots.len()) * stride];
    scratch.resize(batch.len(), 0);
    for (record, &dest) in batch.chunks_exact(stride).zip(slots) {
        scratch[dest * stride..(dest + 1) * stride].copy_from_slice(record);
    }
    batch.copy_from_slice(scratch);
}
