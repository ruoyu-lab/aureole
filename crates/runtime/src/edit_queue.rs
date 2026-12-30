//! Android 的编辑连接和主线程之间的顺序约束。按客户端而非文字内容区分连接。
use std::sync::atomic::{AtomicI64, Ordering};

use crate::text_snapshot::{TextEditAction, TextInputSnapshot};

static NEXT: AtomicI64 = AtomicI64::new(1);

pub(crate) struct EditQueue {
    id: i64,
    pending: usize,
    pub snapshot: TextInputSnapshot,
}

pub(crate) struct Batch {
    pub session: i64,
    pub actions: Vec<TextEditAction>,
}

impl EditQueue {
    pub fn new(snapshot: TextInputSnapshot) -> Self {
        Self { id: NEXT.fetch_add(1, Ordering::Relaxed), pending: 0, snapshot }
    }

    pub fn id(&self) -> i64 { self.id }

    pub fn idle(&self) -> bool { self.pending == 0 }

    pub fn edit(&mut self, session: i64, f: impl FnOnce(&mut TextInputSnapshot) -> Vec<TextEditAction>) -> Option<Batch> {
        if self.id != session { return None; }
        let actions = f(&mut self.snapshot);
        if !actions.is_empty() { self.pending += 1; }
        Some(Batch { session, actions })
    }

    /// 只有全部已提交编辑都抵达客户端，核心推来的状态才可以覆盖乐观快照。
    pub fn complete(&mut self, session: i64) -> bool {
        if self.id != session || self.pending == 0 { return false; }
        self.pending -= 1;
        self.idle()
    }
}
