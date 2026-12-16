//! 播放句柄：主线程上用。发命令给引擎线程，引擎的状态变化投回主线程、写进信号（界面跟着变）。
//!
//! 一个句柄最多一个活跃会话和一个预加载源。换文件时旧线程停下、整份共享状态换新的，旧线程晚到的消息按"第几次打开"认出来扔掉。
//! 音量、静音、倍速、循环、"正在播放"的信息跟着句柄走，换文件不变。

mod output;
mod queue;
mod remote;
mod subtitles;
pub use output::VideoOutput;
pub use queue::{QueueItem, RepeatMode};

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::fmt;
use std::ops::Range;
use std::rc::{Rc, Weak};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use aureole_core::main_thread_sender;
use reactive::{Signal, signal};

use crate::engine::audio::Levels;
use crate::engine::session::{Command, Event};
use crate::engine::{Activation, Bounds, Engine, Redraw, Shared};
use crate::error::MediaError;
use crate::io::MediaInput;
use crate::info::Chapter;
use crate::source::{AudioTrack, SourceInfo};
use crate::system::{NowPlaying, SystemSession};
use crate::time::MediaTime;

/// 播放到哪一步了
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum PlaybackState {
    /// 还没打开东西（或者关掉了）
    #[default]
    Empty,
    /// 正在打开（读文件头、找解码器）
    Opening,
    /// 打开了，停着
    Paused,
    /// 正在放
    Playing,
    /// 放完了（不循环时）。再播放从头开始
    Ended,
    /// 出错了，原因见 [`Player::error`]
    Failed,
}

/// 倍速的范围
const RATE_RANGE: (f64, f64) = (0.25, 4.0);

/// 画面元素拿当前这一份共享状态的地方（换文件时换掉）
pub(crate) type Current = Arc<Mutex<Option<Arc<Shared>>>>;

/// 播放句柄：打开、播放、暂停、跳转、逐帧、倍速、音量、循环、只放一段。复制出来的是同一个播放器。
///
/// 状态都是信号（[`state`](Self::state)、[`position`](Self::position)……），在界面里读就会跟着更新。
/// 句柄的信号和播放任务都属于创建它的作用域。作用域释放时停止播放并取消预加载。
/// 跨页面使用的播放器应在共同的上层作用域或应用启动时创建。
///
/// ```no_run
/// # use aureole_media::*;
/// let player = Player::new();
/// player.open("movie.mp4");
/// player.play();
/// ```
#[derive(Clone)]
pub struct Player {
    inner: Rc<Inner>,
}

struct Inner {
    id: u64,
    /// 第几次打开：引擎的消息带着它，对不上的（换文件以前的）扔掉
    generation: Cell<u64>,
    engine: RefCell<Option<Engine>>,
    current: Current,
    levels: Arc<Levels>,
    redraw: Arc<Redraw>,
    state: Signal<PlaybackState>,
    position: Signal<Duration>,
    info: Signal<Option<SourceInfo>>,
    error: Signal<Option<MediaError>>,
    seeking: Signal<bool>,
    buffering: Signal<bool>,
    buffered: Signal<Vec<Range<Duration>>>,
    streaming: Cell<bool>,
    volume: Signal<f32>,
    muted: Signal<bool>,
    rate: Signal<f64>,
    queue: RefCell<queue::Queue>,
    queue_changed: Signal<()>,
    preload: RefCell<Option<queue::Preload>>,
    preload_ahead: Cell<Duration>,
    range: Cell<Option<(MediaTime, MediaTime)>>,
    autoplay: Cell<bool>,
    /// 独立于异步的 Playing 回执，连续切换和打开中暂停都以最后一次用户意图为准
    want_play: Cell<bool>,
    /// 发出去、引擎还没报"跳完"的跳转数：这期间到的位置是跳转以前发出的旧位置，不用（不然进度条会先退回去再跳过来）
    seeks_in_flight: Cell<u32>,
    /// 拖进度条：上一次拖动的跳转还没落地时，最新的位置先记在这里，落地以后再跳过去
    scrub_next: Cell<Option<Duration>>,
    /// 拖动最后一次真的跳过去的位置：松手时就在这里的话不用再跳
    scrub_last: Cell<Option<Duration>>,
    outputs: output::Outputs,
    device: Signal<Option<crate::AudioDevice>>,
    system: RefCell<SystemSession>,
    now_playing: RefCell<Option<NowPlaying>>,
    subtitles: subtitles::Subtitles,
}

/// `at` 在第几章：开始得不晚于它的最后一章
pub(crate) fn chapter_at(chapters: &[Chapter], at: Duration) -> Option<usize> {
    chapters.partition_point(|c| c.start <= at).checked_sub(1)
}

thread_local! {
    /// 主线程上活着的播放句柄：引擎的消息投回来时按编号找
    static PLAYERS: RefCell<HashMap<u64, Weak<Inner>>> = RefCell::new(HashMap::new());
}

impl Default for Player {
    fn default() -> Self {
        Self::new()
    }
}

impl Player {
    /// 空的播放器
    pub fn new() -> Self {
        let system = SystemSession::new();
        let inner = Rc::new(Inner {
            id: system.id(),
            generation: Cell::new(0),
            engine: RefCell::new(None),
            current: Arc::new(Mutex::new(None)),
            levels: Arc::new(Levels::new()),
            redraw: Arc::new(Redraw::default()),
            state: signal(PlaybackState::Empty),
            position: signal(Duration::ZERO),
            info: signal(None),
            error: signal(None),
            seeking: signal(false),
            buffering: signal(false),
            buffered: signal(Vec::new()),
            streaming: Cell::new(false),
            volume: signal(1.0),
            muted: signal(false),
            rate: signal(1.0),
            queue: RefCell::default(),
            queue_changed: signal(()),
            preload: RefCell::default(),
            preload_ahead: Cell::new(Duration::from_secs(5)),
            range: Cell::new(None),
            autoplay: Cell::new(false),
            want_play: Cell::new(false),
            seeks_in_flight: Cell::new(0),
            scrub_next: Cell::new(None),
            scrub_last: Cell::new(None),
            outputs: output::Outputs::new(),
            device: signal(None),
            system: RefCell::new(system),
            now_playing: RefCell::new(None),
            subtitles: subtitles::Subtitles::new(),
        });
        PLAYERS.with_borrow_mut(|p| p.insert(inner.id, Rc::downgrade(&inner)));
        if reactive::Scope::current().is_some() {
            let owner = Rc::downgrade(&inner);
            reactive::on_cleanup(move || {
                if let Some(inner) = owner.upgrade() {
                    // 外部任务或系统回调可能还持有播放器。信号销毁前注销投递端，并解除回调对句柄的引用。
                    PLAYERS.with_borrow_mut(|players| players.remove(&inner.id));
                    inner.now_playing.take();
                    Player { inner }.close();
                }
            });
        }
        Self { inner }
    }

    /// 打开本地或网络文件、内存里的数据或者应用自己的媒体源（见 [`MediaInput`]）。换掉正在放的；打开以后停在开头，
    /// 开了自动播放（[`set_autoplay`](Self::set_autoplay)）或者打开过程中调了 [`play`](Self::play) 就接着放
    pub fn open(&self, input: impl Into<MediaInput>) {
        self.set_queue([QueueItem::new(input)]);
    }

    /// 关掉并清空队列，取消预加载，回到 [`PlaybackState::Empty`]
    pub fn close(&self) {
        self.set_queue(std::iter::empty::<QueueItem>());
    }

    /// 普通打开、手动切换、自动连播共用这一条路径。调用者在 batch 内更新队列。
    fn start_current(&self, replace: bool) {
        let inner = &self.inner;
        let item = inner.queue.borrow().current().cloned();
        let keep_output = !replace && item.is_some();
        let generation = inner.generation.get().wrapping_add(1);
        inner.generation.set(generation);
        self.stop_engine(keep_output);
        inner.info.set(None);
        inner.error.set(None);
        inner.seeking.set(false);
        inner.position.set(Duration::ZERO);
        inner.redraw.request();
        let Some(item) = item else {
            inner.preload.take();
            inner.want_play.set(false);
            inner.state.set(PlaybackState::Empty);
            return;
        };
        if replace { inner.want_play.set(inner.autoplay.get()); }
        let prepared = self.take_preload(&item).map_or_else(|| Engine::prepare(item.input.clone()), Ok);
        let prepared = match prepared {
            Ok(p) => p,
            Err(error) => return self.handle(Event::Failed(error)),
        };
        let shared = Arc::new(Shared::new(inner.levels.clone(), inner.redraw.clone()));
        *inner.current.lock().unwrap_or_else(PoisonError::into_inner) = Some(shared.clone());
        let (id, sender) = (inner.id, main_thread_sender());
        let notify = Arc::new(move |event: Event| {
            sender.send(move || deliver(id, generation, event));
        });
        #[cfg(feature = "network")]
        let remote = matches!(&item.input, MediaInput::Network(_));
        #[cfg(not(feature = "network"))]
        let remote = false;
        inner.streaming.set(remote);
        inner.buffering.set_if_changed(remote);
        *inner.engine.borrow_mut() = Some(prepared.start(Activation {
            shared,
            open_output: Box::new(crate::platform::open_audio_output),
            notify,
            rate: inner.rate.get_untracked(),
            looping: inner.queue.borrow().loop_current(),
            device: inner.device.get_untracked(),
        }));
        inner.state.set(PlaybackState::Opening);
        self.refresh_now_playing();
    }

    fn stop_engine(&self, keep_output: bool) {
        let inner = &self.inner;
        if !keep_output {
            inner.device.set_if_changed(None);
            inner.system.borrow().release();
        }
        inner.outputs.switch_item(keep_output);
        inner.streaming.set(false);
        inner.buffering.set_if_changed(false);
        inner.buffered.set_if_changed(Vec::new());
        inner.range.set(None);
        inner.subtitles.clear();
        inner.seeks_in_flight.set(0);
        self.forget_scrub();
        *inner.current.lock().unwrap_or_else(PoisonError::into_inner) = None;
        inner.engine.borrow_mut().take();
        inner.system.borrow_mut().set_playing(false, false);
    }

    fn send(&self, cmd: Command) {
        if let Some(engine) = &*self.inner.engine.borrow() {
            engine.send(cmd);
        }
    }

    fn send_seek(&self, to: MediaTime, exact: bool) {
        if self.inner.engine.borrow().is_some() {
            self.inner.preload.take();
            self.inner.seeks_in_flight.set(self.inner.seeks_in_flight.get() + 1);
            // 发出去就算在跳（引擎报"开始跳"之前问 is_seeking 也是真的）
            self.inner.seeking.set(true);
            self.send(Command::Seek { to, exact });
        }
    }

    /// 播放。队列播完后从第一项开始，当前项打开失败时重试
    pub fn play(&self) {
        let inner = &self.inner;
        let state = inner.state.get_untracked();
        if state == PlaybackState::Empty { return; }
        inner.want_play.set(true);
        match state {
            PlaybackState::Empty | PlaybackState::Opening => {}
            PlaybackState::Failed => reactive::batch(|| self.start_current(false)),
            PlaybackState::Ended => {
                if self.rewind_queue() { return; }
                let start = self.bounds().start;
                self.send_seek(start, true);
                inner.position.set(start.max(MediaTime::ZERO).to_duration());
                self.send(Command::Play);
            }
            PlaybackState::Paused | PlaybackState::Playing => self.send(Command::Play),
        }
    }

    /// 暂停。打开过程中也可以取消自动播放
    pub fn pause(&self) {
        self.inner.want_play.set(false);
        self.inner.preload.take();
        self.send(Command::Pause);
    }

    /// 在放就暂停，停着就播放
    pub fn toggle(&self) {
        if self.inner.want_play.get() { self.pause(); } else { self.play(); }
    }

    /// 精确跳到 `to`（从前面的关键帧解到那一刻，画面准）
    pub fn seek(&self, to: Duration) {
        self.forget_scrub();
        self.seek_to(to, true);
    }

    /// 跳到不晚于 `to` 的关键帧（快，但画面是关键帧那一刻的，关键帧隔得远的视频会差好几秒）
    pub fn seek_keyframe(&self, to: Duration) {
        self.forget_scrub();
        self.seek_to(to, false);
    }

    /// 另外跳一次：拖进度条时记下、还没跳过去的位置作废（不然前面的跳转落地以后又被拉回拖动的地方）
    fn forget_scrub(&self) {
        self.inner.scrub_next.set(None);
        self.inner.scrub_last.set(None);
    }

    /// 拖进度条时精确跳转。本地解码正在跳转时只记下最新的位置，落地后再跳过去。
    /// 流式源可以直接撤销旧请求，优先准备最新位置。
    pub fn scrub(&self, to: Duration) {
        let to = self.bounds().clamp(to.into()).to_duration();
        let inner = &self.inner;
        if inner.seeks_in_flight.get() > 0 && !inner.streaming.get() {
            inner.scrub_next.set(Some(to));
            inner.position.set(to);
        } else {
            inner.scrub_last.set(Some(to));
            self.seek_to(to, true);
        }
    }

    /// 拖进度条松手时用：落在 `to`。和最后一次拖动的位置一样、已经在跳了时不再跳一次
    pub fn finish_scrub(&self, to: Duration) {
        let to = self.bounds().clamp(to.into()).to_duration();
        let inner = &self.inner;
        let pending = inner.scrub_next.take();
        let last = inner.scrub_last.take();
        let busy = inner.seeks_in_flight.get() > 0;
        // 最后一次跳的就是这里（正在跳或者已经落地）：不再跳一次
        if pending.is_none() && last == Some(to) {
            return;
        }
        if busy && !inner.streaming.get() {
            // 正在跳的那次落地以后接着跳到这里
            inner.scrub_next.set(Some(to));
            inner.position.set(to);
        } else {
            self.seek_to(to, true);
        }
    }

    fn seek_to(&self, to: Duration, exact: bool) {
        let inner = &self.inner;
        if matches!(inner.state.get_untracked(), PlaybackState::Empty | PlaybackState::Failed | PlaybackState::Opening) {
            return;
        }
        let to = self.bounds().clamp(to.into()).to_duration();
        let target = inner.info.with_untracked(|i| {
            let info = i.as_ref()?;
            match &info.seekable {
                Some(ranges) => ranges.iter().filter(|r| r.start < r.end)
                    .map(|r| to.clamp(r.start, r.end)).min_by_key(|t| t.abs_diff(to)),
                None => (!info.is_live).then_some(to),
            }
        });
        let Some(to) = target else { return };
        if inner.streaming.get() {
            inner.buffering.set_if_changed(true);
        }
        self.send_seek(to.into(), exact);
        inner.position.set(to);
        if inner.state.get_untracked() == PlaybackState::Ended {
            inner.state.set(PlaybackState::Paused);
        }
    }

    /// 暂停时前后走 `frames` 帧（正数往后，负数往前）；在放时先暂停
    pub fn step(&self, frames: i32) {
        if frames == 0 || !matches!(self.inner.state.get_untracked(), PlaybackState::Paused | PlaybackState::Playing | PlaybackState::Ended) {
            return;
        }
        self.pause();
        self.send(Command::Step(frames));
    }

    /// 倍速（0.25 到 4，变速不变调）
    pub fn set_rate(&self, rate: f64) {
        let rate = if rate.is_finite() { rate.clamp(RATE_RANGE.0, RATE_RANGE.1) } else { 1.0 };
        self.inner.rate.set(rate);
        self.send(Command::Rate(rate));
        self.update_preload();
        self.refresh_now_playing();
    }

    /// 音量（0 到 1）
    pub fn set_volume(&self, volume: f32) {
        let volume = if volume.is_finite() { volume.clamp(0.0, 1.0) } else { 1.0 };
        self.inner.levels.set_volume(volume);
        self.inner.volume.set(volume);
    }

    /// 静音（音量记着，取消静音时回来）
    pub fn set_muted(&self, muted: bool) {
        self.inner.levels.set_muted(muted);
        self.inner.muted.set(muted);
    }

    fn bounds(&self) -> Bounds {
        Bounds::new(self.inner.range.get(), self.inner.info.with_untracked(|i| i.as_ref().and_then(|info| info.duration)))
    }

    /// 只放这一段，跳转、拖动和逐帧也受约束。到段尾时按队列与循环模式继续。
    /// 与文件范围取交集，空区间或 `None` 恢复整段。换文件时重置。
    pub fn set_range(&self, range: Option<Range<Duration>>) {
        let range = range.filter(|r| r.start < r.end).map(|r| (MediaTime::from(r.start), MediaTime::from(r.end)));
        self.forget_scrub();
        self.inner.range.set(range);
        if self.inner.state.get_untracked() != PlaybackState::Opening {
            self.send(Command::Range(range));
        }
    }

    /// 以后调用 [`Self::open`]、[`Self::set_queue`] 或向空队列加入第一项时是否自动播放
    pub fn set_autoplay(&self, autoplay: bool) {
        self.inner.autoplay.set(autoplay);
    }

    /// 设置系统媒体信息和媒体键回调。没有单独设置的队列项沿用它。`None` 清除默认值。
    /// 同一时刻只有一个播放器占着：最近开始放的那个
    pub fn set_now_playing(&self, now_playing: Option<NowPlaying>) {
        *self.inner.now_playing.borrow_mut() = now_playing;
        self.sync_now_playing(self.inner.state.get_untracked() == PlaybackState::Playing);
    }

    /// 播放到哪一步了
    pub fn state(&self) -> PlaybackState {
        self.inner.state.get()
    }

    /// 是不是在放
    pub fn is_playing(&self) -> bool {
        self.state() == PlaybackState::Playing
    }

    /// 放到哪了（在放时大约每秒更新 30 次）
    pub fn position(&self) -> Duration {
        self.inner.position.get()
    }

    /// 总时长（打开以后才有；直播、算不出来的没有）
    pub fn duration(&self) -> Option<Duration> {
        self.with_info(|i| i.and_then(|i| i.duration))
    }

    /// 视图订阅元信息时只取需要的字段，避免每帧复制所有章节、音轨和字幕。
    pub(crate) fn with_info<R>(&self, read: impl FnOnce(Option<&SourceInfo>) -> R) -> R {
        self.inner.info.with(|i| read(i.as_ref()))
    }

    /// 打开的东西的信息：画面大小、帧率、有没有声音
    pub fn info(&self) -> Option<SourceInfo> {
        self.inner.info.get()
    }

    /// 按需采样当前播放会话。读取不订阅信号，不触发重绘，也不复制轨道列表。
    /// 计数跨暂停、跳转、清晰度切换保留，关闭后返回空快照。
    pub fn statistics(&self) -> crate::PlaybackStatistics {
        let current = self.inner.current.lock().unwrap_or_else(PoisonError::into_inner).clone();
        let Some(shared) = current else { return crate::PlaybackStatistics::default() };
        let (now, audio) = shared.clock.sample(crate::engine::clock::host_now());
        let mut stats = shared.counters.snapshot(now);
        stats.queued_frames = shared.video.len();
        stats.video_color = shared.video.color();
        if audio {
            stats.audio_video_drift = shared.video.presented().map(|time| time - now);
        }
        self.inner.info.with_untracked(|info| {
            if let Some(info) = info {
                stats.network_bandwidth = info.stream.as_ref().and_then(|s| s.bandwidth);
                stats.video_color = stats.video_color.or(info.video_color);
                stats.video_decoder = info.video_decoder;
                stats.audio_decoder = info.audio_decoder;
            }
        });
        stats
    }

    /// 出错的原因（[`PlaybackState::Failed`] 时）
    pub fn error(&self) -> Option<MediaError> {
        self.inner.error.get()
    }

    /// 正在跳转（精确跳转要从关键帧解过去，长的 GOP 可能要一会儿）
    pub fn is_seeking(&self) -> bool {
        self.inner.seeking.get()
    }

    /// 音量
    pub fn volume(&self) -> f32 {
        self.inner.volume.get()
    }

    /// 是否静音
    pub fn is_muted(&self) -> bool {
        self.inner.muted.get()
    }

    /// 倍速
    pub fn rate(&self) -> f64 {
        self.inner.rate.get()
    }

    /// 声音轨（多语言、带评论音轨的文件有好几条；只有一条时可能是空的）
    pub fn audio_tracks(&self) -> Vec<AudioTrack> {
        self.with_info(|i| i.map(|i| i.audio_tracks.clone()).unwrap_or_default())
    }

    /// 正在放第几条声音轨（[`audio_tracks`](Self::audio_tracks) 里的位置）
    pub fn audio_track(&self) -> Option<usize> {
        self.with_info(|i| i.and_then(|i| i.audio_track))
    }

    /// 换成第 `index` 条声音轨：从当前位置接着放新的那条（画面不停，声音断一下）。放不了那条时还放原来的
    pub fn set_audio_track(&self, index: usize) {
        self.send(Command::AudioTrack(index));
    }

    /// 章节（按开始时间排好；文件里没有时是空的）。跳到某一章用 [`seek`](Self::seek) 跳到它的开始
    pub fn chapters(&self) -> Vec<Chapter> {
        self.with_info(|i| i.map(|i| i.chapters.clone()).unwrap_or_default())
    }

    /// 现在在第几章（[`chapters`](Self::chapters) 里的位置；第一章开始之前、没有章节时是 `None`）。跟着播放位置更新
    pub fn chapter(&self) -> Option<usize> {
        let at = self.inner.position.get();
        self.with_info(|i| chapter_at(&i?.chapters, at))
    }

    /// 画面元素用：当前这一份共享状态、怎么叫元素重画
    pub(crate) fn screen(&self) -> (Current, Arc<Redraw>) {
        (self.inner.current.clone(), self.inner.redraw.clone())
    }

    /// 两个句柄是不是同一个播放器
    pub fn same(&self, other: &Player) -> bool {
        Rc::ptr_eq(&self.inner, &other.inner)
    }

    fn handle(&self, event: Event) {
        let inner = &self.inner;
        match event {
            Event::Opened { info, streaming } => {
                inner.streaming.set(streaming);
                inner.buffering.set_if_changed(streaming);
                self.connect_video_output(&info);
                inner.info.set(Some(info));
                inner.state.set(PlaybackState::Paused);
                self.refresh_now_playing();
                if let Some(range) = inner.range.get() {
                    self.send(Command::Range(Some(range)));
                }
                if inner.want_play.get() {
                    self.send(Command::Play);
                }
            }
            Event::Info(info) => { inner.info.set(Some(info)); self.refresh_now_playing(); }
            Event::Buffer(buffer) => {
                let waiting = buffer.waiting || inner.seeks_in_flight.get() > 0;
                if inner.buffering.set_if_changed(waiting) {
                    self.update_preload();
                    self.refresh_now_playing();
                }
                inner.buffered.set_if_changed(buffer.ranges);
            }
            Event::Device(device) => {
                inner.outputs.clear_audio_error();
                inner.device.set_if_changed(device);
            }
            Event::OutputError(error) => inner.outputs.fail(error),
            Event::Failed(error) => {
                inner.want_play.set(false);
                inner.preload.take();
                inner.buffering.set_if_changed(false);
                inner.buffered.set_if_changed(Vec::new());
                inner.outputs.reset();
                inner.seeks_in_flight.set(0);
                inner.scrub_next.set(None);
                inner.scrub_last.set(None);
                inner.error.set(Some(error));
                inner.state.set(PlaybackState::Failed);
                inner.seeking.set(false);
                self.set_system_playing(false);
            }
            Event::Playing(playing) => {
                inner.state.set(if playing { PlaybackState::Playing } else { PlaybackState::Paused });
                self.set_system_playing(playing);
                if playing { self.update_preload(); }
            }
            Event::Position(at) => {
                if inner.seeks_in_flight.get() == 0 {
                    inner.position.set(self.bounds().clamp(at).to_duration());
                    if inner.want_play.get() && inner.state.get_untracked() == PlaybackState::Playing {
                        self.update_preload();
                    }
                }
            }
            Event::Seeking(seeking) => {
                if !seeking {
                    inner.seeks_in_flight.set(inner.seeks_in_flight.get().saturating_sub(1));
                    // 拖动时记下的最新位置：这次落地了，接着跳过去
                    if inner.seeks_in_flight.get() == 0
                        && let Some(next) = inner.scrub_next.take()
                    {
                        if inner.scrub_last.get().is_some() {
                            inner.scrub_last.set(Some(next));
                        }
                        self.seek_to(next, true);
                    }
                }
                inner.seeking.set(seeking || inner.seeks_in_flight.get() > 0);
                if !seeking {
                    self.refresh_now_playing();
                }
            }
            Event::SubtitlesAdded => inner.subtitles.cues.update(|r| *r += 1),
            Event::Ended => {
                // 旧段尾到达主线程以前用户已经跳到了别处。引擎刚停下，跳转后沿用最新播放意图。
                if inner.seeks_in_flight.get() != 0 {
                    if inner.want_play.get() { self.send(Command::Play); }
                    else { inner.state.set(PlaybackState::Paused); self.set_system_playing(false); }
                    return;
                }
                if inner.want_play.get() {
                    if inner.queue.borrow().loop_current() {
                        self.send(Command::Play);
                        return;
                    }
                    if self.next() { return; }
                }
                inner.preload.take();
                inner.want_play.set(false);
                inner.state.set(PlaybackState::Ended);
                self.set_system_playing(false);
            }
        }
    }

    /// 播放状态变了：防休眠、"正在播放"
    fn set_system_playing(&self, playing: bool) {
        let has_video = self.inner.info.with_untracked(|i| i.as_ref().is_some_and(SourceInfo::has_video));
        self.inner.system.borrow_mut().set_playing(playing, has_video);
        self.sync_now_playing(playing);
    }
}

/// 系统要求停下（iOS 上来电打断、拔掉耳机）：所有在放的播放器暂停。在主线程上调
#[cfg_attr(not(target_os = "ios"), allow(dead_code))]
pub(crate) fn pause_all() {
    let players: Vec<Rc<Inner>> = PLAYERS.with_borrow(|p| p.values().filter_map(Weak::upgrade).collect());
    for inner in players {
        let player = Player { inner };
        if player.inner.want_play.get() {
            player.pause();
        }
    }
}

/// 引擎的消息到了主线程：找到句柄，是这一次打开的就处理
fn deliver(id: u64, generation: u64, event: Event) {
    let Some(inner) = PLAYERS.with_borrow(|p| p.get(&id).and_then(Weak::upgrade)) else { return };
    if inner.generation.get() != generation {
        return;
    }
    reactive::batch(|| Player { inner }.handle(event));
}

impl Drop for Inner {
    fn drop(&mut self) {
        let _ = PLAYERS.try_with(|p| p.borrow_mut().remove(&self.id));
    }
}

impl fmt::Debug for Player {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Player")
            .field("state", &self.inner.state.get_untracked())
            .field("position", &self.inner.position.get_untracked())
            .finish_non_exhaustive()
    }
}

impl Player {
    /// 正在等待网络首包、跳转落地或恢复播放。与播放意图独立，等待时可以暂停。
    pub fn is_buffering(&self) -> bool {
        self.inner.buffering.get()
    }

    /// 已缓存和已解码的时间范围。只报告能通过样本索引和时间戳确定的部分。
    pub fn buffered_ranges(&self) -> Vec<Range<Duration>> {
        self.inner.buffered.get()
    }

    /// 当前源可以跳转到的时间范围。直播源可以提供滑动窗口。
    pub fn seekable_ranges(&self) -> Vec<Range<Duration>> {
        self.with_info(|i| {
            let Some(info) = i else { return Vec::new() };
            if let Some(ranges) = &info.seekable { return ranges.clone(); }
            if info.is_live { return Vec::new(); }
            info.duration.filter(|d| !d.is_zero()).map(|d| Duration::ZERO..d).into_iter().collect()
        })
    }

    /// 当前清单的档位、带宽估计和直播位置。普通文件返回 `None`。
    pub fn stream_info(&self) -> Option<crate::StreamInfo> {
        self.with_info(|i| i?.stream.clone())
    }

    /// 按码率从低到高排列的档位。共享底层列表，适合在界面中读取。
    pub fn variants(&self) -> Arc<[crate::Variant]> {
        self.stream_info().map(|s| s.variants).unwrap_or_default()
    }

    /// 当前档位在 [`Self::variants`] 中的序号。
    pub fn current_quality(&self) -> Option<usize> {
        self.stream_info().map(|s| s.current)
    }

    /// 设置清晰度策略。没有分段清单或指定的档位不存在时返回错误。
    pub fn set_quality(&self, quality: crate::Quality) -> Result<(), MediaError> {
        self.inner.info.with_untracked(|info| {
            let stream = info.as_ref().and_then(|i| i.stream.as_ref()).ok_or_else(|| MediaError::invalid("当前源没有分段清单"))?;
            if matches!(quality, crate::Quality::Fixed(index) if index >= stream.variants.len()) {
                return Err(MediaError::invalid("指定的清晰度不存在"));
            }
            Ok::<(), MediaError>(())
        })?;
        self.send(Command::Quality(quality));
        Ok(())
    }

    /// 最新完整分段的末尾。回到直播时建议用 [`Self::go_live`]，避免跳进尚未下载的部分。
    pub fn live_edge(&self) -> Option<Duration> {
        self.with_info(|i| {
            let info = i.filter(|i| i.is_live)?;
            info.seekable.as_ref()?.last().map(|r| r.end)
        })
    }

    /// 回到直播的推荐起播点，保留播放或暂停状态。没有直播窗口时不操作。
    pub fn go_live(&self) {
        let target = self.inner.info.with_untracked(|i| {
            let info = i.as_ref().filter(|i| i.is_live)?;
            info.stream.as_ref().and_then(|s| s.live_target).or_else(|| info.seekable.as_ref()?.last().map(|r| r.end))
        });
        if let Some(at) = target { self.seek(at); }
    }

    /// 是否为直播。时长未知的点播仍返回 false。
    pub fn is_live(&self) -> bool {
        self.with_info(|i| i.is_some_and(|i| i.is_live))
    }
}
