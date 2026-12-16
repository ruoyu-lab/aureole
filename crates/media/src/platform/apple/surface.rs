//! 系统解码器给的像素缓冲直接当纹理用：底下的 IOSurface 的 Y、CbCr 两个平面各包成一张 Metal 纹理（不复制），
//! 再交给 wgpu。用完以前要拖着像素缓冲不放（系统的缓冲池才不会拿它去装下一帧）。

use objc2_core_video::{CVPixelBufferGetHeightOfPlane, CVPixelBufferGetIOSurface, CVPixelBufferGetPlaneCount, CVPixelBufferGetWidthOfPlane};
use objc2_metal::{MTLDevice, MTLPixelFormat, MTLStorageMode, MTLTextureDescriptor, MTLTextureType, MTLTextureUsage};

use super::PixelBuffer;

/// 包成纹理的两个平面：`[Y, CbCr]`
pub(crate) struct Planes {
    pub(crate) luma: wgpu::Texture,
    pub(crate) chroma: wgpu::Texture,
}

/// 把 `buffer` 的两个平面包成 `device` 上能采样的纹理。不是 Metal 后端、格式不认识、设备没开 16 位格式（10 位视频）时返回原因
pub(crate) fn wrap(device: &wgpu::Device, buffer: &PixelBuffer) -> Result<Planes, String> {
    let layout = buffer.layout().ok_or("不认识的像素格式")?;
    if CVPixelBufferGetPlaneCount(&buffer.0) != 2 {
        return Err("不是两个平面".into());
    }
    if layout.ten_bit && !device.features().contains(wgpu::Features::TEXTURE_FORMAT_16BIT_NORM) {
        return Err("GPU 设备没开 16 位归一化格式，放不了 10 位视频".into());
    }
    let surface = CVPixelBufferGetIOSurface(Some(&buffer.0)).ok_or("像素缓冲底下没有 IOSurface")?;
    let formats = if layout.ten_bit {
        [(wgpu::TextureFormat::R16Unorm, MTLPixelFormat::R16Unorm), (wgpu::TextureFormat::Rg16Unorm, MTLPixelFormat::RG16Unorm)]
    } else {
        [(wgpu::TextureFormat::R8Unorm, MTLPixelFormat::R8Unorm), (wgpu::TextureFormat::Rg8Unorm, MTLPixelFormat::RG8Unorm)]
    };
    // SAFETY: 只在 Metal 后端上取出底层设备；用它建的纹理交给同一个设备
    let hal = unsafe { device.as_hal::<wgpu::wgc::api::Metal>() }.ok_or("GPU 设备不是 Metal 后端")?;
    let max = device.limits().max_texture_dimension_2d;
    let mut planes = Vec::with_capacity(2);
    for (plane, (format, pixel_format)) in formats.into_iter().enumerate() {
        let width = CVPixelBufferGetWidthOfPlane(&buffer.0, plane) as u32;
        let height = CVPixelBufferGetHeightOfPlane(&buffer.0, plane) as u32;
        if width == 0 || height == 0 || width > max || height > max {
            return Err(format!("第 {plane} 个平面大小不对：{width}×{height}"));
        }
        let descriptor = MTLTextureDescriptor::new();
        // SAFETY: 普通的属性设置，值在 Metal 允许的范围里（2D、一层、一级、单采样，大小没超过上限）
        unsafe {
            descriptor.setTextureType(MTLTextureType::Type2D);
            descriptor.setPixelFormat(pixel_format);
            descriptor.setWidth(width as usize);
            descriptor.setHeight(height as usize);
            descriptor.setMipmapLevelCount(1);
            descriptor.setSampleCount(1);
            descriptor.setArrayLength(1);
            descriptor.setUsage(MTLTextureUsage::ShaderRead);
            // IOSurface 底的纹理：macOS 上按托管的建；iOS 没有托管，是共享的（CPU、GPU 同一块内存）
            descriptor.setStorageMode(if cfg!(target_os = "macos") { MTLStorageMode::Managed } else { MTLStorageMode::Shared });
        }
        let raw = hal.raw_device().newTextureWithDescriptor_iosurface_plane(&descriptor, &surface, plane).ok_or("IOSurface 包不成 Metal 纹理")?;
        // SAFETY: `raw` 是这个设备上刚建的 2D 纹理，格式、层数、级数、大小和下面的描述一致
        let hal_texture = unsafe {
            <wgpu::wgc::api::Metal as wgpu::hal::Api>::Device::texture_from_raw(
                raw,
                format,
                MTLTextureType::Type2D,
                1,
                1,
                wgpu::hal::CopyExtent { width, height, depth: 1 },
                None,
            )
        };
        let desc = wgpu::TextureDescriptor {
            label: Some("视频帧的平面"),
            size: wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        };
        planes.push((hal_texture, desc));
    }
    drop(hal);
    let mut textures = planes.into_iter().map(|(hal_texture, desc)| {
        // SAFETY: 底层纹理建在这个设备上，描述和它一致，只拿来采样
        unsafe { device.create_texture_from_hal::<wgpu::wgc::api::Metal>(hal_texture, &desc, wgpu::TextureUses::RESOURCE) }
    });
    let (Some(luma), Some(chroma)) = (textures.next(), textures.next()) else { unreachable!("上面正好包了两个平面") };
    Ok(Planes { luma, chroma })
}
