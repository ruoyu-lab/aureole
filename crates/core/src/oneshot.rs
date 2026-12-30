//! 交给系统那一侧、等它回调一次的结果（选文件、选照片、安全存储、生物识别、定位……）。
//!
//! 系统那一侧可以在别的线程上回调（对话框、钥匙串、门户都有自己的线程）：回调只放下结果、唤醒等它的任务，
//! 任务回到主线程再继续。

use std::future::Future;
use std::marker::PhantomData;
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard};
use std::task::{Context, Poll, Waker};

/// 系统那一侧做完时调用的回调（任何线程）
pub type Done<T> = Box<dyn FnOnce(T) + Send>;

/// 把回调交给 `start`（它马上开始，比如弹出对话框），返回等结果的 future
pub(crate) fn wait<T: Send + 'static>(start: impl FnOnce(Done<T>)) -> Waiting<T> {
    let state = Arc::new(Mutex::new(State { result: None, waker: None }));
    let shared = Arc::downgrade(&state);
    start(Box::new(move |value: T| {
        // 窗口或等待者已关闭时，不再保留等待队列，也不投递迟到的系统结果。
        let Some(shared) = shared.upgrade() else { return };
        let waker = {
            let mut state = lock(&shared);
            state.result = Some(value);
            state.waker.take()
        };
        if let Some(waker) = waker {
            waker.wake();
        }
    }));
    Waiting { state, _main_thread: PhantomData }
}

struct State<T> {
    result: Option<T>,
    waker: Option<Waker>,
}

fn lock<T>(state: &Mutex<State<T>>) -> MutexGuard<'_, State<T>> {
    state.lock().unwrap_or_else(|e| e.into_inner())
}

/// 等系统那一侧的结果
pub(crate) struct Waiting<T> {
    state: Arc<Mutex<State<T>>>,
    /// 只在主线程等（不是 `Send`）：结果虽然从别的线程交回来，等它的任务要留在主线程
    _main_thread: PhantomData<*const ()>,
}

impl<T> Future for Waiting<T> {
    type Output = T;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<T> {
        let mut state = lock(&self.state);
        match state.result.take() {
            Some(value) => Poll::Ready(value),
            None => {
                let old = state.waker.replace(cx.waker().clone());
                drop(state);
                drop(old);
                Poll::Pending
            }
        }
    }
}
