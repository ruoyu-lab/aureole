//! cursor 在播放顺序里的位置。顺序播放直接用列表下标，随机播放才分配排列。
//! 同一条目移动时只修正下标，已播放的历史和已经准备的下一项仍然有效。

use std::rc::Rc;
use super::{QueueItem, RepeatMode};

#[derive(Default)]
pub(crate) struct Queue {
    pub(super) items: Vec<Rc<QueueItem>>,
    pub(super) repeat: RepeatMode,
    cursor: usize,
    shuffled: Option<Vec<usize>>,
}

impl Queue {
    pub(super) fn replace(&mut self, items: Vec<Rc<QueueItem>>) {
        self.items = items;
        self.cursor = 0;
        if let Some(order) = &mut self.shuffled {
            *order = (0..self.items.len()).collect();
            fastrand::shuffle(order);
        }
    }

    pub(super) fn shuffled(&self) -> bool { self.shuffled.is_some() }

    pub(super) fn shuffle(&mut self, enabled: bool) {
        let index = self.index().unwrap_or(0);
        self.shuffled = enabled.then(|| {
            let mut order: Vec<_> = (0..self.items.len()).collect();
            if !order.is_empty() {
                order.swap(0, index);
                fastrand::shuffle(&mut order[1..]);
            }
            order
        });
        self.cursor = if enabled { 0 } else { index };
    }

    fn at(&self, cursor: usize) -> Option<usize> {
        (cursor < self.items.len()).then(|| self.shuffled.as_ref().map_or(cursor, |order| order[cursor]))
    }

    pub(super) fn index(&self) -> Option<usize> { self.at(self.cursor) }

    pub(crate) fn current(&self) -> Option<&Rc<QueueItem>> {
        self.index().map(|i| &self.items[i])
    }

    pub(crate) fn loop_current(&self) -> bool {
        self.repeat == RepeatMode::One || (self.repeat == RepeatMode::All && self.items.len() == 1)
    }

    fn neighbor(&self, forward: bool) -> Option<usize> {
        let len = self.items.len();
        if len < 2 { return None; }
        let wrap = self.repeat == RepeatMode::All;
        if forward {
            if self.cursor + 1 < len { Some(self.cursor + 1) } else { wrap.then_some(0) }
        } else {
            self.cursor.checked_sub(1).or_else(|| wrap.then_some(len - 1))
        }
    }

    pub(crate) fn adjacent(&self, forward: bool) -> Option<&Rc<QueueItem>> {
        self.at(self.neighbor(forward)?).map(|i| &self.items[i])
    }

    pub(super) fn advance(&mut self, forward: bool) -> bool {
        let Some(next) = self.neighbor(forward) else { return false };
        self.cursor = next;
        true
    }

    pub(super) fn rewind(&mut self) -> bool {
        if self.cursor == 0 { return false; }
        self.cursor = 0;
        true
    }

    pub(super) fn select(&mut self, index: usize) -> bool {
        if index >= self.items.len() || self.index() == Some(index) { return false; }
        self.cursor = match &self.shuffled {
            None => index,
            Some(order) => order.iter().position(|&i| i == index).expect("排列覆盖整个队列"),
        };
        true
    }

    pub(super) fn insert(&mut self, index: usize, item: QueueItem) -> bool {
        if index > self.items.len() { return false; }
        if let Some(order) = &mut self.shuffled {
            for i in order.iter_mut() {
                if *i >= index { *i += 1; }
            }
            // 插在未播放的部分，上一首仍然回到之前的条目。
            let at = if order.is_empty() { 0 } else { fastrand::usize(self.cursor + 1..=order.len()) };
            order.insert(at, index);
        } else if !self.items.is_empty() && index <= self.cursor {
            self.cursor += 1;
        }
        self.items.insert(index, Rc::new(item));
        true
    }

    pub(super) fn remove(&mut self, index: usize) -> bool {
        if index >= self.items.len() { return false; }
        self.items.remove(index);
        let removed = if let Some(order) = &mut self.shuffled {
            let at = order.iter().position(|&i| i == index).expect("排列覆盖整个队列");
            order.remove(at);
            for i in order {
                if *i > index { *i -= 1; }
            }
            at
        } else { index };
        if removed < self.cursor {
            self.cursor -= 1;
        } else if self.cursor == self.items.len() {
            self.cursor = if self.repeat == RepeatMode::All { 0 } else { self.cursor.saturating_sub(1) };
        }
        true
    }

    pub(super) fn move_item(&mut self, from: usize, to: usize) -> bool {
        if from == to || from >= self.items.len() || to >= self.items.len() { return false; }
        let item = self.items.remove(from);
        self.items.insert(to, item);
        let remap = |i: &mut usize| {
            if *i == from { *i = to; }
            else if (from..=to).contains(i) { *i -= 1; }
            else if (to..=from).contains(i) { *i += 1; }
        };
        if let Some(order) = &mut self.shuffled {
            order.iter_mut().for_each(remap);
        } else {
            remap(&mut self.cursor);
        }
        true
    }
}
