//! 应用状态与文档事务。界面按需订阅派生值；历史记录只保存反向操作。
use reactive::{Memo, Signal, StoredValue, batch, context, memo, provide_context, signal, stored_value};
use std::collections::VecDeque;
use std::ops::Range;

/// 由消息驱动的共享状态。状态无需实现 Clone，处理函数在主线程就地更新。
pub struct Store<S: 'static, M> {
    state: Signal<S>,
    reduce: fn(&mut S, M),
}

impl<S, M> Copy for Store<S, M> {}
impl<S, M> Clone for Store<S, M> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<S: 'static, M: 'static> Store<S, M> {
    /// 在当前作用域创建，跨窗口共享时应由应用持有。
    pub fn new(initial: S, reduce: fn(&mut S, M)) -> Self {
        Self { state: signal(initial), reduce }
    }

    /// 向当前作用域和子作用域提供这个状态。
    pub fn provide(self) {
        provide_context(self);
    }

    /// 找到最近提供的同类型状态。
    pub fn current() -> Option<Self> {
        context()
    }

    /// 借用当前状态并订阅。
    pub fn with<R>(self, read: impl FnOnce(&S) -> R) -> R {
        self.state.with(read)
    }

    /// 惰性计算选中的部分，结果没变时跳过下游刷新。
    pub fn select<T: PartialEq + 'static>(self, read: impl Fn(&S) -> T + 'static) -> Memo<T> {
        memo(move || self.with(&read))
    }

    /// 发送一条消息。
    pub fn dispatch(self, message: M) {
        self.dispatch_many([message]);
    }

    /// 在一次写入里顺序应用整批消息。空批次不触发订阅。
    pub fn dispatch_many(self, messages: impl IntoIterator<Item = M>) {
        let mut iter = messages.into_iter().peekable();
        if iter.peek().is_some() {
            batch(|| {
                self.state.update(|state| {
                    for message in iter {
                        (self.reduce)(state, message);
                    }
                })
            });
        }
    }
}

/// 可逆编辑。应用后交回反向操作。实现者应先验证输入再修改，反向操作必须能成功执行。
pub trait Edit<T>: Sized {
    /// 修改目标并交回恰好撤销这次修改的操作。
    fn apply(self, target: &mut T) -> Self;
}

/// 替换 UTF-8 字符串的一个字节区间。空区间表示插入，空内容表示删除。
pub struct TextEdit {
    range: Range<usize>,
    text: String,
}

impl TextEdit {
    /// 区间须在应用时落在有效字符边界上。
    pub fn new(range: Range<usize>, text: impl Into<String>) -> Self {
        Self { range, text: text.into() }
    }
}

impl Edit<String> for TextEdit {
    fn apply(self, target: &mut String) -> Self {
        let before = target[self.range.clone()].to_owned();
        let start = self.range.start;
        target.replace_range(self.range, &self.text);
        Self::new(start..start + self.text.len(), before)
    }
}

struct Group<E> {
    label: String,
    operations: Vec<E>,
    destination: u64,
}

struct State<T, E> {
    value: T,
    undo: VecDeque<Group<E>>,
    redo: Vec<Group<E>>,
    capacity: usize,
    revision: u64,
    sequence: u64,
    saved: u64,
}

/// 文档的一次原子编辑。通过 [Document::transaction] 或 [Document::try_transaction] 创建。
pub struct Transaction<'a, T, E: Edit<T>> {
    value: &'a mut T,
    inverse: Vec<E>,
}

impl<T, E: Edit<T>> Transaction<'_, T, E> {
    /// 读取这次编辑到目前为止的结果。
    pub fn value(&self) -> &T {
        self.value
    }

    /// 应用一个操作并记录它的逆操作。
    pub fn apply(&mut self, edit: E) {
        self.inverse.push(edit.apply(self.value));
    }
}

impl Transaction<'_, String, TextEdit> {
    /// 检查 UTF-8 边界后替换文字。错误时交回无效范围，配合 `try_transaction` 和 `?` 回滚前面已完成的步骤。
    pub fn replace(&mut self, range: Range<usize>, text: impl Into<String>) -> Result<(), Range<usize>> {
        if self.value.get(range.clone()).is_none() {
            return Err(range);
        }
        self.apply(TextEdit::new(range, text));
        Ok(())
    }
}

impl<T, E: Edit<T>> Drop for Transaction<'_, T, E> {
    fn drop(&mut self) {
        // 出错或闭包展开时，已经完成的步骤倒序撤销。成功时记录已移交。
        for edit in self.inverse.drain(..).rev() {
            edit.apply(self.value);
        }
    }
}

/// 共享文档。撤销和重做按事务分组，保存点按版本判断，分支修改会清除重做栈。
pub struct Document<T: 'static, E: 'static> {
    state: StoredValue<State<T, E>>,
    changed: Signal<()>,
}

impl<T, E> Copy for Document<T, E> {}
impl<T, E> Clone for Document<T, E> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<T: 'static, E: Edit<T> + 'static> Document<T, E> {
    /// 创建已保存的文档，最多保留 `capacity` 个事务。零表示只编辑、不保留历史。
    pub fn new(value: T, capacity: usize) -> Self {
        Self {
            state: stored_value(State { value, undo: VecDeque::new(), redo: Vec::new(), capacity, revision: 0, sequence: 0, saved: 0 }),
            changed: signal(()),
        }
    }

    fn read<R>(&self, read: impl FnOnce(&State<T, E>) -> R) -> R {
        self.changed.get();
        self.state.with(read)
    }

    // 在交还存值的借用后才发布，空事务、回滚和空栈操作不唤醒订阅者。
    fn change(&self, update: impl FnOnce(&mut State<T, E>) -> bool) -> bool {
        let mut changed = false;
        self.state.update(|state| changed = update(state));
        if changed {
            self.changed.set(());
        }
        changed
    }

    /// 订阅并借用文档。
    pub fn with<R>(self, read: impl FnOnce(&T) -> R) -> R {
        self.read(|s| read(&s.value))
    }

    /// 当前版本。撤销或重做会恢复对应的版本号。
    pub fn revision(self) -> u64 {
        self.read(|s| s.revision)
    }

    /// 当前版本与上次保存的版本不同。
    pub fn is_dirty(self) -> bool {
        self.read(|s| s.revision != s.saved)
    }

    /// 标记保存的版本。异步写文件完成后传入开始保存时记录的版本，避免抹掉后续修改。
    pub fn mark_saved(self, revision: u64) {
        self.change(|s| {
            if revision > s.sequence || revision == s.saved {
                return false;
            }
            s.saved = revision;
            true
        });
    }

    /// 是否可以撤销。
    pub fn can_undo(self) -> bool {
        self.read(|s| !s.undo.is_empty())
    }

    /// 是否可以重做。
    pub fn can_redo(self) -> bool {
        self.read(|s| !s.redo.is_empty())
    }

    /// 下一次撤销的事务名称。
    pub fn undo_label(self) -> Option<String> {
        self.read(|s| s.undo.back().map(|g| g.label.clone()))
    }

    /// 下一次重做的事务名称。
    pub fn redo_label(self) -> Option<String> {
        self.read(|s| s.redo.last().map(|g| g.label.clone()))
    }

    /// 执行一个事务。空事务不占历史位置。
    pub fn transaction(self, label: impl Into<String>, edit: impl FnOnce(&mut Transaction<'_, T, E>)) {
        let Ok(()) = self.try_transaction(label, |tx| {
            edit(tx);
            Ok::<_, std::convert::Infallible>(())
        });
    }

    /// 失败时回滚已执行的编辑，不改变保存点、历史和重做分支。闭包中通过事务读取文档。
    pub fn try_transaction<F>(
        self,
        label: impl Into<String>,
        edit: impl FnOnce(&mut Transaction<'_, T, E>) -> Result<(), F>,
    ) -> Result<(), F> {
        let mut result = Ok(());
        let label = label.into();
        self.change(|s| {
            let mut tx = Transaction { value: &mut s.value, inverse: Vec::new() };
            result = edit(&mut tx);
            if result.is_err() || tx.inverse.is_empty() {
                return false;
            }
            let operations = std::mem::take(&mut tx.inverse);
            s.redo.clear();
            if s.capacity != 0 {
                if s.undo.len() == s.capacity {
                    s.undo.pop_front();
                }
                s.undo.push_back(Group { label, operations, destination: s.revision });
            }
            s.sequence += 1;
            s.revision = s.sequence;
            true
        });
        result
    }

    /// 撤销最近的事务，返回是否发生修改。
    pub fn undo(self) -> bool {
        self.travel(false)
    }

    /// 重做最近撤销的事务，返回是否发生修改。
    pub fn redo(self) -> bool {
        self.travel(true)
    }

    fn travel(self, redo: bool) -> bool {
        self.change(|s| {
            let group = if redo { s.redo.pop() } else { s.undo.pop_back() };
            let Some(mut group) = group else { return false };
            group.operations.reverse();
            group.operations = group.operations.into_iter().map(|e| e.apply(&mut s.value)).collect();
            std::mem::swap(&mut s.revision, &mut group.destination);
            if redo {
                s.undo.push_back(group);
            } else {
                s.redo.push(group);
            }
            true
        })
    }
}
