//! 异步等待的真实计时线程和虚拟时间队列。两种时钟都按到期时间和编号取消。
use std::collections::BTreeMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::task::{Context, Poll, Waker};
use std::time::Duration;

use crate::Instant;
use reactive::Panics;
use super::{Inbox, LOCAL, current_inbox, lock, wake_from_worker};

/// 等一段时间再继续。主线程任务和后台任务里都能用，等待时不占线程。
///
/// 读统一的时钟（和定时器、动画同一个）：真实时间由一个计时线程唤醒（主线程卡住也不耽误后台任务里的 `sleep`）；
/// 测试工具里跟虚拟时间走，由 `Harness::advance`、`Harness::frame` 推进（后台任务里的也是，按发出它的线程的时钟）。
/// 虚拟时间的 `sleep` 不算没做完的后台工作：`settle` 不推进时间，不等它
pub fn sleep(duration: Duration) -> Sleep {
    let inbox = current_inbox();
    let virtual_now = lock(&inbox.state).virtual_time;
    let deadline = match virtual_now {
        Some(now) => Deadline::Virtual(now.saturating_add(duration)),
        None => Instant::now().checked_add(duration).map_or(Deadline::Never, Deadline::Real),
    };
    Sleep { deadline, inbox, entry: None }
}

/// [`sleep`] 返回的 future
pub struct Sleep {
    deadline: Deadline,
    /// 发出它的线程的收件箱：虚拟时间的 `sleep` 登记在这里
    inbox: Arc<Inbox>,
    entry: Option<SleepSlot>,
}

#[derive(Clone, Copy)]
enum Deadline {
    Real(Instant),
    Virtual(Duration),
    /// 超出当前平台能表示的时刻，仍然允许取消。
    Never,
}

/// 睡下以后在哪里登记着
enum SleepSlot {
    /// 计时线程的表：编号和到期时要唤醒的
    Real((Instant, u64), Arc<SleepEntry>),
    /// 收件箱里虚拟时间的表：编号
    Virtual((Duration, u64)),
}

struct SleepEntry {
    waker: Mutex<Option<Waker>>,
    done: AtomicBool,
    inbox: Arc<Inbox>,
}

impl SleepEntry {
    /// 到期：先唤醒再结束（见 [`Inbox::end`]）
    fn fire(&self) {
        if !self.done.swap(true, Ordering::AcqRel) {
            let waker = lock(&self.waker).take();
            if let Some(waker) = waker {
                wake_from_worker(waker);
            }
            self.inbox.end();
        }
    }
}

impl Future for Sleep {
    type Output = ();

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
        match self.deadline {
            Deadline::Real(deadline) => self.poll_real(deadline, cx),
            Deadline::Virtual(deadline) => self.poll_virtual(deadline, cx),
            Deadline::Never => Poll::Pending,
        }
    }
}

impl Sleep {
    fn poll_real(&mut self, deadline: Instant, cx: &mut Context<'_>) -> Poll<()> {
        if let Some(SleepSlot::Real(_, entry)) = &self.entry {
            if entry.done.load(Ordering::Acquire) {
                return Poll::Ready(());
            }
            let old = lock(&entry.waker).replace(cx.waker().clone());
            drop(old);
            // 可能刚好在换唤醒器之前到期：再看一次
            return if entry.done.load(Ordering::Acquire) { Poll::Ready(()) } else { Poll::Pending };
        }
        if Instant::now() >= deadline {
            return Poll::Ready(());
        }
        self.inbox.begin();
        let entry = Arc::new(SleepEntry { waker: Mutex::new(Some(cx.waker().clone())), done: AtomicBool::new(false), inbox: self.inbox.clone() });
        let id = sleepers().add(deadline, entry.clone());
        self.entry = Some(SleepSlot::Real(id, entry));
        Poll::Pending
    }

    /// 虚拟时间：到了就完成；没到就把唤醒器登记（或者换掉）在收件箱的表里，测试工具推进时间时唤醒
    fn poll_virtual(&mut self, deadline: Duration, cx: &mut Context<'_>) -> Poll<()> {
        let mut state = lock(&self.inbox.state);
        if state.virtual_time.is_none_or(|now| now >= deadline) {
            drop(state);
            if let Some(SleepSlot::Virtual(key)) = self.entry.take() {
                let old = lock(&self.inbox.state).virtual_sleeps.remove(&key);
                drop(old);
            }
            return Poll::Ready(());
        }
        let key = if let Some(SleepSlot::Virtual(key)) = self.entry {
            key
        } else {
            state.next_sleep += 1;
            (deadline, state.next_sleep)
        };
        let old = state.virtual_sleeps.insert(key, cx.waker().clone());
        drop(state);
        self.entry = Some(SleepSlot::Virtual(key));
        drop(old);
        Poll::Pending
    }
}

impl Drop for Sleep {
    fn drop(&mut self) {
        match self.entry.take() {
            Some(SleepSlot::Real(key, entry)) if !entry.done.swap(true, Ordering::AcqRel) => {
                sleepers().remove(key);
                entry.inbox.end();
            }
            Some(SleepSlot::Virtual(key)) => {
                let old = lock(&self.inbox.state).virtual_sleeps.remove(&key);
                drop(old);
            }
            _ => {}
        }
    }
}

/// 测试工具改了这个线程的虚拟时间：后台线程上的 sleep 也读这里。
pub(crate) fn set_virtual_time(seconds: f64) {
    LOCAL.with(|l| lock(&l.inbox.state).virtual_time = Some(Duration::from_secs_f64(seconds.max(0.0))));
}

/// 真实和虚拟时钟都只取到期的前缀，唤醒器一律在锁外执行或销毁。
fn take_due<K: Ord + Copy, V>(entries: &mut BTreeMap<(K, u64), V>, now: K) -> Vec<V> {
    let mut due = Vec::new();
    while entries.first_key_value().is_some_and(|(&(deadline, _), _)| deadline <= now) {
        due.push(entries.pop_first().unwrap().1);
    }
    due
}

pub(crate) fn wake_virtual_sleeps(now: Duration, panics: &mut Panics) -> (bool, Option<Duration>) {
    let (due, next) = LOCAL.with(|l| {
        let mut state = lock(&l.inbox.state);
        let due = take_due(&mut state.virtual_sleeps, now);
        let next = state.virtual_sleeps.first_key_value().map(|(&(at, _), _)| at.saturating_sub(now));
        (due, next)
    });
    let woke = !due.is_empty();
    for waker in due {
        panics.catch(move || waker.wake());
    }
    (woke, next)
}

/// 一个计时线程管所有 sleep：睡到最早的到期时间，没有 sleep 时一直睡
struct Sleepers {
    state: Mutex<SleepersState>,
    changed: Condvar,
}

#[derive(Default)]
struct SleepersState {
    entries: BTreeMap<(Instant, u64), Arc<SleepEntry>>,
    next: u64,
    started: bool,
}

fn sleepers() -> &'static Sleepers {
    static SLEEPERS: OnceLock<Sleepers> = OnceLock::new();
    SLEEPERS.get_or_init(|| Sleepers { state: Mutex::default(), changed: Condvar::new() })
}

impl Sleepers {
    fn remove(&self, key: (Instant, u64)) {
        let mut state = lock(&self.state);
        let earliest = state.entries.first_key_value().is_some_and(|(k, _)| *k == key);
        let old = state.entries.remove(&key);
        drop(state);
        if earliest { self.changed.notify_one(); }
        drop(old);
    }

    fn add(&'static self, deadline: Instant, entry: Arc<SleepEntry>) -> (Instant, u64) {
        let mut state = lock(&self.state);
        state.next += 1;
        let key = (deadline, state.next);
        let earliest = state.entries.first_key_value().is_none_or(|(k, _)| key < *k);
        state.entries.insert(key, entry);
        if !state.started {
            state.started = true;
            std::thread::Builder::new().name("aureole-sleep".into()).spawn(move || self.run()).expect("启动计时线程失败");
        }
        drop(state);
        if earliest { self.changed.notify_one(); }
        key
    }

    fn run(&'static self) {
        let mut state = lock(&self.state);
        loop {
            let now = Instant::now();
            let due = take_due(&mut state.entries, now);
            if !due.is_empty() {
                drop(state);
                due.iter().for_each(|entry| entry.fire());
                state = lock(&self.state);
                continue;
            }
            state = match state.entries.first_key_value() {
                Some((&(deadline, _), _)) => self.changed.wait_timeout(state, deadline - now).unwrap_or_else(|e| e.into_inner()).0,
                None => self.changed.wait(state).unwrap_or_else(|e| e.into_inner()),
            };
        }
    }
}
