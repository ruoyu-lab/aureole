//! 在调用线程等待 GPU 初始化和校验完成。每次等待独占一个信号，
//! 不占用线程 park/unpark 的令牌，也不用开启异步运行时。

use std::cell::RefCell;
use std::future::Future;
use std::pin::{Pin, pin};
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::task::{Context, Poll, Wake, Waker};

const IDLE: u8 = 0;
const WAITING: u8 = 1;
const NOTIFIED: u8 = 2;

#[derive(Default)]
struct Signal {
    state: AtomicU8,
    lock: Mutex<()>,
    ready: Condvar,
}

impl Wake for Signal {
    fn wake(self: Arc<Self>) {
        self.wake_by_ref();
    }

    fn wake_by_ref(self: &Arc<Self>) {
        // 即使已有通知也发布本次唤醒之前的写入。只有对方准备睡眠时才需要锁。
        if self.state.swap(NOTIFIED, Ordering::Release) == WAITING {
            let _guard = self.lock.lock().unwrap();
            self.ready.notify_one();
        }
    }
}

impl Signal {
    fn wait(&self) {
        // poll 期间已经收到唤醒时直接继续。否则先声明要睡眠，再持锁检查并等待，
        // 与通知方配对，覆盖从 poll 返回到进入条件变量之间的唤醒。
        if self.state.swap(IDLE, Ordering::Acquire) == NOTIFIED {
            return;
        }
        if self.state.swap(WAITING, Ordering::Acquire) != NOTIFIED {
            let guard = self.lock.lock().unwrap();
            drop(
                self.ready
                    .wait_while(guard, |_| self.state.load(Ordering::Relaxed) == WAITING)
                    .unwrap(),
            );
        }
        self.state.swap(IDLE, Ordering::Acquire);
    }
}

struct Waiter {
    signal: Arc<Signal>,
    waker: Waker,
}

impl Waiter {
    fn new() -> Self {
        let signal = Arc::new(Signal::default());
        let waker = Waker::from(signal.clone());
        Self { signal, waker }
    }

    fn run<F: Future>(&self, mut future: Pin<&mut F>) -> F::Output {
        let mut cx = Context::from_waker(&self.waker);
        self.signal.state.store(IDLE, Ordering::Relaxed);
        loop {
            match future.as_mut().poll(&mut cx) {
                Poll::Ready(result) => return result,
                Poll::Pending => self.signal.wait(),
            }
        }
    }
}

thread_local! {
    static LOCAL: RefCell<Waiter> = RefCell::new(Waiter::new());
}

pub(crate) fn block_on<F: Future>(future: F) -> F::Output {
    let mut future = pin!(future);
    LOCAL
        .try_with(|local| {
            // 在回调里嵌套等待时，使用独立的信号。
            let Ok(mut waiter) = local.try_borrow_mut() else {
                return Waiter::new().run(future.as_mut());
            };
            // 仅 signal 和 waker 各持有一份时才复用，隔离外部留存的 Waker 和迟到的唤醒。
            if Arc::strong_count(&waiter.signal) != 2 {
                *waiter = Waiter::new();
            }
            waiter.run(future.as_mut())
        })
        // 线程局部存储正在析构时，仍可完成等待。
        .unwrap_or_else(|_| Waiter::new().run(future))
}
