//! 一个窗口的出帧节奏：平台给的帧时钟（[`FrameClock`]），加上空闲暂停和按时刻唤醒。
//!
//! - 时钟每帧在主线程上回调：运行时推进这个窗口的一帧，记下这一帧有没有做事、接下来要什么时候的帧；
//! - 连续 [`IDLE_FRAMES`] 帧什么都没做时暂停时钟（[`FramePacer::maybe_sleep`]）：暂停的时钟不再回调，
//!   也不再要事件循环为它醒来（截止时间是 `None`，等刷新的后台线程睡在条件变量上）；
//! - 窗口事件、到期的定时器、做完的任务、后台线程的消息让它恢复（[`FramePacer::wake_up`]），下一次刷新就出帧；
//! - **按时刻唤醒**：最后一帧说只要某个时刻的一帧（[`NextFrame::At`]，比如插入点下一次换亮灭）时，暂停着的时钟的
//!   截止时间就是那个时刻：事件循环睡到那时，[`FramePacer::dispatch`] 恢复时钟，下一次刷新出一帧；这一帧之后
//!   还是只要某个时刻的帧（或者什么都不要）时马上暂停，不再等 [`IDLE_FRAMES`] 帧。插入点闪烁每秒只醒两次。
//! - **窗口看不见**（被完全挡住，[`FramePacer::set_hidden`]）：时钟一直停着，不跟着显示器出帧。要帧时（在动、要某个时刻的帧、
//!   有事叫醒）最多每 [`HIDDEN_INTERVAL`] 一帧，到点由 [`FramePacer::dispatch`] 当场出，不靠平台的时钟（有的平台这时时钟也不走）；
//!   什么都不要时一直停着。动画按时间求值，隔得再久也落在此刻该在的位置。露出来时恢复时钟，调用方马上按此刻出一帧。
//!
//! 事件循环每轮结束时对每个窗口调用 [`FramePacer::dispatch`]，再按 [`next_wake`] 决定睡到什么时候：
//! 所有窗口的时钟都暂停、没有定时器、也没有要按时刻出的帧时一直睡，画面静止的应用不再被唤醒。各平台用的是哪种时钟见 `platform::frame`。

use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};
use std::time::{Duration, Instant};

use platform::{FrameClock, FrameTime, monotonic_time};

use aureole_core::host::{FrameReport, IDLE_FRAMES, clock};
use aureole_core::kinds::NextFrame;

/// 窗口看不见时最多隔这么久出一帧（[`FramePacer::set_hidden`]）：在动的界面、定时器和任务改的状态照样往前走
/// （动画结束的回调、无障碍的树最多晚这么久），主线程不再每次刷新都布局、绘制
pub(crate) const HIDDEN_INTERVAL: Duration = Duration::from_secs(1);

/// 一个窗口的帧时钟和空闲计数，见[模块说明](self)
pub(crate) struct FramePacer {
    /// 必须在窗口之前释放：关窗口时 [`FramePacer::stop`] 先把它放掉
    clock: Option<Box<dyn FrameClock>>,
    state: Rc<State>,
    /// 出一帧：时钟每帧调用，[`FramePacer::frame_now`] 也调用
    frame: Rc<RefCell<dyn FnMut(FrameTime)>>,
}

/// 帧回调和事件循环共用的状态
#[derive(Default)]
struct State {
    /// 连续几帧什么都没做
    idle: Cell<u32>,
    /// 最后一帧要的那个时刻的帧：时钟暂停着时事件循环睡到这时
    wake_at: Cell<Option<Instant>>,
    /// 这一阵是到点醒来的（不是事件叫醒的）
    timed: Cell<bool>,
    /// 到点醒来出的那一帧之后不要每帧了：马上暂停
    sleep_now: Cell<bool>,
    /// 上一帧预计上屏的时刻：帧的时间不往回走（不按时钟出的帧在两次刷新之间）
    last_target: Cell<Duration>,
    /// 窗口看不见，见 [`FramePacer::set_hidden`]
    hidden: Cell<bool>,
    /// 应用进入后台彻底挂起（iOS）：期间绝不恢复时钟、绝不出帧
    suspended: Cell<bool>,
    /// 最近一帧的时刻：看不见时下一帧离它至少 [`HIDDEN_INTERVAL`]
    last_frame: Cell<Option<Instant>>,
    /// 显式窗口帧率上限对应的最短帧间隔；`None` 表示不限
    cap_interval: Cell<Option<Duration>>,
    /// 输入唤醒后待出的第一帧：绝不因帧率上限跳过
    input_woke: Cell<bool>,
    /// 上一次实际执行的帧的目标时刻（用于帧率上限门控）
    last_emitted_target: Cell<Option<Duration>>,
}

impl State {
    /// 看不见时下一帧最早的时刻：上一帧之后 [`HIDDEN_INTERVAL`]（还没出过帧时是此刻）
    fn next_hidden_frame(&self) -> Instant {
        self.last_frame.get().map_or_else(Instant::now, |last| last + HIDDEN_INTERVAL)
    }
}

impl FramePacer {
    /// 开始出帧：之后每帧在主线程上调用 `frame`，它返回这一帧的结果（有没有做事、接下来要什么时候的帧）
    pub(crate) fn new(mut clock: Box<dyn FrameClock>, mut frame: impl FnMut(FrameTime) -> FrameReport + 'static) -> Self {
        let state = Rc::new(State::default());
        let s = state.clone();
        let run: Rc<RefCell<dyn FnMut(FrameTime)>> = Rc::new(RefCell::new(move |time: FrameTime| {
            let target = time.target.max(s.last_target.get());
            // 显式帧率上限门控：时钟本身没按上限降频（或屏幕刷新率不能整除上限）时按时间跳过多余回调；
            // 输入唤醒后的第一帧、到点唤醒的定时帧和隐藏态不跳过
            let force = s.input_woke.replace(false) || s.timed.get();
            if !force
                && !s.hidden.get()
                && let Some(gap) = s.cap_interval.get()
                && let Some(last) = s.last_emitted_target.get()
                && target.saturating_sub(last) < gap.mul_f64(0.95)
            {
                return;
            }
            s.last_target.set(target);
            s.last_emitted_target.set(Some(target));
            let report = frame(FrameTime { target, ..time });
            let frame_instant = time.target_instant();
            s.last_frame.set(Some(frame_instant));
            s.idle.set(if report.busy { 0 } else { s.idle.get().saturating_add(1) });
            if s.hidden.get() {
                // 看不见：还要帧时隔一会儿再出（要的时刻更晚时按它），不要时一直停着
                let later = s.next_hidden_frame();
                s.wake_at.set(match report.next {
                    NextFrame::At(at) => Some((clock::origin() + at).max(later)),
                    NextFrame::Continuous => Some(later),
                    NextFrame::Idle => report.busy.then_some(later),
                });
                return;
            }
            s.wake_at.set(match report.next {
                NextFrame::At(at) => {
                    let wake = clock::origin() + at;
                    Some(match s.cap_interval.get() {
                        Some(gap) => wake.max(frame_instant + gap),
                        None => wake,
                    })
                }
                NextFrame::Idle | NextFrame::Continuous => None,
            });
            s.sleep_now.set(matches!(report.next, NextFrame::At(_)) || (s.timed.get() && report.next != NextFrame::Continuous));
        }));
        let on_clock = run.clone();
        let status = state.clone();
        clock.start(Box::new(move |time| {
            // 显示链接暂停时可能还有一个已排队的回调。隐藏窗口只从 dispatch 按低频出帧。
            if status.suspended.get() || status.hidden.get() {
                return;
            }
            // 帧里面开了嵌套的事件循环（模态对话框）：外面这一帧没做完，这一次跳过
            if let Ok(mut frame) = on_clock.try_borrow_mut() {
                frame(time);
            }
        }));
        Self { clock: Some(clock), state, frame: run }
    }

    /// 不等时钟、现在就出一帧的句柄（[`FrameNow::run`]）：窗口改了大小，这一帧要和窗口的新大小一起生效。
    /// 不借着 `FramePacer`，窗口过程的回调里也能用（窗口的大小真正变之前）
    pub(crate) fn frame_now_handle(&self) -> FrameNow {
        FrameNow { frame: Rc::downgrade(&self.frame), state: Rc::downgrade(&self.state) }
    }

    /// 有事了（输入、定时器、任务、后台的消息之后界面可能要变）：空闲计数清零，暂停着的时钟恢复。
    /// 窗口看不见时不恢复时钟，最晚在上一帧之后 [`HIDDEN_INTERVAL`] 出一帧
    pub(crate) fn wake_up(&self) {
        let state = &self.state;
        state.idle.set(0);
        if state.suspended.get() {
            return;
        }
        if state.hidden.get() {
            let at = state.next_hidden_frame();
            state.wake_at.set(Some(state.wake_at.get().map_or(at, |wake| wake.min(at))));
            return;
        }
        state.input_woke.set(true);
        state.timed.set(false);
        state.sleep_now.set(false);
        if let Some(clock) = &self.clock
            && clock.is_paused()
        {
            clock.set_paused(false);
        }
    }

    /// 显示器、系统刷新率或限帧设置变了，更新帧时钟提示。
    pub(crate) fn set_rate_hint(&self, range: platform::FrameRateRange) {
        if let Some(clock) = &self.clock {
            clock.set_rate_hint(range);
        }
    }

    /// 设置或取消显式窗口帧率上限的兜底门控（在时钟本身未按该上限降频时生效，输入后的第一帧不跳过）
    pub(crate) fn set_max_frame_rate(&self, fps: Option<f32>) {
        let gap = fps.filter(|f| f.is_finite() && *f > 0.0).map(|f| Duration::from_secs_f64(1.0 / f64::from(f)));
        self.state.cap_interval.set(gap);
    }

    /// 窗口看不见了（被完全挡住）/ 又露出来了，见[模块说明](self)。看不见时暂停时钟，在出帧的话隔 [`HIDDEN_INTERVAL`] 再出一帧，
    /// 停着时留着要的时刻（到点按看不见的节奏出）。露出来时恢复时钟；调用方接着马上出一帧（[`FramePacer::frame_now_handle`]），
    /// 不等下一次刷新。返回可见性有没有变化。
    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    pub(crate) fn set_hidden(&self, hidden: bool) -> bool {
        let state = &self.state;
        if state.hidden.replace(hidden) == hidden {
            return false;
        }
        if !hidden {
            self.wake_up();
        } else if let Some(clock) = &self.clock && !clock.is_paused() {
            clock.set_paused(true);
            state.wake_at.set(Some(state.next_hidden_frame()));
        }
        true
    }

    /// 应用进入后台彻底挂起 / 回到前台恢复（iOS）：挂起期间立即暂停帧时钟且绝不按定时补帧，恢复后重新启动
    pub(crate) fn set_suspended(&self, suspended: bool) {
        let state = &self.state;
        if self.clock.is_none() || state.suspended.replace(suspended) == suspended {
            return;
        }
        if suspended {
            state.wake_at.set(None);
            state.timed.set(false);
            state.sleep_now.set(false);
            if let Some(clock) = &self.clock
                && !clock.is_paused()
            {
                clock.set_paused(true);
            }
        } else {
            self.wake_up();
        }
    }

    /// 连续几帧什么都没做、或者到点出的那一帧之后不要每帧了，就暂停时钟。`hold` 时不暂停（拖着文件悬停：要每帧问指针在哪）。
    /// 窗口看不见时时钟一直停着
    pub(crate) fn maybe_sleep(&self, hold: bool) {
        let state = &self.state;
        if !state.hidden.get() && (hold || (state.idle.get() < IDLE_FRAMES && !state.sleep_now.get())) {
            return;
        }
        if let Some(clock) = &self.clock
            && !clock.is_paused()
        {
            clock.set_paused(true);
        }
    }

    /// 时钟暂停着（关掉以后也算）
    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    pub(crate) fn is_paused(&self) -> bool {
        self.clock.as_ref().is_none_or(|clock| clock.is_paused())
    }

    /// 画面静止但仍可见时才需要单独轮询亮度。看不见时不为显示器查询设置唤醒。
    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    pub(crate) fn should_poll_display(&self) -> bool {
        !self.state.hidden.get() && self.is_paused()
    }

    /// 把已经送到、已经到期的帧交给回调，返回交了几帧。暂停着、要的那个时刻到了时先恢复时钟（下一次刷新出帧）；
    /// 窗口看不见时不恢复时钟，到点当场出一帧。回调里接住的 panic 在这里重新抛出
    pub(crate) fn dispatch(&mut self, now: Instant) -> usize {
        let Some(clock) = self.clock.as_mut() else { return 0 };
        let state = &self.state;
        if state.suspended.get() {
            return 0;
        }
        if state.hidden.get()
            && state.wake_at.get().is_some_and(|at| at <= now)
            && let Ok(mut frame) = self.frame.try_borrow_mut()
        {
            state.wake_at.set(None);
            frame(FrameTime::from_instants(now, now));
            return 1;
        }
        if !state.hidden.get()
            && clock.is_paused()
            && let Some(at) = state.wake_at.get()
            && at <= now
        {
            state.wake_at.set(None);
            state.idle.set(0);
            state.timed.set(true);
            state.sleep_now.set(false);
            clock.set_paused(false);
        }
        clock.dispatch(now)
    }

    /// 事件循环最晚什么时候要为这个窗口醒来：时钟走着时是时钟的截止时间（帧会自己叫醒事件循环时是 `None`）；
    /// 暂停着时是要按时刻出的那一帧，没有时是 `None`
    pub(crate) fn deadline(&self) -> Option<Instant> {
        if self.state.suspended.get() {
            return None;
        }
        let clock = self.clock.as_ref()?;
        if clock.is_paused() { self.state.wake_at.get() } else { clock.deadline() }
    }

    /// 关窗口：暂停并放掉时钟（必须在窗口之前）
    pub(crate) fn stop(&mut self) {
        // 在放掉时钟之前让窗口过程持有的即时出帧句柄也失效。
        self.set_suspended(true);
        self.clock.take();
    }
}

/// 现在就出一帧的句柄，见 [`FramePacer::frame_now_handle`]
#[derive(Clone)]
pub(crate) struct FrameNow {
    // 原生尺寸回调可能晚于窗口销毁。它不拥有出帧闭包和闭包捕获的应用资源。
    frame: Weak<RefCell<dyn FnMut(FrameTime)>>,
    state: Weak<State>,
}

impl FrameNow {
    /// 现在就出一帧。窗口挂起、关闭或正在出帧时什么也不做，返回 `false`
    pub(crate) fn run(&self) -> bool {
        let Some(state) = self.state.upgrade() else { return false };
        if state.suspended.get() { return false; }
        let Some(frame) = self.frame.upgrade() else { return false };
        let Ok(mut frame) = frame.try_borrow_mut() else { return false };
        state.input_woke.set(true);
        let now = monotonic_time();
        frame(FrameTime { timestamp: now, target: now });
        true
    }
}

/// 事件循环下一次什么时候醒：几个截止时间（每个窗口的时钟、下一个定时器、问显示器的时刻）里最早的；
/// 都没有时是 `None`，一直睡到有事件
pub(crate) fn next_wake(deadlines: impl IntoIterator<Item = Option<Instant>>) -> Option<Instant> {
    deadlines.into_iter().flatten().min()
}
