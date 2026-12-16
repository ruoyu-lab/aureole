//! 各平台的后端：系统的硬件解码、声音输出、"正在播放"和媒体键、防休眠。只有这里调系统。
//!
//! 分阶段做：现在有 macOS 和 iOS（`apple`）、Windows（`windows`）、Linux（`linux`，画面的系统解码还没有），安卓在后面的阶段；
//! 没做到的平台明确报"还不支持"。

use std::sync::Arc;

use crate::decode::{AudioDecoder, VideoDecoder};
use crate::engine::audio::{AudioOutput, AudioShared};
use crate::error::MediaError;
use crate::info::{AudioTrackInfo, VideoTrackInfo};

#[cfg(target_vendor = "apple")]
pub(crate) mod apple;

#[cfg(target_vendor = "apple")]
pub(crate) use apple::{KeepAwake, NowPlayingCenter};

#[cfg(windows)]
pub(crate) mod windows;

#[cfg(windows)]
pub(crate) use self::windows::{KeepAwake, NowPlayingCenter};

#[cfg(target_os = "linux")]
pub(crate) mod linux;

#[cfg(target_os = "linux")]
pub(crate) use linux::{KeepAwake, NowPlayingCenter};

/// 系统的画面解码器
pub(crate) fn video_decoder(track: &VideoTrackInfo) -> Result<Box<dyn VideoDecoder>, MediaError> {
    #[cfg(target_vendor = "apple")]
    {
        apple::video_toolbox::decoder(track)
    }
    #[cfg(windows)]
    {
        self::windows::mf_video::decoder(track)
    }
    #[cfg(not(any(target_vendor = "apple", windows)))]
    {
        Err(MediaError::unsupported(track.codec, "这个平台还不支持系统的硬件解码"))
    }
}

/// 系统的声音解码器
pub(crate) fn audio_decoder(track: &AudioTrackInfo) -> Result<Box<dyn AudioDecoder>, MediaError> {
    #[cfg(target_vendor = "apple")]
    {
        apple::audio_converter::decoder(track)
    }
    #[cfg(windows)]
    {
        self::windows::mf_audio::decoder(track)
    }
    #[cfg(not(any(target_vendor = "apple", windows)))]
    {
        Err(MediaError::unsupported(track.codec, if cfg!(target_os = "linux") { "Linux 没有系统的声音解码器，这种编码要应用自己登记解码器" } else { "这个平台还不支持系统的声音解码" }))
    }
}

pub(crate) fn audio_devices() -> Result<Vec<crate::AudioDevice>, MediaError> {
    #[cfg(target_os = "macos")]
    { apple::audio_output::devices() }
    #[cfg(windows)]
    { self::windows::wasapi::devices() }
    #[cfg(not(any(target_os = "macos", windows)))]
    { Ok(Vec::new()) }
}

/// 打开系统的声音输出，接到 `shared` 上；拿着返回值期间一直开着
pub(crate) fn open_audio_output(shared: Arc<AudioShared>, device: Option<&crate::AudioDevice>) -> Result<Box<dyn AudioOutput>, MediaError> {
    #[cfg(not(any(target_os = "macos", windows)))]
    if device.is_some() {
        return Err(MediaError::PlatformUnsupported);
    }
    #[cfg(target_vendor = "apple")]
    {
        apple::audio_output::open(shared, device)
    }
    #[cfg(windows)]
    {
        self::windows::wasapi::open(shared, device)
    }
    #[cfg(target_os = "linux")]
    {
        linux::alsa::open(shared)
    }
    #[cfg(not(any(target_vendor = "apple", windows, target_os = "linux")))]
    {
        let _ = shared;
        Err(MediaError::PlatformUnsupported)
    }
}

/// 没有系统集成的平台：什么都不做
#[cfg(not(any(target_vendor = "apple", windows, target_os = "linux")))]
pub(crate) struct KeepAwake;

#[cfg(not(any(target_vendor = "apple", windows, target_os = "linux")))]
impl KeepAwake {
    pub(crate) fn new(_video: bool) -> Option<Self> {
        None
    }
}

#[cfg(not(any(target_vendor = "apple", windows, target_os = "linux")))]
pub(crate) struct NowPlayingCenter;

#[cfg(not(any(target_vendor = "apple", windows, target_os = "linux")))]
impl NowPlayingCenter {
    pub(crate) fn install(_handlers: crate::system::RemoteHandlers) -> Option<Self> {
        None
    }

    pub(crate) fn update(&self, _info: &crate::system::NowPlayingInfo) {}
}
