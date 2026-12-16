//! 层次判定、动态边界更新与间接索引生成。设备管线与帧资源分离。
use super::*;
use wgpu::BufferUsages as Usage;

pub(super) struct Pipelines {
    pose: wgpu::ComputePipeline,
    invalidate: wgpu::ComputePipeline,
    refit: wgpu::ComputePipeline,
    select: wgpu::ComputePipeline,
    reserve: wgpu::ComputePipeline,
    emit: wgpu::ComputePipeline,
    pub totals: wgpu::Buffer,
}

fn buffer(device: &wgpu::Device, label: &str, size: u64, usage: Usage) -> wgpu::Buffer {
    device.create_buffer(&wgpu::BufferDescriptor {
        label: Some(label),
        size,
        usage: usage | Usage::STORAGE,
        mapped_at_creation: false,
    })
}

impl Pipelines {
    pub fn new(device: &wgpu::Device) -> Self {
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("scene3d.hierarchy"),
            source: wgpu::ShaderSource::Wgsl(
                [
                    crate::geometry::GEOMETRY_VERTEX_WGSL,
                    include_str!("schedule.wgsl"),
                    include_str!("pose.wgsl"),
                ]
                .concat()
                .into(),
            ),
        });
        let create = |name| {
            device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                label: Some(name),
                module: &module,
                layout: None,
                entry_point: Some(name),
                compilation_options: Default::default(),
                cache: None,
            })
        };
        Self {
            pose: create("mark_pose"),
            invalidate: create("invalidate"),
            refit: create("refit"),
            select: create("select_pages"),
            reserve: create("reserve_indices"),
            emit: create("emit"),
            totals: buffer(device, "hierarchy.totals", 32, Usage::COPY_DST | Usage::COPY_SRC),
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
pub(super) struct Size {
    pub slots: u32,
    pub nodes: u32,
    pub indices: u32,
    pub shared: u32,
    pub joints: u32,
}

impl Size {
    pub fn motion_bytes(self) -> u64 {
        // 每槽的节点偏差、关节历史与变化标记，末尾是所有槽共用的源网格脏页位图。
        let mask = if self.joints != 0 { self.nodes.div_ceil(32) } else { 0 };
        (u64::from(self.slots) * (u64::from(self.nodes) + 17 * u64::from(self.joints)) + u64::from(mask)) * 4
    }
    pub fn fixed_bytes(self) -> u64 {
        let dispatch = if self.joints == 0 { 12 } else { 24 };
        self.motion_bytes() + u64::from(self.slots) * (8 * u64::from(self.nodes) + 20) + 168 + dispatch
    }
    pub fn index_bytes(self) -> u64 {
        let n = u64::from(self.slots);
        let full = u64::from(self.indices);
        if self.shared == 0 {
            n * full * 4
        } else {
            (full + n * u64::from(self.shared)) * 4
        }
    }
    pub fn bytes(self) -> u64 {
        self.fixed_bytes() + self.index_bytes()
    }
}

pub(super) struct Task {
    pub size: Size,
    pub active: bool,
    pub indices: wgpu::Buffer,
    pub commands: wgpu::Buffer,
    source: Option<wgpu::Buffer>,
    params: wgpu::Buffer,
    dispatch: wgpu::Buffer,
    pose_dispatch: Option<wgpu::Buffer>,
    deviations: wgpu::Buffer,
    work: wgpu::Buffer,
    dirty: Vec<u32>,
    page_bits: Vec<u32>,
    staging: Vec<u8>,
    last: Option<(u64, u64, Option<u64>)>,
    groups: Option<Groups>,
    alternate: Option<Groups>,
}

struct Groups {
    sources: [wgpu::Buffer; 5],
    pose: Option<wgpu::BindGroup>,
    invalidate: wgpu::BindGroup,
    refit: wgpu::BindGroup,
    select: wgpu::BindGroup,
    reserve: wgpu::BindGroup,
    emit: wgpu::BindGroup,
}

pub(super) struct Input<'a> {
    pub tree: &'a wgpu::Buffer,
    pub source_indices: &'a wgpu::Buffer,
    pub vertices: &'a wgpu::Buffer,
    pub skin: &'a wgpu::Buffer,
    pub instances: &'a wgpu::Buffer,
    pub bones: &'a wgpu::Buffer,
    pub params: &'a mut [u8],
    pub version: (u64, u64),
    pub morph: Option<u64>,
    pub skinned: bool,
    pub hierarchy: &'a Hierarchy,
    pub patch: Option<(u64, &'a [std::ops::Range<u64>])>,
}

#[derive(Default)]
pub(super) struct Refit {
    pub clusters: u64,
    pub incremental: u32,
}

impl Task {
    pub fn new(device: &wgpu::Device, size: Size) -> Self {
        let slots = u64::from(size.slots);
        let pages = slots * u64::from(size.nodes);
        Self {
            size,
            active: true,
            dirty: Vec::new(),
            page_bits: Vec::new(),
            staging: Vec::new(),
            last: None,
            groups: None,
            alternate: None,
            source: None,
            indices: buffer(
                device,
                "hierarchy.indices",
                size.index_bytes(),
                Usage::INDEX | Usage::COPY_DST,
            ),
            commands: buffer(device, "hierarchy.draw", slots * 20, Usage::INDIRECT | Usage::COPY_DST),
            dispatch: buffer(device, "hierarchy.dispatch", 12, Usage::INDIRECT | Usage::COPY_DST),
            pose_dispatch: (size.joints != 0)
                .then(|| buffer(device, "hierarchy.pose_dispatch", 12, Usage::INDIRECT | Usage::COPY_DST)),
            deviations: buffer(device, "hierarchy.motion", size.motion_bytes(), Usage::COPY_DST),
            work: buffer(device, "hierarchy.pages", pages * 8 + 8, Usage::COPY_DST),
            params: device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("hierarchy.params"),
                size: 160,
                usage: Usage::UNIFORM | Usage::COPY_DST,
                mapped_at_creation: false,
            }),
        }
    }

    fn bind(&self, device: &wgpu::Device, p: &Pipelines, src: [&wgpu::Buffer; 5]) -> Groups {
        let [tree, vertices, instances, skin, bones] = src;
        let buffers = [
            tree,
            &self.deviations,
            vertices,
            instances,
            &self.params,
            &self.work,
            &self.dispatch,
            &self.commands,
            &self.indices,
            &p.totals,
            skin,
            bones,
            &self.work,
            self.pose_dispatch.as_ref().unwrap_or(&self.dispatch),
        ];
        let group = |pipe: &wgpu::ComputePipeline, slots: &[usize]| {
            let entries: Vec<_> = slots
                .iter()
                .map(|&i| wgpu::BindGroupEntry {
                    binding: i as u32,
                    resource: buffers[i].as_entire_binding(),
                })
                .collect();
            device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("hierarchy.inputs"),
                layout: &pipe.get_bind_group_layout(0),
                entries: &entries,
            })
        };
        Groups {
            sources: src.map(Clone::clone),
            pose: self
                .pose_dispatch
                .as_ref()
                .map(|_| group(&p.pose, &[0, 1, 3, 4, 5, 9, 11, 13])),
            invalidate: group(&p.invalidate, &[0, 1, 4, 12]),
            refit: group(&p.refit, &[0, 1, 2, 3, 4, 10, 11, 12]),
            select: group(&p.select, &[0, 1, 3, 4, 5, 6, 7, 9]),
            reserve: group(&p.reserve, &[4, 7, 9]),
            emit: group(&p.emit, &[0, 1, 3, 4, 5, 7, 8, 9]),
        }
    }

    fn changes(&mut self, input: &Input<'_>) -> Option<u32> {
        let version = (input.version.0, input.version.1, input.morph);
        let previous = self.last.replace(version);
        self.dirty.clear();
        if previous == Some(version) {
            return Some(0);
        }
        let (asset, seq, morph) = previous?;
        let (base, ranges) = input.patch?;
        let adjacent = match (morph, input.morph) {
            (None, None) => seq == base,
            (Some(old), Some(_)) => old == base,
            _ => false,
        };
        (asset == input.version.0 && adjacent && input.hierarchy.touched(ranges, &mut self.dirty, &mut self.page_bits))
            .then_some(self.dirty.len() as u32)
    }

    pub fn run(
        &mut self,
        cx: &mut GpuFrameContext<'_>,
        timer: &mut super::super::gpu_timer::FramePassRecorder<'_>,
        p: &Pipelines,
        input: Input<'_>,
    ) -> Refit {
        self.active = true;
        let sources = [input.tree, input.vertices, input.instances, input.skin, input.bones];
        if self.groups.as_ref().is_none_or(|g| g.sources.each_ref() != sources) {
            // TAA 在两份顶点缓冲间轮换。只有源资产和其余大缓冲不变时才保留另一套绑定。
            let rotating = input.morph.is_some_and(|rev| rev > 1)
                && self.groups.as_ref().is_some_and(|g| {
                    &g.sources[0] == input.tree && &g.sources[2] == input.instances && &g.sources[4] == input.bones
                });
            if self.groups.as_ref().is_none_or(|g| &g.sources[0] != input.tree) || input.morph.is_some_and(|rev| rev <= 1) {
                self.last = None;
            }
            if rotating && self.alternate.as_ref().is_some_and(|g| g.sources.each_ref() == sources) {
                std::mem::swap(&mut self.groups, &mut self.alternate);
            } else {
                self.alternate = if rotating { self.groups.take() } else { None };
                self.groups = Some(self.bind(cx.device, p, sources));
            }
        }
        let changes = self.changes(&input);
        let groups = self.groups.as_ref().unwrap();
        let mut work = Refit::default();
        let mut jobs = 0;
        if let Some(indirect) = &self.pose_dispatch {
            cx.queue
                .write_buffer(indirect, 0, [0u32, 1, 1].map(u32::to_ne_bytes).as_flattened());
            cx.encoder.clear_buffer(&self.work, 0, Some(8));
            if changes.is_some_and(|n| n != 0) {
                self.staging.clear();
                for word in &self.page_bits {
                    self.staging.extend_from_slice(&word.to_ne_bytes());
                }
                cx.queue.write_buffer(
                    &self.deviations,
                    self.size.motion_bytes() - self.staging.len() as u64,
                    &self.staging,
                );
            }
            input.params[148..152].copy_from_slice(&changes.unwrap_or(u32::MAX).to_ne_bytes());
        } else if input.skinned || changes.is_none() {
            // 未保留姿态历史时，每帧从当前矩阵重建。解除蒙皮也须重新初始化。
            if input.skinned {
                self.last = None;
            }
            cx.encoder.clear_buffer(&self.deviations, 0, None);
            if input.skinned || input.morph.is_some() || input.version.1 != 0 {
                let poses = if input.skinned { self.size.slots } else { 1 };
                jobs = poses * self.size.nodes;
                work.clusters = u64::from(poses) * u64::from(input.hierarchy.leaf_clusters);
            }
        } else if !self.dirty.is_empty() {
            jobs = self.dirty.len() as u32;
            self.staging.clear();
            for &id in &self.dirty {
                work.clusters += u64::from(input.hierarchy.clusters_in_page(id));
                self.staging.extend_from_slice(&id.to_ne_bytes());
            }
            cx.queue.write_buffer(&self.work, 8, &self.staging);
            input.params[148..152].copy_from_slice(&jobs.to_ne_bytes());
            work.incremental = jobs;
        }
        if self.size.shared != 0 {
            if self.source.as_ref() != Some(input.source_indices) {
                cx.encoder
                    .copy_buffer_to_buffer(input.source_indices, 0, &self.indices, 0, u64::from(self.size.indices) * 4);
                self.source = Some(input.source_indices.clone());
            }
            cx.encoder.clear_buffer(&self.commands, 0, None);
            input.params[152..156].copy_from_slice(&self.size.shared.to_ne_bytes());
        }
        let limit = cx.device.limits().max_compute_workgroups_per_dimension;
        // 每个实例最多同时选中所有叶页。大队列才需要二维间接命令与单独的有效长度。
        let max_pages = self.size.slots * self.size.nodes.div_ceil(2);
        if max_pages > limit {
            // 让二维网格末行至多浪费一行短边，避免略超一维上限就多调度数万个空组。
            let width = max_pages.div_ceil(limit).max(256).min(limit);
            input.params[156..160].copy_from_slice(&width.to_ne_bytes());
            if self.pose_dispatch.is_none() {
                cx.encoder.clear_buffer(&self.work, 0, Some(8));
            }
        }
        // 均匀铺成多行，越过单行上限时不再多提交接近整行的空工作组。
        let grid = |groups: u32| {
            let y = groups.div_ceil(limit);
            (groups.div_ceil(y), y)
        };
        cx.queue.write_buffer(&self.params, 0, input.params);
        cx.queue
            .write_buffer(&self.dispatch, 0, [0u32, 1, 1].map(u32::to_ne_bytes).as_flattened());
        if let Some(indirect) = &self.pose_dispatch {
            let mut pass = cx.encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some("hierarchy.pose"),
                timestamp_writes: timer.geometry_writes("姿态检测"),
            });
            pass.set_pipeline(&p.pose);
            pass.set_bind_group(0, groups.pose.as_ref().unwrap(), &[]);
            let (x, y) = grid(self.size.slots);
            pass.dispatch_workgroups(x, y, 1);
            pass.set_pipeline(&p.refit);
            pass.set_bind_group(0, &groups.refit, &[]);
            pass.dispatch_workgroups_indirect(indirect, 0);
            drop(pass);
            if max_pages > limit {
                cx.encoder.clear_buffer(&self.work, 0, Some(8));
            }
        }
        {
            let mut pass = cx.encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some("hierarchy.select"),
                timestamp_writes: timer.geometry_writes("层次选择"),
            });
            if work.incremental != 0 {
                pass.set_pipeline(&p.invalidate);
                pass.set_bind_group(0, &groups.invalidate, &[]);
                pass.dispatch_workgroups(jobs.div_ceil(64), 1, 1);
            }
            if jobs != 0 {
                pass.set_pipeline(&p.refit);
                pass.set_bind_group(0, &groups.refit, &[]);
                let (x, y) = grid(jobs);
                pass.dispatch_workgroups(x, y, 1);
            }
            pass.set_pipeline(&p.select);
            pass.set_bind_group(0, &groups.select, &[]);
            let slots = self.size.slots;
            let (x, y) = grid(if self.size.nodes == 1 { slots.div_ceil(64) } else { slots });
            pass.dispatch_workgroups(x, y, 1);
            if self.size.shared != 0 {
                pass.set_pipeline(&p.reserve);
                pass.set_bind_group(0, &groups.reserve, &[]);
                pass.dispatch_workgroups(self.size.slots.div_ceil(64), 1, 1);
            }
        }
        let mut pass = cx.encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
            label: Some("hierarchy.emit"),
            timestamp_writes: timer.geometry_writes("可见索引"),
        });
        pass.set_pipeline(&p.emit);
        pass.set_bind_group(0, &groups.emit, &[]);
        pass.dispatch_workgroups_indirect(&self.dispatch, 0);
        work
    }
}
