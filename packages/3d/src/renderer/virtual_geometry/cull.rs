//! 单次计算生成所有相交页的簇绘制参数。同页共享顶点和索引缓冲。
use super::{DrawBatch, Frustum, Mat4, MeshId, MeshletPage, NodeId};
use aureole::gpu::{GpuFrameContext, wgpu};
use std::collections::HashMap;

#[derive(Default)]
pub(super) struct Dispatch {
    pipeline: Option<wgpu::ComputePipeline>,
    buffers: Option<(wgpu::Buffer, wgpu::Buffer)>,
    ranges: HashMap<(NodeId, MeshId, u32), (u64, u32)>,
    bytes: Vec<u8>,
    multi: bool,
    first: bool,
    maximum: u32,
    count: u32,
}

impl Dispatch {
    pub fn begin(&mut self, cx: &GpuFrameContext<'_>, frustum: &Frustum, enabled: bool) {
        self.ranges.clear();
        self.count = 0;
        self.maximum = 0;
        self.bytes.clear();
        if !enabled {
            return;
        }
        let caps = cx.adapter.get_downlevel_capabilities().flags;
        let limits = cx.device.limits();
        if !caps.contains(wgpu::DownlevelFlags::INDIRECT_EXECUTION | wgpu::DownlevelFlags::COMPUTE_SHADERS)
            || limits.max_compute_workgroup_size_x < 64
            || limits.max_compute_invocations_per_workgroup < 64
            || limits.max_storage_buffers_per_shader_stage < 2
        {
            return;
        }
        self.multi = cx.device.features().contains(wgpu::Features::MULTI_DRAW_INDIRECT_COUNT);
        self.first = cx.device.features().contains(wgpu::Features::INDIRECT_FIRST_INSTANCE);
        self.maximum = limits.max_compute_workgroups_per_dimension.saturating_mul(64).min(
            (limits
                .max_buffer_size
                .min(limits.max_storage_buffer_binding_size)
                .saturating_sub(96)
                / 48) as u32,
        );
        for p in frustum.raw_planes().0 {
            self.bytes.extend_from_slice(p.to_array().map(f32::to_ne_bytes).as_flattened());
        }
    }

    pub fn push(&mut self, world: Mat4, page: &MeshletPage, b: &DrawBatch) {
        let n = page.meshlets.len() as u32;
        if n > self.maximum - self.count || (!self.first && b.first_instance != 0) {
            return;
        }
        self.ranges
            .insert((b.node, b.mesh, b.first_instance), (u64::from(self.count) * 20, n));
        for g in page.meshlets.iter() {
            let bounds = g.bounds.transform(world);
            for v in [bounds.min, bounds.max] {
                self.bytes
                    .extend_from_slice(v.extend(0.).to_array().map(f32::to_ne_bytes).as_flattened());
            }
            let args = [g.triangles.len() as u32 * 3, b.instance_count, g.first_index, b.first_instance];
            self.bytes.extend_from_slice(args.map(u32::to_ne_bytes).as_flattened());
        }
        self.count += n;
    }

    pub fn encode(&mut self, cx: &mut GpuFrameContext<'_>, staging: bool) -> u32 {
        if self.maximum == 0 || (self.count == 0 && !staging) {
            return 0;
        }
        let pipe = self.pipeline.get_or_insert_with(|| {
            let module = cx.device.create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some("scene3d.meshlet_cull"),
                source: wgpu::ShaderSource::Wgsl(include_str!("cull.wgsl").into()),
            });
            cx.device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                label: Some("scene3d.meshlet_cull"),
                layout: None,
                module: &module,
                entry_point: Some("main"),
                compilation_options: Default::default(),
                cache: None,
            })
        });
        if self.count == 0 {
            return 0;
        }
        let size = self.bytes.len() as u64;
        if self.buffers.as_ref().is_none_or(|(a, _)| a.size() < size) {
            let allocate = |size, usage| {
                cx.device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("scene3d.meshlet_commands"),
                    size,
                    usage: wgpu::BufferUsages::STORAGE | usage,
                    mapped_at_creation: false,
                })
            };
            let n = u64::from(self.count).next_power_of_two().min(u64::from(self.maximum));
            self.buffers = Some((
                allocate(n * 48 + 96, wgpu::BufferUsages::COPY_DST),
                allocate(n * 20, wgpu::BufferUsages::INDIRECT),
            ));
        }
        let (input, output) = self.buffers.as_ref().unwrap();
        cx.queue.write_buffer(input, 0, &self.bytes);
        let group = cx.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("scene3d.meshlet_cull"),
            layout: &pipe.get_bind_group_layout(0),
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                        buffer: input,
                        offset: 0,
                        size: std::num::NonZeroU64::new(size),
                    }),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: output.as_entire_binding(),
                },
            ],
        });
        let mut pass = cx.encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
            label: Some("scene3d.meshlet_cull"),
            timestamp_writes: None,
        });
        pass.set_pipeline(pipe);
        pass.set_bind_group(0, &group, &[]);
        pass.dispatch_workgroups(self.count.div_ceil(64), 1, 1);
        self.count
    }

    pub fn draw(&self, pass: &mut wgpu::RenderPass<'_>, b: &DrawBatch) -> bool {
        if self.count == 0 {
            return false;
        }
        let Some(&(offset, n)) = self.ranges.get(&(b.node, b.mesh, b.first_instance)) else {
            return false;
        };
        let args = &self.buffers.as_ref().unwrap().1;
        if self.multi {
            pass.multi_draw_indexed_indirect(args, offset, n);
        } else {
            for j in 0..n {
                pass.draw_indexed_indirect(args, offset + 20 * u64::from(j));
            }
        }
        true
    }
}
