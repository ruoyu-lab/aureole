//! 未打包直接运行（`cargo run`）时使用的默认应用图标：
//! 由 `aureole-bundle` 的 `VectorIcon::aureole()` 预先栅格化出的 256×256（大尺寸 02-H 玫瑰旋环）
//! 与 32×32（小尺寸精简 02-A 三月旋环）PNG，保证开发态与打包态视觉一致，且按需解码、最多解码一次。

use std::io::Cursor;
use std::sync::OnceLock;

/// 默认应用图标（256×256 RGBA PNG，用于 macOS 程序坞、Windows 任务栏与 Linux X11 窗口图标）
pub const DEFAULT_ICON_PNG: &[u8] = include_bytes!("default_icon_256.png");

/// 默认小尺寸应用图标（32×32 RGBA PNG，精简三月旋环，用于 Windows 标题栏小图标）
pub const DEFAULT_SMALL_ICON_PNG: &[u8] = include_bytes!("default_icon_32.png");

/// 解码后的 256×256 默认应用图标：`(RGBA 像素, 宽, 高)`，进程内只解码一次
pub fn default_app_icon_rgba() -> Option<(&'static [u8], u32, u32)> {
    static CACHE: OnceLock<Option<(Vec<u8>, u32, u32)>> = OnceLock::new();
    let (pixels, width, height) = CACHE.get_or_init(|| decode_png_rgba(DEFAULT_ICON_PNG)).as_ref()?;
    Some((pixels.as_slice(), *width, *height))
}

/// 解码后的 32×32 默认小尺寸应用图标：`(RGBA 像素, 宽, 高)`，进程内只解码一次
pub fn default_small_icon_rgba() -> Option<(&'static [u8], u32, u32)> {
    static CACHE: OnceLock<Option<(Vec<u8>, u32, u32)>> = OnceLock::new();
    let (pixels, width, height) = CACHE.get_or_init(|| decode_png_rgba(DEFAULT_SMALL_ICON_PNG)).as_ref()?;
    Some((pixels.as_slice(), *width, *height))
}

/// 把 PNG 字节解成 RGBA8；损坏、截断或非 RGBA 格式时返回 `None`
fn decode_png_rgba(bytes: &[u8]) -> Option<(Vec<u8>, u32, u32)> {
    let mut decoder = png::Decoder::new(Cursor::new(bytes));
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder.read_info().ok()?;
    let output_len = reader.output_buffer_size()?;
    let mut buf = vec![0u8; output_len];
    let info = reader.next_frame(&mut buf).ok()?;
    let expected = (info.width as usize).checked_mul(info.height as usize)?.checked_mul(4)?;
    if info.color_type != png::ColorType::Rgba || info.bit_depth != png::BitDepth::Eight || info.buffer_size() != expected {
        return None;
    }
    buf.truncate(expected);
    Some((buf, info.width, info.height))
}
