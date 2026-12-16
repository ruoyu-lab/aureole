//! 大场景的两级 GPU 调度。更新过的页先按源包围球重算边界，再压紧每个视锥的候选页。
//! 主通道第二遍只复用第一遍的候选页号，不读回 CPU。小场景保留单次调度。

use aureole::gpu::{GpuFrameContext, wgpu};
use wgpu::BufferUsages as Usage;

const SIZE: u32 = 128;
const THRESHOLD: u32 = 32 * 1024;

pub(super) struct Pages {
    refit: wgpu::ComputePipeline,
    schedule: wgpu::ComputePipeline,
    bounds: wgpu::Buffer,
    updates: wgpu::Buffer,
    work: wgpu::Buffer,
    indirect: wgpu::Buffer,
    dirty: Vec<bool>,
    changed: Vec<u32>,
    count: u32,
}

impl Pages {
    pub(super) fn reset(slot: &mut Option<Self>, cx: &mut GpuFrameContext<'_>, count: u32, source: &wgpu::Buffer) {
        if count < THRESHOLD {
            *slot = None;
            return;
        }
        let n = count.div_ceil(SIZE);
        let device = cx.device;
        if slot.as_ref().is_none_or(|p| p.work.size() < u64::from(n) * 4) {
            let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some("scene3d.gpu_pages"),
                source: wgpu::ShaderSource::Wgsl(concat!(include_str!("types.wgsl"), include_str!("pages.wgsl")).into()),
            });
            let pipeline = |entry| device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                label: Some(entry), layout: None, module: &shader, entry_point: Some(entry),
                compilation_options: Default::default(), cache: None,
            });
            let buffer = |label, size, usage| device.create_buffer(&wgpu::BufferDescriptor {
                label: Some(label), size, usage: Usage::STORAGE | usage, mapped_at_creation: false,
            });
            let capacity = u64::from(n.next_power_of_two());
            let indirect = buffer("scene3d.page_dispatch", 12, Usage::COPY_DST | Usage::INDIRECT);
            cx.queue.write_buffer(&indirect, 4, &super::u32_slice_to_bytes(&[1, 1]));
            *slot = Some(Self {
                refit: pipeline("refit"),
                schedule: pipeline("schedule"),
                bounds: buffer("scene3d.page_bounds", capacity * 32, Usage::empty()),
                work: buffer("scene3d.page_work", capacity * 4, Usage::empty()),
                updates: buffer("scene3d.page_updates", (capacity + 1) * 4, Usage::COPY_DST),
                indirect, dirty: Vec::new(), changed: Vec::new(), count,
            });
        }
        let pages = slot.as_mut().unwrap();
        pages.count = count;
        pages.dirty.resize(n as usize, false);
        pages.changed.clear();
        pages.changed.push(count);
        pages.changed.extend(0..n);
        pages.update(cx, source);
    }

    pub(super) fn mark(&mut self, slot: u32) {
        let page = slot / SIZE;
        if !std::mem::replace(&mut self.dirty[page as usize], true) {
            self.changed.push(page);
        }
    }

    pub(super) fn update(&mut self, cx: &mut GpuFrameContext<'_>, source: &wgpu::Buffer) {
        if self.changed.len() <= 1 {
            return;
        }
        cx.queue.write_buffer(&self.updates, 0, &super::u32_slice_to_bytes(&self.changed));
        let bind = cx.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("scene3d.page_refit"),
            layout: &self.refit.get_bind_group_layout(0),
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: source.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 1, resource: self.updates.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 2, resource: self.bounds.as_entire_binding() },
            ],
        });
        let mut pass = cx.encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
            label: Some("scene3d.page_refit"), timestamp_writes: None,
        });
        pass.set_pipeline(&self.refit);
        pass.set_bind_group(0, &bind, &[]);
        pass.dispatch_workgroups(self.changed.len() as u32 - 1, 1, 1);
        for page in self.changed.drain(1..) {
            self.dirty[page as usize] = false;
        }
    }

    pub(super) fn schedule(&self, device: &wgpu::Device, encoder: &mut wgpu::CommandEncoder, params: &wgpu::Buffer, offset: u64, stats: &wgpu::Buffer) {
        encoder.clear_buffer(&self.indirect, 0, Some(4));
        let bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("scene3d.page_schedule"),
            layout: &self.schedule.get_bind_group_layout(0),
            entries: &[
                wgpu::BindGroupEntry { binding: 2, resource: self.bounds.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 3, resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                    buffer: params, offset, size: wgpu::BufferSize::new(super::CULL_UNIFORM_SIZE),
                }) },
                wgpu::BindGroupEntry { binding: 4, resource: self.work.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 5, resource: self.indirect.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 6, resource: stats.as_entire_binding() },
            ],
        });
        let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
            label: Some("scene3d.page_schedule"), timestamp_writes: None,
        });
        pass.set_pipeline(&self.schedule);
        pass.set_bind_group(0, &bind, &[]);
        pass.dispatch_workgroups(self.count.div_ceil(SIZE * 64), 1, 1);
    }
}

impl super::GpuCuller {
    pub(super) fn dispatch_instances(&self, pass: &mut wgpu::ComputePass<'_>) {
        if let Some(pages) = &self.pages {
            pass.dispatch_workgroups_indirect(&pages.indirect, 0);
        } else {
            pass.dispatch_workgroups(self.src_count.div_ceil(SIZE), 1, 1);
        }
    }

    pub(super) fn page_list(&self) -> wgpu::BindingResource<'_> {
        // 单个字是未分页标记，复用只读实例缓冲的首字。
        if let Some(pages) = &self.pages {
            pages.work.as_entire_binding()
        } else {
            wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                buffer: &self.src_instances_buf, offset: 0, size: wgpu::BufferSize::new(4),
            })
        }
    }
}
