//! 布局撤销 / 重做历史栈。

use std::collections::VecDeque;

use crate::model::LayoutState;

/// 记录实质性布局变更的历史栈，支持按上限裁剪。
#[derive(Clone, Debug)]
pub struct History {
    limit: usize,
    past: VecDeque<LayoutState>,
    future: Vec<LayoutState>,
}

impl History {
    /// 创建最多保存 `limit` 步的历史栈（`0` 表示禁用撤销历史）。
    pub fn new(limit: usize) -> Self {
        Self { limit, past: VecDeque::new(), future: Vec::new() }
    }

    /// 是否可以撤销。
    pub fn can_undo(&self) -> bool {
        !self.past.is_empty()
    }

    /// 是否可以重做。
    pub fn can_redo(&self) -> bool {
        !self.future.is_empty()
    }

    /// 当前可撤销步数。
    pub fn undo_count(&self) -> usize {
        self.past.len()
    }

    /// 当前可重做步数。
    pub fn redo_count(&self) -> usize {
        self.future.len()
    }

    /// 在一次实质性改动发生前记下旧快照，并清空重做分支。
    pub fn record(&mut self, previous: LayoutState) {
        if self.limit == 0 {
            return;
        }
        self.past.push_back(previous);
        while self.past.len() > self.limit {
            self.past.pop_front();
        }
        self.future.clear();
    }

    /// 撤销一步，把 `current` 压入重做栈并返回上一个布局快照。
    pub fn undo(&mut self, current: LayoutState) -> Option<LayoutState> {
        let previous = self.past.pop_back()?;
        self.future.push(current);
        Some(previous)
    }

    /// 重做一步，把 `current` 压回撤销栈并返回下一个布局快照。
    pub fn redo(&mut self, current: LayoutState) -> Option<LayoutState> {
        let next = self.future.pop()?;
        self.past.push_back(current);
        Some(next)
    }

    /// 清空全部撤销与重做记录。
    pub fn clear(&mut self) {
        self.past.clear();
        self.future.clear();
    }
}
