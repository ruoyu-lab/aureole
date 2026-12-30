//! 局部重画的底图纹理与全屏贴回 / 活动区清屏管线。
//!
//! 管线按目标格式延迟创建，没触发局部重画（简单画面、离屏截图）时完全不编译；
//! 底图纹理的显存记在 [`crate::GpuMemory::offscreen`] 下，空闲满 [`crate::IDLE_RELEASE`] 或内存紧张时立即归还。

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Instant;

use crate::Color;
use crate::encoder::Surface;
use crate::memory::{self, Kind, Ledger, Tracked};
use crate::pipeline::{COMPILE_LOG, shader_module};
use crate::plan::Variants;

const BLIT_SHADER: &str = r#"
@group(0) @binding(0) var source: texture_2d<f32>;

@vertex
fn vs_main(@builtin(vertex_index) index: u32) -> @builtin(position) vec4<f32> {
    let x = f32(i32(index & 1u) * 4 - 1);
    let y = f32(i32(index >> 1u) * 4 - 1);
    return vec4<f32>(x, y, 0.0, 1.0);
}

@fragment
fn fs_blit(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    return textureLoad(source, vec2<i32>(position.xy), 0);
}
"#;

const CLEAR_SHADER: &str = include_str!("shaders/partial.wgsl");

/// 决定一张底图能否继续复用的全部帧级参数（任一项变化时底图作废）
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct BaseKey {
    pub width: u32,
    pub height: u32,
    pub scale_bits: u32,
    pub format: wgpu::TextureFormat,
    pub clear: Color,
    pub headroom_bits: u32,
    pub transparent: bool,
    pub variants: Variants,
}

/// 局部重画留存的一张整窗底图纹理
pub(crate) struct BaseTexture {
    texture: Tracked<wgpu::Texture>,
    pub view: wgpu::TextureView,
    /// 按 `effect_layout` 建好的绑定组，供贴回通道直接绑定
    pub effect: wgpu::BindGroup,
    pub format: wgpu::TextureFormat,
    pub size: [u32; 2],
    pub key: BaseKey,
    pub last_used: Instant,
    raw_views: bool,
}

impl BaseTexture {
    pub fn new(
        device: &wgpu::Device,
        ledger: &Arc<Ledger>,
        effect_layout: &wgpu::BindGroupLayout,
        key: BaseKey,
        raw_views: bool,
        now: Instant,
    ) -> Self {
        let format = key.format;
        let size = [key.width, key.height];
        let raw = [crate::copy_pass::raw_format(format)];
        let view_formats: &[wgpu::TextureFormat] = if raw_views && format.is_srgb() { &raw } else { &[] };
        let descriptor = wgpu::TextureDescriptor {
            label: Some("partial redraw base"),
            size: wgpu::Extent3d { width: size[0], height: size[1], depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                | wgpu::TextureUsages::TEXTURE_BINDING
                | wgpu::TextureUsages::COPY_SRC
                | wgpu::TextureUsages::COPY_DST,
            view_formats,
        };
        let texture = memory::texture(device, ledger, Kind::Offscreen, &descriptor);
        let view = texture.create_view(&Default::default());
        let effect = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("partial redraw base"),
            layout: effect_layout,
            entries: &[wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&view) }],
        });
        Self { texture, view, effect, format, size, key, last_used: now, raw_views }
    }

    pub fn surface(&self) -> Surface {
        Surface {
            texture: (*self.texture).clone(),
            view: self.view.clone(),
            format: self.format,
            origin: [0.0; 2],
            size: self.size,
            clip_stop: 0,
            pooled: self.raw_views,
        }
    }
}

/// 贴回纹理（不混合、`textureLoad`）与活动区清屏（不混合）的延迟编译管线
pub(crate) struct PartialPass {
    blit_module: wgpu::ShaderModule,
    clear_module: wgpu::ShaderModule,
    blit_layout: wgpu::PipelineLayout,
    clear_layout: wgpu::PipelineLayout,
    blits: HashMap<wgpu::TextureFormat, wgpu::RenderPipeline>,
    clears: HashMap<wgpu::TextureFormat, wgpu::RenderPipeline>,
}

impl PartialPass {
    pub fn new(device: &wgpu::Device, globals_layout: &wgpu::BindGroupLayout, effect_layout: &wgpu::BindGroupLayout) -> Self {
        let blit_module = shader_module(device, "partial blit", wgpu::ShaderSource::Wgsl(BLIT_SHADER.into()));
        let clear_module = shader_module(device, "partial clear", wgpu::ShaderSource::Wgsl(CLEAR_SHADER.into()));
        let blit_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("partial blit"),
            bind_group_layouts: &[Some(effect_layout)],
            immediate_size: 0,
        });
        let clear_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("partial clear"),
            bind_group_layouts: &[Some(globals_layout)],
            immediate_size: 0,
        });
        Self { blit_module, clear_module, blit_layout, clear_layout, blits: HashMap::new(), clears: HashMap::new() }
    }

    /// 把与目标同格式的纹理按像素原样不混合贴到目标的管线
    pub fn blit(&mut self, device: &wgpu::Device, format: wgpu::TextureFormat) -> &wgpu::RenderPipeline {
        self.blits.entry(format).or_insert_with(|| {
            let start = Instant::now();
            let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some("partial blit"),
                layout: Some(&self.blit_layout),
                vertex: wgpu::VertexState { module: &self.blit_module, entry_point: Some("vs_main"), compilation_options: Default::default(), buffers: &[] },
                fragment: Some(wgpu::FragmentState {
                    module: &self.blit_module,
                    entry_point: Some("fs_blit"),
                    compilation_options: Default::default(),
                    targets: &[Some(wgpu::ColorTargetState { format, blend: None, write_mask: wgpu::ColorWrites::ALL })],
                }),
                primitive: wgpu::PrimitiveState { topology: wgpu::PrimitiveTopology::TriangleList, ..Default::default() },
                depth_stencil: None,
                multisample: Default::default(),
                multiview_mask: None,
                cache: None,
            });
            tracing::debug!(target: COMPILE_LOG, "局部重画贴回管线（{format:?}）：{:.1} ms", start.elapsed().as_secs_f64() * 1000.0);
            pipeline
        })
    }

    /// 在活动区裁剪矩形内用线性清屏色不混合盖掉旧内容的管线
    pub fn clear(&mut self, device: &wgpu::Device, format: wgpu::TextureFormat) -> &wgpu::RenderPipeline {
        self.clears.entry(format).or_insert_with(|| {
            let start = Instant::now();
            let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some("partial clear"),
                layout: Some(&self.clear_layout),
                vertex: wgpu::VertexState { module: &self.clear_module, entry_point: Some("vs_main"), compilation_options: Default::default(), buffers: &[] },
                fragment: Some(wgpu::FragmentState {
                    module: &self.clear_module,
                    entry_point: Some("fs_clear"),
                    compilation_options: Default::default(),
                    targets: &[Some(wgpu::ColorTargetState { format, blend: None, write_mask: wgpu::ColorWrites::ALL })],
                }),
                primitive: wgpu::PrimitiveState { topology: wgpu::PrimitiveTopology::TriangleList, ..Default::default() },
                depth_stencil: None,
                multisample: Default::default(),
                multiview_mask: None,
                cache: None,
            });
            tracing::debug!(target: COMPILE_LOG, "局部重画清屏管线（{format:?}）：{:.1} ms", start.elapsed().as_secs_f64() * 1000.0);
            pipeline
        })
    }
}
