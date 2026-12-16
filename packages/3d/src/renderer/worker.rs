//! 材质变体和视口管线共用有界队列。生产者不阻塞，队列满时由下一帧重试。

use std::sync::{OnceLock, mpsc};

type Task = Box<dyn FnOnce() + Send>;
pub(super) enum Submission {
    Queued,
    Full,
    Unavailable,
}

pub(super) fn submit(task: impl FnOnce() + Send + 'static) -> Submission {
    static WORKER: OnceLock<Option<mpsc::SyncSender<Task>>> = OnceLock::new();
    let queue = WORKER.get_or_init(|| {
        let (tx, rx) = mpsc::sync_channel::<Task>(8);
        std::thread::Builder::new().name("aureole-pipelines".into()).spawn(move || {
            for task in rx {
                // 接收端能区分任务中断与仍在排队，两种情况下均不会阻塞后续任务。
                let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(task));
            }
        }).ok()?;
        Some(tx)
    });
    let Some(queue) = queue else { return Submission::Unavailable };
    match queue.try_send(Box::new(task)) {
        Ok(()) => Submission::Queued,
        Err(mpsc::TrySendError::Full(_)) => Submission::Full,
        Err(mpsc::TrySendError::Disconnected(_)) => Submission::Unavailable,
    }
}
