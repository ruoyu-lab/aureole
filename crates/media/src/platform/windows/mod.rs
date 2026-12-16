//! Windows 的后端：Media Foundation 解画面（`mf_video`）和声音（`mf_audio`），两者共用的变换器写法在 `mf`；
//! WASAPI 出声（`wasapi`）；系统媒体传输控件（"正在播放"、媒体键）和电源请求（防休眠）在 `system`。
//!
//! 有渲染设备时画面用显卡解，D3D11 纹理经共享句柄在渲染的 DX12 设备上打开（`d3d`，不经过内存）；没有时解到内存里，走上传路径。

pub(crate) mod d3d;
pub(crate) mod mf;
pub(crate) mod mf_audio;
pub(crate) mod mf_video;
mod system;
pub(crate) mod wasapi;

use std::sync::OnceLock;

use windows::Win32::Media::MediaFoundation::{MF_VERSION, MFSTARTUP_NOSOCKET, MFStartup};
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx};

pub(crate) use system::{KeepAwake, NowPlayingCenter};

use crate::error::MediaError;

/// 这条线程能用 COM 和 Media Foundation 了：COM 每条线程初始化一次（主线程已经是单线程套间时照用），
/// Media Foundation 整个进程启动一次（不关：进程退出时系统收拾）
pub(crate) fn com_ready() -> Result<(), MediaError> {
    thread_local! {
        static COM: () = {
            // SAFETY: 初始化这条线程的 COM；已经按别的套间初始化过时返回错误，照用原来的
            let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        };
    }
    COM.with(|_| ());
    static MF: OnceLock<Result<(), String>> = OnceLock::new();
    // SAFETY: 启动 Media Foundation；整个进程只做一次
    MF.get_or_init(|| unsafe { MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET) }.map_err(|e| e.to_string()))
        .clone()
        .map_err(|e| MediaError::Decode(format!("Media Foundation 启动不了：{e}").into()))
}

/// 系统错误的说明
pub(crate) fn error_text(e: &windows_core::Error) -> String {
    format!("{:#010x} {}", e.code().0, e.message())
}
