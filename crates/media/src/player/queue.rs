//! 主线程维护播放顺序，解码线程只负责当前条目。每次入列都有独立身份，允许相同输入重复出现。

mod order;
pub(super) use order::Queue;
use std::rc::Rc;
use std::time::Duration;

use super::{Command, PlaybackState, Player};
use crate::engine::{Engine, Prepared};
use crate::{MediaInput, NowPlaying};

/// 播完当前条目时如何继续。随机顺序独立设置，见 [`Player::set_shuffle`]。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum RepeatMode {
    /// 顺序前进，最后一项播完后停下
    #[default]
    Off,
    /// 重播当前条目或播放范围。手动切换仍然有效
    One,
    /// 整个队列循环，手动切换也可以跨过首尾
    All,
}

/// 可重复打开的队列条目。普通路径、字节和 [`MediaInput`] 可以直接传给 [`Player::set_queue`]。
#[derive(Clone, Debug)]
pub struct QueueItem {
    /// 打开方式，内存字节和自定义工厂由各次打开共享
    pub input: MediaInput,
    /// 当前项的系统媒体信息。未指定时使用 [`Player::set_now_playing`] 的设置
    pub now_playing: Option<NowPlaying>,
}

impl QueueItem {
    /// 创建条目，不读文件或发起网络请求
    pub fn new(input: impl Into<MediaInput>) -> Self {
        Self { input: input.into(), now_playing: None }
    }

    /// 列表标题。先用媒体标题，再用本地文件名，其他输入用序号，避免把带鉴权参数的地址显示出来
    pub fn label(&self, index: usize) -> String {
        if let Some(title) = self.now_playing.as_ref().and_then(|info| info.title.as_ref()).filter(|s| !s.trim().is_empty()) {
            return title.clone();
        }
        if let MediaInput::File(path) = &self.input && let Some(name) = path.file_stem() {
            return name.to_string_lossy().into_owned();
        }
        format!("第 {} 项", index.saturating_add(1))
    }

    /// 为本项启用系统媒体控制并指定显示信息
    pub fn now_playing(mut self, info: NowPlaying) -> Self {
        self.now_playing = Some(info);
        self
    }
}

impl<T: Into<MediaInput>> From<T> for QueueItem {
    fn from(input: T) -> Self { Self::new(input) }
}

pub(super) struct Preload {
    item: Rc<QueueItem>,
    engine: Prepared,
}

impl Player {
    /// 替换整个队列并打开播放顺序中的第一项。是否马上播放由 [`Self::set_autoplay`] 决定。空队列相当于关闭。
    ///
    /// ```no_run
    /// # use aureole_media::{Player, RepeatMode};
    /// let player = Player::new();
    /// player.set_queue(["part-1.mp4", "part-2.mp4"]);
    /// player.set_repeat_mode(RepeatMode::All);
    /// player.play();
    /// ```
    pub fn set_queue(&self, items: impl IntoIterator<Item = impl Into<QueueItem>>) {
        let items = items.into_iter().map(|item| Rc::new(item.into())).collect();
        reactive::batch(|| {
            self.inner.queue.borrow_mut().replace(items);
            self.inner.queue_changed.set(());
            self.start_current(true);
        });
    }

    /// 队列长度。普通 [`Self::open`] 打开的是单项队列
    pub fn queue_len(&self) -> usize { self.read_queue(|q| q.items.len()) }

    /// 按原列表下标读取条目，重复读取只复制共享句柄
    pub fn queue_item(&self, index: usize) -> Option<Rc<QueueItem>> { self.read_queue(|q| q.items.get(index).cloned()) }

    /// 当前项在原列表里的下标，从零开始。空队列返回空值
    pub fn queue_index(&self) -> Option<usize> { self.read_queue(Queue::index) }

    /// 选中指定项，保留播放或暂停意图。越界或已经选中返回 false
    pub fn set_queue_index(&self, index: usize) -> bool { self.edit_queue(|q| q.select(index)) }

    /// 追加到列表尾部，返回下标。向空队列添加第一项时自动打开
    pub fn enqueue(&self, item: impl Into<QueueItem>) -> usize {
        let index = self.inner.queue.borrow().items.len();
        self.insert_queue_item(index, item);
        index
    }

    /// 在指定下标插入。允许插到末尾，越界返回 false
    pub fn insert_queue_item(&self, index: usize, item: impl Into<QueueItem>) -> bool {
        let item = item.into();
        self.edit_queue(|q| q.insert(index, item))
    }

    /// 移除条目。移除当前项时优先接着放下一项，没有下一项时退到上一项，删空时关闭
    pub fn remove_queue_item(&self, index: usize) -> bool { self.edit_queue(|q| q.remove(index)) }

    /// 移到新的列表下标。当前播放和随机顺序保持不变
    pub fn move_queue_item(&self, from: usize, to: usize) -> bool { self.edit_queue(|q| q.move_item(from, to)) }

    /// 手动前进是否有可切换的条目
    pub fn has_next(&self) -> bool { self.read_queue(|q| q.adjacent(true).is_some()) }

    /// 手动后退是否有可切换的条目
    pub fn has_previous(&self) -> bool { self.read_queue(|q| q.adjacent(false).is_some()) }

    /// 下一项。没有下一项时返回 false，暂停时切换后仍暂停
    pub fn next(&self) -> bool { self.edit_queue(|q| q.advance(true)) }

    /// 上一项。随机播放时沿当前排列回退
    pub fn previous(&self) -> bool { self.edit_queue(|q| q.advance(false)) }

    /// 播完后是否循环当前项或整个队列
    pub fn repeat_mode(&self) -> RepeatMode { self.read_queue(|q| q.repeat) }

    /// 设置循环模式。换队列时保留
    pub fn set_repeat_mode(&self, mode: RepeatMode) {
        self.edit_queue(|q| {
            if q.repeat == mode { return false; }
            q.repeat = mode;
            true
        });
    }

    /// 是否按随机顺序播放
    pub fn is_shuffled(&self) -> bool { self.read_queue(Queue::shuffled) }

    /// 开启时保留当前项并打乱其余条目，每轮各播一次。关闭后从当前位置按列表顺序播放
    pub fn set_shuffle(&self, enabled: bool) {
        self.edit_queue(|q| {
            if q.shuffled() == enabled { return false; }
            q.shuffle(enabled);
            true
        });
    }

    /// 剩余多少播放时间时在后台打开下一项。默认 5 秒，零关闭。当前项直播或时长未知时不预加载
    pub fn set_preload(&self, ahead: Duration) {
        self.inner.preload_ahead.set(ahead);
        self.update_preload();
    }

    fn read_queue<R>(&self, read: impl FnOnce(&Queue) -> R) -> R {
        self.inner.queue_changed.get();
        read(&self.inner.queue.borrow())
    }

    /// 先完成列表变更，再一次发布当前项、播放状态和导航能力。没有换项时保留时钟和解码管线。
    fn edit_queue(&self, edit: impl FnOnce(&mut Queue) -> bool) -> bool {
        let inner = &self.inner;
        let mut queue = inner.queue.borrow_mut();
        let before = queue.current().cloned();
        let looping = queue.loop_current();
        if !edit(&mut queue) { return false; }
        let changed = match (&before, queue.current()) {
            (Some(a), Some(b)) => !Rc::ptr_eq(a, b),
            (None, None) => false,
            _ => true,
        };
        let loop_current = queue.loop_current();
        drop(queue);
        reactive::batch(|| {
            inner.queue_changed.set(());
            if changed {
                self.start_current(before.is_none());
            } else {
                if looping != loop_current { self.send(Command::Looping(loop_current)); }
                self.update_preload();
                self.refresh_now_playing();
            }
        });
        true
    }

    pub(super) fn rewind_queue(&self) -> bool { self.edit_queue(Queue::rewind) }

    pub(super) fn take_preload(&self, item: &Rc<QueueItem>) -> Option<Prepared> {
        self.inner.preload.take().filter(|p| Rc::ptr_eq(&p.item, item)).map(|p| p.engine)
    }

    /// 使用引擎已经投递的位置与缓冲事件，不额外启动计时器。
    fn should_preload(&self) -> bool {
        let inner = &self.inner;
        let ahead = inner.preload_ahead.get();
        if ahead.is_zero() || !inner.want_play.get() || inner.state.get_untracked() != PlaybackState::Playing
            || inner.buffering.get_untracked() || inner.seeking.get_untracked()
        {
            return false;
        }
        inner.info.with_untracked(|info| {
            let Some(info) = info.as_ref().filter(|i| !i.is_live) else { return false };
            let end = super::Bounds::new(inner.range.get(), info.duration).end;
            if end == crate::MediaTime::MAX { return false; }
            let remaining = end.to_duration().saturating_sub(inner.position.get_untracked());
            remaining.div_f64(inner.rate.get_untracked()) <= ahead
        })
    }

    pub(super) fn update_preload(&self) {
        let inner = &self.inner;
        let queue = inner.queue.borrow();
        let target = queue.adjacent(true).filter(|_| !queue.loop_current() && self.should_preload());
        let mut slot = inner.preload.borrow_mut();
        if let Some(item) = target {
            if slot.as_ref().is_some_and(|p| Rc::ptr_eq(&p.item, item)) { return; }
            *slot = None;
            if let Ok(engine) = Engine::prepare(item.input.clone()) {
                *slot = Some(Preload { item: item.clone(), engine });
            }
        } else {
            *slot = None;
        }
    }
}
