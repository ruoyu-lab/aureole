//! 引擎和声音线程之间：一个写一个读的无锁环形缓冲，加上声音线程每次要数据时做的事（暂停出静音、音量渐变、报告位置）。
//!
//! 声音线程是系统的实时线程：不能等锁、不能分配内存，这里的 [`AudioShared::render`] 只读写原子量和预先分配好的缓冲。
//! 各平台的输出（`platform`）只负责把设备接到 `render` 上。

// 声音线程那一半（`render` 和它用到的）由平台的声音输出调用；还没有输出后端的平台上只有引擎这一半
#![cfg_attr(not(any(target_vendor = "apple", windows, target_os = "linux")), allow(dead_code))]

use std::cell::UnsafeCell;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use super::clock::{Clock, HostTime};

/// 一个写（引擎线程）一个读（声音线程）的环形缓冲，存交错的浮点样本，按"帧"（每声道一个样本）计数
pub(crate) struct AudioRing {
    buf: Box<[UnsafeCell<f32>]>,
    channels: usize,
    /// 能存多少帧
    capacity: u64,
    /// 一共写了多少帧、读了多少帧（只增不减，取余得到在缓冲里的位置）
    written: AtomicU64,
    read: AtomicU64,
    /// 读到这里之前的都不要了（跳转、改倍速时引擎设，声音线程下次读时跳过去）
    discard_until: AtomicU64,
}

// SAFETY: 写的一方只写 [read, written + 可写) 以外没人读的格子；读的一方只读 [read, written) 里已经写好的格子。
// 两边用 `written`、`read` 的 Release / Acquire 交接，同一个格子不会同时被读和写
unsafe impl Sync for AudioRing {}
// SAFETY: 里面只有浮点数和原子量
unsafe impl Send for AudioRing {}

impl AudioRing {
    /// 第一帧编号是 `first_frame`（换了声音输出时接着上一个的编号往下编，见 [`AudioShared::new`]）
    pub(crate) fn new(channels: u16, capacity_frames: usize, first_frame: u64) -> Self {
        let channels = usize::from(channels.max(1));
        let buf = (0..capacity_frames * channels).map(|_| UnsafeCell::new(0.0)).collect();
        Self {
            buf,
            channels,
            capacity: capacity_frames as u64,
            written: AtomicU64::new(first_frame),
            read: AtomicU64::new(first_frame),
            discard_until: AtomicU64::new(first_frame),
        }
    }

    pub(crate) fn channels(&self) -> usize {
        self.channels
    }

    /// 还能写多少帧。按读的一方真正读到的位置算：丢掉的部分要等声音线程跳过去（下一次要数据时）才能重新写，
    /// 不然它可能正在读那几格
    pub(crate) fn free_frames(&self) -> usize {
        let w = self.written.load(Ordering::Relaxed);
        let r = self.read.load(Ordering::Acquire);
        (self.capacity - (w - r)) as usize
    }

    /// 已经写了、还没被读走的帧数
    pub(crate) fn queued_frames(&self) -> usize {
        let w = self.written.load(Ordering::Acquire);
        let r = self.read.load(Ordering::Acquire).max(self.discard_until.load(Ordering::Acquire).min(w));
        (w - r) as usize
    }

    /// 一共写了多少帧（也是下一帧的编号）
    pub(crate) fn written_frames(&self) -> u64 {
        self.written.load(Ordering::Acquire)
    }

    /// 写入交错样本（写得下多少写多少），返回写了多少帧。只在引擎线程上调用
    pub(crate) fn write(&self, samples: &[f32]) -> usize {
        let frames = (samples.len() / self.channels).min(self.free_frames());
        let w = self.written.load(Ordering::Relaxed);
        for f in 0..frames {
            let slot = ((w + f as u64) % self.capacity) as usize * self.channels;
            for c in 0..self.channels {
                // SAFETY: 这一格在读的一方的 [read, written) 之外（free_frames 保证），只有这里写
                unsafe { *self.buf[slot + c].get() = samples[f * self.channels + c] };
            }
        }
        self.written.store(w + frames as u64, Ordering::Release);
        frames
    }

    /// 不要已经写进去、还没被读的了：返回新内容从第几帧开始（时钟按它对齐）。只在引擎线程上调用
    pub(crate) fn discard(&self) -> u64 {
        let w = self.written.load(Ordering::Relaxed);
        self.discard_until.store(w, Ordering::Release);
        w
    }

    /// 跳过丢掉的部分，返回读的位置。只在声音线程上调用
    fn skip_discarded(&self) -> u64 {
        let w = self.written.load(Ordering::Acquire);
        let r = self.read.load(Ordering::Relaxed);
        let skip_to = self.discard_until.load(Ordering::Acquire).min(w);
        if skip_to > r {
            self.read.store(skip_to, Ordering::Release);
            return skip_to;
        }
        r
    }

    /// 读出最多 `out.len() / channels` 帧（交错），返回读了多少帧和第一帧的编号。只在声音线程上调用
    fn read_into(&self, out: &mut [f32]) -> (usize, u64) {
        let r = self.skip_discarded();
        let w = self.written.load(Ordering::Acquire);
        let frames = ((w - r) as usize).min(out.len() / self.channels);
        for f in 0..frames {
            let slot = ((r + f as u64) % self.capacity) as usize * self.channels;
            for c in 0..self.channels {
                // SAFETY: 这一格在 [read, written) 里，已经写好（Acquire 看得到），写的一方不会再碰它直到读过去
                out[f * self.channels + c] = unsafe { *self.buf[slot + c].get() };
            }
        }
        self.read.store(r + frames as u64, Ordering::Release);
        (frames, r)
    }
}

/// 音量和静音：播放句柄改，声音线程读（不经过引擎线程，拖音量条马上就变）
pub(crate) struct Levels {
    /// f32 的位
    volume: AtomicU32,
    muted: AtomicBool,
}

impl Levels {
    pub(crate) fn new() -> Self {
        Self { volume: AtomicU32::new(1.0f32.to_bits()), muted: AtomicBool::new(false) }
    }

    pub(crate) fn set_volume(&self, volume: f32) {
        self.volume.store(volume.clamp(0.0, 1.0).to_bits(), Ordering::Relaxed);
    }

    pub(crate) fn set_muted(&self, muted: bool) {
        self.muted.store(muted, Ordering::Relaxed);
    }

    /// 此刻该用的音量（静音是零）
    fn gain(&self) -> f32 {
        if self.muted.load(Ordering::Relaxed) { 0.0 } else { f32::from_bits(self.volume.load(Ordering::Relaxed)) }
    }
}

/// 平台的声音输出（`platform` 实现）：拿着期间设备一直开着，丢掉就关
/// 析构返回时必须已经停止并等完所有读缓冲的回调。
pub(crate) trait AudioOutput: Send {
    /// 指定的端点还可用吗。失去端点时切回系统默认。
    fn connected(&self) -> bool { true }

    /// 交给设备的声音过多久才被听到：设备自己的延迟、系统的安全余量（蓝牙耳机能到一两百毫秒）。问不到时是零。
    /// 引擎在自己的线程上大约每秒问一次（换了设备也跟得上），不在声音线程上问
    fn latency(&self) -> Duration {
        Duration::ZERO
    }
}

/// 引擎和声音线程共用的
pub(crate) struct AudioShared {
    pub(crate) ring: Arc<AudioRing>,
    /// 新端点准备好之前只交静音，不和原端点同时碰读指针。
    attached: AtomicBool,
    pub(crate) sample_rate: u32,
    clock: Arc<Clock>,
    levels: Arc<Levels>,
    playing: AtomicBool,
    /// 输出的延迟（纳秒）：被听到的时刻 = 设备要数据时给的时刻 + 它
    latency: AtomicU64,
    /// 声音线程这边当前实际用的音量（渐变用，只有声音线程碰）
    current_gain: UnsafeCell<f32>,
}

// SAFETY: `current_gain` 只在声音线程上读写（`render` 里）；别的都是原子量或者自己是 Sync 的
unsafe impl Sync for AudioShared {}

/// 音量变化在多少帧里渐变过去（48 kHz 下约 5 毫秒），避免咔哒声
const GAIN_RAMP_FRAMES: f32 = 240.0;

impl AudioShared {
    /// 样本从第 `first_frame` 号编起。换声音轨时旧输出关掉、开新的：新的接着旧的编号往下编，不然旧输出最后报给时钟的编号
    /// （放了几秒，很大）会被当成新输出的，时钟一下跳到几秒以后，排着的画面被当成过时的扔掉、跳回来以后画面停住好几秒
    pub(crate) fn new(sample_rate: u32, channels: u16, clock: Arc<Clock>, levels: Arc<Levels>, first_frame: u64) -> Self {
        // 缓冲 0.75 秒：引擎偶尔慢一下也不断
        let capacity = (sample_rate as usize * 3 / 4).max(4096);
        Self {
            ring: Arc::new(AudioRing::new(channels, capacity, first_frame)),
            attached: AtomicBool::new(true),
            sample_rate,
            clock,
            levels,
            playing: AtomicBool::new(false),
            latency: AtomicU64::new(0),
            current_gain: UnsafeCell::new(0.0),
        }
    }

    /// 复用队列和时钟，不复制采样、不挪读指针。每个声音回调独占自己的增益状态。
    pub(crate) fn pending_output(&self) -> Self {
        Self {
            ring: self.ring.clone(),
            attached: AtomicBool::new(false),
            sample_rate: self.sample_rate,
            clock: self.clock.clone(),
            levels: self.levels.clone(),
            playing: AtomicBool::new(self.playing.load(Ordering::Acquire)),
            latency: AtomicU64::new(0),
            current_gain: UnsafeCell::new(0.0),
        }
    }

    /// 只能在旧设备的回调全部退出后调用。
    pub(crate) fn attach(&self) {
        self.attached.store(true, Ordering::Release);
    }

    pub(crate) fn set_playing(&self, playing: bool) {
        self.playing.store(playing, Ordering::Release);
    }

    pub(crate) fn set_latency(&self, latency: Duration) {
        self.latency.store(latency.as_nanos().min(u128::from(u64::MAX)) as u64, Ordering::Relaxed);
    }

    pub(crate) fn latency(&self) -> Duration {
        Duration::from_nanos(self.latency.load(Ordering::Relaxed))
    }

    /// 声音线程要 `out.len() / 声道数` 帧；`heard_at` 是设备说这一块开始输出的主机时刻（再加上输出的延迟才被听到）。
    /// 暂停时、没数据时出静音；音量在一小段里渐变；报告位置给时钟
    pub(crate) fn render(&self, out: &mut [f32], heard_at: HostTime) {
        if !self.attached.load(Ordering::Acquire) {
            out.fill(0.0);
            return;
        }
        let channels = self.ring.channels();
        if !self.playing.load(Ordering::Acquire) {
            // 暂停时也跳过丢掉的部分：跳转以后引擎才写得进新内容
            self.ring.skip_discarded();
            out.fill(0.0);
            // SAFETY: 只有声音线程碰 current_gain
            unsafe { *self.current_gain.get() = 0.0 };
            return;
        }
        let (frames, first) = self.ring.read_into(out);
        out[frames * channels..].fill(0.0);
        if frames > 0 {
            self.clock.audio_position().publish(first, heard_at.saturating_add(self.latency.load(Ordering::Relaxed)));
        }
        let target = self.levels.gain();
        // SAFETY: 只有声音线程碰 current_gain
        let gain = unsafe { &mut *self.current_gain.get() };
        let step = 1.0 / GAIN_RAMP_FRAMES;
        for frame in out.chunks_exact_mut(channels).take(frames) {
            if *gain != target {
                *gain = if *gain < target { (*gain + step).min(target) } else { (*gain - step).max(target) };
            }
            for s in frame {
                *s *= *gain;
            }
        }
    }
}
