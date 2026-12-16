//! macOS、iOS 的后端：VideoToolbox 硬件解码（`video_toolbox`）、AudioToolbox 解声音（`audio_converter`）、
//! 声音输出（`audio_output`：macOS 上是默认输出或指定的 HAL 设备，iOS 上是 RemoteIO 加声音会话）、IOSurface 当纹理用（`surface`）、
//! "正在播放"和防休眠（`system`）。iOS 还通过 AVKit 提供系统画中画和 AirPlay 选择器。

pub(crate) mod audio_converter;
pub(crate) mod audio_output;
pub(crate) mod surface;
mod color;
mod system;
#[cfg(target_os = "ios")]
pub(crate) mod pip;
#[cfg(target_os = "ios")]
pub(crate) mod route;
pub(crate) mod video_toolbox;

use std::fmt;

use objc2_core_foundation::CFRetained;
use objc2_core_video::{CVPixelBuffer, CVPixelBufferGetHeight, CVPixelBufferGetPixelFormatType, CVPixelBufferGetWidth};

pub(crate) use system::{KeepAwake, NowPlayingCenter};

/// 系统的错误码换成说明（四个字符的错误码按字符写，别的按数字）
pub(crate) fn status_text(status: i32) -> String {
    let bytes = status.to_be_bytes();
    if bytes.iter().all(|b| b.is_ascii_graphic() || *b == b' ') {
        format!("'{}'（{status}）", String::from_utf8_lossy(&bytes))
    } else {
        status.to_string()
    }
}

/// 四个字符的类型码换成整数
pub(crate) const fn four_cc(code: &[u8; 4]) -> u32 {
    u32::from_be_bytes(*code)
}

/// 系统解码器给的一帧：IOSurface 底的像素缓冲（Y 一个平面、CbCr 一个平面）
#[derive(Clone)]
pub(crate) struct PixelBuffer(pub(crate) CFRetained<CVPixelBuffer>);

// SAFETY: CVPixelBuffer 是引用计数的不可变对象（解码器交出来以后不再改，我们也只读），可以在线程之间传、一起读
unsafe impl Send for PixelBuffer {}
// SAFETY: 同上
unsafe impl Sync for PixelBuffer {}

/// 像素缓冲里的排法：8 位还是 10 位，全范围还是有限范围
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct BiPlanar {
    pub(crate) ten_bit: bool,
    pub(crate) full_range: bool,
}

impl PixelBuffer {
    pub(crate) fn size(&self) -> [u32; 2] {
        [CVPixelBufferGetWidth(&self.0) as u32, CVPixelBufferGetHeight(&self.0) as u32]
    }

    /// 认得的两平面 YUV 4:2:0 排法；别的是 `None`
    pub(crate) fn layout(&self) -> Option<BiPlanar> {
        match CVPixelBufferGetPixelFormatType(&self.0) {
            x if x == four_cc(b"420v") => Some(BiPlanar { ten_bit: false, full_range: false }),
            x if x == four_cc(b"420f") => Some(BiPlanar { ten_bit: false, full_range: true }),
            x if x == four_cc(b"x420") => Some(BiPlanar { ten_bit: true, full_range: false }),
            x if x == four_cc(b"xf20") => Some(BiPlanar { ten_bit: true, full_range: true }),
            _ => None,
        }
    }
}

impl fmt::Debug for PixelBuffer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let [w, h] = self.size();
        let code = CVPixelBufferGetPixelFormatType(&self.0).to_be_bytes();
        write!(f, "PixelBuffer({w}×{h}, '{}')", String::from_utf8_lossy(&code))
    }
}
