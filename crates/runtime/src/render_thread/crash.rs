//! 渲染线程出错（panic）以后：接住，把渲染线程的状态连同收消息的一端交回主线程（[`take_crashed`]），主线程为这个窗口重建
//! （[`Crashed::restart`]）；同一个窗口 [`CRASH_WINDOW`] 之内第 [`MAX_CRASHES`] 次出错时放弃。还有测试用的主动出错开关
//! （`AUREOLE_SIMULATE_RENDER_PANIC`）

use std::any::Any;
use std::cell::RefCell;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::Ordering;
use std::sync::mpsc::Receiver;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use super::{RenderMsg, RenderThread};
use crate::window::WindowHandle;

/// 同一个窗口的渲染线程在这段时间里出错到 [`MAX_CRASHES`] 次就不再重建
const CRASH_WINDOW: Duration = Duration::from_secs(10);
const MAX_CRASHES: usize = 3;

/// 运行 `f`，接住 panic，返回 panic 的信息（状态留在调用方手里，交给主线程重建）
pub(super) fn guarded(f: impl FnOnce()) -> Result<(), String> {
    catch_unwind(AssertUnwindSafe(f)).map_err(|panic| panic_message(&*panic))
}

fn panic_message(payload: &(dyn Any + Send)) -> String {
    match (payload.downcast_ref::<&str>(), payload.downcast_ref::<String>()) {
        (Some(message), _) => (*message).to_owned(),
        (_, Some(message)) => message.clone(),
        _ => "（panic 的值不是文字）".to_owned(),
    }
}

thread_local! {
    /// 主线程：渲染线程出错后交回来、还没处理的
    static CRASHED: RefCell<Vec<Crashed>> = const { RefCell::new(Vec::new()) };
}

/// 主线程：收下出错的渲染线程交回来的（渲染线程投递过来，等 [`take_crashed`] 取走）
pub(super) fn keep(crashed: Crashed) {
    CRASHED.with(|c| c.borrow_mut().push(crashed));
}

/// 主线程：取走渲染线程出错后交回来的（投递过来的工作执行之后调用）
pub(crate) fn take_crashed() -> Vec<Crashed> {
    CRASHED.with(|c| std::mem::take(&mut *c.borrow_mut()))
}

/// 出错（panic）的渲染线程交回主线程的东西：表面、设备、合成层都还在，渲染器作废；
/// 收消息的一端也在，窗口那一半照常往里发消息
pub(crate) struct Crashed {
    pub(super) window: WindowHandle,
    pub(super) render: RenderThread,
    pub(super) receiver: Receiver<RenderMsg>,
    pub(super) message: String,
}

impl Crashed {
    /// 出错的是哪个窗口的渲染线程
    pub(crate) fn window(&self) -> WindowHandle {
        self.window
    }

    /// 在新的线程上重建这个窗口的渲染线程：置位补交图集的标志，新线程先重建 GPU 那一侧再照常运行；
    /// 主线程要恢复这个窗口的帧时钟，下一帧把图集和图片的完整内容交过去。
    /// 同一个窗口 [`CRASH_WINDOW`] 之内第 [`MAX_CRASHES`] 次出错时不再重建，返回原因（按没有可用的 GPU 处理）
    pub(crate) fn restart(self) -> Result<JoinHandle<()>, String> {
        let Self { window, mut render, receiver, message } = self;
        if !render.crashes.record(Instant::now()) {
            crate::performance::update_render_health(|h| h.failures += 1);
            return Err(format!(
                "窗口「{}」的渲染线程 {} 秒内出错 {} 次，不再重建（最后一次：{message}）",
                render.label,
                CRASH_WINDOW.as_secs(),
                MAX_CRASHES
            ));
        }
        render.refill.store(true, Ordering::Release);
        // iOS 上 `CAMetalLayer` 的属性配置必须在主线程完成，重启前先在主线程重建表面配置与渲染器
        #[cfg(target_os = "ios")]
        render.rebuild();
        let result = render.spawn(window, receiver, !cfg!(target_os = "ios"));
        crate::performance::update_render_health(|h| {
            if result.is_ok() { h.restarts += 1; } else { h.failures += 1; }
        });
        result
    }
}

/// 一个窗口的渲染线程出错的时刻
#[derive(Default)]
pub(super) struct CrashHistory(Vec<Instant>);

impl CrashHistory {
    /// 记下 `at` 这一次，返回还该不该重建：[`CRASH_WINDOW`] 之内这是第 [`MAX_CRASHES`] 次时不该
    pub(super) fn record(&mut self, at: Instant) -> bool {
        self.0.retain(|&t| at.saturating_duration_since(t) < CRASH_WINDOW);
        self.0.push(at);
        self.0.len() < MAX_CRASHES
    }
}

/// 测试开关 `AUREOLE_SIMULATE_RENDER_PANIC=秒[,次数]`：渲染线程每次（重新）开始后过这么多秒主动 panic，
/// 一共这么多次（默认 1 次）。`1` 测一次出错后的重建，`1,3` 测 10 秒内第三次出错时放弃
#[derive(Debug, PartialEq)]
pub(super) struct SimulatedPanic {
    after: Duration,
    remaining: u32,
    /// 这一次到时的时刻；还没开始计时、次数用完时是 `None`
    at: Option<Instant>,
}

impl SimulatedPanic {
    pub(super) fn parse(value: &str) -> Option<Self> {
        let (seconds, times) = match value.split_once(',') {
            Some((seconds, times)) => (seconds, times.trim().parse().ok()?),
            None => (value, 1),
        };
        let seconds: f64 = seconds.trim().parse().ok()?;
        let after = Duration::try_from_secs_f64(seconds).ok()?;
        Instant::now().checked_add(after)?;
        (times > 0).then_some(Self { after, remaining: times, at: None })
    }

    /// 渲染线程（重新）开始了：还有次数时从 `now` 起计时
    pub(super) fn arm(&mut self, now: Instant) {
        self.at = if self.remaining > 0 { now.checked_add(self.after) } else { None };
    }

    /// 离到时还有多久（渲染线程空闲时按它醒来）
    pub(super) fn wait(&self, now: Instant) -> Option<Duration> {
        self.at.map(|at| at.saturating_duration_since(now))
    }

    /// 到时了：用掉一次，返回 `true`
    pub(super) fn due(&mut self, now: Instant) -> bool {
        if self.at.is_none_or(|at| now < at) {
            return false;
        }
        self.at = None;
        self.remaining -= 1;
        true
    }
}
