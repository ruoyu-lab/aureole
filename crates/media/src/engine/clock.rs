//! 媒体时钟：此刻该显示、该听到媒体里的哪个时间。
//!
//! - 有声音时以声音的输出为主时钟：声音线程每次交数据时报告"第几个样本在哪个主机时刻被听到"（[`AudioPosition`]），
//!   时钟按它推算；画面跟着声音走，声音不会被画面拖着变调或断续。
//! - 没有声音时（或者声音还没开始出）跟着主机时间走。
//!
//! 所有时间都按 [`HostTime`]（进程里一个固定起点开始的纳秒）比；测试里传自己定的时刻，结果是确定的。

use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::Instant;

use crate::time::MediaTime;

/// 主机时刻：进程里一个固定起点开始的纳秒
pub(crate) type HostTime = u64;

/// 现在的主机时刻
pub(crate) fn host_now() -> HostTime {
    host_from_instant(Instant::now())
}

/// `Instant` 换成主机时刻
pub(crate) fn host_from_instant(at: Instant) -> HostTime {
    static EPOCH: OnceLock<Instant> = OnceLock::new();
    let epoch = *EPOCH.get_or_init(Instant::now);
    at.checked_duration_since(epoch).map_or(0, |d| d.as_nanos().min(u128::from(u64::MAX)) as u64)
}

/// 声音线程报告的位置："第 `frame` 个样本（从开始输出算）在主机时刻 `host` 被听到"。
/// 两个数用序号锁一起写一起读：声音线程不等锁，读的一方碰上写到一半时重读
#[derive(Default)]
pub(crate) struct AudioPosition {
    seq: AtomicU32,
    frame: AtomicU64,
    host: AtomicU64,
}

impl AudioPosition {
    /// 声音线程调用（不会阻塞）
    #[cfg_attr(not(any(target_vendor = "apple", windows, target_os = "linux")), allow(dead_code))]
    pub(crate) fn publish(&self, frame: u64, host: HostTime) {
        self.seq.fetch_add(1, Ordering::AcqRel);
        self.frame.store(frame, Ordering::Release);
        self.host.store(host, Ordering::Release);
        self.seq.fetch_add(1, Ordering::AcqRel);
    }

    /// 最近一次报告；还没报告过是 `None`
    pub(crate) fn read(&self) -> Option<(u64, HostTime)> {
        loop {
            let before = self.seq.load(Ordering::Acquire);
            if before == 0 {
                return None;
            }
            if before % 2 == 1 {
                std::hint::spin_loop();
                continue;
            }
            let frame = self.frame.load(Ordering::Acquire);
            let host = self.host.load(Ordering::Acquire);
            if self.seq.load(Ordering::Acquire) == before {
                return Some((frame, host));
            }
        }
    }
}

/// 时钟跟着什么走
#[derive(Clone, Copy, Debug, PartialEq)]
enum Mode {
    /// 跟着主机时间：`anchor_host` 时刻是 `anchor_media`
    Host { anchor_media: MediaTime, anchor_host: HostTime },
    /// 跟着声音：输出的第 `base_frame` 个样本是 `base_media`，每个样本推进 `rate / sample_rate` 秒。
    /// 新位置的声音还没被听到时停在 `base_media` 等它：不按主机时间先跑（跑在前面的时钟等声音一出来就得倒回去，
    /// 画面会停住、来回跳）。声音不会来了（跳到了声音的结尾之后）由引擎换成跟着主机时间
    /// `floor` 是换设备前最后听到的位置，和样本的时间映射分开存，避免连续换设备累积误差。
    Audio { base_media: MediaTime, base_frame: u64, sample_rate: u32, floor: MediaTime },
}

#[derive(Debug)]
struct State {
    mode: Mode,
    rate: f64,
    playing: bool,
    /// 暂停时停在哪
    paused_at: MediaTime,
}

/// 媒体时钟：引擎、渲染线程、主线程一起读，引擎改
pub(crate) struct Clock {
    state: Mutex<State>,
    audio: AudioPosition,
}

impl Clock {
    pub(crate) fn new() -> Self {
        Self {
            state: Mutex::new(State { mode: Mode::Host { anchor_media: MediaTime::ZERO, anchor_host: 0 }, rate: 1.0, playing: false, paused_at: MediaTime::ZERO }),
            audio: AudioPosition::default(),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// 声音线程报告位置的地方
    #[cfg_attr(not(any(target_vendor = "apple", windows, target_os = "linux")), allow(dead_code))]
    pub(crate) fn audio_position(&self) -> &AudioPosition {
        &self.audio
    }

    /// 同一时刻读出位置和时钟来源。刚切换设备、首个有效采样到来之前没有音画差值。
    pub(crate) fn sample(&self, host: HostTime) -> (MediaTime, bool) {
        let s = self.lock();
        if !s.playing { return (s.paused_at, false); }
        Self::running_time(&s, &self.audio, host)
    }

    /// `host` 时刻的媒体时间
    pub(crate) fn time_at(&self, host: HostTime) -> MediaTime {
        self.sample(host).0
    }

    fn running_time(s: &State, audio: &AudioPosition, host: HostTime) -> (MediaTime, bool) {
        let elapsed = |from: HostTime| MediaTime::from_nanos(host.saturating_sub(from).min(i64::MAX as u64) as i64 - from.saturating_sub(host).min(i64::MAX as u64) as i64);
        match s.mode {
            Mode::Host { anchor_media, anchor_host } => (anchor_media + elapsed(anchor_host).scale(s.rate), false),
            Mode::Audio { base_media, base_frame, sample_rate, floor } => match audio.read() {
                Some((frame, at)) if frame >= base_frame => {
                    // 报告的那个样本之后又过了多久：按采样率推算到 `host` 时刻听到的样本
                    let heard = MediaTime::from_rational(frame.saturating_sub(base_frame).min(i64::MAX as u64) as i64, sample_rate) + elapsed(at);
                    ((base_media + heard.scale(s.rate)).max(floor), true)
                }
                // 声音还没从新的位置出来：停在起点等
                _ => (floor, false),
            },
        }
    }

    /// 从 `media` 开始，跟着主机时间走（没有声音）。`playing` 为假时停在那里
    pub(crate) fn start_host(&self, media: MediaTime, host: HostTime, playing: bool) {
        let mut s = self.lock();
        s.mode = Mode::Host { anchor_media: media, anchor_host: host };
        s.playing = playing;
        s.paused_at = media;
    }

    /// 从 `media` 开始，跟着声音走：声音输出的第 `base_frame` 个样本是 `media`
    pub(crate) fn start_audio(&self, media: MediaTime, base_frame: u64, sample_rate: u32, playing: bool) {
        let mut s = self.lock();
        s.mode = Mode::Audio { base_media: media, base_frame, sample_rate: sample_rate.max(1), floor: media };
        s.playing = playing;
        s.paused_at = media;
    }

    /// 旧回调已退出，新回调尚未接管。只认从下一帧起的新报告，等待时保持进度不倒退。
    pub(crate) fn switch_output(&self, media: MediaTime, frame: u64, host: HostTime) {
        let mut s = self.lock();
        if let Mode::Audio { sample_rate, .. } = s.mode {
            let floor = Self::running_time(&s, &self.audio, host).0.max(media);
            s.mode = Mode::Audio { base_media: media, base_frame: frame, sample_rate, floor };
        }
    }

    /// 跟着声音、在放、新位置的声音还没被听到
    pub(crate) fn waiting_for_audio(&self) -> bool {
        let s = self.lock();
        match s.mode {
            Mode::Audio { base_frame, .. } => s.playing && self.audio.read().is_none_or(|(frame, _)| frame < base_frame),
            Mode::Host { .. } => false,
        }
    }

    /// 暂停：停在此刻
    pub(crate) fn pause(&self, host: HostTime) {
        let mut s = self.lock();
        if s.playing {
            s.paused_at = Self::running_time(&s, &self.audio, host).0;
            s.playing = false;
        }
    }

    /// 用旧倍速读一次当前位置，再以此为新起点。换声音缓冲之前也不能让渲染线程读到用新倍速重算的旧样本。
    pub(crate) fn set_rate(&self, rate: f64, host: HostTime) -> MediaTime {
        let mut s = self.lock();
        let now = if s.playing { Self::running_time(&s, &self.audio, host).0 } else { s.paused_at };
        s.mode = Mode::Host { anchor_media: now, anchor_host: host };
        s.rate = rate;
        now
    }
}
