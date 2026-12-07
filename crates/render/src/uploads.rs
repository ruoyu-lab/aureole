//! 显示列表和每帧的数据怎么交给 GPU。
//!
//! - **经队列**（[`Mode::Queue`]，独立显卡、软件渲染）：`queue.write_buffer`。wgpu 先写进一块暂存区，提交时用拷贝命令
//!   拷进 GPU 读的缓冲区。
//! - **直接写**（[`Mode::Direct`]，CPU 和 GPU 共用内存的设备，Apple 芯片）：GPU 读的缓冲区本身能映射，CPU 直接写进去，
//!   不经暂存区、不用拷贝命令。Metal 上拷贝命令一用起来，驱动就给进程另分一块（M4 Pro 上约 80 MB），隔两秒不再用才标成
//!   可回收；每帧都上传的话它一直占着。直接写以后一直在动的窗口只占渲染那一块。
//!
//! 直接写时 GPU 可能还在读上一帧写的：每帧的数据（全局参数、合成层、额外的图元、模糊参数）六份轮着用，一份交给 GPU 后申请
//! 重新映射，轮回来时 GPU 一般早用完了（没用完就等它）。显示列表（图元、裁剪、渐变）也是三份，只在换列表、修补时换下一份：
//! 那一份只落后几次修补时只补这几次改过的图元，不然整份写。
//!
//! 字形、路径的图集和图片直接写时经渲染通道画进去，背景模糊、混合模式拷出背后的内容
//! 也画一遍（`copy_pass.rs`）。

use std::collections::VecDeque;
use std::ops::Range;
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};
use std::time::Duration;

use crate::encoder::{Globals, MAX_BLUR_PASSES, UNIFORM_STRIDE};
use crate::memory::{self, Ledger, Tracked};
use crate::{Clip, LayerTransform, Quad};

/// 每帧的数据几份轮着用：CPU 最多领先 GPU 这么多帧（不等 GPU 连着提交时，份数少了要等它做完、等映射的回调；
/// 每份只有几 KB）
const FRAMES: usize = 6;
/// 显示列表几份轮着用
const LISTS: usize = 3;
/// 等 GPU 用完一份最多等这么久：再久（设备丢了、卡死了）就换新的一块
const WAIT: Duration = Duration::from_secs(2);
/// 修补的图元超过这么多段时合成一段写（每段都有固定的开销）
const PATCH_SPANS: usize = 16;

/// 建绑定组要的：布局、采样器、三个图集
pub(crate) struct BindInputs<'a> {
    pub layout: &'a wgpu::BindGroupLayout,
    pub sampler: &'a wgpu::Sampler,
    pub atlases: [&'a wgpu::Texture; 3],
}

/// 这一帧编码时用的：主绑定组（全局参数、合成层、裁剪、渐变、图集）、图元、额外的图元、模糊参数
pub(crate) struct Current {
    pub bind_group: wgpu::BindGroup,
    pub instances: wgpu::Buffer,
    pub extras: wgpu::Buffer,
    /// 直接写时这一帧的模糊参数（经队列时纹理池里每块纹理自己绑着那一个）
    pub blur: Option<wgpu::Buffer>,
}

/// 一帧攒下的数据
pub(crate) struct FrameData<'a> {
    pub layers: &'a [LayerTransform],
    pub globals: &'a [u8],
    pub extras: &'a [Quad],
    pub blur: &'a [u8],
    /// 这一帧的颜色矩阵（滤镜在渲染线程上动的分组，见 `plan::FRAME_FILTERS`）
    pub filters: &'a [[f32; 4]],
}

/// 一帧要的缓冲区大小（个数）
#[derive(Clone, Copy)]
pub(crate) struct FrameSizes {
    pub targets: usize,
    pub extras: usize,
    pub layers: usize,
    pub filters: usize,
}

pub(crate) struct Uploads {
    mode: Mode,
    ledger: Arc<Ledger>,
}

enum Mode {
    Queue(Box<Queued>),
    Direct(Box<Direct>),
}

impl Uploads {
    /// `direct`：设备开着 `MAPPABLE_PRIMARY_BUFFERS`、CPU 和 GPU 共用内存（见 [`direct_writes`]）
    pub fn new(device: &wgpu::Device, ledger: &Arc<Ledger>, direct: bool) -> Self {
        let mode = if direct { Mode::Direct(Box::new(Direct::new(device, ledger))) } else { Mode::Queue(Box::new(Queued::new(device, ledger))) };
        Self { mode, ledger: ledger.clone() }
    }

    /// 走的是直接写
    pub fn is_direct(&self) -> bool {
        matches!(self.mode, Mode::Direct(_))
    }

    /// 经队列时纹理池里每块纹理绑着的模糊参数；直接写时没有（每次模糊现建绑定组）
    pub fn pool_blur_params(&self) -> Option<&wgpu::Buffer> {
        match &self.mode {
            Mode::Queue(q) => Some(&q.blur_params),
            Mode::Direct(_) => None,
        }
    }

    /// 图集换了：绑定组下一帧重建
    pub fn invalidate_binds(&mut self) {
        match &mut self.mode {
            Mode::Queue(q) => q.bind = None,
            Mode::Direct(d) => d.binds = Default::default(),
        }
    }

    /// 新的显示列表（`clips` 已经带着下标 0 的"不裁剪"）；`patch` 给了时只有这几段图元变了，结构和上一份一样。
    /// 返回要不要跟着一帧提交（经队列写的要；直接写的不要）
    pub fn list(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, quads: &[Quad], clips: &[Clip], gradients: &[[f32; 4]], patch: Option<&[Range<u32>]>) -> bool {
        match &mut self.mode {
            Mode::Queue(q) => {
                q.list(device, queue, &self.ledger, quads, clips, gradients, patch);
                true
            }
            Mode::Direct(d) => {
                d.list(device, &self.ledger, quads, clips, gradients, patch);
                false
            }
        }
    }

    /// 一帧开始：缓冲区够大（`targets` 份全局参数、`extras` 个额外的图元、`layers` 个合成层、`filters` 行这一帧的颜色矩阵），
    /// 这一帧用哪一份
    pub fn begin_frame(&mut self, device: &wgpu::Device, sizes: FrameSizes, inputs: &BindInputs<'_>) -> Current {
        match &mut self.mode {
            Mode::Queue(q) => q.begin_frame(device, &self.ledger, sizes, inputs),
            Mode::Direct(d) => d.begin_frame(device, &self.ledger, sizes, inputs),
        }
    }

    /// 写这一帧攒下的数据（提交之前）
    pub fn write_frame(&mut self, queue: &wgpu::Queue, data: &FrameData<'_>) {
        match &mut self.mode {
            Mode::Queue(q) => q.write_frame(queue, data),
            Mode::Direct(d) => d.write_frame(data),
        }
    }

    /// 这一帧提交了
    pub fn submitted(&mut self, index: &wgpu::SubmissionIndex) {
        if let Mode::Direct(d) = &mut self.mode {
            d.submitted(index);
        }
    }
}

/// 设备支持直接写：开着 `MAPPABLE_PRIMARY_BUFFERS`（只在 CPU、GPU 共用内存的适配器上开，见 `context.rs`）
pub(crate) fn direct_writes(device: &wgpu::Device) -> bool {
    device.features().contains(wgpu::Features::MAPPABLE_PRIMARY_BUFFERS)
}

fn stored(len: usize, size: usize) -> u64 {
    (len.max(1) * size) as u64
}

fn grown(len: usize) -> usize {
    len.max(1).next_power_of_two()
}

fn bind_group(device: &wgpu::Device, inputs: &BindInputs<'_>, globals: &wgpu::Buffer, [layers, clips, gradients, filters]: [&wgpu::Buffer; 4]) -> wgpu::BindGroup {
    let [mask, color, path] = inputs.atlases.map(|atlas| atlas.create_view(&Default::default()));
    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("quad"),
        layout: inputs.layout,
        entries: &[
            wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding { buffer: globals, offset: 0, size: wgpu::BufferSize::new(size_of::<Globals>() as u64) }),
            },
            wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(&mask) },
            wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::TextureView(&color) },
            wgpu::BindGroupEntry { binding: 3, resource: wgpu::BindingResource::Sampler(inputs.sampler) },
            wgpu::BindGroupEntry { binding: 4, resource: layers.as_entire_binding() },
            wgpu::BindGroupEntry { binding: 5, resource: clips.as_entire_binding() },
            wgpu::BindGroupEntry { binding: 6, resource: wgpu::BindingResource::TextureView(&path) },
            wgpu::BindGroupEntry { binding: 7, resource: gradients.as_entire_binding() },
            wgpu::BindGroupEntry { binding: 8, resource: filters.as_entire_binding() },
        ],
    })
}

// ---------- 经队列 ----------

/// 一个缓冲区和它能放多少个
struct Grow {
    buffer: Tracked<wgpu::Buffer>,
    capacity: usize,
    label: &'static str,
    size: usize,
    usage: wgpu::BufferUsages,
}

impl Grow {
    fn new(device: &wgpu::Device, ledger: &Arc<Ledger>, label: &'static str, capacity: usize, size: usize, usage: wgpu::BufferUsages) -> Self {
        let buffer = Self::create(device, ledger, label, capacity, size, usage);
        Self { buffer, capacity, label, size, usage }
    }

    fn create(device: &wgpu::Device, ledger: &Arc<Ledger>, label: &str, capacity: usize, size: usize, usage: wgpu::BufferUsages) -> Tracked<wgpu::Buffer> {
        memory::buffer(device, ledger, &wgpu::BufferDescriptor { label: Some(label), size: stored(capacity, size), usage: usage | wgpu::BufferUsages::COPY_DST, mapped_at_creation: false })
    }

    /// 放得下 `len` 个；换了新的返回 `true`
    fn reserve(&mut self, device: &wgpu::Device, ledger: &Arc<Ledger>, len: usize) -> bool {
        if len <= self.capacity {
            return false;
        }
        self.capacity = grown(len);
        self.buffer = Self::create(device, ledger, self.label, self.capacity, self.size, self.usage);
        true
    }
}

struct Queued {
    globals: Grow,
    layers: Grow,
    clips: Grow,
    gradients: Grow,
    instances: Grow,
    extras: Grow,
    filters: Grow,
    blur_params: Tracked<wgpu::Buffer>,
    bind: Option<wgpu::BindGroup>,
}

impl Queued {
    fn new(device: &wgpu::Device, ledger: &Arc<Ledger>) -> Self {
        Self {
            globals: Grow::new(device, ledger, "globals", 4, UNIFORM_STRIDE, wgpu::BufferUsages::UNIFORM),
            layers: Grow::new(device, ledger, "layers", 64, size_of::<LayerTransform>(), wgpu::BufferUsages::STORAGE),
            clips: Grow::new(device, ledger, "clips", 16, size_of::<Clip>(), wgpu::BufferUsages::STORAGE),
            gradients: Grow::new(device, ledger, "gradients", 16, 16, wgpu::BufferUsages::STORAGE),
            instances: Grow::new(device, ledger, "quad instances", 1024, size_of::<Quad>(), wgpu::BufferUsages::VERTEX),
            extras: Grow::new(device, ledger, "extra quads", 16, size_of::<Quad>(), wgpu::BufferUsages::VERTEX),
            filters: Grow::new(device, ledger, "frame filters", 1, 16, wgpu::BufferUsages::STORAGE),
            blur_params: memory::buffer(
                device,
                ledger,
                &wgpu::BufferDescriptor {
                    label: Some("blur params"),
                    size: (MAX_BLUR_PASSES * UNIFORM_STRIDE) as u64,
                    usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                },
            ),
            bind: None,
        }
    }

    fn list(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, ledger: &Arc<Ledger>, quads: &[Quad], clips: &[Clip], gradients: &[[f32; 4]], patch: Option<&[Range<u32>]>) {
        if let Some(ranges) = patch {
            let size = size_of::<Quad>() as u64;
            for r in spans(ranges).iter() {
                queue.write_buffer(&self.instances.buffer, u64::from(r.start) * size, bytemuck::cast_slice(&quads[r.start as usize..r.end as usize]));
            }
            return;
        }
        self.instances.reserve(device, ledger, quads.len());
        if !quads.is_empty() {
            queue.write_buffer(&self.instances.buffer, 0, bytemuck::cast_slice(quads));
        }
        if self.clips.reserve(device, ledger, clips.len()) {
            self.bind = None;
        }
        queue.write_buffer(&self.clips.buffer, 0, bytemuck::cast_slice(clips));
        // 没有渐变时不用上传：没有图元引用缓冲区里的内容
        if !gradients.is_empty() {
            if self.gradients.reserve(device, ledger, gradients.len()) {
                self.bind = None;
            }
            queue.write_buffer(&self.gradients.buffer, 0, bytemuck::cast_slice(gradients));
        }
    }

    fn begin_frame(&mut self, device: &wgpu::Device, ledger: &Arc<Ledger>, sizes: FrameSizes, inputs: &BindInputs<'_>) -> Current {
        if self.layers.reserve(device, ledger, sizes.layers) | self.globals.reserve(device, ledger, sizes.targets) | self.filters.reserve(device, ledger, sizes.filters) {
            self.bind = None;
        }
        self.extras.reserve(device, ledger, sizes.extras);
        let bind = self
            .bind
            .get_or_insert_with(|| bind_group(device, inputs, &self.globals.buffer, [&self.layers.buffer, &self.clips.buffer, &self.gradients.buffer, &self.filters.buffer]))
            .clone();
        Current { bind_group: bind, instances: (*self.instances.buffer).clone(), extras: (*self.extras.buffer).clone(), blur: None }
    }

    fn write_frame(&mut self, queue: &wgpu::Queue, data: &FrameData<'_>) {
        queue.write_buffer(&self.layers.buffer, 0, bytemuck::cast_slice(data.layers));
        queue.write_buffer(&self.globals.buffer, 0, data.globals);
        if !data.extras.is_empty() {
            queue.write_buffer(&self.extras.buffer, 0, bytemuck::cast_slice(data.extras));
        }
        if !data.blur.is_empty() {
            queue.write_buffer(&self.blur_params, 0, data.blur);
        }
        if !data.filters.is_empty() {
            queue.write_buffer(&self.filters.buffer, 0, bytemuck::cast_slice(data.filters));
        }
    }
}

/// 修补的几段：按起点排序并合并重叠或相邻区间（多帧累积的修补区段未必有序）；
/// 合并后仍超过 [`PATCH_SPANS`] 段时合为全局最小起点到最大终点的一段
fn spans(ranges: &[Range<u32>]) -> Vec<Range<u32>> {
    let mut sorted: Vec<Range<u32>> = ranges.iter().filter(|r| r.start < r.end).cloned().collect();
    if sorted.is_empty() {
        return Vec::new();
    }
    sorted.sort_unstable_by_key(|r| (r.start, r.end));
    let mut merged: Vec<Range<u32>> = Vec::with_capacity(sorted.len().min(PATCH_SPANS + 1));
    for r in sorted {
        match merged.last_mut() {
            Some(last) if r.start <= last.end => last.end = last.end.max(r.end),
            _ => merged.push(r),
        }
    }
    if merged.len() > PATCH_SPANS {
        let start = merged.first().unwrap().start;
        let end = merged.last().unwrap().end;
        return std::iter::once(start..end).collect();
    }
    merged
}

// ---------- 直接写 ----------

const UNMAPPED: u8 = 0;
const PENDING: u8 = 1;
const MAPPED: u8 = 2;

/// 一个能映射的、GPU 也直接读的缓冲区：映射着时 CPU 写，交给 GPU 前解除映射，GPU 用完再映射回来
struct Mapped {
    buffer: Tracked<wgpu::Buffer>,
    /// [`UNMAPPED`]、[`PENDING`]（申请了映射，等 GPU 用完）、[`MAPPED`]
    state: Arc<AtomicU8>,
    label: &'static str,
    usage: wgpu::BufferUsages,
}

impl Mapped {
    /// 建的时候就映射着（能马上写）
    fn new(device: &wgpu::Device, ledger: &Arc<Ledger>, label: &'static str, bytes: u64, usage: wgpu::BufferUsages) -> Self {
        let buffer = memory::buffer(
            device,
            ledger,
            &wgpu::BufferDescriptor { label: Some(label), size: bytes.max(16).next_multiple_of(16), usage: usage | wgpu::BufferUsages::MAP_WRITE, mapped_at_creation: true },
        );
        Self { buffer, state: Arc::new(AtomicU8::new(MAPPED)), label, usage }
    }

    fn mapped(&self) -> bool {
        self.state.load(Ordering::Acquire) == MAPPED
    }

    /// 至少 `bytes` 字节、映射着能写：不够大时换一块新的；GPU 还在用时等它用完（`used` 是最后用它的那次提交），
    /// 等不到时也换一块新的。换了新的返回 `true`（里面是空的，绑定组要重建）
    fn ready(&mut self, device: &wgpu::Device, ledger: &Arc<Ledger>, bytes: u64, used: Option<&wgpu::SubmissionIndex>) -> bool {
        if self.buffer.size() < bytes {
            *self = Self::new(device, ledger, self.label, bytes.next_power_of_two(), self.usage);
            return true;
        }
        if self.mapped() {
            return false;
        }
        self.reopen();
        let _ = device.poll(wgpu::PollType::Wait { submission_index: used.cloned(), timeout: Some(WAIT) });
        if self.mapped() {
            return false;
        }
        tracing::warn!(buffer = self.label, "等不到 GPU 用完这块缓冲区，换一块新的");
        *self = Self::new(device, ledger, self.label, self.buffer.size(), self.usage);
        true
    }

    /// 从 `offset` 字节起写（映射着的时候）
    fn write(&self, offset: u64, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        match self.buffer.slice(offset..offset + bytes.len() as u64).get_mapped_range_mut() {
            Ok(mut view) => view.copy_from_slice(bytes),
            Err(error) => tracing::error!(buffer = self.label, "写不进映射的缓冲区：{error}"),
        }
    }

    /// 交给 GPU 之前解除映射（没映射着时什么都不做）
    fn close(&self) {
        if self.mapped() {
            self.buffer.unmap();
            self.state.store(UNMAPPED, Ordering::Release);
        }
    }

    /// 申请映射回来：GPU 用完以后回调把它标成能写（已经申请了、映射着时什么都不做）
    fn reopen(&self) {
        if self.state.compare_exchange(UNMAPPED, PENDING, Ordering::AcqRel, Ordering::Acquire).is_err() {
            return;
        }
        let state = self.state.clone();
        self.buffer.slice(..).map_async(wgpu::MapMode::Write, move |result| state.store(if result.is_ok() { MAPPED } else { UNMAPPED }, Ordering::Release));
    }
}

/// 一帧的数据
struct FrameSlot {
    globals: Mapped,
    layers: Mapped,
    extras: Mapped,
    blur: Mapped,
    filters: Mapped,
    /// 最后用它的那次提交
    used: Option<wgpu::SubmissionIndex>,
}

impl FrameSlot {
    fn new(device: &wgpu::Device, ledger: &Arc<Ledger>) -> Self {
        Self {
            globals: Mapped::new(device, ledger, "globals", stored(4, UNIFORM_STRIDE), wgpu::BufferUsages::UNIFORM),
            layers: Mapped::new(device, ledger, "layers", stored(64, size_of::<LayerTransform>()), wgpu::BufferUsages::STORAGE),
            extras: Mapped::new(device, ledger, "extra quads", stored(16, size_of::<Quad>()), wgpu::BufferUsages::VERTEX),
            blur: Mapped::new(device, ledger, "blur params", (MAX_BLUR_PASSES * UNIFORM_STRIDE) as u64, wgpu::BufferUsages::UNIFORM),
            filters: Mapped::new(device, ledger, "frame filters", stored(1, 16), wgpu::BufferUsages::STORAGE),
            used: None,
        }
    }

    fn all(&self) -> [&Mapped; 5] {
        [&self.globals, &self.layers, &self.extras, &self.blur, &self.filters]
    }
}

/// 一份显示列表
struct ListSlot {
    instances: Mapped,
    clips: Mapped,
    gradients: Mapped,
    /// 里面是第几版（0 是什么都没写过）
    version: u64,
    used: Option<wgpu::SubmissionIndex>,
}

impl ListSlot {
    fn new(device: &wgpu::Device, ledger: &Arc<Ledger>) -> Self {
        Self {
            instances: Mapped::new(device, ledger, "quad instances", stored(1024, size_of::<Quad>()), wgpu::BufferUsages::VERTEX),
            clips: Mapped::new(device, ledger, "clips", stored(16, size_of::<Clip>()), wgpu::BufferUsages::STORAGE),
            gradients: Mapped::new(device, ledger, "gradients", stored(16, 16), wgpu::BufferUsages::STORAGE),
            version: 0,
            used: None,
        }
    }

    fn all(&self) -> [&Mapped; 3] {
        [&self.instances, &self.clips, &self.gradients]
    }
}

struct Direct {
    frames: [FrameSlot; FRAMES],
    /// 下一帧用哪一份
    frame: usize,
    lists: [ListSlot; LISTS],
    /// 现在用的是哪一份显示列表
    list: usize,
    /// 最新的显示列表是第几版、最近一次整份换的是第几版
    version: u64,
    full: u64,
    /// 整份换了以后每一版修补了哪几段（只留最近几版）
    patches: VecDeque<(u64, Vec<Range<u32>>)>,
    /// 每帧的数据、显示列表各用哪一份时的绑定组
    binds: [[Option<wgpu::BindGroup>; LISTS]; FRAMES],
    /// 最近一次提交
    last: Option<wgpu::SubmissionIndex>,
}

impl Direct {
    fn new(device: &wgpu::Device, ledger: &Arc<Ledger>) -> Self {
        Self {
            frames: std::array::from_fn(|_| FrameSlot::new(device, ledger)),
            frame: 0,
            lists: std::array::from_fn(|_| ListSlot::new(device, ledger)),
            list: 0,
            version: 0,
            full: 0,
            patches: VecDeque::new(),
            binds: Default::default(),
            last: None,
        }
    }

    fn list(&mut self, device: &wgpu::Device, ledger: &Arc<Ledger>, quads: &[Quad], clips: &[Clip], gradients: &[[f32; 4]], patch: Option<&[Range<u32>]>) {
        // 让 GPU 用完的映射回调先到
        let _ = device.poll(wgpu::PollType::Poll);
        self.version += 1;
        match patch {
            Some(ranges) => {
                self.patches.push_back((self.version, ranges.to_vec()));
                while self.patches.len() > LISTS {
                    self.patches.pop_front();
                }
            }
            None => {
                self.full = self.version;
                self.patches.clear();
            }
        }
        let next = (self.list + 1) % LISTS;
        let slot = &mut self.lists[next];
        let used = slot.used.clone();
        let mut replaced = slot.instances.ready(device, ledger, stored(quads.len(), size_of::<Quad>()), used.as_ref());
        replaced |= slot.clips.ready(device, ledger, stored(clips.len(), size_of::<Clip>()), used.as_ref());
        replaced |= slot.gradients.ready(device, ledger, stored(gradients.len(), 16), used.as_ref());
        // 这一份只落后几次修补：只补这几次改过的图元
        let behind = self.version - slot.version;
        let catch_up = !replaced && slot.version >= self.full && slot.version > 0 && behind as usize <= self.patches.len();
        if catch_up {
            let size = size_of::<Quad>() as u64;
            let ranges: Vec<Range<u32>> = self.patches.iter().filter(|(v, _)| *v > slot.version).flat_map(|(_, r)| r.iter().cloned()).collect();
            for r in spans(&ranges) {
                slot.instances.write(u64::from(r.start) * size, bytemuck::cast_slice(&quads[r.start as usize..r.end as usize]));
            }
        } else {
            slot.instances.write(0, bytemuck::cast_slice(quads));
            slot.clips.write(0, bytemuck::cast_slice(clips));
            slot.gradients.write(0, bytemuck::cast_slice(gradients));
        }
        slot.version = self.version;
        for buffer in slot.all() {
            buffer.close();
        }
        if replaced {
            for row in &mut self.binds {
                row[next] = None;
            }
        }
        // 原来那一份不再用：GPU 用完以后映射回来，下次轮到时能写
        let old = &mut self.lists[self.list];
        old.used = self.last.clone();
        for buffer in old.all() {
            buffer.reopen();
        }
        self.list = next;
    }

    fn begin_frame(&mut self, device: &wgpu::Device, ledger: &Arc<Ledger>, sizes: FrameSizes, inputs: &BindInputs<'_>) -> Current {
        let _ = device.poll(wgpu::PollType::Poll);
        let k = self.frame;
        let slot = &mut self.frames[k];
        let used = slot.used.clone();
        let mut replaced = slot.globals.ready(device, ledger, stored(sizes.targets, UNIFORM_STRIDE), used.as_ref());
        replaced |= slot.layers.ready(device, ledger, stored(sizes.layers, size_of::<LayerTransform>()), used.as_ref());
        replaced |= slot.filters.ready(device, ledger, stored(sizes.filters, 16), used.as_ref());
        slot.extras.ready(device, ledger, stored(sizes.extras, size_of::<Quad>()), used.as_ref());
        slot.blur.ready(device, ledger, (MAX_BLUR_PASSES * UNIFORM_STRIDE) as u64, used.as_ref());
        if replaced {
            self.binds[k] = Default::default();
        }
        // 现在用的显示列表交给 GPU 之前不能映射着（还没上传过列表时，建的时候映射着）
        for buffer in self.lists[self.list].all() {
            buffer.close();
        }
        let (frame, list) = (&self.frames[k], &self.lists[self.list]);
        let bind = self.binds[k][self.list]
            .get_or_insert_with(|| bind_group(device, inputs, &frame.globals.buffer, [&frame.layers.buffer, &list.clips.buffer, &list.gradients.buffer, &frame.filters.buffer]))
            .clone();
        Current { bind_group: bind, instances: (*list.instances.buffer).clone(), extras: (*frame.extras.buffer).clone(), blur: Some((*frame.blur.buffer).clone()) }
    }

    fn write_frame(&mut self, data: &FrameData<'_>) {
        let slot = &self.frames[self.frame];
        slot.layers.write(0, bytemuck::cast_slice(data.layers));
        slot.globals.write(0, data.globals);
        slot.extras.write(0, bytemuck::cast_slice(data.extras));
        slot.blur.write(0, data.blur);
        slot.filters.write(0, bytemuck::cast_slice(data.filters));
        for buffer in slot.all() {
            buffer.close();
        }
    }

    fn submitted(&mut self, index: &wgpu::SubmissionIndex) {
        let slot = &mut self.frames[self.frame];
        slot.used = Some(index.clone());
        // GPU 用完以后映射回来，再轮到时能写
        for buffer in slot.all() {
            buffer.reopen();
        }
        self.lists[self.list].used = Some(index.clone());
        self.last = Some(index.clone());
        self.frame = (self.frame + 1) % FRAMES;
    }
}
