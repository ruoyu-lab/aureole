//! 共用内存的设备上，像素怎么写进纹理：字形、路径的图集，图片（图片图集和单独的纹理，各级 mip，动图换帧）。
//!
//! 经队列上传纹理（`queue.write_texture`）时，wgpu 先把像素写进暂存区，提交时再用拷贝命令拷进纹理。Metal 上只要用到
//! 拷贝命令，驱动就给进程另分一块内存（M4 Pro 上约 80 MB），停用约 1.5 秒后才放掉。界面上有字在变（计数、时间、新来的
//! 消息）、有动图在动时，隔一会儿就要上传，这一块就一直占着。
//!
//! 这里改成：像素直接写进一块 CPU 能映射、GPU 也能直接读的缓冲区，再用一个很小的渲染通道把它们画进纹理。在画东西时，
//! 驱动给渲染分的那一块本来就占着，不会另外多占。每个要写的块是一个实例（`shaders/texture_writes.wgsl`），同一张纹理的
//! 同一级一个通道。同一块写了几次时（变形中的路径）按先后顺序画，后写的盖住先写的。sRGB 的纹理经不编码的视图写，
//! 字节原样不变；半精度浮点的原样写进半精度浮点的纹理。
//!
//! 攒下的块在下一次提交里、所有通道之前画进去（[`TextureWriter::encode`]）。新建的纹理每一级第一次写时用"清空"开始
//! 通道（整级顺带清成 0，wgpu 就不用另外清）；一块盖满整级时也是。纹理换掉了，攒下的、写给旧纹理的块丢掉。

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use crate::memory::{self, Ledger};
use crate::pipeline::{COMPILE_LOG, shader_module};

const SHADER: &str = include_str!("shaders/texture_writes.wgsl");
/// 每一块的描述占几个 u32：横、纵、宽、高，像素从第几个字节开始，这一级的宽、高，一个空位
const WORDS: usize = 8;
const HEADER: usize = WORDS * 4;

/// 写进这种纹理时用的视图格式和片元着色器：sRGB 的按不编码的格式写
fn write_format(format: wgpu::TextureFormat) -> Option<(wgpu::TextureFormat, &'static str)> {
    match format {
        wgpu::TextureFormat::R8Unorm => Some((format, "fs_coverage")),
        wgpu::TextureFormat::Rgba8Unorm | wgpu::TextureFormat::Rgba8UnormSrgb => Some((wgpu::TextureFormat::Rgba8Unorm, "fs_color")),
        wgpu::TextureFormat::Rgba16Float => Some((format, "fs_float")),
        _ => None,
    }
}

/// 这种格式能不能这样写（别的格式照旧经队列）
pub(crate) fn writable(format: wgpu::TextureFormat) -> bool {
    write_format(format).is_some()
}

/// 攒下的一块：写到哪张纹理的哪一级的哪里，像素在 `bytes` 里的哪一段
struct Block {
    target: wgpu::Texture,
    level: u32,
    rect: [u32; 4],
    start: usize,
    len: usize,
}

#[allow(clippy::mutable_key_type, reason = "纹理按 wgpu 的编号比较、哈希，里面可变的部分不参与")]
pub(crate) struct TextureWriter {
    device: wgpu::Device,
    ledger: Arc<Ledger>,
    /// 第一次要写时才建
    pipelines: Option<Pipelines>,
    blocks: Vec<Block>,
    /// 攒下的像素（每块从 4 字节对齐的地方开始）
    bytes: Vec<u8>,
    /// 新建、还没写过的纹理的各级
    fresh: HashSet<(wgpu::Texture, u32)>,
}

impl TextureWriter {
    pub(crate) fn new(device: &wgpu::Device, ledger: &Arc<Ledger>) -> Self {
        Self { device: device.clone(), ledger: ledger.clone(), pipelines: None, blocks: Vec::new(), bytes: Vec::new(), fresh: HashSet::new() }
    }

    /// 新建的纹理：每一级第一次写时整级清成 0
    pub(crate) fn created(&mut self, texture: &wgpu::Texture) {
        for level in 0..texture.mip_level_count() {
            self.fresh.insert((texture.clone(), level));
        }
    }

    /// 不再用的纹理：攒下的、写给它的块丢掉
    pub(crate) fn discard(&mut self, texture: &wgpu::Texture) {
        self.blocks.retain(|block| block.target != *texture);
        self.fresh.retain(|(t, _)| t != texture);
        if self.blocks.is_empty() {
            self.bytes.clear();
        }
    }

    /// 攒下一块：写到 `target` 第 `level` 级的 `origin`，`size` 是宽、高，`pixels` 逐行紧密排列
    pub(crate) fn push(&mut self, target: &wgpu::Texture, level: u32, origin: [u32; 2], size: [u32; 2], pixels: &[u8]) {
        if size[0] == 0 || size[1] == 0 || pixels.is_empty() {
            return;
        }
        self.bytes.resize(self.bytes.len().next_multiple_of(4), 0);
        let start = self.bytes.len();
        self.bytes.extend_from_slice(pixels);
        let [x, y] = origin;
        self.blocks.push(Block { target: target.clone(), level, rect: [x, y, size[0], size[1]], start, len: pixels.len() });
    }

    /// 有攒下、还没画进纹理的块
    pub(crate) fn has_pending(&self) -> bool {
        !self.blocks.is_empty()
    }

    /// 把攒下的块画进纹理。要编在这次提交里所有用到这些纹理的通道前面
    pub(crate) fn encode(&mut self, commands: &mut wgpu::CommandEncoder) {
        if self.blocks.is_empty() {
            return;
        }
        let device = &self.device;
        let pipelines = self.pipelines.get_or_insert_with(|| Pipelines::new(device));
        let mut blocks = std::mem::take(&mut self.blocks);
        // 同一张纹理的同一级挨在一起，一个通道（稳定排序：同一级里的先后不变）
        blocks.sort_by(|a, b| (&a.target, a.level).cmp(&(&b.target, b.level)));
        // 一块缓冲区绑定的大小有上限：超过时分几批（一块最大的，4096 见方的彩色字形，也只有 64 MB）
        let limit = device.limits().max_storage_buffer_binding_size as usize;
        let mut rest = &blocks[..];
        while !rest.is_empty() {
            let mut size = 0;
            let count = rest
                .iter()
                .take_while(|block| {
                    size += HEADER + block.len.next_multiple_of(4);
                    size <= limit
                })
                .count()
                .max(1);
            let (batch, tail) = rest.split_at(count);
            let buffer = fill(device, &self.ledger, &self.bytes, batch);
            draw(device, commands, pipelines, &buffer, batch, &mut self.fresh);
            rest = tail;
        }
        self.bytes.clear();
    }

    /// 不画、只把攒下的块画进纹理并提交（上传了却一直不画时，见 `Renderer::submit_uploads`）
    pub(crate) fn submit(&mut self, queue: &wgpu::Queue, submission: crate::submission::Submission) {
        let mut commands = self.device.create_command_encoder(&Default::default());
        self.encode(&mut commands);
        submission.submit(queue, Some(commands.finish()));
    }
}

/// 第 `level` 级的宽、高
fn level_size(texture: &wgpu::Texture, level: u32) -> [u32; 2] {
    [(texture.width() >> level).max(1), (texture.height() >> level).max(1)]
}

/// 一批块的描述和像素写进一块新的、建的时候就映射着的缓冲区（GPU 用完它，wgpu 就回收）
fn fill(device: &wgpu::Device, ledger: &Arc<Ledger>, bytes: &[u8], batch: &[Block]) -> memory::Tracked<wgpu::Buffer> {
    let header = batch.len() * HEADER;
    let size = header + batch.iter().map(|block| block.len.next_multiple_of(4)).sum::<usize>();
    let buffer = memory::buffer(
        device,
        ledger,
        &wgpu::BufferDescriptor { label: Some("texture writes"), size: size as u64, usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::MAP_WRITE, mapped_at_creation: true },
    );
    match buffer.slice(..).get_mapped_range_mut() {
        Ok(mut view) => {
            let mut at = header;
            for (i, block) in batch.iter().enumerate() {
                let [x, y, width, height] = block.rect;
                let [level_width, level_height] = level_size(&block.target, block.level);
                let words = [x, y, width, height, at as u32, level_width, level_height, 0];
                view.slice(i * HEADER..(i + 1) * HEADER).copy_from_slice(bytemuck::cast_slice(&words));
                view.slice(at..at + block.len).copy_from_slice(&bytes[block.start..block.start + block.len]);
                at += block.len.next_multiple_of(4);
            }
        }
        Err(error) => tracing::error!("写不进像素缓冲区：{error}"),
    }
    buffer.unmap();
    buffer
}

/// 一批块画进各自的纹理：同一张纹理的同一级一个通道
#[allow(clippy::mutable_key_type, reason = "纹理按 wgpu 的编号比较、哈希，里面可变的部分不参与")]
fn draw(device: &wgpu::Device, commands: &mut wgpu::CommandEncoder, pipelines: &mut Pipelines, buffer: &wgpu::Buffer, batch: &[Block], fresh: &mut HashSet<(wgpu::Texture, u32)>) {
    let bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("texture writes"),
        layout: &pipelines.layout,
        entries: &[wgpu::BindGroupEntry { binding: 0, resource: buffer.as_entire_binding() }],
    });
    let mut first = 0;
    while first < batch.len() {
        let (target, level) = (&batch[first].target, batch[first].level);
        let end = first + batch[first..].iter().take_while(|block| block.target == *target && block.level == level).count();
        let Some((format, entry)) = write_format(target.format()) else {
            first = end;
            continue;
        };
        let view = target.create_view(&wgpu::TextureViewDescriptor { format: Some(format), base_mip_level: level, mip_level_count: Some(1), ..Default::default() });
        // 新建的纹理这一级第一次写、或者第一块就盖满整级：清空开始（不用读原来的内容，wgpu 也不用另外清）
        let [x, y, width, height] = batch[first].rect;
        let whole = [x, y, width, height] == [0, 0, level_size(target, level)[0], level_size(target, level)[1]];
        let load = if fresh.remove(&(target.clone(), level)) || whole { wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT) } else { wgpu::LoadOp::Load };
        let mut pass = commands.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("texture writes"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment { view: &view, depth_slice: None, resolve_target: None, ops: wgpu::Operations { load, store: wgpu::StoreOp::Store } })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        pass.set_pipeline(pipelines.for_format(device, format, entry));
        pass.set_bind_group(0, &bind, &[]);
        pass.draw(0..4, first as u32..end as u32);
        first = end;
    }
}

/// 写纹理的管线：覆盖率（单字节）、彩色（四字节）、半精度浮点（八字节）各一条，第一次用到时建
struct Pipelines {
    module: wgpu::ShaderModule,
    layout: wgpu::BindGroupLayout,
    pipeline_layout: wgpu::PipelineLayout,
    by_format: HashMap<wgpu::TextureFormat, wgpu::RenderPipeline>,
}

impl Pipelines {
    fn new(device: &wgpu::Device) -> Self {
        let module = shader_module(device, "texture writes", wgpu::ShaderSource::Wgsl(SHADER.into()));
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("texture writes"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Storage { read_only: true }, has_dynamic_offset: false, min_binding_size: None },
                count: None,
            }],
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor { label: Some("texture writes"), bind_group_layouts: &[Some(&layout)], immediate_size: 0 });
        Self { module, layout, pipeline_layout, by_format: HashMap::new() }
    }

    /// 写进 `format`（视图的格式，见 [`write_format`]）用的管线
    fn for_format(&mut self, device: &wgpu::Device, format: wgpu::TextureFormat, entry: &str) -> &wgpu::RenderPipeline {
        let (module, layout) = (&self.module, &self.pipeline_layout);
        self.by_format.entry(format).or_insert_with(|| {
            let start = std::time::Instant::now();
            let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some("texture writes"),
                layout: Some(layout),
                vertex: wgpu::VertexState { module, entry_point: Some("vs_main"), compilation_options: Default::default(), buffers: &[] },
                fragment: Some(wgpu::FragmentState {
                    module,
                    entry_point: Some(entry),
                    compilation_options: Default::default(),
                    targets: &[Some(wgpu::ColorTargetState { format, blend: None, write_mask: wgpu::ColorWrites::ALL })],
                }),
                primitive: wgpu::PrimitiveState { topology: wgpu::PrimitiveTopology::TriangleStrip, ..Default::default() },
                depth_stencil: None,
                multisample: Default::default(),
                multiview_mask: None,
                cache: None,
            });
            tracing::debug!(target: COMPILE_LOG, "写纹理的管线（{format:?}）：{:.1} ms", start.elapsed().as_secs_f64() * 1000.0);
            pipeline
        })
    }
}
