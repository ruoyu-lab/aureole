//! 等内核、页面答复的 future：内核在它的线程上做完（读 Cookie、清缓存）、页面的脚本算完、DevTools 命令有了结果时，
//! 这里把结果交给等着的人。
//!
//! 答复的一方（[`Responder`]）能跨线程；没答复就被放掉时按 [`WebError::Closed`] 答复（网页关了、渲染进程退出了、
//! 内核关了），等的一方不会一直等。

use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError};
use std::task::{Context, Poll, Waker};

use crate::WebError;

struct State<T> {
    value: Option<Result<T, WebError>>,
    waker: Option<Waker>,
}

/// 等一件事的结果：读写 Cookie、清缓存、执行脚本、DevTools 命令、截图、存成 PDF……
/// 在主线程上 `.await`（`spawn_local` 里），得到 `Result<T, WebError>`；不等的话结果丢掉，事照样做完
#[must_use = "不等它的话结果就丢了"]
pub struct Reply<T> {
    state: Arc<Mutex<State<T>>>,
}

/// 答复 [`Reply`] 的一方
pub(crate) struct Responder<T> {
    state: Option<Arc<Mutex<State<T>>>>,
}

fn lock<T>(state: &Mutex<State<T>>) -> std::sync::MutexGuard<'_, State<T>> {
    state.lock().unwrap_or_else(PoisonError::into_inner)
}

/// 一对：等的一方、答复的一方
pub(crate) fn reply<T>() -> (Reply<T>, Responder<T>) {
    let state = Arc::new(Mutex::new(State { value: None, waker: None }));
    (Reply { state: state.clone() }, Responder { state: Some(state) })
}

impl<T> Reply<T> {
    /// 马上就有结果的（网页没打开、参数不对）
    pub(crate) fn ready(value: Result<T, WebError>) -> Self {
        let (reply, responder) = reply();
        responder.respond(value);
        reply
    }

    /// 已经有结果了（不等，看一眼）：没有时 `None`，有的话拿走
    pub fn try_take(&self) -> Option<Result<T, WebError>> {
        lock(&self.state).value.take()
    }
}

impl<T> Responder<T> {
    /// 答复（只答一次：答复以后再放掉不会再答）
    pub(crate) fn respond(mut self, value: Result<T, WebError>) {
        self.send(value);
    }

    /// 答复成功的结果
    #[cfg_attr(any(target_os = "ios", target_os = "android"), allow(dead_code))]
    pub(crate) fn ok(self, value: T) {
        self.respond(Ok(value));
    }

    fn send(&mut self, value: Result<T, WebError>) {
        let Some(state) = self.state.take() else { return };
        let waker = {
            let mut state = lock(&state);
            state.value = Some(value);
            state.waker.take()
        };
        if let Some(waker) = waker {
            waker.wake();
        }
    }
}

impl<T> Drop for Responder<T> {
    fn drop(&mut self) {
        self.send(Err(WebError::Closed));
    }
}

impl<T> Future for Reply<T> {
    type Output = Result<T, WebError>;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let mut state = lock(&self.state);
        match state.value.take() {
            Some(value) => Poll::Ready(value),
            None => {
                state.waker = Some(cx.waker().clone());
                Poll::Pending
            }
        }
    }
}
