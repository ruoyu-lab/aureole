//! 有界逐像素透明。分条复用同一份计数和片元存储，重叠超过上限的像素改读加权结果。

use aureole::gpu::wgpu;

const MAX_BYTES: u64 = 128 << 20;
const RECORD: u64 = 12;

pub(super) struct Layers {
    pub rows: u32,
    pub counts: wgpu::Buffer,
    pub colors: wgpu::Buffer,
    pub bind: wgpu::BindGroup,
    pub depth: wgpu::TextureView,
}

pub(in crate::renderer) fn storage(binding: u32, read_only: bool) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::FRAGMENT,
        ty: wgpu::BindingType::Buffer {
            ty: wgpu::BufferBindingType::Storage { read_only },
            has_dynamic_offset: false,
            min_binding_size: None,
        },
        count: None,
    }
}

pub(super) fn capture_layout(device: &wgpu::Device, samples: u32) -> wgpu::BindGroupLayout {
    let depth = wgpu::BindGroupLayoutEntry {
        binding: 2, visibility: wgpu::ShaderStages::FRAGMENT,
        ty: wgpu::BindingType::Texture {
            sample_type: wgpu::TextureSampleType::Depth,
            view_dimension: wgpu::TextureViewDimension::D2,
            multisampled: samples > 1,
        },
        count: None,
    };
    device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("scene3d.capture_layers"), entries: &[storage(0, false), storage(1, false), depth],
    })
}

fn strip_rows(size: [u32; 2], layers: u8, samples: u32, limit: u64) -> u32 {
    let row_bytes = u64::from(size[0]) * RECORD * u64::from(layers) * u64::from(samples);
    (limit.min(MAX_BYTES) / row_bytes).clamp(1, u64::from(size[1])) as u32
}

impl Layers {
    pub fn new(device: &wgpu::Device, layout: &wgpu::BindGroupLayout, depth: &wgpu::TextureView, size: [u32; 2], layers: u8, samples: u32) -> Self {
        let limits = device.limits();
        let rows = strip_rows(size, layers, samples, limits.max_storage_buffer_binding_size.min(limits.max_buffer_size));
        let pixels = u64::from(samples) * u64::from(rows) * u64::from(size[0]);
        let make = |label, size, extra| device.create_buffer(&wgpu::BufferDescriptor {
            label: Some(label), size, usage: wgpu::BufferUsages::STORAGE | extra, mapped_at_creation: false,
        });
        let counts = make("scene3d.layer_counts", pixels * 4, wgpu::BufferUsages::COPY_DST);
        let colors = make("scene3d.layer_colors", pixels * u64::from(layers) * RECORD, wgpu::BufferUsages::empty());
        let bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
            layout,
            label: Some("scene3d.capture_layers"),
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: counts.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 1, resource: colors.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::TextureView(depth) },
            ],
        });
        Self { rows, counts, colors, bind, depth: depth.clone() }
    }
}
