//! 异步任务：在后台线程上运行 future 和耗时的计算，结果交回主线程更新界面。
//!
//! ```no_run
//! # use aureole::prelude::*;
//! # async fn load_user(id: u32) -> String { String::new() }
//! let name = signal(String::new());
//! // 后台线程池上运行，结果在主线程交给闭包，闭包里可以直接写信号
//! aureole::spawn(load_user(7)).then(move |user| name.set(user));
//! // 耗时的同步代码（计算、读大文件）放到阻塞线程池
//! aureole::spawn_blocking(|| (1..=20_000_000u64).filter(|n| n % 7 == 0).count()).then(|n| println!("{n}"));
//! // 主线程上的 async 流程：可以读写信号，用 .await 等后台任务
//! aureole::spawn_local(async move {
//!     let Ok(user) = aureole::spawn(load_user(7)).await else { return };
//!     name.set(user);
//! });
//! ```
//!
//! - **线程规则**：信号、元素这些界面句柄不是 `Send` 的，带不进后台任务（编译不过）。后台只处理数据，
//!   结果必须是 `Send`；回到主线程（[`Task::then`] 的闭包、[`spawn_local`] 里 `.await` 之后）再写信号。
//! - **归属**：任务和定时器一样归创建时的作用域所有，作用域释放（元素卸载、窗口关闭、副作用重新执行）时自动取消：
//!   后台的 future 被丢弃，结果不会再交回来。丢掉 [`Task`] 句柄不会取消任务。
//! - 主线程上的任务在创建时的作用域和窗口里、在批量更新里执行，和处理器一样。
//! - 完成的后台任务通过事件循环代理唤醒主线程，主线程在这一轮事件处理完时执行就绪的任务。
//!   没有任务时没有任何线程在工作：线程池的线程空闲时睡眠，空闲久了退出。
//! - 后台的工作交给执行器（[`Spawner`]）：默认是内置的线程池（[`PoolSpawner`]），应用可以换掉
//!   （`App::spawner`、[`set_spawner`]），比如 `tokio` 特性的 `TokioSpawner` 让 [`spawn`] 也跑在 tokio 上。
//! - 需要 tokio 运行时的库（reqwest、sqlx、tonic……）用 `tokio` 特性的 `spawn_tokio`：同样的 [`Task`]，
//!   在 tokio 运行时上跑。

use std::any::Any;
use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, VecDeque};
use std::future::Future;
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, Weak};
use std::task::{Context, Poll, Wake, Waker};
use std::time::Duration;
use crate::Instant;

use reactive::{CleanupRegistration, Panics, Scope, batch, untracked};

use crate::host::{WindowId, current_window_id, run_in_window};

mod sleepers;
pub use sleepers::{Sleep, sleep};
pub(crate) use sleepers::{set_virtual_time, wake_virtual_sleeps};

#[cfg(feature = "tokio")]
mod tokio_bridge;
#[cfg(feature = "tokio")]
pub use tokio_bridge::{TokioSpawner, set_tokio_runtime, spawn_tokio, tokio_handle};

/// 后台任务 panic 时的负载
pub(crate) type Panic = Box<dyn Any + Send>;
type LocalFuture = Pin<Box<dyn Future<Output = ()>>>;
/// 交给执行器的 future（[`Spawner::spawn`]）
pub type SendFuture = Pin<Box<dyn Future<Output = ()> + Send>>;
/// 交给执行器的阻塞工作（[`Spawner::spawn_blocking`]）
pub type BlockingJob = Box<dyn FnOnce() + Send>;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

/// panic 的信息（`panic!` 的字符串），记日志用
pub(crate) fn panic_message(payload: &(dyn Any + Send)) -> &str {
    payload.downcast_ref::<&str>().copied().or_else(|| payload.downcast_ref::<String>().map(String::as_str)).unwrap_or("（不是字符串）")
}

// ---------- 主线程：本地任务 ----------

/// 一个线程的收件箱：被唤醒的本地任务、投递过来要在这个线程上执行的工作（任何线程都可能放进来），
/// 以及这个线程发出、还没结束的后台工作数（测试工具等它们结束）
#[derive(Default)]
struct Inbox {
    state: Mutex<InboxState>,
    changed: Condvar,
}

#[derive(Default)]
struct InboxState {
    ready: Vec<Ready>,
    /// 投递过来的工作（[`MainThreadSender`]），按投递的顺序执行
    posted: Vec<BlockingJob>,
    /// 还没结束的后台任务、sleep
    pending: usize,
    /// 有任务就绪时叫醒主线程；测试里没有
    waker: Option<MainThreadWaker>,
    /// 这个线程（和它发出的后台任务）用的执行器；`None` 是内置的线程池
    spawner: Option<Arc<dyn Spawner>>,
    /// 测试工具的虚拟时间；`None` 是真实时间。后台线程上的 `sleep` 也从这里读发出它的线程的时钟
    virtual_time: Option<Duration>,
    /// 跟虚拟时间走的 `sleep`：(到期时间, 编号, 唤醒器)，测试工具推进时间时唤醒（[`wake_virtual_sleeps`]）
    virtual_sleeps: BTreeMap<(Duration, u64), Waker>,
    next_sleep: u64,
}

impl InboxState {
    /// 没有就绪的任务，也没有投递过来的工作
    fn is_idle(&self) -> bool {
        self.ready.is_empty() && self.posted.is_empty()
    }

    /// 在锁内决定要不要唤醒，回调必须在解锁后执行。
    fn idle_waker(&self) -> Option<MainThreadWaker> {
        if self.is_idle() { self.waker.clone() } else { None }
    }
}

impl Inbox {
    fn push(&self, id: Ready) {
        let mut state = lock(&self.state);
        let wake = state.idle_waker();
        state.ready.push(id);
        // 只有首项会让等待队列清空的主线程从睡眠转为可运行。
        if state.ready.len() > 1 { return; }
        drop(state);
        self.changed.notify_all();
        if let Some(wake) = wake { wake.wake(); }
    }

    fn post(&self, job: BlockingJob, delivered: Option<&AtomicUsize>) {
        let mut state = lock(&self.state);
        let wake = state.idle_waker();
        state.posted.push(job);
        // wait_until 在同一把锁下判断结束。计数必须在入队后、通知前发布。
        if let Some(count) = delivered {
            count.fetch_add(1, Ordering::Release);
        }
        drop(state);
        self.changed.notify_all();
        if let Some(wake) = wake { wake.wake(); }
    }

    /// 开始一项后台工作，返回交给哪个执行器（同一次加锁里取，发出任务只锁一次收件箱）
    fn begin(&self) -> Option<Arc<dyn Spawner>> {
        let mut state = lock(&self.state);
        state.pending += 1;
        state.spawner.clone()
    }

    /// 一项后台工作结束。调用前先唤醒等它的任务，测试工具才不会在"结束了、还没就绪"的间隙里提前返回
    fn end(&self) {
        let mut state = lock(&self.state);
        state.pending = state.pending.saturating_sub(1);
        drop(state);
        self.changed.notify_all();
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum LocalTag {}
type LocalId = arena::Id<LocalTag>;

/// 槽位可以复用。批次按创建顺序执行，取消和迟到的唤醒只按带代数的编号定位。
#[derive(Clone, Copy)]
struct Ready {
    order: u64,
    id: LocalId,
}

struct Local {
    inbox: Arc<Inbox>,
    tasks: RefCell<arena::Arena<LocalId, LocalEntry>>,
    next: Cell<u64>,
    cancelled_ready: Cell<usize>,
}

struct LocalEntry {
    /// 正在轮询时为 `None`
    future: Option<LocalFuture>,
    scope: Option<Scope>,
    window: Option<WindowId>,
    wake: Arc<LocalWake>,
    _registration: Option<CleanupRegistration>,
}

impl Drop for LocalEntry {
    fn drop(&mut self) {
        // 已结束任务的外部唤醒器不再投递空工作。
        self.wake.queued.store(true, Ordering::Release);
    }
}

thread_local! {
    static LOCAL: Local = Local { inbox: Arc::default(), tasks: RefCell::default(), next: Cell::new(0), cancelled_ready: Cell::new(0) };
    /// 正在轮询的后台任务算在哪个线程头上：里面再发出的任务、sleep 也算在它头上
    static CURRENT: RefCell<Option<Arc<Inbox>>> = const { RefCell::new(None) };
}

fn current_inbox() -> Arc<Inbox> {
    CURRENT.with(|c| c.borrow().clone()).unwrap_or_else(|| LOCAL.with(|l| l.inbox.clone()))
}

fn in_background() -> bool {
    CURRENT.with(|c| c.borrow().is_some())
}

/// 在 `f` 期间把工作算在 `inbox` 的线程头上。`f` panic 了也恢复（守卫在展开时恢复），线程池的线程不会一直顶着别人的收件箱
fn with_inbox<R>(inbox: &Arc<Inbox>, f: impl FnOnce() -> R) -> R {
    /// 离开时（正常返回或者 panic 展开）恢复原来的
    struct Restore(Option<Arc<Inbox>>);
    impl Drop for Restore {
        fn drop(&mut self) {
            let previous = self.0.take();
            let _ = CURRENT.try_with(|c| *c.borrow_mut() = previous);
        }
    }
    let _restore = Restore(CURRENT.with(|c| c.replace(Some(inbox.clone()))));
    f()
}

struct LocalWake {
    ready: Ready,
    inbox: Weak<Inbox>,
    queued: AtomicBool,
}

impl Wake for LocalWake {
    fn wake(self: Arc<Self>) { self.wake_by_ref(); }

    #[inline]
    fn wake_by_ref(self: &Arc<Self>) {
        // 已在队列中也要发布调用方先前的写入。轮询前的 Acquire 读取同一原子的释放序列。
        if self.queued.swap(true, Ordering::Release) { return; }
        if let Some(inbox) = self.inbox.upgrade() { inbox.push(self.ready); }
    }
}

/// 主线程上的任务（[`spawn_local`]、[`Task::then`] 返回）
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct LocalTask(LocalId, std::marker::PhantomData<*const ()>);

impl LocalTask {
    /// 取消：丢弃 future，不再执行。已经结束的不做任何事
    pub fn cancel(self) {
        // 线程退出时（守卫析构）也可能走到这里
        let entry = LOCAL.try_with(|local| {
            let mut tasks = local.tasks.borrow_mut();
            let entry = tasks.remove(self.0)?;
            if entry.wake.queued.load(Ordering::Relaxed) {
                // 同一帧反复创建再取消任务时，过期编号不能随取消次数无限增长。
                // 只在累计取消量足够抵消一次扫描时加锁，保留存活任务及其创建顺序。
                let count = local.cancelled_ready.get() + 1;
                if count >= 256 && count >= tasks.len() {
                    lock(&local.inbox.state).ready.retain(|job| tasks.contains_key(job.id));
                    local.cancelled_ready.set(0);
                } else {
                    local.cancelled_ready.set(count);
                }
            }
            Some(entry)
        }).ok().flatten();
        drop(entry);
    }

    /// 已经结束（完成或被取消），和 [`Task::is_finished`] 同一个问法
    pub fn is_finished(self) -> bool {
        !LOCAL.with(|l| l.tasks.borrow().contains_key(self.0))
    }
}

/// 在主线程上运行 future：可以读写信号、更新界面，用 `.await` 等后台任务（[`spawn`]、[`spawn_blocking`]）、
/// 文件对话框、[`sleep`]。只能在主线程调用。
///
/// 在这一轮事件处理完时开始执行（不是马上）；每次被唤醒都在创建时的作用域和窗口里、在批量更新里继续执行。
/// 作用域释放时取消
pub fn spawn_local(future: impl Future<Output = ()> + 'static) -> LocalTask {
    assert!(!in_background(), "spawn_local 只能在主线程调用，后台任务里用 spawn");
    let scope = Scope::current();
    let window = current_window_id();
    LOCAL.with(|local| {
        let order = local.next.get().checked_add(1).expect("任务序号耗尽");
        local.next.set(order);
        let id = local.tasks.borrow_mut().insert_with(|id| {
            let task = LocalTask(id, std::marker::PhantomData);
            let wake = Arc::new(LocalWake {
                ready: Ready { order, id }, inbox: Arc::downgrade(&local.inbox), queued: AtomicBool::new(true),
            });
            LocalEntry {
                future: Some(Box::pin(future)), scope, window, wake,
                _registration: CleanupRegistration::new(move || task.cancel()),
            }
        });
        local.inbox.push(Ready { order, id });
        LocalTask(id, std::marker::PhantomData)
    })
}

// ---------- 叫醒主线程 ----------

/// 叫醒主线程的句柄：后台线程有结果要交回主线程（任务做完、图片解码好、监视的文件读好）时调用，
/// 让睡着的事件循环醒来处理。运行时在事件循环开始前装上（[`set_main_thread_waker`]），实现是给事件循环发一个唤醒事件；
/// 没装时（测试工具）没有人叫：测试工具每帧自己去取结果。可以复制，可以带到别的线程
#[derive(Clone)]
pub struct MainThreadWaker(Arc<dyn Fn() + Send + Sync>);

impl MainThreadWaker {
    /// `wake` 会在任意线程上调用，要很快返回（不等主线程）
    pub fn new(wake: impl Fn() + Send + Sync + 'static) -> Self {
        Self(Arc::new(wake))
    }

    /// 叫醒主线程
    pub fn wake(&self) {
        (self.0)()
    }
}

impl std::fmt::Debug for MainThreadWaker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("MainThreadWaker")
    }
}

thread_local! {
    /// 这个线程（主线程）装上的叫醒句柄
    static WAKER: RefCell<Option<MainThreadWaker>> = const { RefCell::new(None) };
}

/// 在主线程上装上叫醒它的句柄：之后就绪的任务、解码好的图片、读好的文件都用它叫醒事件循环。
/// 运行时在事件循环开始前调用一次
pub fn set_main_thread_waker(waker: MainThreadWaker) {
    let previous = LOCAL.with(|l| lock(&l.inbox.state).waker.replace(waker.clone()));
    WAKER.with(|w| w.replace(Some(waker)));
    drop(previous);
}

/// 这个线程装上的叫醒句柄；没装时（测试工具、事件循环开始前）是 `None`
pub fn main_thread_waker() -> Option<MainThreadWaker> {
    WAKER.with(|w| w.borrow().clone())
}

/// 执行投递过来的工作和就绪的本地任务（事件循环每轮、测试工具每帧调用），返回是否做了事
pub fn run_ready_tasks() -> bool {
    LOCAL.with(|local| {
        let mut ran = false;
        // 任务不停唤醒自己时也不能卡住事件循环：最多几轮，剩下的留到下一轮
        for _ in 0..64 {
            let (posted, mut ready) = {
                let mut state = lock(&local.inbox.state);
                local.cancelled_ready.set(0);
                (std::mem::take(&mut state.posted), std::mem::take(&mut state.ready))
            };
            if posted.is_empty() && ready.is_empty() {
                return ran;
            }
            ran = true;
            ready.sort_unstable_by_key(|job| job.order);
            let mut panics = Panics::default();
            batch(|| {
                run_posted_jobs(posted, &mut panics);
                for Ready { id, .. } in ready {
                    if !panics.catch(|| poll_local(local, id)) {
                        LocalTask(id, std::marker::PhantomData).cancel();
                    }
                }
            });
            panics.resume();
        }
        let wake = {
            let state = lock(&local.inbox.state);
            if state.is_idle() { None } else { state.waker.clone() }
        };
        if let Some(waker) = wake { waker.wake(); }
        ran
    })
}

/// 投递过来的工作：不在任何作用域、窗口里，不追踪依赖
fn run_posted_jobs(posted: Vec<BlockingJob>, panics: &mut Panics) {
    for job in posted {
        panics.catch(|| untracked(job));
    }
}

/// 只执行投递过来的工作（每帧开始时、借用元素树之前，窗口宿主调用）：后台线程交回的结果
/// （解码好的图片、重新读好的文件）在这一帧就用上，不用等事件循环下一轮
pub(crate) fn run_posted() {
    let posted = LOCAL.with(|l| {
        let mut state = lock(&l.inbox.state);
        if state.posted.is_empty() { Vec::new() } else { std::mem::take(&mut state.posted) }
    });
    if !posted.is_empty() {
        let mut panics = Panics::default();
        batch(|| run_posted_jobs(posted, &mut panics));
        panics.resume();
    }
}

/// 等这个线程的收件箱有变化（有投递、有任务就绪、后台工作结束），直到 `done()`；超时返回 `false`。
/// 后台线程先改好 `done` 看的状态再投递，就不会错过（测试工具等图片解码完用）
pub(crate) fn wait_until(timeout: Duration, done: impl Fn() -> bool) -> bool {
    let deadline = Instant::now() + timeout;
    let inbox = LOCAL.with(|l| l.inbox.clone());
    let mut state = lock(&inbox.state);
    loop {
        if done() {
            return true;
        }
        let now = Instant::now();
        if now >= deadline {
            return false;
        }
        state = inbox.changed.wait_timeout(state, deadline - now).unwrap_or_else(|e| e.into_inner()).0;
    }
}

// ---------- 主线程投递 ----------

/// 往主线程投递工作的句柄：任何线程上都能用（可以复制、带到别的线程），投进来的闭包在主线程上按投递的顺序执行，
/// 在批量更新里，不在任何作用域和窗口里。投递时叫醒事件循环，这一轮就执行；测试工具里在下一帧（或 `settle`）执行。
///
/// 给第三方库接主线程回调用：系统、原生库在别的线程上回调，要在主线程上碰界面的那一半。
/// 闭包要 `Send`，带不进信号；要更新界面，在主线程上用 [`spawn_local`] 等一个通道更顺手，
/// 投递适合"在主线程上做一下"（打开窗口、调只能在主线程调的系统接口、交给主线程上登记的处理器）
///
/// ```no_run
/// let sender = aureole::main_thread_sender();
/// std::thread::spawn(move || {
///     // ……别的线程上的回调……
///     sender.send(aureole::quit);
/// });
/// ```
#[derive(Clone)]
pub struct MainThreadSender {
    inbox: Weak<Inbox>,
}

impl MainThreadSender {
    /// 投递 `job`，在主线程上执行。主线程已经退出时直接丢掉，返回 `false`
    pub fn send(&self, job: impl FnOnce() + Send + 'static) -> bool {
        self.post(job, None)
    }

    pub(crate) fn post(&self, job: impl FnOnce() + Send + 'static, delivered: Option<&AtomicUsize>) -> bool {
        let Some(inbox) = self.inbox.upgrade() else { return false };
        inbox.post(Box::new(job), delivered);
        true
    }
}

impl std::fmt::Debug for MainThreadSender {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("MainThreadSender")
    }
}

/// 投递到这个线程（一般是主线程）的句柄；在后台任务里调用时是发出它的线程的
pub fn main_thread_sender() -> MainThreadSender {
    MainThreadSender { inbox: Arc::downgrade(&current_inbox()) }
}

fn poll_local(local: &Local, id: LocalId) {
    let taken = local.tasks.borrow_mut().get_mut(id).and_then(|e| {
        let future = e.future.take()?;
        e.wake.queued.swap(false, Ordering::Acquire);
        Some((future, e.scope, e.window, Waker::from(e.wake.clone())))
    });
    // 已经结束、被取消，或者重复唤醒
    let Some((mut future, scope, window, waker)) = taken else { return };
    let mut poll = || untracked(|| future.as_mut().poll(&mut Context::from_waker(&waker)));
    let in_scope = || match scope {
        Some(scope) => scope.run(poll),
        None => poll(),
    };
    let result = match window {
        Some(window) => run_in_window(window, in_scope),
        None => in_scope(),
    };
    if result.is_ready() {
        let entry = local.tasks.borrow_mut().remove(id);
        drop(entry);
    } else if let Some(entry) = local.tasks.borrow_mut().get_mut(id) {
        entry.future = Some(future);
        return;
    }
    // 结束了，或者轮询期间被取消了：在借用之外析构
    drop(future);
}

// ---------- 后台：执行器 ----------

/// 后台执行器：[`spawn`]、[`spawn_blocking`]（以及 [`crate::resource`] 的请求）把工作交给它。
///
/// - 内置的是 [`PoolSpawner`]：按需开线程的计算池和阻塞池，没有任务时没有线程在工作；
/// - `tokio` 特性有 `TokioSpawner`：交给 tokio 运行时，依赖 tokio 的 future（reqwest、sqlx……）也能直接 `spawn`；
/// - 别的运行时自己实现这两个方法。
///
/// 每个线程（一般就是主线程）用一个执行器，后台任务里再发出的任务交给发出它的线程的那一个。
/// 应用用 `App::spawner` 换掉，测试和别的线程用 [`set_spawner`]。
///
/// 交来的 future 已经包好了：接住 panic、检查取消、把结果交回主线程、记在发出它的线程头上（测试工具等得到），
/// 执行器只管轮询到完成。取消时 future 会被唤醒，下一次轮询就结束，所以执行器不用实现取消。
/// 运行时关闭、没轮询完就丢掉 future 也可以：等结果的一方按 panic 收到"任务没有完成就被丢弃了"
///
/// ```no_run
/// use std::sync::Arc;
/// use aureole::{PoolSpawner, Spawner, SendFuture, BlockingJob};
///
/// /// 数一数发出了多少任务，再交给内置的线程池
/// struct Counting(Arc<std::sync::atomic::AtomicUsize>);
///
/// impl Spawner for Counting {
///     fn spawn(&self, future: SendFuture) {
///         self.0.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
///         PoolSpawner.spawn(future);
///     }
///     fn spawn_blocking(&self, job: BlockingJob) {
///         PoolSpawner.spawn_blocking(job);
///     }
/// }
/// ```
pub trait Spawner: Send + Sync + 'static {
    /// 在后台轮询 `future` 直到完成；它被唤醒时要再轮询它。可以在任何线程上调用，调用方可能正拿着别的锁，
    /// 所以不要在这里同步地轮询
    fn spawn(&self, future: SendFuture);
    /// 在可以长时间阻塞的线程上运行 `job`（大量计算、同步读写文件），不占运行 future 的线程
    fn spawn_blocking(&self, job: BlockingJob);
}

/// 内置的执行器：两个按需开线程的线程池。future 在计算池上轮询（`aureole-async-N`，线程数是核数，限制在 2 到 8），
/// 阻塞的工作在阻塞池上（`aureole-blocking-N`，最多 64 个）。有活又没有空闲线程时开新线程，空闲久了的线程退出，
/// 没有任务时没有线程在工作。
///
/// 计算池没有 IO 反应器和计时器：依赖 tokio 的 future 放进来会 panic（"没有 tokio 运行时"），
/// 那种要换成 `TokioSpawner` 或者用 `spawn_tokio`。[`sleep`] 在哪个执行器上都能用
#[derive(Clone, Copy, Debug, Default)]
pub struct PoolSpawner;

impl Spawner for PoolSpawner {
    fn spawn(&self, future: SendFuture) {
        let task = Arc::new(BgTask { future: Mutex::new(Some(future)), scheduled: AtomicBool::new(false) });
        task.schedule();
    }

    fn spawn_blocking(&self, job: BlockingJob) {
        blocking_pool().execute(job);
    }
}

/// 为这个线程换上执行器：之后在这个线程上发出的后台任务（和它们里面再发出的）都交给它，已经发出的不受影响。
/// 应用一般用 `App::spawner`（运行时在事件循环开始前在主线程调用这里）；测试可以在自己的线程上换
pub fn set_spawner(spawner: impl Spawner) {
    let spawner: Arc<dyn Spawner> = Arc::new(spawner);
    LOCAL.with(|l| lock(&l.inbox.state).spawner = Some(spawner));
}

/// 这个线程正在用的执行器（后台任务里是发出它的线程的那一个），第三方库可以直接把自己的 future 交给它
/// （结果不交回主线程，要交回用 [`spawn`]）
pub fn spawner() -> Arc<dyn Spawner> {
    lock(&current_inbox().state).spawner.clone().unwrap_or_else(|| Arc::new(PoolSpawner))
}

/// 交给 `spawner`；`None` 是内置的线程池（不经过虚调用）
fn dispatch(spawner: Option<Arc<dyn Spawner>>, future: SendFuture) {
    match spawner {
        Some(spawner) => spawner.spawn(future),
        None => PoolSpawner.spawn(future),
    }
}

/// 包住交给执行器的 future：每次轮询都算在发出它的线程头上（里面再发出的任务、`sleep` 也是），测试工具才等得到
struct Homed<F> {
    future: F,
    inbox: Arc<Inbox>,
}

impl<F: Future + Unpin> Future for Homed<F> {
    type Output = F::Output;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<F::Output> {
        let this = &mut *self;
        with_inbox(&this.inbox, || Pin::new(&mut this.future).poll(cx))
    }
}

// ---------- 后台：线程池 ----------

/// 按需开线程的线程池：有活、又没有空闲线程时开新线程（不超过上限）；空闲超过 `keep_alive` 的线程退出。
///
/// 出错不拖垮应用：每个活外面包着 `catch_unwind`，panic 记一条错误，线程接着干活；万一线程还是因为 panic 退出了
/// （框架自己的代码出错），退出时补上一个新线程，排着的活照样有人做
pub(crate) struct Pool {
    name: &'static str,
    max: usize,
    keep_alive: Duration,
    state: Mutex<PoolState>,
    available: Condvar,
}

#[derive(Default)]
struct PoolState {
    jobs: VecDeque<BlockingJob>,
    threads: usize,
    idle: usize,
    spawned: usize,
}

impl Pool {
    pub(crate) const fn new(name: &'static str, max: usize, keep_alive: Duration) -> Self {
        Self {
            name,
            max,
            keep_alive,
            state: Mutex::new(PoolState { jobs: VecDeque::new(), threads: 0, idle: 0, spawned: 0 }),
            available: Condvar::new(),
        }
    }

    pub(crate) fn execute(&'static self, job: BlockingJob) {
        let mut state = lock(&self.state);
        state.jobs.push_back(job);
        if state.idle > 0 {
            self.available.notify_one();
        }
        if state.jobs.len() > state.idle && state.threads < self.max {
            self.start_thread(state);
        }
    }

    /// 开一个线程（调用方已经确认没到上限）
    fn start_thread(&'static self, mut state: MutexGuard<'_, PoolState>) {
        state.threads += 1;
        state.spawned += 1;
        let name = format!("{}-{}", self.name, state.spawned);
        drop(state);
        if std::thread::Builder::new().name(name).spawn(move || self.work()).is_err() {
            lock(&self.state).threads -= 1;
        }
    }

    fn work(&'static self) {
        // 线程因为 panic 退出时补上一个（正常退出时它什么都不做）
        let _respawn = Respawn(self);
        let mut state = lock(&self.state);
        loop {
            if let Some(job) = state.jobs.pop_front() {
                drop(state);
                // 开发工具在模拟慢的 CPU：干完按用的 CPU 时间多等几倍（没开时只读一个原子量）
                #[cfg(feature = "inspect")]
                let work = crate::simulate::begin(crate::simulate::Lane::Worker);
                // 交来的活（任务、解码）一般自己接住了 panic；没接住的在这里接住，线程不会因此退出
                if let Err(panic) = catch_unwind(AssertUnwindSafe(job)) {
                    tracing::error!(pool = self.name, "后台线程上的工作 panic 了：{}", panic_message(&*panic));
                }
                #[cfg(feature = "inspect")]
                work.end();
                state = lock(&self.state);
                continue;
            }
            state.idle += 1;
            let (guard, wait) = self.available.wait_timeout(state, self.keep_alive).unwrap_or_else(|e| e.into_inner());
            state = guard;
            state.idle -= 1;
            if wait.timed_out() && state.jobs.is_empty() {
                state.threads -= 1;
                return;
            }
        }
    }
}

/// 线程池的线程因为 panic 退出（展开到线程函数外面）时，记一条错误、补上一个线程接着做排着的活
struct Respawn(&'static Pool);

impl Drop for Respawn {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            return;
        }
        let pool = self.0;
        let mut state = lock(&pool.state);
        state.threads -= 1;
        tracing::error!(pool = pool.name, "线程池的线程 panic 退出了，补上一个新线程");
        if !state.jobs.is_empty() && state.threads < pool.max {
            pool.start_thread(state);
        }
    }
}

/// 运行 future 的线程池：future 不该阻塞，线程数不超过核数
fn async_pool() -> &'static Pool {
    static POOL: OnceLock<Pool> = OnceLock::new();
    POOL.get_or_init(|| {
        let cores = std::thread::available_parallelism().map_or(4, |n| n.get());
        Pool::new("aureole-async", cores.clamp(2, 8), Duration::from_secs(30))
    })
}

/// 运行阻塞代码的线程池：可以同时阻塞很多个
fn blocking_pool() -> &'static Pool {
    static POOL: OnceLock<Pool> = OnceLock::new();
    POOL.get_or_init(|| Pool::new("aureole-blocking", 64, Duration::from_secs(10)))
}

/// 计算池上的一个 future
struct BgTask {
    future: Mutex<Option<SendFuture>>,
    /// 已经排进线程池、还没开始轮询
    scheduled: AtomicBool,
}

impl Wake for BgTask {
    fn wake(self: Arc<Self>) {
        self.schedule();
    }

    fn wake_by_ref(self: &Arc<Self>) {
        self.schedule();
    }
}

impl BgTask {
    fn schedule(self: &Arc<Self>) {
        if !self.scheduled.swap(true, Ordering::AcqRel) {
            let task = self.clone();
            async_pool().execute(Box::new(move || task.run()));
        }
    }

    fn run(self: Arc<Self>) {
        // 先清标记：轮询期间被唤醒会再排一次，等这次轮询完再轮询
        self.scheduled.store(false, Ordering::Release);
        let mut slot = lock(&self.future);
        let Some(future) = slot.as_mut() else { return };
        let waker = Waker::from(self.clone());
        if future.as_mut().poll(&mut Context::from_waker(&waker)).is_ready() {
            let finished = slot.take();
            drop(slot);
            drop(finished);
        }
    }
}

/// 后台任务的结果，在后台线程和等它的一方之间传递
struct Slot<T> {
    registration: Option<CleanupRegistration>,
    state: Mutex<SlotState<T>>,
    cancelled: AtomicBool,
    inbox: Arc<Inbox>,
}

enum Canceller {
    Poll(Waker),
    #[cfg(feature = "tokio")]
    Abort(tokio::task::AbortHandle),
}

impl Canceller {
    fn wake(self) {
        match self {
            Self::Poll(waker) => waker.wake(),
            #[cfg(feature = "tokio")]
            Self::Abort(handle) => handle.abort(),
        }
    }
}

struct SlotState<T> {
    result: Option<Result<T, Panic>>,
    finished: bool,
    /// 等结果的一方
    waiter: Option<Waker>,
    /// 取消时唤醒后台的 future，让它尽快被丢弃
    canceller: Option<Canceller>,
}

impl<T> Slot<T> {
    /// 在 `inbox` 名下开始一项后台工作，同时取出交给哪个执行器
    fn new(inbox: Arc<Inbox>) -> (Arc<Self>, Option<Arc<dyn Spawner>>)
    where
        T: Send + 'static,
    {
        let spawner = inbox.begin();
        let slot = Arc::new_cyclic(|weak: &Weak<Self>| {
            let registration = if in_background() {
                None
            } else {
                let weak = weak.clone();
                CleanupRegistration::new(move || {
                    if let Some(slot) = weak.upgrade() { slot.cancel(); }
                })
            };
            let state = SlotState { result: None, finished: false, waiter: None, canceller: None };
            Self { registration, state: Mutex::new(state), cancelled: AtomicBool::new(false), inbox }
        });
        (slot, spawner)
    }

    /// 轮询没完成：记下这次的唤醒器，取消时用它唤醒后台的 future（下一次轮询看到取消标记就结束）。
    /// 自定义执行器可以在两次 poll 之间更换任务。只唤醒最新一次，Tokio 的专用取消句柄则始终优先。
    fn park(&self, waker: &Waker) {
        let mut state = lock(&self.state);
        let replace = match &state.canceller {
            None => true,
            Some(Canceller::Poll(previous)) => !previous.will_wake(waker),
            #[cfg(feature = "tokio")]
            Some(Canceller::Abort(_)) => false,
        };
        let previous = if replace && !state.finished && !self.is_cancelled() {
            state.canceller.replace(Canceller::Poll(waker.clone()))
        } else {
            None
        };
        drop(state);
        drop(previous);
        // 可能刚好在检查取消标记之后、记下唤醒器之前被取消：那次取消没唤醒任何人，这里补上
        if self.is_cancelled() {
            waker.wake_by_ref();
        }
    }

    fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Acquire)
    }

    /// 结束；`None` 表示被取消。只有第一次有效
    fn finish(&self, result: Option<Result<T, Panic>>) {
        let mut state = lock(&self.state);
        if state.finished {
            return;
        }
        state.finished = true;
        if !self.is_cancelled() {
            state.result = result;
        }
        let waiter = state.waiter.take();
        let canceller = state.canceller.take();
        drop(state);
        // 外部执行器可能在释放唤醒器时 panic，不得跳过等待方和收件箱计数。
        let mut panics = Panics::default();
        panics.catch(|| drop(canceller));
        if let Some(waiter) = waiter {
            wake_from_worker(waiter);
        }
        self.inbox.end();
        if !std::thread::panicking() { panics.resume(); }
    }

    fn cancel(&self) {
        let mut state = lock(&self.state);
        self.cancelled.store(true, Ordering::Release);
        // 不等待正在运行的阻塞闭包退出。所有唤醒和析构都在放开锁后执行。
        let waiter = state.waiter.take();
        let result = state.result.take();
        let canceller = state.canceller.take();
        drop(state);
        let mut panics = Panics::default();
        panics.catch(|| drop(result));
        if let Some(canceller) = canceller {
            panics.catch(|| canceller.wake());
        }
        if let Some(waiter) = waiter {
            panics.catch(|| waiter.wake());
        }
        if !std::thread::panicking() { panics.resume(); }
    }

    fn poll_result(&self, cx: &mut Context<'_>) -> Poll<Result<T, TaskFailure>> {
        let mut state = lock(&self.state);
        match state.result.take() {
            Some(result) => Poll::Ready(result.map_err(TaskFailure::Panic)),
            None if self.is_cancelled() => Poll::Ready(Err(TaskFailure::Cancelled)),
            None if state.waiter.as_ref().is_some_and(|old| old.will_wake(cx.waker())) => Poll::Pending,
            None => {
                let previous = state.waiter.replace(cx.waker().clone());
                drop(state);
                drop(previous);
                Poll::Pending
            }
        }
    }
}

/// 包住用户的 future：接住 panic、检查取消，结束时把结果放进 [`Slot`]
struct Body<F: Future> {
    future: Option<Pin<Box<F>>>,
    slot: Arc<Slot<F::Output>>,
}

impl<F: Future> Future for Body<F> {
    type Output = ();

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
        let this = &mut *self;
        let Some(future) = this.future.as_mut() else { return Poll::Ready(()) };
        let result = if this.slot.is_cancelled() {
            None
        } else {
            match catch_unwind(AssertUnwindSafe(|| future.as_mut().poll(cx))) {
                Ok(Poll::Pending) => {
                    this.slot.park(cx.waker());
                    return Poll::Pending;
                }
                Ok(Poll::Ready(value)) => Some(Ok(value)),
                Err(panic) => Some(Err(panic)),
            }
        };
        // 先丢掉 future（释放它占着的资源），再宣布结束：结束了就保证 future 已经析构
        let future = this.future.take();
        let _ = catch_unwind(AssertUnwindSafe(move || drop(future)));
        this.slot.finish(result);
        Poll::Ready(())
    }
}

/// 没轮询完就被丢弃（tokio 的 abort、运行时关闭）：同样先析构 future 再宣布结束。
/// 不是被取消的（运行时关闭）按 panic 处理，`.await` 的一方不会一直等下去
impl<F: Future> Drop for Body<F> {
    fn drop(&mut self) {
        let Some(future) = self.future.take() else { return };
        let _ = catch_unwind(AssertUnwindSafe(move || drop(future)));
        let result = (!self.slot.is_cancelled()).then(|| Err(Box::new("任务没有完成就被丢弃了（运行时已经关闭）") as Panic));
        self.slot.finish(result);
    }
}

pub(crate) enum TaskFailure {
    Cancelled,
    Panic(Panic),
}

/// 等待后台任务时，创建任务的作用域已经取消它。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TaskCancelled;

impl std::fmt::Display for TaskCancelled {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("后台任务已取消")
    }
}

impl std::error::Error for TaskCancelled {}

/// 后台任务（[`spawn`]、[`spawn_blocking`] 返回）。
///
/// - `.await` 拿到结果（在 [`spawn_local`] 或另一个后台任务里）；后台 panic 时 `.await` 的一方也 panic。
/// - [`Task::then`] 在主线程处理结果；后台 panic 时不调用（panic 信息已经打印在终端）。
/// - `.await` 成功返回 `Ok(value)`，创建它的作用域取消任务时返回 `Err(TaskCancelled)`，不调用 `then`。
pub struct Task<T> {
    slot: Arc<Slot<T>>,
}

impl<T: Send + 'static> Task<T> {
    /// 完成后在主线程调用 `f`：在调用 `then` 时的作用域和窗口里、在批量更新里，可以直接写信号。
    /// 只能在主线程调用。作用域释放时连同任务一起取消。`f` 的返回值不用
    pub fn then<R>(self, f: impl FnOnce(T) -> R + 'static) -> LocalTask {
        spawn_local(async move {
            match self.result().await {
                Ok(value) => drop(f(value)),
                Err(TaskFailure::Cancelled) => {}
                Err(TaskFailure::Panic(panic)) => tracing::error!("后台任务 panic 了，then 的处理器不调用：{}", panic_message(&*panic)),
            }
        })
    }

    /// 取消：还没开始的不再开始；`spawn` 的 future 被丢弃；`spawn_blocking` 已经在运行的闭包会跑完，结果丢掉
    pub fn cancel(self) {
        self.slot.cancel();
    }

    /// 已经结束（完成、panic 或被取消）
    pub fn is_finished(&self) -> bool {
        lock(&self.slot.state).finished
    }

    /// 供资源和回调分别处理取消与后台异常。
    pub(crate) fn result(self) -> impl Future<Output = Result<T, TaskFailure>> {
        std::future::poll_fn(move |cx| self.slot.poll_result(cx))
    }
}

impl<T> Future for Task<T> {
    type Output = Result<T, TaskCancelled>;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        match self.slot.poll_result(cx) {
            Poll::Ready(Ok(value)) => Poll::Ready(Ok(value)),
            Poll::Ready(Err(TaskFailure::Cancelled)) => Poll::Ready(Err(TaskCancelled)),
            Poll::Ready(Err(TaskFailure::Panic(panic))) => resume_unwind(panic),
            Poll::Pending => Poll::Pending,
        }
    }
}

// 结果尚未被等待方取走时仍要能取消。最后一个引用释放后再撤销登记；
// 后台线程没有权限访问主线程的响应式树，把销毁动作投递回主线程。
impl<T> Drop for Slot<T> {
    fn drop(&mut self) {
        if let Some(registration) = self.registration.take()
            && !registration.is_local()
        {
            self.inbox.post(Box::new(move || drop(registration)), None);
        }
    }
}

/// 在后台运行 future，结果必须是 `Send`（界面句柄带不进去）。交给这个线程的执行器（[`Spawner`]，
/// 默认是内置的计算池；后台任务里是发出它的线程的那一个）。
/// 马上开始执行；用 [`Task::then`] 或 `.await` 拿结果。在主线程调用时归当前作用域所有，作用域释放时取消。
/// 在后台任务里也能调用
pub fn spawn<F>(future: F) -> Task<F::Output>
where
    F: Future + Send + 'static,
    F::Output: Send + 'static,
{
    let inbox = current_inbox();
    let (slot, spawner) = Slot::new(inbox.clone());
    let body = Body { future: Some(Box::pin(future)), slot: slot.clone() };
    dispatch(spawner, Box::pin(Homed { future: body, inbox }));
    Task { slot }
}

/// 在后台线程上运行阻塞的代码（大量计算、同步读写文件），不占用运行 future 的线程
/// （交给执行器的 [`Spawner::spawn_blocking`]，默认是内置的阻塞池）。
/// 结果必须是 `Send`。归属和取消同 [`spawn`]
pub fn spawn_blocking<T, F>(f: F) -> Task<T>
where
    F: FnOnce() -> T + Send + 'static,
    T: Send + 'static,
{
    let inbox = current_inbox();
    let (slot, spawner) = Slot::new(inbox.clone());
    let mut body = BlockingBody { f: Some(f), slot: slot.clone(), inbox };
    let job: BlockingJob = Box::new(move || body.run());
    match spawner {
        Some(spawner) => spawner.spawn_blocking(job),
        None => PoolSpawner.spawn_blocking(job),
    }
    Task { slot }
}

/// 包住阻塞的闭包，同 [`Body`]：检查取消、接住 panic，结束时把结果放进 [`Slot`]
struct BlockingBody<F: FnOnce() -> T, T> {
    f: Option<F>,
    slot: Arc<Slot<T>>,
    inbox: Arc<Inbox>,
}

impl<F: FnOnce() -> T, T> BlockingBody<F, T> {
    fn run(&mut self) {
        let Some(f) = self.f.take() else { return };
        let result = if self.slot.is_cancelled() {
            // 即使捕获的资源在析构时 panic，也要向收件箱归还 pending。
            let _ = catch_unwind(AssertUnwindSafe(move || drop(f)));
            None
        } else {
            Some(with_inbox(&self.inbox, || catch_unwind(AssertUnwindSafe(f))))
        };
        self.slot.finish(result);
    }
}

/// 执行器没运行就丢掉了（运行时关闭）：同 [`Body`] 的 `Drop`，按 panic 交回
impl<F: FnOnce() -> T, T> Drop for BlockingBody<F, T> {
    fn drop(&mut self) {
        let Some(f) = self.f.take() else { return };
        let _ = catch_unwind(AssertUnwindSafe(move || drop(f)));
        let result = (!self.slot.is_cancelled()).then(|| Err(Box::new("任务没有完成就被丢弃了（运行时已经关闭）") as Panic));
        self.slot.finish(result);
    }
}

/// 后台任务和计时线程共享的唤醒边界。外部执行器的 Waker 出错也要归还待处理计数。
fn wake_from_worker(waker: Waker) {
    if let Err(payload) = catch_unwind(AssertUnwindSafe(|| waker.wake())) {
        tracing::error!("后台唤醒等待者失败：{}", panic_message(&*payload));
    }
}

// ---------- 测试工具 ----------

/// 执行就绪的本地任务，等这个线程发出的后台工作（任务、sleep）全部结束，直到没有事可做。
/// 超时返回 `false`
pub fn settle(timeout: Duration) -> bool {
    let start = Instant::now();
    let inbox = LOCAL.with(|l| l.inbox.clone());
    loop {
        run_ready_tasks();
        let mut state = lock(&inbox.state);
        // 自唤醒任务或持续投递会让收件箱永不空闲，每一批也必须检查超时。
        loop {
            if state.is_idle() && state.pending == 0 { return true; }
            let remaining = timeout.saturating_sub(start.elapsed());
            if remaining.is_zero() { return false; }
            if !state.is_idle() { break; }
            state = inbox.changed.wait_timeout(state, remaining).unwrap_or_else(|e| e.into_inner()).0;
        }
    }
}
