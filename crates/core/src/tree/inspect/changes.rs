//! 属性为什么变了：属性绑定（副作用）写新值时，记下这一次是从哪来的——最初写的那个信号（写在哪一行、什么时候）、
//! 一路经过的派生值（响应式的记录：`reactive::inspect::running_cause`）；读的是元素自己的状态（悬停、按下……）时
//! 记下此刻是哪个状态。开发工具开着记录时才记，最近的留一些。
//!
//! 只记绑定写的、值真的变了的：挂载时第一次算的不算变化；动画每帧写的中间值不经过绑定，不记（记的是它的目标变了）。
//! 开发工具按元素看（每个属性最近几次），也按一次写看（时间线上点一次写：谁跟着变了）。

use std::collections::VecDeque;

use super::{SourceLine, Tree, raw};
use crate::property::registry::{PropId, PropType};
use crate::style::State;
use crate::tree::NodeId;

/// 最近的变化最多留这么多
const MAX_CHANGES: usize = 1024;

/// 一次属性的变化
#[derive(Clone, Debug, PartialEq)]
pub struct InspectedChange {
    /// 第几次（从 1 起）
    pub seq: u64,
    /// 元素
    pub node: u64,
    /// 属性名
    pub property: &'static str,
    /// 什么时候（宿主时刻，统一时钟的秒数）
    pub time: f64,
    /// 之前的值（写成文字）
    pub from: String,
    /// 新的值（写成文字）
    pub to: String,
    /// 从哪来的
    pub cause: ChangeCause,
}

/// 一次变化从哪来的
#[derive(Clone, Debug, PartialEq)]
pub struct ChangeCause {
    /// 最初写的信号在最前面，然后是一路的派生值（属性绑定自己不算）
    pub links: Vec<CauseStep>,
    /// 引起它的那次写；太早的已经不在记录里了是 `None`
    pub write: Option<CauseWrite>,
    /// 读的是元素自己的状态（样式对象按状态给的值）：此刻是哪个状态（`悬停`、`平时`）
    pub state: Option<String>,
}

/// 来龙去脉上的一个信号、派生值
#[derive(Clone, Debug, PartialEq)]
pub struct CauseStep {
    /// 编号（和信号的列表里的一样）
    pub node: u64,
    /// 是派生值（不然是信号）
    pub memo: bool,
    /// 创建的那一行
    pub location: SourceLine,
}

/// 引起变化的那次写
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CauseWrite {
    /// 第几次写（和时间线上的写一样）
    pub seq: u64,
    /// 什么时候（宿主时刻）
    pub time: f64,
    /// 写的那一行
    pub location: SourceLine,
}

#[derive(Default)]
pub(in crate::tree) struct Log {
    pub(in crate::tree) on: bool,
    next: u64,
    list: VecDeque<InspectedChange>,
}

impl Log {
    pub(super) fn set_on(&mut self, on: bool) {
        self.on = on;
        if !on {
            self.list.clear();
        }
    }

    /// 元素最近的变化，最新的在前面；每个属性最多 `per_property` 次
    pub(super) fn of(&self, node: u64, per_property: usize) -> Vec<InspectedChange> {
        let mut out: Vec<InspectedChange> = Vec::new();
        for change in self.list.iter().rev().filter(|c| c.node == node) {
            if out.iter().filter(|c| c.property == change.property).count() < per_property {
                out.push(change.clone());
            }
        }
        out
    }

    /// 第 `seq` 次写引起的变化，按先后
    pub(super) fn by_write(&self, seq: u64) -> Vec<InspectedChange> {
        self.list.iter().filter(|c| c.cause.write.is_some_and(|w| w.seq == seq)).cloned().collect()
    }
}

/// 状态的位写成话
fn state_text(bits: u16) -> String {
    let names = [(State::Hovered, "悬停"), (State::Focused, "焦点"), (State::Pressed, "按下"), (State::Disabled, "禁用")];
    let on: Vec<&str> = names.iter().filter(|(s, _)| bits & s.bit() != 0).map(|(_, n)| *n).collect();
    if on.is_empty() { "平时".to_owned() } else { on.join("、") }
}

impl Tree {
    /// 属性绑定要写新值（在它的副作用里）：值变了、是因为写信号重新算的时候记下来
    pub(in crate::tree) fn note_change<T: PropType>(&mut self, id: NodeId, prop: PropId, value: &T) {
        let Some(cause) = reactive::inspect::running_cause() else { return };
        let meta = prop.metadata();
        let mut from = String::new();
        if let Some(current) = (meta.read)(self, id) {
            (meta.format)(&current, &mut from);
        }
        let mut to = String::new();
        value.format(&mut to);
        if from == to {
            return;
        }
        let now = crate::timer::now();
        // 写的时刻是响应式自己的钟：换成宿主时刻
        let offset = now - reactive::inspect::now();
        let states = self.inspector.records.get(id).and_then(|r| r.states.as_ref()).map(|s| (s.bits.inspect_id(), s.bits));
        let root = cause.links.first().map(|l| l.node);
        let state = states.filter(|(signal, _)| Some(*signal) == root).map(|(_, bits)| state_text(reactive::untracked(|| bits.get())));
        let log = &mut self.inspector.changes;
        log.next += 1;
        if log.list.len() >= MAX_CHANGES {
            log.list.pop_front();
        }
        log.list.push_back(InspectedChange {
            seq: log.next,
            node: raw(id),
            property: meta.name,
            time: now,
            from,
            to,
            cause: ChangeCause {
                links: cause
                    .links
                    .iter()
                    .map(|l| CauseStep { node: l.node, memo: l.kind == reactive::inspect::NodeKind::Memo, location: SourceLine::of(l.location) })
                    .collect(),
                write: cause.write.map(|w| CauseWrite { seq: w.seq, time: w.write.time + offset, location: SourceLine::of(w.write.location) }),
                state,
            },
        });
    }
}
