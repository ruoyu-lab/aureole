//! 引擎线程：从媒体源读、把画面放进帧队列、把声音（换成立体声、按倍速伸缩）写进环形缓冲，处理播放、暂停、跳转、
//! 逐帧、倍速、循环、只放一段，判断放完了没有，把状态告诉主线程。
//!
//! 播放会话按需读取。播放时根据时钟补充缓冲，暂停后本地源备好数据就等待命令。

mod buffering;
use buffering::Buffering;
pub(crate) use buffering::Buffered;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant};

use super::{Bounds, Shared};
use super::audio::{AudioOutput, AudioShared};
use super::clock::{HostTime, host_now};
use super::stretch::Stretcher;
use crate::error::MediaError;
use crate::frame::{AudioBuffer, VideoFrame};
use crate::source::{MediaSource, SourceInfo, SourceItem};
use crate::time::MediaTime;

/// 主线程发给引擎的命令
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Command {
    Play,
    Pause,
    /// 跳到哪；`exact` 为真时精确到那一刻（从关键帧解到那里），否则到不晚于它的关键帧（快）
    Seek { to: MediaTime, exact: bool },
    /// 暂停时前后走几帧
    Step(i32),
    Rate(f64),
    Looping(bool),
    /// 只放这一段（到头了停下或者循环回段首）
    Range(Option<(MediaTime, MediaTime)>),
    /// 换成第几条声音轨
    AudioTrack(usize),
    Quality(crate::Quality),
    Device(Option<crate::AudioDevice>),
}

/// 引擎告诉主线程的事
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Event {
    Opened { info: SourceInfo, streaming: bool },
    /// 打开以后信息变了（换了声音轨）
    Info(SourceInfo),
    Failed(MediaError),
    Device(Option<crate::AudioDevice>),
    OutputError(MediaError),
    Playing(bool),
    Position(MediaTime),
    Buffer(Buffered),
    /// 一次跳转开始（`true`）、落地（`false`：目标那一帧解出来了，声音也缓冲好了）。每个跳转命令各报一次开始、一次落地；
    /// 被后来的跳转盖掉的那次马上报落地
    Seeking(bool),
    Ended,
    /// 读到了新的内嵌字幕（主线程重新看该显示哪条：停着的时候位置不变，不叫它就不会更新）
    SubtitlesAdded,
}

pub(crate) type Notify = Arc<dyn Fn(Event) + Send + Sync>;

/// 打开声音输出：拿着返回的东西期间设备一直开着，丢掉就关
pub(crate) type OpenOutput = Box<dyn Fn(Arc<AudioShared>, Option<&crate::AudioDevice>) -> Result<Box<dyn AudioOutput>, MediaError> + Send>;

/// 声音事先读多少（秒）：缓冲到这么多就不读了
const AUDIO_AHEAD: f64 = 0.4;
/// 画面最多事先排多少帧（够应付 B 帧重排和偶尔的慢解码；再多就是浪费内存）
const VIDEO_AHEAD: usize = 8;
/// 预卷时声音至少缓冲这么多（秒）才开始走
const PREROLL_AUDIO: f64 = 0.1;
/// 预卷最多等声音这么久，之后先跟着画面走
const PREROLL_WAIT: Duration = Duration::from_secs(1);
/// 多久问一次声音输出的延迟（换了设备、连上蓝牙耳机时跟上）
const LATENCY_EVERY: Duration = Duration::from_secs(1);
/// 声音都交给设备以后最多等多久它放完（设备不再取了时照样结束）
const AUDIO_DRAIN_LIMIT: Duration = Duration::from_secs(1);
/// 位置多久告诉主线程一次（进度条够顺）
const POSITION_EVERY: Duration = Duration::from_millis(33);

/// 声音这一路
struct AudioPath {
    shared: Arc<AudioShared>,
    output: Box<dyn AudioOutput>,
    /// 上次问输出延迟的时候
    latency_checked: Instant,
    stretcher: Option<Stretcher>,
    /// 单声道和多声道的降混空间。立体声直接借用解码器的样本。
    stereo: Vec<f32>,
    /// 算好了、缓冲满了还没写进去的立体声样本
    backlog: Vec<f32>,
    /// 下一个要写的输入样本是媒体里的哪个时间（中间缺了补静音，重叠了裁掉）
    next_time: MediaTime,
    /// 输出的第 `base_frame` 帧是媒体里的 `base_media`（和时钟一致）
    base_media: MediaTime,
    base_frame: u64,
}

impl AudioPath {
    /// 输出到第 `frame` 帧时是媒体里的哪个时间
    fn media_at(&self, frame: u64, rate: f64) -> MediaTime {
        self.base_media + MediaTime::from_rational(frame.saturating_sub(self.base_frame).min(i64::MAX as u64) as i64, self.shared.sample_rate).scale(rate)
    }

    /// 已经交给声音线程的位置（下一帧读哪）
    fn read_frame(&self) -> u64 {
        self.shared.ring.written_frames() - self.shared.ring.queued_frames() as u64
    }

    /// 缓冲里还有多少秒没放（含没写进去的）
    fn buffered_secs(&self) -> f64 {
        (self.shared.ring.queued_frames() + self.backlog.len() / 2) as f64 / f64::from(self.shared.sample_rate)
    }

    fn write(&mut self, samples: &[f32], channels: usize) {
        let stereo = to_stereo(samples, channels, &mut self.stereo);
        match &mut self.stretcher {
            Some(s) => s.process(stereo, &mut self.backlog),
            None if self.backlog.is_empty() => {
                let frames = self.shared.ring.write(stereo);
                self.backlog.extend_from_slice(&stereo[frames * 2..]);
                return;
            }
            None => self.backlog.extend_from_slice(stereo),
        }
        self.flush_backlog();
    }

    /// 静音在降混前后相同。固定块喂给伸缩器，避免按输入声道数分配整段静音。
    fn silence(&mut self, mut frames: usize) {
        const ZERO: [f32; 2048] = [0.0; 2048];
        while frames != 0 {
            let count = frames.min(ZERO.len() / 2);
            self.write(&ZERO[..count * 2], 2);
            frames -= count;
        }
    }

    /// 把积压的尽量写进去
    fn flush_backlog(&mut self) {
        if self.backlog.is_empty() { return; }
        let frames = self.shared.ring.write(&self.backlog);
        self.backlog.drain(..frames * 2);
    }
}

pub(crate) struct Session {
    closed: Arc<AtomicBool>,
    source: Box<dyn MediaSource>,
    info: SourceInfo,
    shared: Arc<Shared>,
    open_output: OpenOutput,
    device: Option<crate::AudioDevice>,
    audio: Option<AudioPath>,
    /// 声音设备打不开时不再试，只放画面
    audio_failed: bool,
    notify: Notify,
    playing: bool,
    rate: f64,
    looping: bool,
    bounds: Bounds,
    range: Option<(MediaTime, MediaTime)>,
    buffer: Option<Buffering>,
    /// 媒体源读完了，或者已经读过播放段尾
    eof: bool,
    /// 任一轨先越过段尾时，给另一轨留出解码重排空间，不能因只剩一轨而读完整个文件。
    past_end: usize,
    ended: bool,
    /// 精确跳转的目标：结束得比它早的画面扔掉
    exact_target: Option<MediaTime>,
    /// 逐帧走过以后声音和画面对不上了：再播放时从当前位置精确跳一次
    resync: bool,
    /// 预卷：要放了，但新位置的画面还没解出来、声音还没缓冲够，时钟和声音先停着，都备好了一起走
    /// （不然时钟先跑，4K、关键帧隔得远的视频从关键帧解到目标的这段时间里进度条跑在画面前面）
    preroll: bool,
    /// 跳转命令还没报落地：画面的目标帧、声音备好以后报
    seek_landing: bool,
    /// 预卷从什么时候开始：声音一直不来（媒体源说有声音却迟迟不给）时最多等 `PREROLL_WAIT`
    preroll_since: Instant,
    /// 排进去的画面最晚结束在哪（判断放完了没有）
    video_end: MediaTime,
    /// 开始等待设备放完尾部的时刻。超过设备延迟和容忍时间后仍然可以结束。
    drain_since: Option<Instant>,
    /// 声音设备打不开时：读掉的声音最晚到哪（照样按时钟读，时钟走到这里才算放完）
    silent_audio_end: MediaTime,
    last_position: Option<HostTime>,
    /// 下一个打开的声音输出的样本从几号编起：接着上一个输出写到的编号（见 [`AudioShared::new`]）
    next_output_frame: u64,
}

impl Session {
    pub(crate) fn new(source: Box<dyn MediaSource>, start: super::Activation, closed: Arc<AtomicBool>) -> Self {
        let super::Activation { shared, open_output, notify, device, rate, looping } = start;
        shared.clock.set_rate(rate, host_now());
        let info = source.info();
        Self {
            closed,
            buffer: source.buffer_policy().map(Buffering::new),
            range: None,
            source,
            shared,
            open_output,
            device,
            audio: None,
            audio_failed: false,
            notify,
            playing: false,
            rate,
            looping,
            bounds: Bounds::new(None, info.duration),
            info,
            eof: false,
            past_end: 0,
            ended: false,
            exact_target: None,
            resync: false,
            preroll: false,
            seek_landing: false,
            preroll_since: Instant::now(),
            video_end: MediaTime::MIN,
            drain_since: None,
            silent_audio_end: MediaTime::MIN,
            last_position: None,
            next_output_frame: 0,
        }
    }

    /// 关闭信号独立于命令顺序。一次同步读取返回后，跳过队列里所有失效的操作。
    pub(crate) fn run(mut self, commands: &Receiver<Command>) {
        (self.notify)(Event::Opened { info: self.info.clone(), streaming: self.buffer.is_some() });
        let start = self.info.stream.as_ref().and_then(|s| s.live_target)
            .or_else(|| self.info.seekable.as_ref()?.first().map(|r| r.start)).unwrap_or_default();
        self.shared.clock.start_host(start.into(), host_now(), false);
        if !start.is_zero() { (self.notify)(Event::Position(start.into())); }
        let mut pending = None;
        loop {
            // 先清空命令队列。同一轮里的连续拖动只在最后一个位置启动新的读取。
            for cmd in pending.take().into_iter().chain(commands.try_iter()) {
                if self.closed.load(Ordering::Acquire) { return; }
                if let Err(e) = self.handle(cmd) { return self.fail(e); }
            }
            if self.closed.load(Ordering::Acquire) { return; }
            match self.step() {
                Ok(false) if self.can_sleep() => {
                    // 本地源没有外部生产者。直接等命令，避免 park 的唤醒令牌被其他库消耗。
                    pending = if let Some(a) = &self.audio {
                        let wait = LATENCY_EVERY.saturating_sub(a.latency_checked.elapsed());
                        match commands.recv_timeout(wait) {
                            Ok(cmd) => Some(cmd),
                            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => None,
                            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => return,
                        }
                    } else {
                        let Ok(cmd) = commands.recv() else { return };
                        Some(cmd)
                    };
                }
                // 播放、定位和流式源还要推进时钟或刷新窗口。网络结果和控制命令会提前唤醒。
                Ok(false) => std::thread::park_timeout(Duration::from_millis(10)),
                Ok(true) => {}
                Err(e) => return self.fail(e),
            }
        }
    }

    fn can_sleep(&self) -> bool {
        !self.playing && !self.seek_landing && !self.info.is_live && self.buffer.is_none() && !self.needs_input()
    }

    fn fail(&mut self, e: MediaError) {
        tracing::warn!("播放出错：{e}");
        self.set_playing(false);
        (self.notify)(Event::Failed(e));
    }

    /// 暂停时仍刷新直播窗口。恢复前先丢掉已过期的缓冲，避免先放出旧的声音。
    fn refresh_window(&mut self, position: MediaTime, resume: bool) -> Result<bool, MediaError> {
        if self.buffer.is_none() && !self.info.is_live { return Ok(false); }
        if self.source.refresh(position) { self.update_info(); }
        if resume && self.info.stream.is_some()
            && let Some(window) = self.info.seekable.as_ref().and_then(|r| r.first())
            && position.to_duration() < window.start && self.bounds.end.to_duration() > window.start
        {
            let target = self.info.stream.as_ref().and_then(|s| s.live_target).unwrap_or(window.start);
            let at = self.bounds.clamp(target.into());
            self.seek(at, true)?;
            (self.notify)(Event::Position(at));
            return Ok(true);
        }
        Ok(false)
    }

    /// 读一点、判断放完了没有、报告位置。返回还要不要接着读（不歇）
    fn step(&mut self) -> Result<bool, MediaError> {
        let now = host_now();
        let position = self.shared.clock.time_at(now);
        if self.refresh_window(position, self.playing)? { return Ok(true); }
        // 画面没人取时（元素没显示出来）扔掉过时的帧，引擎不会因为队列满了停下
        self.shared.video.drop_stale(position - MediaTime::from_millis(100));
        if let Some(a) = &mut self.audio {
            a.flush_backlog();
            if a.latency_checked.elapsed() >= LATENCY_EVERY {
                a.latency_checked = Instant::now();
                a.shared.set_latency(a.output.latency());
                if self.device.is_some() && !a.output.connected() {
                    self.switch_device(None);
                    (self.notify)(Event::OutputError(MediaError::AudioDevice("所选声音设备已断开".into())));
                }
            }
        }
        let busy = self.fill()?;
        if self.closed.load(Ordering::Acquire) { return Ok(false); }
        self.check_underrun(position);
        if (self.preroll || self.seek_landing) && self.ready() {
            if std::mem::replace(&mut self.preroll, false) {
                self.start_clock(host_now());
            }
            if std::mem::replace(&mut self.seek_landing, false) {
                (self.notify)(Event::Seeking(false));
                (self.notify)(Event::Position(self.shared.clock.time_at(host_now())));
            }
        }
        self.check_audio_gone(now);
        if !self.preroll {
            self.check_end(position)?;
        }
        self.report_buffer();
        if self.playing && self.last_position.is_none_or(|t| now.saturating_sub(t) >= POSITION_EVERY.as_nanos() as u64) {
            self.last_position = Some(now);
            (self.notify)(Event::Position(self.bounds.clamp(self.shared.clock.time_at(host_now()))));
        }
        Ok(busy)
    }

    /// 两条轨可能不同时开始或结束。任一队列到了上限，预卷就必须允许另一条缺席，
    /// 否则时钟等数据，读取又等时钟消费队列。仅剩声音时同样限制预读，避免积压整首歌。
    fn full(&self) -> bool {
        self.shared.video.len() >= VIDEO_AHEAD * 3 || self.audio.as_ref().is_some_and(|a| a.buffered_secs() >= AUDIO_AHEAD * 2.0)
    }

    fn update_info(&mut self) {
        let info = self.source.info();
        if info.audio != self.info.audio {
            let now = host_now();
            let at = self.shared.clock.time_at(now);
            self.release_audio();
            self.audio_failed = false;
            self.shared.clock.start_host(at, now, self.playing && !self.preroll);
        }
        self.info = info;
        self.bounds = Bounds::new(self.range, self.info.duration);
        (self.notify)(Event::Info(self.info.clone()));
    }

    fn needs_input(&self) -> bool {
        if self.eof { return false; }
        let audio_short = self.info.has_audio()
            && if self.audio_failed {
                // 没有声音设备：照样按时钟的节奏读掉，读得到结尾
                self.silent_audio_end < self.shared.clock.time_at(host_now()) + MediaTime::from_secs_f64(AUDIO_AHEAD)
            } else {
                self.audio.as_ref().is_none_or(|a| a.buffered_secs() < AUDIO_AHEAD)
            };
        let video_short = self.info.has_video() && self.shared.video.len() < VIDEO_AHEAD;
        (audio_short || video_short) && !self.full()
    }

    /// 缓冲不够时读一样东西。等待外部数据时返回 false，交给主循环休眠。
    fn fill(&mut self) -> Result<bool, MediaError> {
        if !self.needs_input() || self.closed.load(Ordering::Acquire) { return Ok(false); }
        let item = self.source.next();
        // 同步读取可能在关闭后才返回。丢弃结果，避免为旧会话打开设备或提交画面。
        if self.closed.load(Ordering::Acquire) { return Ok(false); }
        let item = item?;
        if let Some(buffer) = &mut self.buffer {
            buffer.pending = matches!(item, Some(SourceItem::Pending));
        }
        match item {
            Some(SourceItem::Pending) => return Ok(false),
            Some(SourceItem::InfoChanged) => self.update_info(),
            Some(SourceItem::Seeked(start)) => {
                if self.seek_landing && self.exact_target.is_none() {
                    let position = self.bounds.clamp(start);
                    self.restart_outputs(position);
                    if start < position { self.exact_target = Some(position); }
                }
            }
            Some(SourceItem::Video(frame)) => self.push_video(frame),
            Some(SourceItem::Audio(mut buffer)) => {
                buffer.trim_end_at(self.bounds.end);
                if buffer.frames() > 0 {
                    self.push_audio(buffer)?;
                } else if buffer.time() >= self.bounds.end {
                    self.past_boundary(!self.info.has_video() || self.video_end >= self.bounds.end);
                }
            }
            Some(SourceItem::Subtitle { track, cue }) => {
                if track >= self.info.subtitles.len() { return Ok(true); }
                let now = self.shared.clock.time_at(host_now());
                let added = {
                    let mut lists = self.shared.subtitles.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                    if lists.len() <= track {
                        lists.resize_with(track + 1, Default::default);
                    }
                    let added = lists[track].insert(cue);
                    if added { lists[track].trim(now); }
                    added
                };
                if added {
                    (self.notify)(Event::SubtitlesAdded);
                }
            }

            None => self.eof = true,
        }
        // 文件结束和区间结束都要把伸缩器末尾不足一个窗口的声音交给设备。
        if self.eof && let Some(a) = &mut self.audio && let Some(stretcher) = a.stretcher.take() {
            stretcher.finish(&mut a.backlog);
            a.flush_backlog();
        }
        Ok(true)
    }

    fn past_boundary(&mut self, other_done: bool) {
        self.past_end += 1;
        if other_done || self.past_end >= VIDEO_AHEAD * 3 {
            self.eof = true;
        }
    }

    fn push_video(&mut self, frame: VideoFrame) {
        self.shared.counters.decoded();
        if !self.info.has_video() {
            return;
        }
        // 没写时长的帧（应用自己的媒体源常这样）按帧率估一个：不然精确跳转会把含着目标的那一帧当成目标以前的扔掉
        let duration = if frame.duration() > MediaTime::ZERO {
            frame.duration()
        } else {
            self.info.frame_rate.filter(|r| *r > 0.0).map_or(MediaTime::from_nanos(1), |r| MediaTime::from_secs_f64(1.0 / r))
        };
        let end = frame.time() + duration;
        if let Some(target) = self.exact_target {
            // 精确跳转：结束得比目标早的扔掉，含着目标的那帧留着
            if end <= target {
                return;
            }
            self.exact_target = None;
        }
        self.video_end = self.video_end.max(end.min(self.bounds.end));
        if frame.time() >= self.bounds.end {
            self.past_boundary(!self.info.has_audio() || self.audio_failed || self.audio.as_ref().is_some_and(|a| a.next_time >= self.bounds.end));
            return;
        }
        let first_after_seek = self.shared.video.len() == 0;
        self.shared.video.push(frame);
        // 暂停时跳转：新位置的第一帧到了，叫画面重画一次
        if first_after_seek && !self.playing {
            self.shared.request_redraw();
        }
    }

    fn push_audio(&mut self, buffer: AudioBuffer) -> Result<(), MediaError> {
        if self.audio_failed {
            self.silent_audio_end = self.silent_audio_end.max(buffer.time() + buffer.duration());
            return Ok(());
        }
        if self.audio.is_none() {
            // 解码器跳转的预读包可能全在目标之前，不要为这些包打开输出、启动空时钟。
            if buffer.time() + buffer.duration() <= self.shared.clock.time_at(host_now()) {
                return Ok(());
            }
            self.open_audio(&buffer)?;
        }
        let Some(a) = &mut self.audio else { return Ok(()) };
        if buffer.sample_rate() != a.shared.sample_rate {
            // 中途换采样率（很少见）：先不放这段
            tracing::warn!("声音中途换了采样率（{} → {}），这一段不放", a.shared.sample_rate, buffer.sample_rate());
            return Ok(());
        }
        let mut buffer = buffer;
        let rate = buffer.sample_rate();
        let one_frame = MediaTime::from_rational(1, rate);
        // 和上一段接不上：重叠的裁掉，缺的补静音（最多一秒），写进去的声音在时间上始终是连着的
        if buffer.time() + buffer.duration() <= a.next_time {
            return Ok(());
        }
        if buffer.time() < a.next_time {
            let overlap = (a.next_time - buffer.time()).to_rational(rate).max(0) as usize;
            buffer.trim_front(overlap);
        } else if buffer.time() > a.next_time + one_frame {
            let gap = (buffer.time() - a.next_time).to_rational(rate).clamp(0, i64::from(rate)) as usize;
            a.silence(gap);
        }
        a.next_time = buffer.time() + buffer.duration();
        a.write(buffer.samples(), usize::from(buffer.channels()));
        Ok(())
    }

    /// 新端点成功打开后才关闭旧端点。没有跳转，也不会让两个声音线程同时读同一个环形缓冲。
    fn switch_device(&mut self, device: Option<crate::AudioDevice>) {
        if !self.info.has_audio() {
            (self.notify)(Event::OutputError(MediaError::AudioDevice("当前媒体没有声音轨".into())));
            return;
        }
        if device == self.device && !self.audio_failed {
            return;
        }
        if let Some(a) = &mut self.audio {
            let shared = Arc::new(a.shared.pending_output());
            let output = match (self.open_output)(shared.clone(), device.as_ref()) {
                Ok(output) => output,
                Err(error) => {
                    (self.notify)(Event::OutputError(error));
                    return;
                }
            };
            shared.set_latency(output.latency());
            a.output = output; // 等旧回调退出后再交出读权
            a.shared = shared;
            if self.playing && !self.preroll && a.buffered_secs() > 0.0 {
                let frame = a.read_frame();
                self.shared.clock.switch_output(a.media_at(frame, self.rate), frame, host_now());
            }
            a.shared.attach();
            a.latency_checked = Instant::now();
            (self.notify)(Event::Device(device.clone()));
        }
        self.device = device;
        self.audio_failed = false;
    }

    /// 第一次有声音时打开输出设备：采样率按解出来的声音（HE-AAC 这种解出来和文件里写的不一样）
    fn open_audio(&mut self, first: &AudioBuffer) -> Result<(), MediaError> {
        let shared = Arc::new(AudioShared::new(first.sample_rate(), 2, self.shared.clock.clone(), self.shared.levels.clone(), self.next_output_frame));
        let mut opened = (self.open_output)(shared.clone(), self.device.as_ref());
        if opened.is_err() && self.device.take().is_some() {
            (self.notify)(Event::Device(None));
            if let Err(error) = opened {
                (self.notify)(Event::OutputError(error));
            }
            opened = (self.open_output)(shared.clone(), None);
        }
        match opened {
            Ok(output) => {
                let position = self.shared.clock.time_at(host_now());
                let base_frame = shared.ring.discard();
                let stretcher = (self.rate != 1.0).then(|| Stretcher::new(self.rate, first.sample_rate(), 2));
                let running = self.playing && !self.preroll;
                shared.set_playing(running);
                shared.set_latency(output.latency());
                self.audio = Some(AudioPath {
                    shared,
                    output,
                    latency_checked: Instant::now(),
                    stretcher,
                    stereo: Vec::new(),
                    backlog: Vec::new(),
                    next_time: position,
                    base_media: position,
                    base_frame,
                });
                self.shared.clock.start_audio(position, base_frame, first.sample_rate(), running);
                if self.device.is_some() {
                    (self.notify)(Event::Device(self.device.clone()));
                }
                Ok(())
            }
            Err(e) => {
                // 声音出不来时照样放画面（时钟跟着主机时间）
                tracing::warn!("声音设备打不开，只放画面：{e}");
                (self.notify)(Event::OutputError(e));
                self.audio_failed = true;
                Ok(())
            }
        }
    }

    /// 时钟在等新位置的声音，可声音不会来了（读完了、缓冲里也没有：跳到了声音的结尾之后）：改跟着主机时间
    fn check_audio_gone(&mut self, now: HostTime) {
        let Some(a) = &self.audio else { return };
        if (self.eof || self.full()) && a.backlog.is_empty() && a.shared.ring.queued_frames() == 0 && self.shared.clock.waiting_for_audio() {
            let at = self.shared.clock.time_at(now);
            self.shared.clock.start_host(at, now, self.playing);
        }
    }

    /// 放完了（或者到了要放的那段的末尾）：循环回去，或者停下
    fn check_end(&mut self, position: MediaTime) -> Result<(), MediaError> {
        if !self.playing {
            return Ok(());
        }
        let reached_range = position >= self.bounds.end;
        // 声音：缓冲交完了，而且时钟走到了最后一个样本（交出去的还排在设备、声音服务里，那边的缓冲可能比要的大）；
        // 设备延迟之外多给一秒，防止提前截断无线音箱还在缓冲的结尾
        let drained = self.audio.as_ref().is_none_or(|a| a.backlog.is_empty() && a.shared.ring.queued_frames() == 0);
        // 时钟按上一次回调推算，可能先于下一次设备回调到达段尾。区间内的样本已经在入队时裁过。
        if reached_range || (self.eof && drained) {
            self.drain_since.get_or_insert_with(Instant::now);
        } else {
            self.drain_since = None;
        }
        let timed_out = self.audio.as_ref().is_some_and(|a| {
            self.drain_since.is_some_and(|t| t.elapsed() >= a.shared.latency().saturating_add(AUDIO_DRAIN_LIMIT))
        });
        if !drained && !timed_out { return Ok(()); }
        let audio_done = self.audio.as_ref().is_none_or(|a| position >= a.next_time || timed_out)
            && (self.silent_audio_end == MediaTime::MIN || position >= self.silent_audio_end);
        let video_done = !self.info.has_video() || self.video_end == MediaTime::MIN || position >= self.video_end;
        if !(reached_range || (self.eof && audio_done && video_done)) {
            return Ok(());
        }
        if self.looping {
            return self.seek(self.bounds.start, true);
        }
        // Ended 是一次完整的状态切换。主线程可能立刻连播，不先发布一次用户暂停。
        self.ended = true;
        self.set_playing(false);
        (self.notify)(Event::Position(self.bounds.clamp(position)));
        (self.notify)(Event::Ended);
        Ok(())
    }

    fn handle(&mut self, cmd: Command) -> Result<(), MediaError> {
        match cmd {
            Command::Play => {
                self.refresh_window(self.shared.clock.time_at(host_now()), true)?;
                if self.ended {
                    self.ended = false;
                    self.seek(self.bounds.start, true)?;
                } else if self.resync {
                    let at = self.shared.clock.time_at(host_now());
                    self.seek(at, true)?;
                }
                self.set_playing(true);
            }
            Command::Pause => self.set_playing(false),
            Command::Seek { to, exact } => {
                (self.notify)(Event::Seeking(true));
                // 上一次跳转还没落地就被这次盖掉了：它也算完了
                if std::mem::replace(&mut self.seek_landing, false) {
                    (self.notify)(Event::Seeking(false));
                }
                let to = self.bounds.clamp(to);
                // 停着往后精确跳、媒体源接着读就能到（拖进度条往后拖）：不回关键帧重来
                if exact && !self.playing && self.source.can_continue_to(to) {
                    self.continue_to(to);
                } else {
                    self.seek(to, exact)?;
                }
                // 目标那一帧解出来以后（`step` 里）再报落地
                self.seek_landing = true;
            }
            Command::Step(n) => self.step_frames(n)?,
            Command::Rate(rate) => {
                let rate = rate.clamp(0.25, 4.0);
                if rate != self.rate {
                    self.rate = rate;
                    let at = self.shared.clock.set_rate(rate, host_now());
                    // 有声音时换倍速要换伸缩器：从此刻精确地重新开始
                    if self.audio.is_some() {
                        self.seek(at, true)?;
                    }
                }
            }
            Command::Looping(on) => self.looping = on,
            Command::Range(range) => {
                self.range = range;
                let bounds = Bounds::new(range, self.info.duration);
                if bounds != self.bounds {
                    self.bounds = bounds;
                    // 旧缓冲可能含有新段尾以后的样本，或者上次在旧段尾停止了读取。
                    let at = self.shared.clock.time_at(host_now());
                    let to = if at >= bounds.end { bounds.start } else { bounds.clamp(at) };
                    self.seek(to, true)?;
                    (self.notify)(Event::Position(to));
                }
            }
            Command::Device(device) => self.switch_device(device),
            Command::Quality(quality) => {
                if self.source.set_quality(quality).is_ok() {
                    let at = self.shared.clock.time_at(host_now());
                    self.seek(at, true)?;
                }
            }
            Command::AudioTrack(index) => {
                if self.info.audio_track == Some(index) {
                    return Ok(());
                }
                let now = host_now();
                let at = self.shared.clock.time_at(now);
                match self.source.select_audio_track(index, at) {
                    Ok(()) => {
                        self.info = self.source.info();
                        (self.notify)(Event::Info(self.info.clone()));
                        if self.info.stream.is_some() {
                            self.release_audio();
                            self.audio_failed = false;
                            self.seek(at, true)?;
                            return Ok(());
                        }
                        // 只换声音，画面不跳（跳的话要从关键帧解到此刻，画面会停一下）。新的那条采样率、声道可能不一样：
                        // 旧的声音输出关掉，时钟先跟着主机时间接着走；新的声音来了按它重开输出，从时钟那一刻接上（早的裁掉）
                        self.release_audio();
                        self.eof = false;
                        self.past_end = 0;
                        self.audio_failed = false;
                        self.drain_since = None;
                        self.silent_audio_end = MediaTime::MIN;
                        self.shared.clock.start_host(at, now, self.playing && !self.preroll);
                    }
                    // 放不了那条（没有解码器）：接着放原来的
                    Err(e) => tracing::warn!("换不了声音轨：{e}"),
                }
            }
        }
        Ok(())
    }

    fn set_playing(&mut self, playing: bool) {
        if playing == self.playing {
            return;
        }
        self.playing = playing;
        let now = host_now();
        if playing {
            // 画面和声音备好了马上走，没备好先预卷（`step` 里备好了再走）
            if self.ready() {
                self.start_clock(now);
            } else {
                self.begin_preroll();
            }
            self.last_position = None;
        } else {
            self.preroll = false;
            self.shared.clock.pause(now);
            if let Some(a) = &self.audio {
                a.shared.set_playing(false);
            }
            // 停下以后画面元素不再连续出帧：叫它按停下的时刻再画一次（窗口刚好没出帧的时候停下，画面也会落到最后该显示的那帧）
            self.shared.request_redraw();
            (self.notify)(Event::Position(self.bounds.clamp(self.shared.clock.time_at(now))));
        }
        if !self.ended { (self.notify)(Event::Playing(playing)); }
        self.report_buffer();
    }

    fn begin_preroll(&mut self) {
        self.preroll = true;
        self.preroll_since = Instant::now();
    }

    /// 新位置的画面、声音都备好了：画面有了第一帧，声音缓冲了一点（读完了也算；声音等太久了不等）
    fn ready(&self) -> bool {
        if self.eof || self.full() {
            return true;
        }
        if let Some(buffer) = &self.buffer { return self.stream_ready(buffer); }
        // 画面有了：排着的有，或者渲染线程已经取走显示了（跳转时清空队列会把"显示过的"也清掉）
        let video = !self.info.has_video() || self.shared.video.len() > 0 || self.shared.video.presented().is_some();
        let audio = !self.info.has_audio()
            || self.audio_failed
            || self.audio.as_ref().is_some_and(|a| a.buffered_secs() >= PREROLL_AUDIO)
            || (self.preroll && self.preroll_since.elapsed() >= PREROLL_WAIT);
        video && audio
    }

    fn release_audio(&mut self) {
        if let Some(old) = self.audio.take() {
            self.next_output_frame = old.shared.ring.written_frames();
        }
    }

    /// 时钟和声音开始走（从停着的地方）
    fn start_clock(&mut self, now: HostTime) {
        // 跳过音轨末尾时旧设备再也不会报告新样本。先用主机时钟，若又收到声音，
        // push_audio 会按此刻重新打开输出（也适用于中间有一段无声的源）。
        if self.audio.as_ref().is_some_and(|a| a.buffered_secs() == 0.0) {
            self.release_audio();
        }
        match &mut self.audio {
            Some(a) => {
                // 从声音线程下一帧要读的地方接着：它在媒体里的时间按原来的对应算
                let frame = a.read_frame();
                let at = a.media_at(frame, self.rate);
                a.base_media = at;
                a.base_frame = frame;
                self.shared.clock.start_audio(at, frame, a.shared.sample_rate, true);
                a.shared.set_playing(true);
            }
            None => {
                let at = self.shared.clock.time_at(now);
                self.shared.clock.start_host(at, now, true);
            }
        }
    }

    /// 跳到 `to`：媒体源从关键帧开始给，清掉排着的画面和声音，时钟从新位置开始
    fn seek(&mut self, to: MediaTime, exact: bool) -> Result<(), MediaError> {
        let to = self.bounds.clamp(to);
        let to = if (self.info.stream.is_some() || self.info.is_live) && let Some(range) = self.info.seekable.as_ref().and_then(|r| r.first()) {
            to.clamp(range.start.into(), range.end.into())
        } else { to };
        let start = self.source.seek(to)?;
        self.reset_buffer();
        // 快速跳转选到段首之前的关键帧时，从它解码，显示从段首开始。
        let position = if exact { to } else { self.bounds.clamp(start) };
        let exact = exact || start < self.bounds.start;
        self.shared.video.clear();
        self.video_end = MediaTime::MIN;
        self.drain_since = None;
        self.silent_audio_end = MediaTime::MIN;
        self.eof = false;
        self.past_end = 0;
        self.ended = false;
        self.resync = false;
        self.exact_target = exact.then_some(position);
        if exact {
            self.source.discard_video_before(position);
        }
        self.restart_outputs(position);
        Ok(())
    }

    /// 精确跳到后面不远的地方：媒体源接着往后读（见 `MediaSource::can_continue_to`），排着的画面只留目标以后的
    fn continue_to(&mut self, to: MediaTime) {
        self.shared.video.keep_from(to);
        self.ended = false;
        self.resync = false;
        self.exact_target = Some(to);
        self.past_end = 0;
        self.source.discard_video_before(to);
        self.restart_outputs(to);
    }

    /// 跳转以后：声音缓冲清空、从 `position` 接着写，时钟停在 `position`；在放的话预卷，备好了再走
    fn restart_outputs(&mut self, position: MediaTime) {
        let now = host_now();
        match &mut self.audio {
            Some(a) => {
                let base_frame = a.shared.ring.discard();
                a.backlog.clear();
                a.stretcher = (self.rate != 1.0).then(|| Stretcher::new(self.rate, a.shared.sample_rate, 2));
                a.next_time = position;
                a.base_media = position;
                a.base_frame = base_frame;
                // 先停着：新位置的声音缓冲好、画面解出来以后再走（预卷）
                a.shared.set_playing(false);
                self.shared.clock.start_audio(position, base_frame, a.shared.sample_rate, false);
            }
            None => self.shared.clock.start_host(position, now, false),
        }
        if self.playing {
            self.begin_preroll();
        }
        self.shared.request_redraw();
    }

    /// 暂停时前后走 `n` 帧
    fn step_frames(&mut self, n: i32) -> Result<(), MediaError> {
        if n == 0 || !self.info.has_video() {
            return Ok(());
        }
        self.set_playing(false);
        let now = host_now();
        let current = self.shared.video.presented().unwrap_or_else(|| self.shared.clock.time_at(now));
        if n > 0 {
            let mut at = current;
            for _ in 0..n {
                // 往后的帧可能还没读到：读到有为止（最多读一会儿）
                let mut tries = 0;
                while self.shared.video.first_after(at).is_none() && !self.eof && tries < 64 {
                    if !self.fill()? { break; }
                    tries += 1;
                }
                match self.shared.video.first_after(at) {
                    Some(t) => at = t,
                    None => break,
                }
            }
            self.shared.clock.start_host(self.bounds.clamp(at), now, false);
            // 声音还停在原来的地方：再播放时从这里重新对齐
            self.resync = true;
            self.shared.request_redraw();
        } else {
            let frame = self.info.frame_rate.filter(|r| *r > 0.0).map_or(MediaTime::from_millis(40), |r| MediaTime::from_secs_f64(1.0 / r));
            let to = (current - MediaTime::from_nanos(frame.as_nanos().saturating_mul(-i64::from(n))) + MediaTime::from_nanos(frame.as_nanos() / 2)).max(MediaTime::ZERO);
            self.seek(to, true)?;
        }
        (self.notify)(Event::Position(self.bounds.clamp(self.shared.clock.time_at(now))));
        Ok(())
    }
}

/// 交错的多声道换成立体声：单声道复制到两边；三声道以上按 L、R、C、LFE、Ls、Rs 的顺序混成两个声道
fn to_stereo<'a>(samples: &'a [f32], channels: usize, scratch: &'a mut Vec<f32>) -> &'a [f32] {
    if channels == 2 { return samples; }
    scratch.clear();
    scratch.reserve(samples.len() / channels * 2);
    if channels == 1 {
        scratch.extend(samples.iter().flat_map(|&s| [s, s]));
    } else {
        let norm = 1.0 / (1.0 + 0.707 + if channels > 4 { 0.707 } else { 0.0 });
        for f in samples.chunks_exact(channels) {
            let c = f[2] * 0.707;
            let (ls, rs) = (f.get(4).copied().unwrap_or(0.0) * 0.707, f.get(5).copied().unwrap_or(0.0) * 0.707);
            scratch.extend_from_slice(&[(f[0] + c + ls) * norm, (f[1] + c + rs) * norm]);
        }
    }
    scratch
}
