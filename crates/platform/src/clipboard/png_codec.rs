//! 剪贴板图片用的 PNG 编解码（纯 Rust，所有平台共用并可在桌面测试）。
//!
//! 解码把外部字节当作不可信输入处理：限制单张图片的像素尺寸与展开后的字节上限，防止畸形头导致巨量分配。

use std::io::Cursor;
use std::sync::Arc;

use super::RgbaImage;
use crate::PlatformError;

/// 允许解码的单张剪贴板图片单边最大像素数与最大 RGBA 字节数（256 MiB）
const MAX_DIMENSION: u32 = 16_384;
const MAX_RGBA_BYTES: usize = 256 * 1024 * 1024;

/// 把直通 sRGB RGBA8 位图编码成 PNG 字节
pub fn encode_png(image: &RgbaImage) -> Result<Vec<u8>, PlatformError> {
    if !image.is_valid() {
        return Err(PlatformError::System(
            format!("图片的像素数不对：{}×{}，{} 字节", image.width, image.height, image.rgba.len()).into(),
        ));
    }
    let mut bytes = Vec::new();
    let mut encoder = png::Encoder::new(&mut bytes, image.width, image.height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder
        .write_header()
        .map_err(|error| PlatformError::System(format!("写入 PNG 文件头失败：{error}").into()))?;
    writer
        .write_image_data(&image.rgba)
        .map_err(|error| PlatformError::System(format!("写入 PNG 像素失败：{error}").into()))?;
    drop(writer);
    Ok(bytes)
}

/// 把外部 PNG 字节解码成 8 位直通 RGBA 位图；畸形或超限输入返回结构化错误
pub fn decode_png(bytes: &[u8]) -> Result<RgbaImage, PlatformError> {
    if bytes.is_empty() {
        return Err(PlatformError::System("PNG 数据为空".into()));
    }
    let mut decoder = png::Decoder::new(Cursor::new(bytes));
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder
        .read_info()
        .map_err(|error| PlatformError::System(format!("读取 PNG 信息失败：{error}").into()))?;
    let info = reader.info();
    if info.width == 0 || info.height == 0 || info.width > MAX_DIMENSION || info.height > MAX_DIMENSION {
        return Err(PlatformError::System(format!("PNG 尺寸不合法：{}×{}", info.width, info.height).into()));
    }
    let rgba_bytes = (info.width as usize)
        .checked_mul(info.height as usize)
        .and_then(|pixels| pixels.checked_mul(4))
        .filter(|&n| n <= MAX_RGBA_BYTES)
        .ok_or_else(|| PlatformError::System("PNG 展开后尺寸超出上限".into()))?;
    let buffer_size = reader
        .output_buffer_size()
        .filter(|&n| n <= MAX_RGBA_BYTES)
        .ok_or_else(|| PlatformError::System("PNG 输出缓冲超出上限".into()))?;
    let mut raw = vec![0u8; buffer_size];
    let frame = reader
        .next_frame(&mut raw)
        .map_err(|error| PlatformError::System(format!("解码 PNG 像素失败：{error}").into()))?;
    let pixels = &raw[..frame.buffer_size()];
    let rgba = match frame.color_type {
        png::ColorType::Rgba => {
            if pixels.len() != rgba_bytes {
                return Err(PlatformError::System("PNG 像素长度与尺寸不符".into()));
            }
            pixels.to_vec()
        }
        png::ColorType::Rgb => {
            let mut out = Vec::with_capacity(rgba_bytes);
            for &[r, g, b] in pixels.as_chunks::<3>().0 {
                out.extend_from_slice(&[r, g, b, 255]);
            }
            out
        }
        png::ColorType::GrayscaleAlpha => {
            let mut out = Vec::with_capacity(rgba_bytes);
            for &[g, a] in pixels.as_chunks::<2>().0 {
                out.extend_from_slice(&[g, g, g, a]);
            }
            out
        }
        png::ColorType::Grayscale => {
            let mut out = Vec::with_capacity(rgba_bytes);
            for &g in pixels {
                out.extend_from_slice(&[g, g, g, 255]);
            }
            out
        }
        png::ColorType::Indexed => {
            return Err(PlatformError::System("未展开的索引色 PNG".into()));
        }
    };
    if rgba.len() != rgba_bytes {
        return Err(PlatformError::System("PNG 展开后像素数不匹配".into()));
    }
    Ok(RgbaImage { width: frame.width, height: frame.height, rgba: Arc::from(rgba) })
}
