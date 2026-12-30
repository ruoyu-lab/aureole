//! 统计是可丢弃的异步旁路。绘制和后续调度永远不依赖读回。
use super::*;
use std::sync::{
    Condvar, Mutex,
    atomic::{AtomicBool, Ordering},
};

#[derive(Default)]
struct Readback {
    latest: Mutex<Sample>,
    ready: Condvar,
}

#[derive(Default)]
struct Sample {
    frame: u64,
    values: Option<[u32; 8]>,
}

#[derive(Default)]
pub(super) struct Telemetry {
    slots: Vec<(wgpu::Buffer, Arc<AtomicBool>)>,
    readback: Arc<Readback>,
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
        let readback = self.readback.clone();
        self.serial += 1;
        let frame = self.serial;
        encoder.copy_buffer_to_buffer(src, 0, &buffer, 0, 32);
        let view = buffer.clone();
        encoder.map_buffer_on_submit(&buffer, wgpu::MapMode::Read, .., move |result| {
            let values = result.ok().and_then(|()| {
                let values = view.slice(..).get_mapped_range().ok().map(|data| {
                    let words = data.as_chunks::<4>().0;
                    let mut values: [u32; 8] = std::array::from_fn(|i| u32::from_ne_bytes(words[i]));
                    // 与同一帧的 CPU 调度计数合并，后续多次查询不会重复相加。
                    values[6] = values[6].saturating_add(cpu.0.min(u64::from(u32::MAX)) as u32);
                    values[7] = values[7].saturating_add(cpu.1);
                    values
                });
                view.unmap();
                values
            });
            let mut last = crate::lock(&readback.latest);
            if last.frame < frame {
                *last = Sample { frame, values };
                readback.ready.notify_one();
            }
            busy.store(false, Ordering::Release);
        });
        Some(frame)
    }

    pub fn margin(&self, serial: u64) -> Option<f32> {
        let last = crate::lock(&self.readback.latest);
        let values = last.values?;
        (last.frame == serial).then(|| {
            if values[3] == 0 {
                f32::INFINITY
            } else {
                f32::from_bits(!values[3])
            }
        })
    }

    pub fn apply(&self, stats: &mut GeometryStats) {
        if let Some(values) = crate::lock(&self.readback.latest).values {
            Self::update(stats, values);
        }
    }

    /// 只在离屏提交已经完成后调用。共享设备的另一个轮询线程可能还在执行映射回调。
    pub fn finish(&self, stats: &mut GeometryStats) -> Result<(), String> {
        let last = crate::lock(&self.readback.latest);
        let (sample, _) = self.readback.ready
            .wait_timeout_while(last, std::time::Duration::from_secs(5), |s| s.frame < self.serial)
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if sample.frame != self.serial {
            return Err(format!("等待离屏几何统计第 {} 帧超时", self.serial));
        }
        Self::update(stats, sample.values.ok_or("离屏几何统计映射失败")?);
        Ok(())
    }

    fn update(stats: &mut GeometryStats, values: [u32; 8]) {
        let [pages, clusters, triangles, _, fallback, visits, clusters_refit, pages_refit] = values;
        stats.pool_fallback_instances = fallback;
        stats.scheduled_pages = pages;
        stats.visited_nodes = visits;
        stats.refit_clusters = u64::from(clusters_refit);
        stats.incremental_pages = pages_refit;
        stats.scheduled_clusters = clusters;
        stats.scheduled_triangles = triangles;
    }
}
