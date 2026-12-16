//! 画面上屏：画面元素的渲染器在渲染线程上每帧按媒体时钟从帧队列里取该显示的那一帧，
//! 包成纹理（系统解码器的帧不复制，内存里的帧传上去），用 `video.wgsl` 换成 RGB 画进元素的目标纹理。
//!
//! 上屏和解码在不同线程：引擎线程只往队列里放，这里只取。暂停时不取新帧，画面停在最后一帧。

mod color;
mod textures;

use std::sync::{Arc, LazyLock, Mutex, PoisonError, Weak};

use aureole_core::ImageFit;
use render::{GpuFrameContext, GpuSurfaceOptions, GpuSurfaceRenderer};

use self::color::Params;
use self::textures::FrameTextures;
use crate::engine::clock::host_now;
use crate::frame::VideoFrame;
use crate::player::Current;

/// 主线程交给渲染器的：怎么放进框里、画面转了多少、显示的大小
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Layout {
    pub(crate) fit: ImageFit,
    /// 顺时针转了几度（0、90、180、270）
    pub(crate) rotation: u16,
    /// 显示的大小（转过、按像素宽高比拉过）；没有时按帧的大小
    pub(crate) display: Option<[u32; 2]>,
}

/// 画面元素的渲染器
pub(crate) struct VideoRenderer {
    current: Current,
    /// 上一帧来自哪次打开。换源后即使新媒体没有画面，也要清掉旧纹理。
    source: Weak<crate::engine::Shared>,
    layout: Arc<Mutex<Layout>>,
    pipeline: Option<Pipeline>,
    /// 只有第一次取出到点的帧才统计，重绘和换窗口不重复计数。
    pending: Option<Arc<crate::engine::Shared>>,
    /// 正在显示的帧和包好的纹理
    shown: Option<(VideoFrame, Option<FrameTextures>)>,
    /// 上一帧的资源，等本次命令提交完成后释放。
    retired: Option<(VideoFrame, Option<FrameTextures>)>,
}

struct Pipeline {
    gpu_id: u64,
    format: wgpu::TextureFormat,
    pipeline: wgpu::RenderPipeline,
    layout: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    uniforms: wgpu::Buffer,
    /// 不用的纹理槽位放的 1×1 纹理
    blank: wgpu::TextureView,
}

impl VideoRenderer {
    pub(crate) fn new(current: Current, layout: Arc<Mutex<Layout>>) -> Self {
        Self { current, source: Weak::new(), layout, pipeline: None, pending: None, shown: None, retired: None }
    }

    fn select_frame(&mut self) {
        let shared = self.current.lock().unwrap_or_else(PoisonError::into_inner).clone();
        let changed = shared.as_ref().map_or_else(|| self.shown.is_some(), |s| self.source.as_ptr() != Arc::as_ptr(s));
        let mut fresh = false;
        let frame = shared.as_ref().and_then(|s| {
            let now = s.clock.time_at(host_now());
            if let Some(frame) = s.video.take_due(now) {
                fresh = true;
                Some(frame)
            } else {
                // 全屏或外屏重新挂载时，暂停的画面仍需要重新绘制。
                if changed || self.shown.is_none() { s.video.latest() } else { None }
            }
        });
        if changed || frame.is_some() {
            if changed { self.source = shared.as_ref().map_or_else(Weak::new, Arc::downgrade); }
            if fresh { self.pending = shared; }
            self.retired = self.shown.take();
            self.shown = frame.map(|f| (f, None));
        }
    }
}

impl GpuSurfaceRenderer for VideoRenderer {
    fn frame_config(&mut self, config: GpuSurfaceOptions) -> GpuSurfaceOptions {
        self.select_frame();
        let Some((frame, _)) = &self.shown else { return config };
        let color = frame.color().resolved(frame.size()[1]);
        if color.needs_extended_range() {
            config.hdr_output(color.peak_nits() / crate::ColorInfo::REFERENCE_WHITE_NITS)
        } else { config }
    }

    fn render(&mut self, cx: &mut GpuFrameContext<'_>) {
        if let Some(old) = self.retired.take() { cx.keep_alive(old); }
        if cx.device_changed {
            self.pipeline = None;
            if let Some((_, textures)) = &mut self.shown {
                *textures = None;
            }
        }
        if self.pipeline.as_ref().is_none_or(|p| p.gpu_id != cx.gpu_id || p.format != cx.format) {
            self.pipeline = Some(Pipeline::new(cx.device, cx.format, cx.gpu_id));
        }
        let Some(pipeline) = &self.pipeline else { return };

        // 包纹理（每帧一次；失败的帧跳过，记一下原因）
        let mut draw = None;
        if let Some((frame, textures)) = &mut self.shown {
            if textures.is_none() {
                match FrameTextures::new(cx.device, cx.queue, frame) {
                    Ok(t) => *textures = Some(t),
                    Err(e) => tracing::warn!("这一帧上不了屏：{e}"),
                }
            }
            if let Some(t) = textures {
                let layout = *self.layout.lock().unwrap_or_else(PoisonError::into_inner);
                let mut params = color::params(frame.color(), frame.size()[1], t.sampling, t.bits, t.container_bits);
                let display = layout.display.unwrap_or_else(|| rotated(frame.size(), layout.rotation));
                params.rect = fit_rect(layout.fit, display, cx.size);
                params.mode[2] = u32::from(layout.rotation / 90 % 4);
                draw = Some((params, t.bind_group(cx.device, pipeline)));
            }
        }

        let mut pass = cx.encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("视频"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: cx.target_view,
                depth_slice: None,
                resolve_target: None,
                // 框里画面以外的部分透明：元素自己的背景（比如黑色）露出来
                ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT), store: wgpu::StoreOp::Store },
            })],
            ..Default::default()
        });
        let success = draw.is_some();
        if let Some((params, bind_group)) = draw {
            cx.queue.write_buffer(&pipeline.uniforms, 0, bytemuck::bytes_of(&params));
            pass.set_pipeline(&pipeline.pipeline);
            pass.set_bind_group(0, &bind_group, &[]);
            pass.draw(0..4, 0..1);
        }
        if let Some(shared) = self.pending.take() { shared.counters.submitted(success); }
    }
}

/// 转过以后的大小
pub(crate) fn rotated(size: [u32; 2], rotation: u16) -> [u32; 2] {
    if rotation % 180 == 90 { [size[1], size[0]] } else { size }
}

/// 画面（显示大小 `content`，像素）按 `fit` 放进 `target`（宽高）里有多大。
/// `pixels_per_unit` 是目标的一个单位合几个像素（原始大小、只缩小不放大这两种要用）
pub(crate) fn fitted_size(fit: ImageFit, content: [u32; 2], target: [f32; 2], pixels_per_unit: f32) -> [f32; 2] {
    let natural = content.map(|n| n.max(1) as f32 / pixels_per_unit.max(f32::EPSILON));
    fit.fitted_size(natural, target.map(|n| n.max(1.0)))
}

/// 画面在 `target`（物理像素）里的哪块，裁剪空间（左、下、右、上）
fn fit_rect(fit: ImageFit, content: [u32; 2], target: [u32; 2]) -> [f32; 4] {
    let t = [target[0].max(1) as f32, target[1].max(1) as f32];
    let [w, h] = fitted_size(fit, content, t, 1.0);
    let (w, h) = (w / t[0], h / t[1]);
    [-w, -h, w, h]
}

impl Pipeline {
    fn new(device: &wgpu::Device, format: wgpu::TextureFormat, gpu_id: u64) -> Self {
        static SHADER: LazyLock<String> = LazyLock::new(|| [render::SRGB_WGSL, include_str!("video.wgsl")].concat());
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("视频"),
            source: wgpu::ShaderSource::Wgsl(SHADER.as_str().into()),
        });
        let texture = |binding| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Texture { sample_type: wgpu::TextureSampleType::Float { filterable: true }, view_dimension: wgpu::TextureViewDimension::D2, multisampled: false },
            count: None,
        };
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("视频"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                    ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Uniform, has_dynamic_offset: false, min_binding_size: None },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry { binding: 1, visibility: wgpu::ShaderStages::FRAGMENT, ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering), count: None },
                texture(2),
                texture(3),
                texture(4),
            ],
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor { label: Some("视频"), bind_group_layouts: &[Some(&layout)], immediate_size: 0 });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("视频"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState { module: &shader, entry_point: Some("vs"), compilation_options: Default::default(), buffers: &[] },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs"),
                compilation_options: wgpu::PipelineCompilationOptions {
                    constants: &[
                        ("REFERENCE_WHITE_NITS", f64::from(render::REFERENCE_WHITE_NITS)),
                        ("HLG_PEAK_NITS", f64::from(render::HLG_PEAK_NITS)),
                    ],
                    ..Default::default()
                },
                targets: &[Some(wgpu::ColorTargetState { format, blend: None, write_mask: wgpu::ColorWrites::ALL })],
            }),
            primitive: wgpu::PrimitiveState { topology: wgpu::PrimitiveTopology::TriangleStrip, ..Default::default() },
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview_mask: None,
            cache: None,
        });
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("视频"),
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        let uniforms = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("视频"),
            size: size_of::<Params>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let blank = device
            .create_texture(&wgpu::TextureDescriptor {
                label: Some("视频的空槽位"),
                size: wgpu::Extent3d { width: 1, height: 1, depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::R8Unorm,
                usage: wgpu::TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
            })
            .create_view(&Default::default());
        Self { gpu_id, format, pipeline, layout, sampler, uniforms, blank }
    }
}
