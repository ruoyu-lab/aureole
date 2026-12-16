//! 统计是可丢弃的异步旁路。绘制和后续调度永远不依赖读回。
use super::*;
use std::sync::{
    Mutex,
    atomic::{AtomicBool, Ordering},
};

#[derive(Default)]
pub(super) struct Telemetry {
    slots: Vec<(wgpu::Buffer, Arc<AtomicBool>)>,
    latest: Arc<Mutex<(u64, [u32; 8])>>,
    serial: u64,
}

impl Telemetry {
    pub fn capture(
        &mut self,
        device: &wgpu::Device,
        encoder: &mut wgpu::CommandEncoder,
        src: &wgpu::Buffer,
        cpu: (u64, u32),
    ) -> Option<u64> {
        self.serial += 1;
        let index = match self.slots.iter().position(|(_, busy)| !busy.load(Ordering::Acquire)) {
            Some(i) => i,
            None if self.slots.len() >= 3 => return None,
            None => {
                self.slots.push((
                    device.create_buffer(&wgpu::BufferDescriptor {
                        label: Some("hierarchy.stats"),
                        size: 32,
                        usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
                        mapped_at_creation: false,
                    }),
                    Arc::new(AtomicBool::new(false)),
                ));
                self.slots.len() - 1
            }
        };
        let (buffer, busy) = self.slots[index].clone();
        busy.store(true, Ordering::Release);
        let latest = self.latest.clone();
        let frame = self.serial;
        encoder.copy_buffer_to_buffer(src, 0, &buffer, 0, 32);
        let view = buffer.clone();
        encoder.map_buffer_on_submit(&buffer, wgpu::MapMode::Read, .., move |result| {
            if result.is_ok() {
                let values = view.slice(..).get_mapped_range().map(|data| {
                    let words = data.as_chunks::<4>().0;
                    std::array::from_fn(|i| u32::from_ne_bytes(words[i]))
                });
                view.unmap();
                let mut last = crate::lock(&latest);
                if let Ok(mut values) = values
                    && last.0 < frame
                {
                    // 与同一帧的 CPU 调度计数合并，后续多次查询不会重复相加。
                    values[6] = values[6].saturating_add(cpu.0.min(u64::from(u32::MAX)) as u32);
                    values[7] = values[7].saturating_add(cpu.1);
                    *last = (frame, values);
                }
            }
            busy.store(false, Ordering::Release);
        });
        Some(frame)
    }

    pub fn margin(&self, serial: u64) -> Option<f32> {
        let (id, values) = *crate::lock(&self.latest);
        (id == serial).then(|| {
            if values[3] == 0 {
                f32::INFINITY
            } else {
                f32::from_bits(!values[3])
            }
        })
    }

    pub fn apply(&self, stats: &mut GeometryStats) {
        let [pages, clusters, triangles, _, fallback, visits, clusters_refit, pages_refit] = crate::lock(&self.latest).1;
        stats.pool_fallback_instances = fallback;
        stats.scheduled_pages = pages;
        stats.visited_nodes = visits;
        stats.refit_clusters = u64::from(clusters_refit);
        stats.incremental_pages = pages_refit;
        stats.scheduled_clusters = clusters;
        stats.scheduled_triangles = triangles;
    }
}
