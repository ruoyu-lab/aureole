//! Aureole 的音视频播放引擎。
//!
//! 框架负责解封装、时钟、音画同步、画面上屏、声道降混与输出。PCM 和 FLAC 由框架解码，
//! 其余常用编码通过 Apple 平台的 VideoToolbox、AudioToolbox 或 Windows 的 Media Foundation 解码。
//!
//! 扩展接口按需要选择：
//!
//! - 启用 `network` 后，用 `MediaInput::url` 打开 HTTP/HTTPS 文件、HLS 或 DASH。用 `NetworkInput` 配置传输和缓存，
//!   用 [`Player::set_quality`] 选择清晰度，用 [`Player::go_live`] 回到直播。
//! - [`ByteSource`]：只接管文件的随机读取，复用框架的解封装和解码；
//! - [`VideoDecoder`]、[`AudioDecoder`]：通过 [`register_video_decoder`]、[`register_audio_decoder`] 按编码登记，优先于内置和系统解码；
//! - [`MediaSource`]：交出已解码的画面和声音，复用同步、上屏、出声和控件。
//!
//! [`Player::set_queue`] 按列表连播。用 [`QueueItem`] 指定系统媒体信息，[`RepeatMode`] 和 [`Player::set_shuffle`] 独立控制循环和顺序。
//! 同一个播放器可通过 [`Player::set_video_output`] 在原画面、画中画和外屏间切换。
//! [`audio_devices`] 列出可用输出，用 [`Player::set_audio_device`] 单独选择声音的去向。
//!
//! PQ、HLG 和广色域画面自动使用扩展范围纹理，按窗口的显示余量合成。轨道和帧的静态亮度信息见 [`ColorInfo::hdr`]。
//! [`Player::statistics`] 按需读取帧数、音画时差、缓冲和后端信息。
//!
//! 文件支持 MP4 / MOV、Matroska / WebM、WAV、FLAC、MP3、ADTS AAC 和 Ogg Opus。
//! 系统解码能力因平台和硬件而异，先用 [`probe`] 和 [`can_play`] 可查询这台机器的实际轨道选择。

mod bitstream;
mod decode;
mod demux;
mod engine;
mod error;
mod frame;
mod hdr;
mod info;
mod io;
#[cfg(feature = "network")]
pub mod network;
mod packet;
mod pipeline;
mod platform;
mod player;
mod present;
mod source;
mod statistics;
mod subtitle;
mod system;
mod time;
mod view;
mod yuv;

pub use decode::{AudioDecoder, VideoDecoder, register_audio_decoder, register_video_decoder};
pub use error::MediaError;
pub use frame::{AudioBuffer, PixelFormat, Plane, VideoFrame};
pub use hdr::{HdrMetadata, MasteringDisplay};
pub use info::{AudioTrackInfo, Chapter, Codec, ColorInfo, ColorPrimaries, FourCc, MatrixCoefficients, MediaInfo, PcmFormat, TransferFunction, VideoTrackInfo};
pub use io::{ByteSource, MediaInput};
pub use packet::Packet;
pub use pipeline::{PlaybackSupport, can_play, probe};
pub use player::{PlaybackState, Player, QueueItem, RepeatMode, VideoOutput};
#[cfg(feature = "network")]
pub use network::{NetworkFormat, NetworkInput, NetworkOptions, StreamOptions};
pub use source::{AudioTrack, BufferPolicy, MediaSource, Quality, SourceInfo, SourceItem, StreamInfo, Variant};
pub use statistics::{DecoderInfo, PlaybackStatistics};
pub use subtitle::{
    Karaoke, KaraokeMode, SubtitleBitmap, SubtitleContent, SubtitleCue, SubtitleDocument, SubtitleFormat, SubtitleIndex,
    SubtitleLayer, SubtitleLayout, SubtitleMotion, SubtitlePixels, SubtitlePlacement, SubtitlePreferences, SubtitleRegion,
    SubtitleRun, SubtitleSlot, SubtitleStyle, SubtitleText, SubtitleTrack, SubtitleTransform, parse_subtitles, parse_vobsub, read_subtitles,
};
pub use system::{AudioDevice, NowPlaying, audio_devices};
pub use time::MediaTime;
pub use view::{VideoView, parts, video};

/// 字幕文件选择器的扩展名。DVD 字幕选同名的 idx 或 sub 即可。
pub const SUBTITLE_EXTENSIONS: &[&str] = &["srt", "vtt", "ass", "ssa", "sup", "idx", "sub"];

/// 用于文件选择器的常见扩展名（不含点），文件实际按内容识别。能否解码见 [`can_play`]。
pub const FILE_EXTENSIONS: &[&str] = &[
    "mp4", "m4v", "mov", "m4a", "mkv", "mka", "webm", "flac", "wav", "mp3", "aac", "adts", "opus", "ogg", "oga",
];

#[cfg(target_os = "ios")]
pub use platform::apple::route::route_picker;
