//! 画面帧队列：引擎解出来的帧按显示时间排好放进来，渲染线程按时钟取到点的那一帧

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, PoisonError};

use crate::statistics::Counters;

use crate::frame::VideoFrame;
use crate::time::MediaTime;

pub(crate) struct VideoQueue {
    frames: Mutex<Frames>,
    counters: Arc<Counters>,
}

/// 待显示帧和最近显示帧属于同一条时间线，跳转时一起作废。
#[derive(Default)]
struct Frames {
    queued: VecDeque<VideoFrame>,
    latest: Option<VideoFrame>,
}

impl VideoQueue {
    pub(crate) fn new(counters: Arc<Counters>) -> Self {
        Self { counters, frames: Mutex::default() }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Frames> {
        self.frames.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// 放一帧（按显示时间插到对的位置：有 B 帧时解码顺序和显示顺序不一样）
    pub(crate) fn push(&self, frame: VideoFrame) {
        let q = &mut self.lock().queued;
        let at = q.partition_point(|f| f.time() <= frame.time());
        q.insert(at, frame);
    }

    pub(crate) fn len(&self) -> usize {
        self.lock().queued.len()
    }

    /// 清空（跳转）
    pub(crate) fn clear(&self) {
        let mut frames = self.lock();
        frames.queued.clear();
        frames.latest = None;
    }

    /// 渲染线程：`now` 时该显示的帧。比它早的扔掉，只交出最后一个不晚于 `now` 的；还没到点、已经交过的不交
    pub(crate) fn take_due(&self, now: MediaTime) -> Option<VideoFrame> {
        let mut frames = self.lock();
        let Frames { queued: q, latest } = &mut *frames;
        let before = q.len();
        let mut due = None;
        while q.front().is_some_and(|f| f.time() <= now) {
            due = q.pop_front();
        }
        let frame = due?;
        // 迟到的帧（比已经显示的还早，解码慢了的 B 帧）不倒回去显示
        let late = latest.as_ref().is_some_and(|last| frame.time() < last.time());
        self.counters.drop_frames(before - q.len() - usize::from(!late));
        if late {
            return None;
        }
        *latest = Some(frame.clone());
        Some(frame)
    }

    /// 统计只读取当前帧的色彩，不复制像素或纹理引用。
    pub(crate) fn color(&self) -> Option<crate::ColorInfo> {
        self.lock().latest.as_ref().map(|f| f.color().resolved(f.size()[1]))
    }

    /// 最近交给渲染线程的那一帧（刚挂上、手里还没有帧的画面元素先显示它）
    pub(crate) fn latest(&self) -> Option<VideoFrame> {
        self.lock().latest.clone()
    }

    /// 没人取（画面元素没显示出来）时引擎自己扔掉过时的帧，免得队列满了引擎停下、声音跟着断：
    /// 比 `before` 早的都扔掉，只留最后一个
    pub(crate) fn drop_stale(&self, before: MediaTime) {
        let q = &mut self.lock().queued;
        let len = q.len();
        while q.len() > 1 && q.get(1).is_some_and(|f| f.time() <= before) {
            q.pop_front();
        }
        self.counters.drop_frames(len - q.len());
    }

    /// 接着往后读的精确跳转：扔掉结束得不晚于 `time` 的帧，"显示过的"也重新算（排着的都在目标以后）
    pub(crate) fn keep_from(&self, time: MediaTime) {
        let mut frames = self.lock();
        frames.queued.retain(|f| f.time() + f.duration().max(MediaTime::from_nanos(1)) > time);
        frames.latest = None;
    }

    /// 最近交给渲染线程的帧的时间
    pub(crate) fn presented(&self) -> Option<MediaTime> {
        self.lock().latest.as_ref().map(VideoFrame::time)
    }

    /// 时间在 `after` 之后的第一帧的时间（逐帧往前走）
    pub(crate) fn first_after(&self, after: MediaTime) -> Option<MediaTime> {
        self.lock().queued.iter().map(VideoFrame::time).find(|&t| t > after)
    }
}
