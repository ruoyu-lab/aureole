//! 磁盘网格的异步页请求。GPU 计算投影需求，CPU 只调度返回的分支和 I/O。
//! 每个视图、绘制和资产版本至多一份在途请求，连续移动时合并到最新相机。
use super::{plan::Capacity, *};
use std::{collections::HashSet, sync::mpsc};
use wgpu::BufferUsages as Usage;

/// 每页一个位，保留原页号，读取成本与请求密度无关。只给真正进入调度堆的分支计算精确优先级。
#[derive(Default)]
pub(super) struct Mask {
    words: Vec<u32>,
    count: u32,
}

impl Mask {
    pub fn contains(&self, page: u32) -> bool {
        self.words
            .get((page >> 5) as usize)
            .is_some_and(|w| w & (1 << (page & 31)) != 0)
    }
}

pub(super) type Requests = HashMap<Draw, Arc<Mask>>;
const VIEW: u64 = 208;

#[derive(Default)]
pub(super) struct Feedback {
    pipeline: Option<wgpu::ComputePipeline>,
    directories: HashMap<MeshId, Directory>,
    jobs: HashMap<Draw, Job>,
}

struct Directory {
    version: u64,
    buffer: wgpu::Buffer,
    staging: Vec<u8>,
    next_page: usize,
    written: u64,
}

fn buffer(device: &wgpu::Device, label: &str, size: u64, usage: Usage) -> wgpu::Buffer {
    device.create_buffer(&wgpu::BufferDescriptor {
        label: Some(label),
        size,
        usage,
        mapped_at_creation: false,
    })
}

impl Directory {
    fn new(device: &wgpu::Device, version: u64, mesh: &VirtualMesh) -> Self {
        let len = mesh.pages().len() as u64 / 2 * 32;
        Self {
            version,
            buffer: buffer(device, "geometry.directory", len, Usage::STORAGE | Usage::COPY_DST),
            staging: Vec::new(),
            next_page: 0,
            written: 0,
        }
    }

    fn upload(&mut self, cx: &GpuFrameContext<'_>, mesh: &VirtualMesh, budget: u64, stats: &mut GeometryStats) -> bool {
        if self.written == self.buffer.size() {
            return true;
        }
        // 避免初次打开大归档时完整转换目录。即使上传预算小于单条记录也能前进。
        let size = (self.buffer.size() - self.written)
            .min(budget.saturating_sub(stats.uploaded_bytes))
            .min(512 << 10)
            / 4
            * 4;
        if size == 0 {
            return false;
        }
        let start = (self.written % 32) as usize;
        let end = start + size as usize;
        self.staging.reserve(end);
        while self.staging.len() < end {
            let i = self.next_page;
            self.next_page += 1;
            let p = &mesh.pages()[i];
            if p.children.is_none() {
                continue;
            }
            let center = p.bounds.center().extend(p.error);
            self.staging
                .extend_from_slice(center.to_array().map(f32::to_ne_bytes).as_flattened());
            self.staging
                .extend_from_slice(p.bounds.half_extents().to_array().map(f32::to_ne_bytes).as_flattened());
            self.staging.extend_from_slice(&(i as u32).to_ne_bytes());
        }
        cx.queue.write_buffer(&self.buffer, self.written, &self.staging[start..end]);
        stats.uploaded_bytes += size;
        self.written += size;
        self.staging.drain(..end / 32 * 32);
        if self.written == self.buffer.size() {
            self.staging = Vec::new();
            return true;
        }
        false
    }
}

struct Job {
    uniform: wgpu::Buffer,
    output: wgpu::Buffer,
    readback: wgpu::Buffer,
    bind: wgpu::BindGroup,
    pending: Option<mpsc::Receiver<Option<Arc<Mask>>>>,
    submitted: Vec<u8>,
    result: Option<Arc<Mask>>,
}

impl Job {
    fn new(device: &wgpu::Device, pipe: &wgpu::ComputePipeline, d: &Directory, size: u64) -> Self {
        let uniform = buffer(device, "geometry.view", VIEW, Usage::UNIFORM | Usage::COPY_DST);
        let output = buffer(
            device,
            "geometry.requests",
            size,
            Usage::STORAGE | Usage::COPY_SRC | Usage::COPY_DST,
        );
        let readback = buffer(device, "geometry.readback", size, Usage::MAP_READ | Usage::COPY_DST);
        let bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("geometry.feedback"),
            layout: &pipe.get_bind_group_layout(0),
            entries: &[&d.buffer, &uniform, &output]
                .iter()
                .enumerate()
                .map(|(binding, buf)| wgpu::BindGroupEntry {
                    binding: binding as u32,
                    resource: buf.as_entire_binding(),
                })
                .collect::<Vec<_>>(),
        });
        Self {
            uniform,
            output,
            readback,
            bind,
            pending: None,
            submitted: Vec::new(),
            result: Some(Arc::default()),
        }
    }

    fn request(
        &mut self,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        pipe: &wgpu::ComputePipeline,
        params: &[u8],
        groups: u32,
        stats: &mut GeometryStats,
    ) {
        if let Some(rx) = &self.pending {
            match rx.try_recv() {
                Ok(value) => self.result = value,
                Err(mpsc::TryRecvError::Empty) => {
                    stats.pending_pages += 1;
                    return;
                }
                Err(_) => self.result = None,
            }
            self.pending = None;
        }
        if self.submitted == params {
            return;
        }
        self.submitted.clear();
        self.submitted.extend_from_slice(params);
        queue.write_buffer(&self.uniform, 0, params);
        encoder.clear_buffer(&self.output, 0, None);
        {
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some("geometry.feedback"),
                timestamp_writes: None,
            });
            pass.set_pipeline(pipe);
            pass.set_bind_group(0, &self.bind, &[]);
            pass.dispatch_workgroups(groups, 1, 1);
        }
        encoder.copy_buffer_to_buffer(&self.output, 0, &self.readback, 0, self.output.size());
        let view = self.readback.clone();
        let (tx, rx) = mpsc::channel();
        self.pending = Some(rx);
        encoder.map_buffer_on_submit(&self.readback, wgpu::MapMode::Read, .., move |res| {
            let mask = if res.is_ok() {
                let output = view.slice(..).get_mapped_range().ok().map(|data| {
                    let words: Vec<_> = data.as_chunks::<4>().0.iter().copied().map(u32::from_ne_bytes).collect();
                    let count = words.iter().map(|w| w.count_ones()).sum();
                    Arc::new(Mask { words, count })
                });
                view.unmap();
                output
            } else {
                None
            };
            let _ = tx.send(mask);
        });
        stats.pending_pages += 1;
        stats.feedback_dispatches += 1;
        stats.feedback_readback_bytes += self.output.size();
    }
}

fn pipeline(device: &wgpu::Device) -> wgpu::ComputePipeline {
    let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("geometry.feedback"),
        source: wgpu::ShaderSource::Wgsl(include_str!("feedback.wgsl").into()),
    });
    device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
        label: Some("geometry.feedback"),
        module: &module,
        layout: None,
        entry_point: Some("request_pages"),
        compilation_options: Default::default(),
        cache: None,
    })
}

impl Feedback {
    #[allow(clippy::too_many_arguments)]
    pub fn update(
        &mut self,
        cx: &mut GpuFrameContext<'_>,
        frame: &FrameData,
        plan: &mut Plan,
        camera: &Camera3D,
        frustum: &Frustum,
        height: u32,
        error: f32,
        upload: u64,
        enabled: bool,
        stats: &mut GeometryStats,
    ) -> Requests {
        let mut result = Requests::new();
        let limits = cx.device.limits();
        if !enabled
            || !cx
                .adapter
                .get_downlevel_capabilities()
                .flags
                .contains(wgpu::DownlevelFlags::COMPUTE_SHADERS)
            || limits.max_compute_workgroup_size_x < 64
            || limits.max_compute_invocations_per_workgroup < 64
            || limits.max_storage_buffers_per_shader_stage < 2
        {
            *self = Self::default();
            return result;
        }
        let mut live = HashSet::new();
        let mut views = HashSet::new();
        let mut params = super::super::hierarchy::params(camera, frustum, height);
        let mut draws: Vec<_> = plan.placements.keys().copied().collect();
        draws.sort_unstable();
        for draw in draws {
            let id = draw.1;
            let mesh = &frame.virtual_meshes[&id];
            let n = mesh.pages().len() as u64 / 2;
            // 内存网格可直接访问所有页，保留编辑当帧的同步反馈。
            if mesh.in_memory()
                || n == 0
                || n * 32 > limits.max_buffer_size.min(limits.max_storage_buffer_binding_size)
                || n.div_ceil(64) > u64::from(limits.max_compute_workgroups_per_dimension)
            {
                continue;
            }
            let queue = (mesh.pages().len() as u64).div_ceil(32) * 4;
            let bytes = VIEW + 2 * queue + if live.contains(&id) { 0 } else { n * 32 };
            let [a, b] = mesh.pages()[0].children.unwrap();
            let left = Capacity::cost(mesh, a);
            let right = Capacity::cost(mesh, b);
            // 极小预算也要允许第一对子页工作，不能让查询缓冲挤掉可绘制几何。
            if bytes + left.gpu + right.gpu > plan.spare.gpu || bytes + left.total + right.total > plan.spare.total {
                continue;
            }
            plan.spare.reserve(Capacity {
                gpu: bytes,
                total: bytes,
            });
            stats.feedback_bytes += bytes;
            let pipe = self.pipeline.get_or_insert_with(|| pipeline(cx.device));
            let version = frame.virtual_versions[&id];
            if live.insert(id) && self.directories.get(&id).is_none_or(|d| d.version != version) {
                self.directories.insert(id, Directory::new(cx.device, version, mesh));
                self.jobs.retain(|key, _| key.1 != id);
            }
            let directory = self.directories.get_mut(&id).unwrap();
            if !directory.upload(cx, mesh, upload, stats) {
                stats.pending_pages += 1;
                result.insert(draw, Arc::default());
                continue;
            }
            views.insert(draw);
            let job = self
                .jobs
                .entry(draw)
                .or_insert_with(|| Job::new(cx.device, pipe, directory, queue));
            params.truncate(128);
            let (world, group, cull) = match plan.placements[&draw] {
                Placement::Single { world, cull } => (world, -1., cull),
                Placement::Group(scale) => (Mat4::IDENTITY, scale, false),
            };
            world.write_bytes(&mut params);
            params.extend_from_slice(
                [error, world.max_scale(), group, if cull { 1. } else { 0. }]
                    .map(f32::to_ne_bytes)
                    .as_flattened(),
            );
            job.request(cx.queue, cx.encoder, pipe, &params, n.div_ceil(64) as u32, stats);
            if let Some(mask) = &job.result {
                stats.feedback_requests += mask.count;
                result.insert(draw, mask.clone());
            } else {
                stats.feedback_failures += 1;
            }
        }
        self.directories.retain(|id, _| live.contains(id));
        self.jobs.retain(|key, _| views.contains(key));
        result
    }
}
