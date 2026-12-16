//! 压缩的包：解封装读出来、交给解码器的一个样本（一帧画面，或者一段声音）

use std::sync::Arc;

use crate::time::MediaTime;

/// 压缩的一个样本
#[derive(Clone, Debug, PartialEq)]
pub struct Packet {
    /// 显示时间
    pub pts: MediaTime,
    /// 解码时间（有 B 帧时比显示时间早；没有重排的编码和显示时间一样）
    pub dts: MediaTime,
    /// 时长；不知道时是零
    pub duration: MediaTime,
    /// 关键帧（不靠别的帧就能解出来，可以从这里开始解）
    pub keyframe: bool,
    /// 数据。H.264、HEVC 是"长度 + NAL 单元"一串（长度字段几个字节见 [`crate::VideoTrackInfo::nal_length_size`]）
    pub data: Arc<[u8]>,
}

/// 包属于哪条轨道
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum TrackKind {
    Video,
    Audio,
    /// 字幕：[`crate::info::MediaInfo::subtitles`] 里的第几条
    Subtitle(usize, SubtitleFraming),
}

/// 同一字幕格式在不同容器中的封包方式。不要根据正文中碰巧出现的字节猜测。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum SubtitleFraming {
    Native,
    Mp4Vtt,
    MatroskaVtt,
    WebmVtt,
}
