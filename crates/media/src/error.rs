//! 播放出的错：打不开、格式不认识、解码失败、声音设备出错……都说清楚是哪一种、为什么

use std::fmt;
use std::sync::Arc;

use crate::info::Codec;

/// 播放出的错
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub enum MediaError {
    /// 传输失败或服务器响应与请求的字节范围不符
    Network(Arc<str>),
    /// 读不了文件（不存在、没权限、读到一半出错）
    Io(Arc<str>),
    /// 文件格式（容器）不认识
    UnknownFormat,
    /// 文件坏了，或者不合规范：哪里不对
    InvalidData(Arc<str>),
    /// 这台机器放不了这种编码：系统没有它的解码器，也没有登记的（[`crate::register_video_decoder`]）
    UnsupportedCodec {
        /// 哪种编码
        codec: Codec,
        /// 为什么（系统给的原因，或者"没有解码器"）
        reason: Arc<str>,
    },
    /// 解码出错
    Decode(Arc<str>),
    /// 声音输出设备出错
    AudioDevice(Arc<str>),
    /// 画中画或外接显示器不可用
    VideoOutput(Arc<str>),
    /// 文件里既没有能放的画面，也没有能放的声音
    NothingToPlay,
    /// 这个平台还不支持播放
    PlatformUnsupported,
}

impl MediaError {
    /// 文件坏了：`what` 说哪里不对
    pub fn invalid(what: impl Into<Arc<str>>) -> Self {
        Self::InvalidData(what.into())
    }

    /// 解码出错：`what` 说为什么
    pub fn decode(what: impl Into<Arc<str>>) -> Self {
        Self::Decode(what.into())
    }

    /// 放不了这种编码
    pub fn unsupported(codec: Codec, reason: impl Into<Arc<str>>) -> Self {
        Self::UnsupportedCodec { codec, reason: reason.into() }
    }
}

impl fmt::Display for MediaError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Network(e) => write!(f, "网络读取失败：{e}"),
            Self::Io(e) => write!(f, "读不了文件：{e}"),
            Self::UnknownFormat => f.write_str("不认识的文件格式"),
            Self::InvalidData(e) => write!(f, "文件不对：{e}"),
            Self::UnsupportedCodec { codec, reason } => write!(f, "放不了 {codec} 编码：{reason}"),
            Self::Decode(e) => write!(f, "解码出错：{e}"),
            Self::AudioDevice(e) => write!(f, "声音设备出错：{e}"),
            Self::VideoOutput(e) => write!(f, "画面输出失败：{e}"),
            Self::NothingToPlay => f.write_str("文件里没有能放的画面和声音"),
            Self::PlatformUnsupported => f.write_str("这个平台还不支持播放"),
        }
    }
}

impl std::error::Error for MediaError {}

impl From<std::io::Error> for MediaError {
    fn from(e: std::io::Error) -> Self {
        if let Some(error) = e.get_ref().and_then(|e| e.downcast_ref::<Self>()) {
            return error.clone();
        }
        Self::Io(e.to_string().into())
    }
}
