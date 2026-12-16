//! iOS 主运行循环唤醒与定时调度：
//!
//! - `CFRunLoopSource`：跨线程安全唤醒（装进核心的 `MainThreadWaker`，后台任务/图片解码完成后唤醒主线程）；
//! - `CFRunLoopTimer`：按 [`crate::pacing::next_wake`] 调度定时器和按时刻出帧（`NextFrame::At`）的唤醒时刻；
//! - `CFRunLoopObserver(BeforeWaiting)`：每轮系统事件处理完、运行循环即将休眠前执行一轮 [`super::turn`]，
//!   与桌面事件循环的 `about_to_wait` 语义一致。

use std::ffi::c_void;
use std::panic::AssertUnwindSafe;
use std::ptr::null_mut;
use std::time::Instant;

use objc2_core_foundation::{
    CFAbsoluteTimeGetCurrent, CFRetained, CFRunLoop, CFRunLoopActivity, CFRunLoopObserver, CFRunLoopSource, CFRunLoopSourceContext, CFRunLoopTimer,
    kCFRunLoopCommonModes,
};

use aureole_core::host::MainThreadWaker;

/// 没有待触发定时任务时把定时器放到足够远的将来（约 31 年），避免空唤醒
const FAR_FUTURE_SECS: f64 = 1.0e9;

/// 跨线程唤醒主运行循环的句柄
struct RunLoopWaker {
    runloop: CFRetained<CFRunLoop>,
    source: CFRetained<CFRunLoopSource>,
}

// SAFETY: CoreFoundation 文档明确保证 `CFRunLoopSourceSignal` 与 `CFRunLoopWakeUp` 均为线程安全函数，
// 专门用于从任意后台线程唤醒目标运行循环；`CFRetained` 持有引用计数，主运行循环在进程存活期间始终有效。
unsafe impl Send for RunLoopWaker {}
// SAFETY: 同上，两个 CoreFoundation 句柄仅执行只读唤醒信号调用，不存在非线程安全的可变共享状态。
unsafe impl Sync for RunLoopWaker {}

impl RunLoopWaker {
    fn wake(&self) {
        self.source.signal();
        self.runloop.wake_up();
    }
}

/// 挂在 iOS 主运行循环上的驱动对象（由主线程运行时长期持有，销毁时摘除并失效）
pub(super) struct MainRunLoopDriver {
    source: CFRetained<CFRunLoopSource>,
    timer: CFRetained<CFRunLoopTimer>,
    observer: CFRetained<CFRunLoopObserver>,
}

impl MainRunLoopDriver {
    /// 挂到主线程的 `CFRunLoop`（common 模式）并返回跨线程 [`MainThreadWaker`]
    pub(super) fn install() -> (Self, MainThreadWaker) {
        let runloop = CFRunLoop::main().expect("获取 iOS 主运行循环失败");
        let mut source_ctx = CFRunLoopSourceContext {
            version: 0,
            info: null_mut(),
            retain: None,
            release: None,
            copyDescription: None,
            equal: None,
            hash: None,
            schedule: None,
            cancel: None,
            perform: Some(on_source_perform),
        };
        // SAFETY: `source_ctx` 满足 version 0 要求，`perform` 回调有效且不要求上下文指针，
        // 回调内包了 `catch_unwind` 确保不跨越 C 栈帧展开。
        let source = unsafe { CFRunLoopSource::new(None, 0, &mut source_ctx) }.expect("创建 CFRunLoopSource 失败");
        let far = CFAbsoluteTimeGetCurrent() + FAR_FUTURE_SECS;
        // SAFETY: `on_timer_fire` 为有效回调且不需要上下文指针，内部包了 `catch_unwind`。
        let timer = unsafe { CFRunLoopTimer::new(None, far, FAR_FUTURE_SECS, 0, 0, Some(on_timer_fire), null_mut()) }.expect("创建 CFRunLoopTimer 失败");
        // SAFETY: `on_before_waiting` 为有效回调且不需要上下文指针，内部包了 `catch_unwind`。
        let observer =
            unsafe { CFRunLoopObserver::new(None, CFRunLoopActivity::BeforeWaiting.0, true, 0, Some(on_before_waiting), null_mut()) }
                .expect("创建 CFRunLoopObserver 失败");

        // SAFETY: `kCFRunLoopCommonModes` 是 CoreFoundation 导出的全局常量。
        let mode = unsafe { kCFRunLoopCommonModes };
        runloop.add_source(Some(&source), mode);
        runloop.add_timer(Some(&timer), mode);
        runloop.add_observer(Some(&observer), mode);

        let waker_state = RunLoopWaker { runloop, source: source.clone() };
        let waker = MainThreadWaker::new(move || waker_state.wake());
        (Self { source, timer, observer }, waker)
    }

    /// 设定下一次按时刻唤醒的时间；`None` 表示不需要定时唤醒（完全休眠）
    pub(super) fn schedule(&self, deadline: Option<Instant>) {
        let fire_date = match deadline {
            Some(at) => {
                let wait = at.saturating_duration_since(Instant::now()).as_secs_f64();
                CFAbsoluteTimeGetCurrent() + wait
            }
            None => CFAbsoluteTimeGetCurrent() + FAR_FUTURE_SECS,
        };
        self.timer.set_next_fire_date(fire_date);
    }
}

impl Drop for MainRunLoopDriver {
    fn drop(&mut self) {
        self.observer.invalidate();
        self.timer.invalidate();
        self.source.invalidate();
    }
}

unsafe extern "C-unwind" fn on_source_perform(_info: *mut c_void) {
    if std::panic::catch_unwind(AssertUnwindSafe(super::turn)).is_err() {
        tracing::error!("iOS 主运行循环唤醒回调发生 panic");
    }
}

unsafe extern "C-unwind" fn on_timer_fire(_timer: *mut CFRunLoopTimer, _info: *mut c_void) {
    crate::performance::woke_on_schedule();
    if std::panic::catch_unwind(AssertUnwindSafe(super::turn)).is_err() {
        tracing::error!("iOS 主运行循环定时回调发生 panic");
    }
}

unsafe extern "C-unwind" fn on_before_waiting(_observer: *mut CFRunLoopObserver, _activity: CFRunLoopActivity, _info: *mut c_void) {
    if std::panic::catch_unwind(AssertUnwindSafe(super::turn)).is_err() {
        tracing::error!("iOS 主运行循环休眠前回调发生 panic");
    }
}
