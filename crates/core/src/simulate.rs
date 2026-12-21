//! 开发工具模拟慢的机器：CPU、GPU 慢几倍。
//!
//! 办法是一段活干完以后，按它用的时间再等几倍：主线程的一帧、渲染线程的一帧、后台线程池的一件活按 CPU 慢的倍数，
//! 渲染线程按量到的 GPU 时间、GPU 慢的倍数。等着不占 CPU：多等了多久按在哪等的分开累计，开发工具的性能页按它画出
//! "真是慢的机器会多占多少"。缓存、内存带宽、核的个数这些差别模拟不出来。
//!
//! 一段活用了多久按这个线程的 CPU 时间算（运行时装上读法，见 [`set_thread_clock`]）：等文件、等锁的时间不跟着翻倍。
//! 读不到时按墙上的钟。没开模拟时每段活只多读一个原子量，不读钟。

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::time::Duration;
use crate::Instant;

/// 一段活在哪干的
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lane {
    /// 主线程的一帧
    Main,
    /// 渲染线程的一帧
    Render,
    /// 后台线程池的一件活
    Worker,
    /// GPU 画一帧（渲染线程替它等）
    Gpu,
}

/// 一次最多多等这么久：倍数大、活又长时不至于卡死
const MAX_EXTRA: Duration = Duration::from_secs(2);

/// 倍数乘 100：100 是不慢
static CPU: AtomicU32 = AtomicU32::new(100);
static GPU: AtomicU32 = AtomicU32::new(100);
/// 各处一共多等了多少纳秒
static EXTRA: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
static THREAD_CLOCK: OnceLock<fn() -> Option<Duration>> = OnceLock::new();

/// CPU、GPU 慢几倍（1 是不慢，最多 20）
pub fn set_slowdown(cpu: f32, gpu: f32) {
    let store = |slot: &AtomicU32, k: f32| slot.store((k.clamp(1.0, 20.0) * 100.0).round() as u32, Ordering::Relaxed);
    store(&CPU, cpu);
    store(&GPU, gpu);
}

/// 这一处的活此刻慢几倍
pub fn slowdown(lane: Lane) -> f32 {
    let slot = if lane == Lane::Gpu { &GPU } else { &CPU };
    slot.load(Ordering::Relaxed) as f32 / 100.0
}

/// 运行时装上读"这个线程到现在用了多少 CPU 时间"的办法（系统接口在平台层）
pub fn set_thread_clock(clock: fn() -> Option<Duration>) {
    let _ = THREAD_CLOCK.set(clock);
}

/// 这一处到现在一共多等了多久（开发工具隔一会儿读一次，按差值算这段时间里多等的）
pub fn extra(lane: Lane) -> Duration {
    Duration::from_nanos(EXTRA[lane as usize].load(Ordering::Relaxed))
}

/// 一段活开始：干完调 [`Work::end`]。没在模拟时什么都不读
pub fn begin(lane: Lane) -> Work {
    if slowdown(lane) <= 1.0 {
        return Work(None);
    }
    Work(Some((lane, THREAD_CLOCK.get().and_then(|clock| clock()), Instant::now())))
}

/// 正在干的一段活
#[must_use = "干完了要调 end"]
pub struct Work(Option<(Lane, Option<Duration>, Instant)>);

impl Work {
    /// 干完了：按用的时间多等几倍
    pub fn end(self) {
        let Some((lane, cpu, wall)) = self.0 else { return };
        let spent = match (cpu, THREAD_CLOCK.get().and_then(|clock| clock())) {
            (Some(before), Some(after)) => after.saturating_sub(before),
            _ => wall.elapsed(),
        };
        wait(lane, spent);
    }
}

/// 一段活用了 `spent`（GPU 的时间晚一两帧才量到，渲染线程量到了再调）：按这一处的倍数多等
pub fn wait(lane: Lane, spent: Duration) {
    let k = slowdown(lane);
    if k <= 1.0 || spent.is_zero() {
        return;
    }
    let extra = spent.mul_f32(k - 1.0).min(MAX_EXTRA);
    EXTRA[lane as usize].fetch_add(extra.as_nanos() as u64, Ordering::Relaxed);
    std::thread::sleep(extra);
}
