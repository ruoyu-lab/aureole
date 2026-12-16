//! GPU 批量姿态，复用光栅、阴影与拾取的骨骼缓冲布局。
//! 每个批次保留最近一次计算的矩阵，在覆盖之前复制给 TAA，无 CPU 读回。
use super::{batches::FrameBatches, create_buffer_init, frame::FrameInstanceBatch};
use crate::{GpuAnimation, InstancesId};
use aureole::gpu::{GpuFrameContext, wgpu};
use std::{collections::HashMap, sync::Arc};

pub(super) struct Job {
    id: InstancesId,
    animation: GpuAnimation,
    offset: u64,
    previous: u64,
    actors: u32,
}

#[derive(Default, Copy, Clone, PartialEq, Eq)]
pub(super) struct Palette {
    start: u32,
    previous: u32,
    actors: u32,
    joints: u32,
}

impl Palette {
    pub fn index(self, slot: usize, previous: bool) -> u32 {
        if self.actors == 0 {
            return 0;
        }
        let base = if previous { self.previous } else { self.start };
        base + (slot as u32 % self.actors) * self.joints + 1
    }
    pub fn active(self) -> bool {
        self.actors != 0
    }
}

impl FrameBatches {
    pub(super) fn animate(&mut self, batch: &FrameInstanceBatch, device: &wgpu::Device) -> Palette {
        let Some(animation) = &batch.animation else {
            return Palette::default();
        };
        let actors = animation.actors().min(batch.transforms.len() as u32);
        let joints = animation.rig.joints;
        let offset = self.skin_bytes.len() as u64 + self.gpu_skin_bytes;
        let previous = self.prev_skin_bytes.len() as u64 + self.gpu_skin_bytes;
        let bytes = u64::from(actors) * u64::from(joints) * 64;
        let limits = device.limits();
        let limit = limits.max_storage_buffer_binding_size.min(limits.max_buffer_size);
        if actors == 0
            || limits.max_storage_buffers_per_shader_stage < 3
            || bytes + offset.max(previous) > limit
            || animation.rig.data.len() as u64 > limit
            || animation.states.len() as u64 > limit
            || limits.max_compute_invocations_per_workgroup < 64
            || limits.max_compute_workgroup_size_x < 64
            || u64::from(actors.div_ceil(64)) > u64::from(limits.max_compute_workgroups_per_dimension).pow(2)
        {
            self.rejected_animations += 1;
            return Palette::default();
        }
        self.animations.push(Job {
            id: batch.id,
            animation: animation.clone(),
            offset,
            previous,
            actors,
        });
        self.gpu_skin_bytes += bytes;
        Palette {
            start: (offset / 64) as u32,
            previous: (previous / 64) as u32,
            actors,
            joints,
        }
    }
}

struct Buffers {
    anim: GpuAnimation,
    actors: u32,
    input: wgpu::Buffer,
    output: wgpu::Buffer,
    clock: wgpu::Buffer,
    group: wgpu::BindGroup,
    last: Option<f32>,
    used: u64,
}

#[derive(Default)]
pub(super) struct Animator {
    pipeline: Option<wgpu::ComputePipeline>,
    batches: HashMap<InstancesId, Buffers>,
    rigs: HashMap<usize, (wgpu::Buffer, u64)>,
    frame: u64,
    pub continuous: bool,
    pub evaluated: u64,
    pub uploaded: u64,
}

impl Animator {
    pub fn prepare(&mut self, device: &wgpu::Device) {
        self.pipeline.get_or_insert_with(|| {
            let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some("scene3d.animation"),
                source: wgpu::ShaderSource::Wgsl(include_str!("animation.wgsl").into()),
            });
            device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                label: Some("scene3d.animation"),
                layout: None,
                module: &module,
                entry_point: Some("main"),
                compilation_options: Default::default(),
                cache: None,
            })
        });
    }

    pub fn evaluate(&mut self, cx: &mut GpuFrameContext<'_>, jobs: &[Job], skin: &wgpu::Buffer, history: Option<&wgpu::Buffer>, time: f32) {
        self.continuous = false;
        self.evaluated = 0;
        self.uploaded = 0;
        if jobs.is_empty() {
            self.batches.clear();
            self.rigs.clear();
            return;
        }
        self.frame = self.frame.wrapping_add(1);
        self.prepare(cx.device);
        let pipe = self.pipeline.as_ref().unwrap();
        let max_x = cx.device.limits().max_compute_workgroups_per_dimension;
        for job in jobs {
            let anim = &job.animation;
            let bytes = u64::from(job.actors) * u64::from(anim.rig.joints) * 64;
            let time = anim.time.unwrap_or(time);
            self.continuous |= anim.time.is_none() && time < anim.until;
            let (rig, used) = self.rigs.entry(Arc::as_ptr(&anim.rig) as usize).or_insert_with(|| {
                self.uploaded += anim.rig.data.len() as u64;
                (
                    create_buffer_init(cx.device, cx.queue, "scene3d.tracks", &anim.rig.data, wgpu::BufferUsages::STORAGE),
                    self.frame,
                )
            });
            *used = self.frame;
            if self
                .batches
                .get(&job.id)
                .is_some_and(|b| !Arc::ptr_eq(&anim.rig, &b.anim.rig) || b.actors != job.actors)
            {
                self.batches.remove(&job.id);
            }
            let state = self.batches.entry(job.id).or_insert_with(|| {
                let buffer = |size, usage| {
                    cx.device.create_buffer(&wgpu::BufferDescriptor {
                        label: Some("scene3d.poses"),
                        size,
                        usage,
                        mapped_at_creation: false,
                    })
                };
                let input = buffer(
                    u64::from(job.actors) * 48,
                    wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
                );
                let output = buffer(bytes, wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC);
                let clock = buffer(16, wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST);
                let group = cx.device.create_bind_group(&wgpu::BindGroupDescriptor {
                    label: Some("scene3d.actors"),
                    layout: &pipe.get_bind_group_layout(0),
                    entries: &[
                        wgpu::BindGroupEntry {
                            binding: 0,
                            resource: rig.as_entire_binding(),
                        },
                        wgpu::BindGroupEntry {
                            binding: 1,
                            resource: input.as_entire_binding(),
                        },
                        wgpu::BindGroupEntry {
                            binding: 2,
                            resource: output.as_entire_binding(),
                        },
                        wgpu::BindGroupEntry {
                            binding: 3,
                            resource: clock.as_entire_binding(),
                        },
                    ],
                });
                Buffers {
                    anim: anim.clone(),
                    actors: job.actors,
                    input,
                    output,
                    clock,
                    group,
                    last: None,
                    used: self.frame,
                }
            });
            state.used = self.frame;
            let first = state.last.is_none();
            if let Some(hist) = history
                && !first
            {
                cx.encoder.copy_buffer_to_buffer(&state.output, 0, hist, job.previous, bytes);
            }
            let changed = first || !Arc::ptr_eq(&state.anim.states, &anim.states);
            if changed {
                cx.queue.write_buffer(&state.input, 0, &anim.states[..job.actors as usize * 48]);
                self.uploaded += u64::from(job.actors) * 48;
                state.anim = anim.clone();
            }
            let sample = if anim.until.is_finite() { time.min(anim.until) } else { time };
            if changed || (state.last != Some(sample) && anim.until != f32::NEG_INFINITY) {
                let groups = job.actors.div_ceil(64);
                let x = groups.min(max_x);
                let clock = [time.to_bits(), anim.rig.joints, job.actors, x].map(u32::to_ne_bytes);
                cx.queue.write_buffer(&state.clock, 0, clock.as_flattened());
                self.uploaded += 16;
                let mut pass = cx.encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                    label: Some("scene3d.animate"),
                    timestamp_writes: None,
                });
                pass.set_pipeline(pipe);
                pass.set_bind_group(0, &state.group, &[]);
                pass.dispatch_workgroups(x, groups.div_ceil(x), 1);
                state.last = Some(sample);
                self.evaluated += bytes / 64;
            }
            cx.encoder.copy_buffer_to_buffer(&state.output, 0, skin, job.offset, bytes);
            if let Some(hist) = history
                && first
            {
                cx.encoder.copy_buffer_to_buffer(&state.output, 0, hist, job.previous, bytes);
            }
        }
        self.batches.retain(|_, b| b.used == self.frame);
        self.rigs.retain(|_, (_, used)| *used == self.frame);
    }
}
