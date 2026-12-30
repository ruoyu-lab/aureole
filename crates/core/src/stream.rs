//! 有界消息流，后台按需等待容量，主线程按批次接收。
use crate::{Cancel, LocalTask, Task, spawn, spawn_local};
use std::collections::HashMap;
use reactive::Panics;
use std::future::poll_fn;
use std::sync::{Arc, Mutex, MutexGuard};
use std::task::{Poll, Waker};

struct Queue<T> {
    messages: Vec<T>,
    capacity: usize,
    receiving: bool,
    receiver: Option<Waker>,
    senders: usize,
    next: u64,
    blocked: HashMap<u64, Waker>,
}

struct Channel<T>(Mutex<Queue<T>>);

impl<T> Channel<T> {
    fn lock(&self) -> MutexGuard<'_, Queue<T>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// 非阻塞发送失败。两种情况都交回原值。
#[derive(Debug, PartialEq, Eq)]
pub enum StreamError<T> {
    /// 缓冲已满，可等待容量或由应用合并。
    Full(T),
    /// 接收方已释放。
    Closed(T),
}

/// 可复制给后台线程的有界发送端。最后一个发送端释放时，主线程交付余下消息再结束。
pub struct StreamSender<T>(Arc<Channel<T>>);

impl<T> Clone for StreamSender<T> {
    fn clone(&self) -> Self {
        self.0.lock().senders += 1;
        Self(self.0.clone())
    }
}

impl<T> Drop for StreamSender<T> {
    fn drop(&mut self) {
        let mut state = self.0.lock();
        state.senders -= 1;
        let wake = if state.senders == 0 { state.receiver.take() } else { None };
        drop(state);
        if let Some(waker) = wake {
            waker.wake();
        }
    }
}

struct Waiting<'a, T> {
    channel: &'a Channel<T>,
    id: Option<u64>,
}

impl<T> Drop for Waiting<'_, T> {
    fn drop(&mut self) {
        if let Some(id) = self.id {
            let previous = self.channel.lock().blocked.remove(&id);
            drop(previous);
        }
    }
}

impl<T> StreamSender<T> {
    /// 尝试发送，不阻塞，也不会覆盖旧消息。
    pub fn try_send(&self, value: T) -> Result<(), StreamError<T>> {
        let mut state = self.0.lock();
        if !state.receiving {
            return Err(StreamError::Closed(value));
        }
        if state.messages.len() == state.capacity {
            return Err(StreamError::Full(value));
        }
        state.messages.push(value);
        let wake = state.receiver.take();
        drop(state);
        if let Some(waker) = wake {
            waker.wake();
        }
        Ok(())
    }

    /// 一次入队一整批。容量不足或订阅已结束时原样返回整批，不会部分交付。
    /// 空批次在连接有效时直接成功，也不会请求唤醒。
    pub fn try_send_batch(&self, mut values: Vec<T>) -> Result<(), StreamError<Vec<T>>> {
        let mut state = self.0.lock();
        if !state.receiving { return Err(StreamError::Closed(values)); }
        if values.len() > state.capacity - state.messages.len() { return Err(StreamError::Full(values)); }
        if values.is_empty() { return Ok(()); }
        if state.messages.is_empty() {
            std::mem::swap(&mut state.messages, &mut values);
        } else {
            state.messages.append(&mut values);
        }
        let wake = state.receiver.take();
        drop(state);
        if let Some(waker) = wake { waker.wake(); }
        Ok(())
    }

    /// 等待容量，不占住线程。订阅被取消时返回未发送的值。
    pub async fn send(&self, value: T) -> Result<(), T> {
        let mut value = Some(value);
        let mut waiting = Waiting { channel: &self.0, id: None };
        poll_fn(|cx| {
            let mut state = self.0.lock();
            if !state.receiving {
                return Poll::Ready(Err(value.take().unwrap()));
            }
            if state.messages.len() == state.capacity {
                let id = *waiting.id.get_or_insert_with(|| {
                    state.next += 1;
                    state.next
                });
                let previous = state.blocked.insert(id, cx.waker().clone());
                drop(state);
                drop(previous);
                return Poll::Pending;
            }
            state.messages.push(value.take().unwrap());
            let wake = state.receiver.take();
            drop(state);
            if let Some(waker) = wake {
                waker.wake();
            }
            Poll::Ready(Ok(()))
        })
        .await
    }

    /// 接收方已结束，生产者可以停止工作。
    pub fn is_closed(&self) -> bool {
        !self.0.lock().receiving
    }
}

// 外部执行器的唤醒可能异常。先让同一批等待者都有机会继续，再向调用方报告。
fn wake_senders(blocked: HashMap<u64, Waker>, panics: &mut Panics) {
    for wake in blocked.into_values() {
        panics.catch(|| wake.wake());
    }
}

struct Receiver<T>(Arc<Channel<T>>);

impl<T> Drop for Receiver<T> {
    fn drop(&mut self) {
        let mut state = self.0.lock();
        state.receiving = false;
        let messages = std::mem::take(&mut state.messages);
        let blocked = std::mem::take(&mut state.blocked);
        let receiver = state.receiver.take();
        drop(state);
        let mut panics = Panics::default();
        panics.catch(|| drop((messages, receiver)));
        wake_senders(blocked, &mut panics);
        if !std::thread::panicking() { panics.resume(); }
    }
}

impl<T> Receiver<T> {
    // 一次轮询最多交付一批，交回事件循环后才能继续；回调可以重入发送或取消。
    fn poll(&self, cx: &mut std::task::Context<'_>, receive: &mut impl FnMut(Vec<T>)) -> Poll<()> {
        let mut state = self.0.lock();
        let finished = state.senders == 0;
        let previous = if finished { state.receiver.take() } else { state.receiver.replace(cx.waker().clone()) };
        let messages = std::mem::take(&mut state.messages);
        let blocked = std::mem::take(&mut state.blocked);
        drop(state);
        let mut panics = Panics::default();
        panics.catch(|| drop(previous));
        wake_senders(blocked, &mut panics);
        if !messages.is_empty() {
            panics.catch(|| receive(messages));
        }
        panics.resume();
        if finished { Poll::Ready(()) } else { Poll::Pending }
    }
}

/// 订阅归创建时的作用域和窗口。丢掉句柄不取消，使用 [Cancel::guard] 随值释放。
pub struct Subscription {
    local: LocalTask,
    producer: Option<Task<()>>,
}

impl Subscription {
    /// 停止交付，清空队列，并取消由 [spawn_stream] 创建的生产者。
    pub fn cancel(self) {
        self.local.cancel();
        if let Some(task) = self.producer {
            task.cancel();
        }
    }

    /// 交付是否已经结束。
    pub fn is_finished(&self) -> bool {
        self.local.is_finished()
    }
}

impl Cancel for Subscription {
    fn cancel(self) {
        self.cancel();
    }
}

/// 在主线程订阅外部事件，容量必须大于零。同一批次内保证入队顺序，回调可以直接更新信号。
pub fn subscribe<T: Send + 'static>(capacity: usize, mut receive: impl FnMut(Vec<T>) + 'static) -> (StreamSender<T>, Subscription) {
    assert!(capacity > 0, "订阅容量必须大于零");
    let queue = Arc::new(Channel(Mutex::new(Queue {
        messages: Vec::new(),
        capacity,
        receiving: true,
        receiver: None,
        senders: 1,
        next: 0,
        blocked: HashMap::new(),
    })));
    let receiver = Receiver(queue.clone());
    let local = spawn_local(poll_fn(move |cx| receiver.poll(cx, &mut receive)));
    (StreamSender(queue), Subscription { local, producer: None })
}

/// 在后台生成消息，主线程分批接收。适用于进度、日志和流式文本。生产者可以用 [StreamSender::send] 等待容量。
pub fn spawn_stream<T, F>(
    capacity: usize,
    produce: impl FnOnce(StreamSender<T>) -> F + Send + 'static,
    receive: impl FnMut(Vec<T>) + 'static,
) -> Subscription
where
    T: Send + 'static,
    F: Future<Output = ()> + Send + 'static,
{
    let (sender, mut subscription) = subscribe(capacity, receive);
    subscription.producer = Some(spawn(async move { produce(sender).await }));
    subscription
}
