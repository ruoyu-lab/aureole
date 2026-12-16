//! 一帧画面变成能采样的纹理：系统解码器的帧直接包（不复制），内存里的帧传上去，应用给的纹理原样用。

use super::Pipeline;
use super::color::Sampling;
use crate::frame::{CpuPicture, Picture, PixelFormat, VideoFrame};

/// 包好的一帧
pub(super) struct FrameTextures {
    /// 按着色器的槽位顺序（Y、CbCr 或 Y、Cb、Cr，或者一张 RGB）
    views: Vec<wgpu::TextureView>,
    pub(super) sampling: Sampling,
    /// 样本的有效位数
    pub(super) bits: u32,
    /// 纹理里每个样本占几位
    pub(super) container_bits: u32,
    bind_group: Option<(u64, wgpu::BindGroup)>,
}

impl FrameTextures {
    pub(super) fn new(device: &wgpu::Device, queue: &wgpu::Queue, frame: &VideoFrame) -> Result<Self, String> {
        let view = |t: &wgpu::Texture| t.create_view(&wgpu::TextureViewDescriptor::default());
        let (views, sampling, bits, container_bits) = match &frame.picture {
            #[cfg(target_vendor = "apple")]
            Picture::Native(buffer) => {
                let planes = crate::platform::apple::surface::wrap(device, buffer)?;
                let ten_bit = buffer.layout().is_some_and(|l| l.ten_bit);
                (vec![view(&planes.luma), view(&planes.chroma)], Sampling::BiPlanar, if ten_bit { 10 } else { 8 }, if ten_bit { 16 } else { 8 })
            }
            #[cfg(windows)]
            Picture::Native(frame) => {
                let texture = frame.open(device)?;
                let ten_bit = frame.ten_bit();
                let plane = |aspect, format| {
                    texture.create_view(&wgpu::TextureViewDescriptor { format: Some(format), aspect, ..Default::default() })
                };
                let (luma, chroma) = if ten_bit {
                    (wgpu::TextureFormat::R16Unorm, wgpu::TextureFormat::Rg16Unorm)
                } else {
                    (wgpu::TextureFormat::R8Unorm, wgpu::TextureFormat::Rg8Unorm)
                };
                let views = vec![plane(wgpu::TextureAspect::Plane0, luma), plane(wgpu::TextureAspect::Plane1, chroma)];
                (views, Sampling::BiPlanar, if ten_bit { 10 } else { 8 }, if ten_bit { 16 } else { 8 })
            }
            Picture::Texture(texture) => (vec![view(texture)], Sampling::Rgb { srgb_texture: texture.format().is_srgb() }, 8, 8),
            Picture::Cpu(picture) => upload(device, queue, picture)?,
        };
        Ok(Self { views, sampling, bits, container_bits, bind_group: None })
    }

    /// 这一帧的绑定组（同一个设备上建一次）
    pub(super) fn bind_group(&mut self, device: &wgpu::Device, pipeline: &Pipeline) -> wgpu::BindGroup {
        if let Some((gpu, group)) = &self.bind_group
            && *gpu == pipeline.gpu_id
        {
            return group.clone();
        }
        let slot = |i: usize| self.views.get(i).unwrap_or(&pipeline.blank);
        let group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("视频帧"),
            layout: &pipeline.layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: pipeline.uniforms.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::Sampler(&pipeline.sampler) },
                wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::TextureView(slot(0)) },
                wgpu::BindGroupEntry { binding: 3, resource: wgpu::BindingResource::TextureView(slot(1)) },
                wgpu::BindGroupEntry { binding: 4, resource: wgpu::BindingResource::TextureView(slot(2)) },
            ],
        });
        self.bind_group = Some((pipeline.gpu_id, group.clone()));
        group
    }
}

/// 内存里的帧：每个平面一张纹理，按行距传上去
fn upload(device: &wgpu::Device, queue: &wgpu::Queue, picture: &CpuPicture) -> Result<(Vec<wgpu::TextureView>, Sampling, u32, u32), String> {
    use wgpu::TextureFormat as F;
    let (formats, sampling, bits, container_bits): (&[F], _, _, _) = match picture.format {
        PixelFormat::Yuv420p => (&[F::R8Unorm, F::R8Unorm, F::R8Unorm], Sampling::Planar, 8, 8),
        PixelFormat::Nv12 => (&[F::R8Unorm, F::Rg8Unorm], Sampling::BiPlanar, 8, 8),
        PixelFormat::P010 => (&[F::R16Unorm, F::Rg16Unorm], Sampling::BiPlanar, 10, 16),
        PixelFormat::Rgba8 => (&[F::Rgba8Unorm], Sampling::Rgb { srgb_texture: false }, 8, 8),
        PixelFormat::Bgra8 => (&[F::Bgra8Unorm], Sampling::Rgb { srgb_texture: false }, 8, 8),
    };
    if container_bits > 8 && !device.features().contains(wgpu::Features::TEXTURE_FORMAT_16BIT_NORM) {
        return Err("GPU 设备没开 16 位归一化格式，放不了 10 位的帧".into());
    }
    let mut views = Vec::with_capacity(formats.len());
    for (i, (&format, plane)) in formats.iter().zip(&picture.planes).enumerate() {
        let ([width, height], _) = picture.format.plane_geometry(i, picture.width, picture.height);
        let size = wgpu::Extent3d { width, height, depth_or_array_layers: 1 };
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("视频帧的平面"),
            size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        queue.write_texture(
            texture.as_image_copy(),
            &plane.data,
            wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(plane.stride), rows_per_image: None },
            size,
        );
        views.push(texture.create_view(&wgpu::TextureViewDescriptor::default()));
    }
    Ok((views, sampling, bits, container_bits))
}
