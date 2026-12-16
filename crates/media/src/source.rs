//! 第一层扩展接口：媒体源。应用交出解码好的画面和声音，音画同步、上屏、声音输出、控件、系统集成由引擎做。
//!
//! 文件播放本身也是一个媒体源（`pipeline.rs`：解封装加解码器），引擎只认这一个接口。

use std::time::Duration;

use crate::error::MediaError;
use crate::frame::{AudioBuffer, VideoFrame};
use crate::info::{Chapter, language_name};
use crate::subtitle::{SubtitleCue, SubtitleTrack};
use crate::time::MediaTime;

/// 一档可以选择的流。码率以 bit/s 计，纯音频没有画面尺寸。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Variant {
    /// 清单声明的码率，未声明时为 0。
    pub bitrate: u64,
    /// 画面宽高。
    pub resolution: Option<[u32; 2]>,
    /// 清单的编码描述。
    pub codecs: Option<String>,
}

/// 选择清晰度的方式。序号对应 [`crate::Player::variants`]。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Quality {
    /// 根据实际下载速度和缓冲水位自动调整。
    #[default]
    Auto,
    /// 自动调整，偏好不超过给定的 bit/s。没有符合条件的档位时使用最低档。
    MaxBitrate(u64),
    /// 固定使用一档。
    Fixed(usize),
}

/// 当前流的选择状态和时间窗口。清单更新和切档不改变播放器句柄。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StreamInfo {
    /// 按码率升序排列的档位。
    pub variants: std::sync::Arc<[Variant]>,
    /// 当前正在解码的档位。
    pub current: usize,
    /// 用户选择。
    pub quality: Quality,
    /// 最近估计的可用吞吐量，单位 bit/s。
    pub bandwidth: Option<u64>,
    /// 推荐的直播起播位置，已扣除延迟保护区。
    pub live_target: Option<Duration>,
}

/// 流式媒体的预卷策略。按可播放时间计，帧队列达到容量或读完时会提前结束等待。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BufferPolicy {
    /// 首次播放和跳转后，期望至少准备多久的内容。
    pub startup: Duration,
    /// 断流恢复时希望积累的内容时长。频繁卡顿时会自适应增加，受队列容量限制。
    pub resume: Duration,
}

impl Default for BufferPolicy {
    fn default() -> Self {
        Self { startup: Duration::from_millis(100), resume: Duration::from_millis(250) }
    }
}

/// 媒体源交出的一样东西
#[derive(Debug)]
#[non_exhaustive]
pub enum SourceItem {
    /// 暂时没有数据，稍后再取。与真正的流末尾 `Ok(None)` 分开。
    Pending,
    /// 异步跳转完成，下一包从这里开始。用于快速跳转时校正关键帧时间。
    Seeked(MediaTime),
    /// 时长、轨道或可跳转范围发生变化，请重新查询媒体源信息。
    InfoChanged,
    /// 一帧画面
    Video(VideoFrame),
    /// 一段声音
    Audio(AudioBuffer),
    /// 一条字幕：`track` 是 [`SourceInfo::subtitles`] 里的第几条。可以比它显示的时间早交（引擎记下来，到点显示）
    Subtitle {
        /// 第几条字幕轨
        track: usize,
        /// 字幕
        cue: SubtitleCue,
    },
}

/// 媒体源里有什么
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SourceInfo {
    /// 分段流的清晰度和直播同步信息。
    pub stream: Option<StreamInfo>,
    /// 直播由媒体源明确声明。未知时长也可以是点播。
    pub is_live: bool,
    /// 媒体源明确给出的可跳转范围。未指定时，点播默认可在整个已知时长内跳转，直播默认不可跳转。
    pub seekable: Option<Vec<std::ops::Range<Duration>>>,
    /// 总时长；直播这种没有尽头的是 `None`
    pub duration: Option<Duration>,
    /// 有画面时：显示的宽高（像素）
    pub video_size: Option<[u32; 2]>,
    /// 轨道声明的颜色信息。渲染时以每一帧实际携带的信息为准。
    pub video_color: Option<crate::ColorInfo>,
    /// 视频解码后端及硬件加速状态。
    pub video_decoder: Option<crate::DecoderInfo>,
    /// 音频解码后端及硬件加速状态。
    pub audio_decoder: Option<crate::DecoderInfo>,
    /// 有画面时：顺时针转多少度显示（0、90、180、270）
    pub rotation: u16,
    /// 有画面时：平均帧率
    pub frame_rate: Option<f64>,
    /// 有声音时：采样率和声道数
    pub audio: Option<(u32, u16)>,
    /// 内嵌的字幕轨（字幕由 [`SourceItem::Subtitle`] 交出）
    pub subtitles: Vec<SubtitleTrack>,
    /// 能选的声音轨（只有一条时可以不填）；换轨见 [`MediaSource::select_audio_track`]
    pub audio_tracks: Vec<AudioTrack>,
    /// 正在放 `audio_tracks` 里的第几条
    pub audio_track: Option<usize>,
    /// 章节（按开始时间排好）
    pub chapters: Vec<Chapter>,
}

/// 一条声音轨（给人选的）：语言、名字、声道数
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AudioTrack {
    /// 语言（文件里写的代码，`chi`、`eng` 这类）
    pub language: Option<String>,
    /// 名字（文件里写的，比如"导演评论"）
    pub name: Option<String>,
    /// 声道数
    pub channels: u16,
}

impl AudioTrack {
    /// 给人看的名字：有名字用名字，没有用语言（常见的换成中文），都没有用"音轨 n"（`index` 从 0 数）
    pub fn label(&self, index: usize) -> String {
        self.name
            .clone()
            .filter(|n| !n.trim().is_empty())
            .or_else(|| self.language.as_deref().and_then(language_name))
            .unwrap_or_else(|| format!("音轨 {}", index + 1))
    }
}

impl SourceInfo {
    /// 有没有画面
    pub fn has_video(&self) -> bool {
        self.video_size.is_some()
    }

    /// 有没有声音
    pub fn has_audio(&self) -> bool {
        self.audio.is_some()
    }
}

/// 媒体源：自带全套解码（包括受专利保护的格式，许可由用它的应用自己负责）、网络流、视频通话、云游戏、程序生成的画面。
///
/// 在引擎的后台线程上调用。画面和声音按时间先后交替交出来就行，不用严格排序（画面在引擎里按显示时间排）；
/// 引擎读到够用就停，跳转以后从新的位置接着读。
///
/// ```no_run
/// use aureole_media::{AudioBuffer, MediaError, MediaSource, MediaTime, SourceInfo, SourceItem};
///
/// /// 一秒钟的 440 赫兹正弦波
/// struct Beep {
///     next: i64,
/// }
///
/// impl MediaSource for Beep {
///     fn info(&self) -> SourceInfo {
///         SourceInfo { duration: Some(std::time::Duration::from_secs(1)), audio: Some((48000, 1)), ..SourceInfo::default() }
///     }
///
///     fn next(&mut self) -> Result<Option<SourceItem>, MediaError> {
///         if self.next >= 48000 {
///             return Ok(None);
///         }
///         let start = self.next;
///         let samples: Vec<f32> = (start..start + 480).map(|i| (i as f32 * 440.0 * std::f32::consts::TAU / 48000.0).sin() * 0.2).collect();
///         self.next += 480;
///         Ok(Some(SourceItem::Audio(AudioBuffer::new(MediaTime::from_rational(start, 48000), 48000, 1, samples)?)))
///     }
///
///     fn seek(&mut self, target: MediaTime) -> Result<MediaTime, MediaError> {
///         self.next = target.to_rational(48000).clamp(0, 48000);
///         Ok(MediaTime::from_rational(self.next, 48000))
///     }
/// }
/// ```
pub trait MediaSource: Send + 'static {
    /// 当前轨道、时长和可跳转范围。打开、切轨或收到 [`SourceItem::InfoChanged`] 时重新读取。
    fn info(&self) -> SourceInfo;

    /// 需要缓冲的媒体源返回预卷策略。此时读取应当及时返回，数据尚未到达时交出 [`SourceItem::Pending`]。
    fn buffer_policy(&self) -> Option<BufferPolicy> { None }

    /// 已在本地缓存的媒体时间段。只报告能由时间索引确定的部分，引擎再合并实际解码队列。
    fn buffered_ranges(&self) -> Vec<std::ops::Range<Duration>> { Vec::new() }

    /// 在暂停或队列已满时也能发布直播窗口等变化。应立即返回。
    fn refresh(&mut self, _position: MediaTime) -> bool { false }

    /// 请求切换到新的清晰度策略。成功后引擎从当前位置重新预卷。
    fn set_quality(&mut self, _quality: Quality) -> Result<(), MediaError> {
        Err(MediaError::invalid("当前源不能切换清晰度"))
    }

    /// 下一样东西；没有了是 `None`（之后跳转了还会再读）
    fn next(&mut self) -> Result<Option<SourceItem>, MediaError>;

    /// 跳到 `target` 或者它之前最近的、能开始的地方（视频是关键帧），返回实际从哪开始；之后 [`Self::next`] 从这里接着给。
    /// 精确跳转时引擎把 `target` 之前的部分扔掉。不能跳的源（直播）返回错误
    fn seek(&mut self, target: MediaTime) -> Result<MediaTime, MediaError>;

    /// 提示（可以不管，默认什么都不做）：精确跳转以后引擎会扔掉结束得比 `time` 早的画面。
    /// 源能不解就不解（比如没有别的帧参考的帧），跳转落地得快；要参考的帧照常解、照常交
    fn discard_video_before(&mut self, time: MediaTime) {
        let _ = time;
    }

    /// 提示（可以不管，默认 `false`）：要精确跳到 `target`。从现在读到的地方接着往后读就能到、比重新从关键帧读快时返回 `true`
    /// （目标在后面，中间没有更近的关键帧），引擎就不调 [`Self::seek`]，接着读，只扔掉目标以前的部分。
    /// 往后拖进度条时画面因此跟得上，不用每一步都回到关键帧重新解
    fn can_continue_to(&self, target: MediaTime) -> bool {
        let _ = target;
        false
    }

    /// 换成第 `index` 条声音轨（[`SourceInfo::audio_tracks`] 里的位置），正在放到 `at`。成功以后 [`Self::next`] 交出的声音换成新的那条，
    /// 从不晚于 `at` 的地方开始（做不到的话从已经读到的地方接着给也行：早于正在放的部分引擎裁掉，缺的补静音）；
    /// 画面接着原来读到的地方给，不要重新跳——引擎不跳转，画面一直走着。[`Self::info`] 里的 `audio`、`audio_track` 跟着变。
    /// 默认不能换（只有一条声音轨的源不用管）
    fn select_audio_track(&mut self, index: usize, at: MediaTime) -> Result<(), MediaError> {
        let _ = (index, at);
        Err(MediaError::invalid("这个媒体源不能换声音轨"))
    }
}
