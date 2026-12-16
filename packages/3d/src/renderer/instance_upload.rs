//! 在当前视口、当前命令编码器中提交实例差量。短列表直接写连续区间，碎片较多时一次上传并行散写。
//! 输入槽位必须唯一，避免同一计算通道内多个线程写同一位置。

use aureole::gpu::wgpu;

/// 最近一次 GPU 剔除实例表同步的成本。只统计源实例和可见标记，不含相机、材质及间接绘制参数。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct InstanceUploadStats {
    /// 本帧刷新的源实例字节数（每槽 128 字节）
    pub source_bytes: u64,
    /// 本帧实际队列写入次数
    pub queue_writes: u32,
    /// 是否通过计算通道分散写入
    pub scattered: bool,
    /// 此视口累计完整重建分组的次数
    pub rebuilds: u64,
}

const STRIDE: usize = 128;
const DIRECT_RUNS: usize = 16;

#[derive(Default)]
pub(super) struct InstanceUpload {
    bytes: Vec<u8>,
    runs: Vec<(u32, usize)>,
    staging: Vec<u8>,
    scatter: Scatter<{ STRIDE as u64 }, true>,
}

impl InstanceUpload {
    pub(super) fn push(&mut self, slot: u32, data: &[u8; STRIDE]) {
        if let Some((first, count)) = self.runs.last_mut() && *first + *count as u32 == slot {
            *count += 1;
        } else {
            self.runs.push((slot, 1));
        }
        self.bytes.extend_from_slice(data);
    }

    pub(super) fn flush(
        &mut self,
        cx: &mut aureole::gpu::GpuFrameContext<'_>,
        instances: &wgpu::Buffer,
        visibility: &wgpu::Buffer,
        stats: &mut InstanceUploadStats,
    ) {
        let slots = self.bytes.len() / STRIDE;
        if slots == 0 {
            return;
        }
        stats.source_bytes = self.bytes.len() as u64;
        if self.runs.len() > DIRECT_RUNS && self.scatter.fits(&cx.device.limits(), slots) {
            let mut chunks = self.bytes.as_chunks::<STRIDE>().0.iter();
            for &(start, count) in &self.runs {
                for slot in start..start + count as u32 {
                    self.scatter.push(slot, |out| out.extend_from_slice(chunks.next().unwrap()));
                }
            }
            self.scatter.flush(cx, instances, Some(visibility));
            stats.scattered = true;
            stats.queue_writes = 1;
        } else {
            let mut offset = 0;
            for &(first, count) in &self.runs {
                let end = offset + count * STRIDE;
                cx.queue.write_buffer(instances, u64::from(first) * STRIDE as u64, &self.bytes[offset..end]);
                if self.staging.len() < count * 4 {
                    self.staging.resize(count * 4, 0);
                }
                let flags = &mut self.staging[..count * 4];
                for word in flags.as_chunks_mut::<4>().0 {
                    word.copy_from_slice(&1u32.to_ne_bytes());
                }
                cx.queue.write_buffer(visibility, u64::from(first) * 4, flags);
                stats.queue_writes += 2;
                offset = end;
            }
        }
        self.runs.clear();
        self.bytes.clear();
    }

    pub(super) fn prepare(&mut self, device: &wgpu::Device) {
        self.scatter.prepare(device);
    }
}

/// 将多个不连续区间合成一次写入和一次计算。每个目标缓冲独占一份暂存，
/// 所有批次收集完才编码，避免同一帧内后续的队列写覆盖较早的计算输入。
#[derive(Default)]
pub(super) struct Scatter<const STRIDE: u64, const MARK: bool> {
    pipeline: Option<wgpu::ComputePipeline>,
    buffer: Option<wgpu::Buffer>,
    patches: Vec<u8>,
}

impl<const STRIDE: u64, const MARK: bool> Scatter<STRIDE, MARK> {
    pub fn fits(&self, limits: &wgpu::Limits, additional: usize) -> bool {
        let size = self.patches.len() as u64 + additional as u64 * (STRIDE + 4);
        size <= limits.max_storage_buffer_binding_size.min(limits.max_buffer_size)
            && (size / (STRIDE + 4)).div_ceil(64) <= u64::from(limits.max_compute_workgroups_per_dimension)
    }

    pub fn push(&mut self, slot: u32, write: impl FnOnce(&mut Vec<u8>)) {
        self.patches.extend_from_slice(&slot.to_ne_bytes());
        let start = self.patches.len();
        write(&mut self.patches);
        debug_assert_eq!((self.patches.len() - start) as u64, STRIDE);
    }

    pub fn prepare(&mut self, device: &wgpu::Device) {
        self.pipeline.get_or_insert_with(|| {
            let source = SCATTER.replace("WORDS", &format!("{}u", STRIDE / 4))
                .replace("VISIBILITY", if MARK { "@group(0) @binding(2) var<storage, read_write> visible: array<u32>;" } else { "" })
                .replace("MARK_VISIBLE", if MARK { "visible[slot] = 1u;" } else { "" });
            let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some("scene3d.instance_scatter"),
                source: wgpu::ShaderSource::Wgsl(source.into()),
            });
            device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                label: Some("scene3d.instance_scatter"),
                layout: None, module: &shader, entry_point: Some("scatter"),
                compilation_options: Default::default(), cache: None,
            })
        });
    }

    pub fn flush(&mut self, cx: &mut aureole::gpu::GpuFrameContext<'_>, instances: &wgpu::Buffer, visibility: Option<&wgpu::Buffer>) {
        if self.patches.is_empty() { return; }
        debug_assert_eq!(visibility.is_some(), MARK);
        self.prepare(cx.device);
        let pipe = self.pipeline.as_ref().unwrap();
        let size = self.patches.len() as u64;
        if self.buffer.as_ref().is_none_or(|buf| buf.size() < size) {
            self.buffer = Some(cx.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("scene3d.instance_patches"),
                size: size.next_power_of_two().min(cx.device.limits().max_buffer_size),
                usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            }));
        }
        let buffer = self.buffer.as_ref().unwrap();
        cx.queue.write_buffer(buffer, 0, &self.patches);
        let mut entries = vec![
            wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                buffer, offset: 0, size: std::num::NonZeroU64::new(size),
            }) },
            wgpu::BindGroupEntry { binding: 1, resource: instances.as_entire_binding() },
        ];
        if let Some(visibility) = visibility {
            entries.push(wgpu::BindGroupEntry { binding: 2, resource: visibility.as_entire_binding() });
        }
        let bind = cx.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("scene3d.instance_patches"),
            layout: &pipe.get_bind_group_layout(0),
            entries: &entries,
        });
        let mut pass = cx.encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
            label: Some("scene3d.instance_scatter"), timestamp_writes: None,
        });
        pass.set_pipeline(pipe);
        pass.set_bind_group(0, &bind, &[]);
        pass.dispatch_workgroups((size / (STRIDE + 4)).div_ceil(64) as u32, 1, 1);
        self.patches.clear();
    }
}

const SCATTER: &str = r#"
struct Patch {
    slot: u32,
    words: array<u32, WORDS>,
}
@group(0) @binding(0) var<storage, read> updates: array<Patch>;
@group(0) @binding(1) var<storage, read_write> instances: array<u32>;
VISIBILITY

@compute @workgroup_size(64)
fn scatter(@builtin(global_invocation_id) id: vec3<u32>) {
    if id.x >= arrayLength(&updates) { return; }
    let slot = updates[id.x].slot;
    for (var j = 0u; j < WORDS; j++) {
        instances[WORDS * slot + j] = updates[id.x].words[j];
    }
    MARK_VISIBLE
}
"#;
