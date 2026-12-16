//! 每次打开独立的统计，主线程按需取快照。帧计数不依赖界面刷新率。

use std::sync::atomic::{AtomicI64, AtomicU64, Ordering::Relaxed};
use std::time::Duration;

use crate::{ColorInfo, MediaTime};

/// 当前轨道实际选中的解码器。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DecoderInfo {
    /// 后端报告的名称，自定义解码器默认用 Rust 类型名。
    pub name: &'static str,
    /// 系统或解码器未报告时为 `None`。
    pub hardware_accelerated: Option<bool>,
}

/// [播放器](crate::Player::statistics)的一次采样。计数跨跳转、循环和输出切换累积，打开另一份媒体或关闭时归零。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PlaybackStatistics {
    /// 播放引擎收到的解码后视频帧数，包含自定义源。
    pub decoded_frames: u64,
    /// 成功提交绘制或交给系统画中画的新帧数。重绘和全屏重新挂载不重复计算。
    pub rendered_frames: u64,
    /// 迟到、被更新帧替代、积压过期或提交失败的帧数。主动跳转和裁剪丢弃的帧不计入。
    pub dropped_frames: u64,
    /// 按时间戳排队等待显示的帧数。
    pub queued_frames: usize,
    /// 当前画面时间戳减去采样时的音频时钟。负值表示画面在后，暂停或没有有效的音频时钟时为 `None`。
    pub audio_video_drift: Option<MediaTime>,
    /// 从当前位置起连续可播放的时长。网络源包含已缓冲的完整区间。
    pub buffered_duration: Duration,
    /// 播放中因断流重新缓冲的次数，不含打开和主动跳转。
    pub rebuffer_count: u64,
    /// 自适应播放估算的网络吞吐量，单位 bit/s。没有测量值时为 `None`。
    pub network_bandwidth: Option<u64>,
    /// 当前画面色彩描述，首帧前使用轨道声明。
    pub video_color: Option<ColorInfo>,
    /// 当前视频解码器。直接交付已解码帧的源可留空。
    pub video_decoder: Option<DecoderInfo>,
    /// 当前音频解码器。
    pub audio_decoder: Option<DecoderInfo>,
}

#[derive(Default)]
pub(crate) struct Counters {
    decoded: AtomicU64,
    rendered: AtomicU64,
    dropped: AtomicU64,
    stalls: AtomicU64,
    playable_end: AtomicI64,
}

impl Counters {
    pub(crate) fn decoded(&self) { self.decoded.fetch_add(1, Relaxed); }
    pub(crate) fn rebuffer(&self) { self.stalls.fetch_add(1, Relaxed); }

    pub(crate) fn submitted(&self, success: bool) {
        if success { self.rendered.fetch_add(1, Relaxed); } else { self.drop_frames(1); }
    }

    pub(crate) fn drop_frames(&self, count: usize) {
        if count > 0 { self.dropped.fetch_add(count as u64, Relaxed); }
    }

    pub(crate) fn buffer_until(&self, end: MediaTime) {
        self.playable_end.store(end.as_nanos(), Relaxed);
    }

    pub(crate) fn snapshot(&self, position: MediaTime) -> PlaybackStatistics {
        PlaybackStatistics {
            decoded_frames: self.decoded.load(Relaxed),
            rendered_frames: self.rendered.load(Relaxed),
            dropped_frames: self.dropped.load(Relaxed),
            rebuffer_count: self.stalls.load(Relaxed),
            buffered_duration: (MediaTime::from_nanos(self.playable_end.load(Relaxed)) - position).to_duration(),
            ..Default::default()
        }
    }
}
