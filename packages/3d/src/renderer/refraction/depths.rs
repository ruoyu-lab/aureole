//! 相交玻璃在同一组着色器内先选深度再逐层着色。整屏保留邻域，避免折射射线跨条带时读到不同阶段的背景。

use aureole::gpu::wgpu;
use super::super::{create_buffer_init, shaders::PbrOutputMode};

const MAX_BYTES: u64 = 128 << 20;

pub(crate) struct Depths {
    size: [u32; 2],
    samples: u32,
    pub layers: usize,
    pub buffer: wgpu::Buffer,
    pub layout: wgpu::BindGroupLayout,
    pub binds: Vec<wgpu::BindGroup>,
}

pub(crate) fn capacity(size: [u32; 2], samples: u32, requested: usize, limit: u64) -> usize {
    let bytes = u64::from(size[0]) * u64::from(size[1]) * u64::from(samples) * 4;
    requested.min((limit.min(MAX_BYTES) / bytes) as usize)
}

impl Depths {
    // 单独预热隐藏材质时仅需布局，无需整屏深度表。
    pub fn layout(device: &wgpu::Device) -> wgpu::BindGroupLayout {
        device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("scene3d.glass_layers"),
            entries: &[
                super::super::oit::layers::storage(0, false),
                wgpu::BindGroupLayoutEntry {
                    binding: 1, visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform, has_dynamic_offset: false, min_binding_size: None,
                    },
                    count: None,
                },
            ],
        })
    }

    pub fn output(&self, motion: bool) -> PbrOutputMode {
        PbrOutputMode::Glass { samples: self.samples, motion }
    }

    pub fn ensure(slot: &mut Option<Self>, device: &wgpu::Device, queue: &wgpu::Queue, size: [u32; 2], samples: u32, layers: usize) {
        if slot.as_ref().is_some_and(|d| (d.size, d.samples, d.layers) == (size, samples, layers)) {
            return;
        }
        let buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("scene3d.glass_depths"),
            size: u64::from(size[0]) * u64::from(size[1]) * u64::from(samples) * layers as u64 * 4,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let layout = Self::layout(device);
        let binds = (0..=layers).map(|rank| {
            let params = [size[0], samples, layers as u32, rank as u32].map(u32::to_le_bytes);
            let uniform = create_buffer_init(device, queue, "scene3d.glass_rank", params.as_flattened(), wgpu::BufferUsages::UNIFORM);
            device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("scene3d.glass_layer"), layout: &layout,
                entries: &[
                    wgpu::BindGroupEntry { binding: 0, resource: buffer.as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 1, resource: uniform.as_entire_binding() },
                ],
            })
        }).collect();
        *slot = Some(Self { size, samples, layers, buffer, layout, binds });
    }
}

#[test]
fn bounded_per_sample_at_high_resolution() {
    assert_eq!(capacity([1920, 1080], 4, 8, MAX_BYTES), 4);
    assert_eq!(capacity([3840, 2160], 1, 8, MAX_BYTES), 4);
    assert_eq!(capacity([3840, 2160], 4, 8, 64 << 20), 0);
}
