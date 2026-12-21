//! 性能页：资源用量的读数和模拟慢的机器。
//!
//! - **读数**：工具要了性能（`Subscribe` 的 `performance`）时，后台线程每 0.5 秒读一次，直接发给工具，不叫醒主线程：
//!   每个线程的 CPU 时间（按主线程、渲染线程、后台线程池、别的分开）、内存、显存、整块 GPU 多忙，和这一段里在看的窗口
//!   出了几帧、每帧主线程、渲染线程、GPU 各用了多久。资源用量要问系统和渲染器，这个 crate 不依赖它们：运行时装上读法
//!   （[`set_source`]）；帧由运行时在主线程、渲染线程上每帧交来（[`main_frame`]、[`render_frame`]、[`gpu_frame`]），
//!   没在看时只多读一个原子量。
//! - **模拟**（`simulate`）：CPU、GPU 慢几倍在核心里（主线程、渲染线程、后台线程池干完一段活多等几倍），帧率上限、
//!   低电量、显存紧由运行时读这里的开关（[`frame_rate_cap`]、[`is_low_power_mode`]、[`is_vram_tight`]），"减少动态效果"
//!   换掉核心里那个信号的值。工具断开时代理还原。

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::{SyncSender, TrySendError};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use aureole_core::internal::host_now;
use aureole_core::internal::simulate as sim;

use crate::protocol::{CpuUsage, Message, PerfSample, Simulation, VramUsage};

/// 运行时在主线程的帧、渲染线程里用：一段活开始、干完（模拟慢的 CPU 时多等几倍），GPU 的时间量到了多等
pub use aureole_core::internal::simulate::{Lane, Work, begin, set_thread_clock, wait};

/// 多久读一次
const PERIOD: Duration = Duration::from_millis(500);
/// 两帧隔得比这还久就不算连着出帧（不算掉帧）
const CONTINUOUS: Duration = Duration::from_millis(250);

/// 运行时交来的读数：平台层、渲染器的东西
#[derive(Clone, Debug, Default)]
pub struct Reading {
    /// 物理内存占用（读不到时是常驻内存），字节
    pub memory: Option<u64>,
    /// 每个线程
    pub threads: Vec<ThreadReading>,
    /// 渲染器自己记的显存：图集、图片、离屏、缓存、缓冲区
    pub vram: [u64; 5],
    /// 系统看到的本进程一共分配的显存
    pub vram_system: Option<u64>,
    /// 系统给的显存上限
    pub vram_budget: Option<u64>,
    /// 整块 GPU 多忙，0 到 100
    pub gpu_busy: Option<f32>,
    /// 渲染用的 GPU（名字、图形接口、种类）
    pub adapter: String,
}

/// 一个线程到现在用了多少 CPU 时间
#[derive(Clone, Debug, Default)]
pub struct ThreadReading {
    /// 编号
    pub id: u64,
    /// 名字
    pub name: String,
    /// CPU 时间
    pub cpu: Duration,
}

type Source = Box<dyn Fn() -> Reading + Send + Sync>;

static SOURCE: OnceLock<Source> = OnceLock::new();
static MAIN_THREAD: AtomicU64 = AtomicU64::new(0);

/// 运行时装上读法（在主线程上，`main_thread` 是主线程的编号，和读数里线程的编号一套）
pub fn set_source(main_thread: u64, read: impl Fn() -> Reading + Send + Sync + 'static) {
    MAIN_THREAD.store(main_thread, Ordering::Relaxed);
    let _ = SOURCE.set(Box::new(read));
}

// ---------- 帧 ----------

/// 在看的窗口的编号加一；0 是没在看
static WATCHED: AtomicU64 = AtomicU64::new(0);
/// 在看的窗口所在显示器的刷新率（f32 的位）
static REFRESH: AtomicU32 = AtomicU32::new(0);

// 正常半秒内即使 1000 Hz 也不会填满。后台采样线程延迟时只保留最近一段。
const SAMPLE_LIMIT: usize = 1024;

#[derive(Default)]
struct Timings(Vec<u64>);

impl Timings {
    fn record(&mut self, count: u32, elapsed: Duration) {
        let ns = elapsed.as_nanos() as u64;
        if self.0.len() < SAMPLE_LIMIT {
            self.0.push(ns);
        } else {
            self.0[(count as usize - 1) % SAMPLE_LIMIT] = ns;
        }
    }

    fn distribution(mut self, hz: f32) -> crate::protocol::FrameDistribution {
        let count = self.0.len();
        if count == 0 {
            return Default::default();
        }
        self.0.sort_unstable();
        let limit = (1e9 / f64::from(hz)).round() as u64;
        crate::protocol::FrameDistribution {
            count,
            p95_ms: self.0[(count * 95).div_ceil(100) - 1] as f32 / 1e6,
            peak_ms: self.0[count - 1] as f32 / 1e6,
            over_budget: count - self.0.partition_point(|&ns| ns <= limit),
        }
    }
}

#[derive(Default)]
struct Frames {
    stages: [Timings; 3],
    main: u32,
    main_ns: u64,
    render: u32,
    render_ns: u64,
    gpu: u32,
    gpu_ns: u64,
    dropped: u32,
    /// 上一帧结束的时刻、那一帧要不要下一帧接着来
    last: Option<(Instant, bool)>,
}

static FRAMES: Mutex<Frames> = Mutex::new(Frames {
    stages: [const { Timings(Vec::new()) }; 3],
    main: 0, main_ns: 0, render: 0, render_ns: 0, gpu: 0, gpu_ns: 0, dropped: 0, last: None,
});

fn frames() -> std::sync::MutexGuard<'static, Frames> {
    FRAMES.lock().unwrap_or_else(|e| e.into_inner())
}

/// 工具在看这个窗口的性能
pub fn is_watched(window: u64) -> bool {
    WATCHED.load(Ordering::Relaxed) == window.wrapping_add(1)
}

/// 渲染线程要不要量 GPU 时间：在看性能，或者在模拟慢的 GPU（要按量到的时间多等）
pub fn measures_gpu() -> bool {
    WATCHED.load(Ordering::Relaxed) != 0 || sim::slowdown(Lane::Gpu) > 1.0
}

/// 主线程推进完一帧（在主线程上）：`spent` 不含模拟多等的，`wants_next` 是这一帧要下一帧马上接着来（在动）
pub fn main_frame(window: u64, spent: Duration, wants_next: bool) {
    if !is_watched(window) {
        return;
    }
    let now = Instant::now();
    let mut f = frames();
    f.main += 1;
    f.main_ns += spent.as_nanos() as u64;
    let count = f.main;
    f.stages[0].record(count, spent);
    // 上一帧要接着来：隔了几帧的时间就是掉了几帧
    if let Some((last, true)) = f.last {
        let gap = now - last;
        if gap < CONTINUOUS {
            let missed = (gap.as_secs_f32() * max_fps()).round() as i64 - 1;
            f.dropped += missed.clamp(0, 1000) as u32;
        }
    }
    f.last = Some((now, wants_next));
}

/// 渲染线程画完一帧（在渲染线程上）：`spent` 不含等交换链、模拟多等的
pub fn render_frame(window: u64, spent: Duration) {
    if is_watched(window) {
        let mut f = frames();
        f.render += 1;
        f.render_ns += spent.as_nanos() as u64;
        let count = f.render;
        f.stages[1].record(count, spent);
    }
}

/// 渲染线程量到一帧的 GPU 时间（晚一两帧才量到）
pub fn gpu_frame(window: u64, took: Duration) {
    if is_watched(window) {
        let mut f = frames();
        f.gpu += 1;
        f.gpu_ns += took.as_nanos() as u64;
        let count = f.gpu;
        f.stages[2].record(count, took);
    }
}

/// 取走这一段的帧（上一帧的时刻留着，下一段接着算掉帧）
fn take_frames() -> Frames {
    let mut f = frames();
    let last = f.last;
    std::mem::replace(&mut *f, Frames { last, ..Frames::default() })
}

/// 在看的窗口每秒最多出几帧：显示器的刷新率和模拟的上限里小的
fn max_fps() -> f32 {
    let refresh = f32::from_bits(REFRESH.load(Ordering::Relaxed));
    let refresh = if refresh > 0.0 { refresh } else { 60.0 };
    frame_rate_cap().map_or(refresh, |cap| cap.min(refresh))
}

// ---------- 模拟 ----------

/// 模拟的帧率上限（f32 的位），0 是没有
static MAX_FPS: AtomicU32 = AtomicU32::new(0);
static LOW_POWER: AtomicBool = AtomicBool::new(false);
static TIGHT_VRAM: AtomicBool = AtomicBool::new(false);
static CURRENT: Mutex<Option<Simulation>> = Mutex::new(None);

/// 换成这一套模拟（在主线程上：减少动态效果的信号在主线程）
pub(crate) fn simulate(s: Simulation) {
    sim::set_slowdown(s.cpu, s.gpu);
    MAX_FPS.store(s.max_fps.map_or(0, |f| f.max(1.0).to_bits()), Ordering::Relaxed);
    LOW_POWER.store(s.low_power, Ordering::Relaxed);
    TIGHT_VRAM.store(s.tight_vram, Ordering::Relaxed);
    sim::simulate_motion_reduced(s.reduced_motion.then_some(true));
    *CURRENT.lock().unwrap_or_else(|e| e.into_inner()) = Some(s);
}

/// 此刻在模拟什么
pub fn simulation() -> Simulation {
    CURRENT.lock().unwrap_or_else(|e| e.into_inner()).unwrap_or_default()
}

/// 运行时：此刻每秒最多出几帧（模拟的上限，模拟着低电量时最多 60）；没模拟时是 `None`
pub fn frame_rate_cap() -> Option<f32> {
    let cap = f32::from_bits(MAX_FPS.load(Ordering::Relaxed));
    let cap = (cap > 0.0).then_some(cap);
    if LOW_POWER.load(Ordering::Relaxed) { Some(cap.map_or(60.0, |c| c.min(60.0))) } else { cap }
}

/// 运行时：当作开着低电量模式
pub fn is_low_power_mode() -> bool {
    LOW_POWER.load(Ordering::Relaxed)
}

/// 运行时：显存紧，渲染器不留分组缓存
pub fn is_vram_tight() -> bool {
    TIGHT_VRAM.load(Ordering::Relaxed)
}

// ---------- 读数 ----------

/// 第几轮读数：开始、停下时加一，旧的线程看到变了就退出
static GENERATION: AtomicU64 = AtomicU64::new(0);

/// 看哪个窗口的帧（`refresh` 是它所在显示器的刷新率）
pub(crate) fn watch(window: Option<(u64, Option<f32>)>) {
    WATCHED.store(window.map_or(0, |(w, _)| w.wrapping_add(1)), Ordering::Relaxed);
    REFRESH.store(window.and_then(|(_, r)| r).unwrap_or(0.0).to_bits(), Ordering::Relaxed);
    *frames() = Frames::default();
}

/// 开始每 0.5 秒读一次，读数直接放进发给工具的队列
pub(crate) fn start(out: SyncSender<String>) {
    let generation = GENERATION.fetch_add(1, Ordering::Relaxed) + 1;
    let spawned = std::thread::Builder::new().name("aureole-devtools-perf".into()).spawn(move || {
        let mut sampler = Sampler::new();
        loop {
            std::thread::sleep(PERIOD);
            if GENERATION.load(Ordering::Relaxed) != generation {
                return;
            }
            let sample = sampler.read();
            let Ok(line) = serde_json::to_string(&Message::Performance { sample: Box::new(sample) }) else { continue };
            // 工具读得慢时丢掉这一次；连接断了就不读了
            if let Err(TrySendError::Disconnected(_)) = out.try_send(line) {
                return;
            }
        }
    });
    if let Err(error) = spawned {
        tracing::warn!("开发工具的性能读数线程没有启动：{error}");
    }
}

/// 不读了
pub(crate) fn stop() {
    GENERATION.fetch_add(1, Ordering::Relaxed);
    watch(None);
}

/// Linux 上系统只留线程名的前 15 个字节（`TASK_COMM_LEN` 是 16，含结尾的 0），读回来的名字最多这么长
const OS_THREAD_NAME_MAX: usize = 15;

/// 线程属于哪一组：主线程、渲染线程、后台线程池、别的。前缀也只比前 15 个字节：
/// `aureole-blocking-3` 在 Linux 上读回来是 `aureole-blockin`
fn group(id: u64, name: &str, main: u64) -> usize {
    let has_prefix = |prefix: &str| name.starts_with(&prefix[..prefix.len().min(OS_THREAD_NAME_MAX)]);
    if id == main {
        0
    } else if has_prefix("render:") {
        1
    } else if ["aureole-async", "aureole-blocking", "image-decode"].into_iter().any(has_prefix) {
        2
    } else {
        3
    }
}

struct Sampler {
    at: Instant,
    threads: HashMap<u64, Duration>,
    extra: [Duration; 4],
}

impl Sampler {
    fn new() -> Self {
        let threads = SOURCE.get().map(|read| read().threads.into_iter().map(|t| (t.id, t.cpu)).collect()).unwrap_or_default();
        let extra = [Lane::Main, Lane::Render, Lane::Worker, Lane::Gpu].map(sim::extra);
        take_frames();
        Self { at: Instant::now(), threads, extra }
    }

    fn read(&mut self) -> PerfSample {
        let reading = SOURCE.get().map(|read| read()).unwrap_or_default();
        let now = Instant::now();
        let span = now.duration_since(self.at).as_secs_f64().max(1e-3);
        self.at = now;
        let percent = |d: Duration| (d.as_secs_f64() / span * 100.0) as f32;
        // 每个线程这一段用的 CPU 时间，按组加起来（新出来的线程从 0 算）
        let main = MAIN_THREAD.load(Ordering::Relaxed);
        let mut groups = [Duration::ZERO; 4];
        let mut workers = 0;
        let mut seen = HashMap::with_capacity(reading.threads.len());
        for t in &reading.threads {
            let before = self.threads.get(&t.id).copied().unwrap_or_default();
            let g = group(t.id, &t.name, main);
            groups[g] += t.cpu.saturating_sub(before);
            workers += u32::from(g == 2);
            seen.insert(t.id, t.cpu);
        }
        self.threads = seen;
        let extra = [Lane::Main, Lane::Render, Lane::Worker, Lane::Gpu].map(sim::extra);
        let more: Vec<Duration> = extra.iter().zip(&self.extra).map(|(now, before)| now.saturating_sub(*before)).collect();
        self.extra = extra;
        let f = take_frames();
        let hz = max_fps();
        let avg = |ns: u64, n: u32| if n == 0 { 0.0 } else { ns as f32 / n as f32 / 1e6 };
        let gpu_ms = (f.gpu > 0).then(|| avg(f.gpu_ns, f.gpu));
        // 这一段 GPU 忙的时间：每帧的 GPU 时间乘出了几帧（GPU 的时间晚一两帧量到，个数和主线程的帧不一定一样）
        let gpu = gpu_ms.map(|ms| (ms as f64 * f64::from(f.main.max(f.render)) / 1000.0 / span * 100.0) as f32);
        PerfSample {
            time: host_now(),
            span,
            frames: f.main,
            dropped: f.dropped,
            max_fps: hz,
            stages: f.stages.map(|samples| samples.distribution(hz)),
            main_ms: avg(f.main_ns, f.main),
            render_ms: avg(f.render_ns, f.render),
            gpu_ms,
            cpu: CpuUsage {
                main: percent(groups[0]),
                render: percent(groups[1]),
                workers: percent(groups[2]),
                worker_threads: workers,
                other: percent(groups[3]),
                simulated: [percent(more[0]), percent(more[1]), percent(more[2])],
            },
            gpu: gpu.map(|g| g.min(100.0)),
            gpu_simulated: percent(more[3]).min(100.0),
            gpu_all: reading.gpu_busy,
            memory: reading.memory,
            vram: VramUsage { parts: reading.vram, system: reading.vram_system, budget: reading.vram_budget },
            simulation: simulation(),
            adapter: reading.adapter,
        }
    }
}
