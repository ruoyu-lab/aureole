//! 事件的分发记录：开发工具的时间线开着时才记，别的时候分发路上只多一次判断。
//!
//! 会传播的事件在 `tree/route/dispatch.rs` 里记：路径（从目标往外）、每一段（捕获、目标、冒泡）上执行了的处理器和它们登记的那一行、
//! 哪个处理器或者哪个元素的内置行为停止了传播。只发给元素自己的事件（焦点、悬停、输入框改了……）在取出处理器的地方记成只有目标一段。
//! 一连串的指针移动（目标和处理器都一样）合成一条，记着合了几次。

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;

use super::{SourceLine, Tree, event_name, raw};
use crate::element::Origin;
use crate::event::PropagationPhase;
use crate::handlers::{EventType, HandlerList};
use crate::tree::route::Routed;
use crate::tree::{NodeId, TreeRef};

/// 事件记录最多留这么多条：工具一直没来取时丢掉最早的
const MAX_EVENTS: usize = 2000;

/// 事件的大类（工具里按它筛）
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EventCategory {
    /// 指针、点击、滚轮、手势、悬停
    Pointer,
    /// 按键、输入框的改动和提交
    Keyboard,
    /// 焦点
    Focus,
    /// 元素之间的拖放、拖文件、别的应用拖来的
    DragDrop,
    /// 别的（辅助技术要求改值）
    Other,
}

impl EventCategory {
    fn of(kind: EventType) -> Self {
        use EventType::*;
        match kind {
            KeyDown | KeyUp | Submit | Change | Commit | TextInsert | FieldChange => Self::Keyboard,
            Focus | KeyboardFocus => Self::Focus,
            DragEnter | DragOver | DragLeave | Drop | DragOutEnd | FileHover | FileDrop | ExternalDragOver | ExternalDragLeave | ExternalDrop => Self::DragDrop,
            ValueRequest => Self::Other,
            _ => Self::Pointer,
        }
    }
}

/// 传播路径上的一个元素
#[derive(Clone, Debug, PartialEq)]
pub struct TracedNode {
    /// 元素的编号
    pub id: u64,
    /// 显示的名字
    pub label: String,
}

/// 执行了的一个处理器
#[derive(Clone, Debug, PartialEq)]
pub struct TracedHandler {
    /// 登记它的那一行
    pub location: Option<SourceLine>,
    /// 框架内置的
    pub builtin: bool,
    /// 它停止了传播
    pub stopped: bool,
}

/// 传到一个元素、执行了处理器
#[derive(Clone, Debug, PartialEq)]
pub struct TracedStep {
    /// 元素的编号
    pub node: u64,
    /// 哪一段
    pub phase: PropagationPhase,
    /// 执行了的处理器，按调用的顺序
    pub handlers: Vec<TracedHandler>,
}

/// 传播停在哪
#[derive(Clone, Debug, PartialEq)]
pub enum TraceStop {
    /// 处理器调用了 `stop_propagation`
    Handler {
        /// 元素的编号
        node: u64,
        /// 哪一段
        phase: PropagationPhase,
        /// 处理器登记的那一行
        location: Option<SourceLine>,
    },
    /// 元素的内置行为（输入框的编辑、浮层的 Esc……）停止了传播
    Builtin {
        /// 元素的编号
        node: u64,
        /// 哪一段
        phase: PropagationPhase,
    },
}

/// 分发过的一个事件
#[derive(Clone, Debug, PartialEq)]
pub struct TracedEvent {
    /// 第几个（从 1 起，窗口里递增）
    pub seq: u64,
    /// 发生的时刻（统一时钟的秒数）
    pub time: f64,
    /// 事件的名字（`click`、`key_down`……）
    pub kind: &'static str,
    /// 大类
    pub category: EventCategory,
    /// 传播路径，从目标往外；只发给元素自己的事件只有目标
    pub path: Vec<TracedNode>,
    /// 会传播（有捕获和冒泡）
    pub propagates: bool,
    /// 执行了处理器的那几步，按发生的顺序
    pub steps: Vec<TracedStep>,
    /// 传播停在哪；没被停止时是 `None`
    pub stopped: Option<TraceStop>,
    /// 事件本身的内容：位置、按键、修饰键、连击……
    pub fields: Vec<(&'static str, String)>,
    /// 合进这一条的次数（一连串的指针移动），至少 1
    pub repeats: u32,
    /// 处理它时写的信号：第几次写之后（不含）到第几次写（含）。只发给元素自己的事件不知道，两个数一样
    pub writes: [u64; 2],
}

/// 还没写成文字的一条记录
struct Raw {
    seq: u64,
    time: f64,
    kind: EventType,
    path: Vec<NodeId>,
    propagates: bool,
    steps: Vec<RawStep>,
    stopped: Option<RawStop>,
    fields: Vec<(&'static str, String)>,
    repeats: u32,
    writes: [u64; 2],
}

#[derive(PartialEq)]
struct RawStep {
    node: NodeId,
    phase: PropagationPhase,
    handlers: Vec<(Origin, bool, bool)>,
}

#[derive(Clone, Copy, PartialEq)]
enum RawStop {
    Handler(NodeId, PropagationPhase, Origin),
    Builtin(NodeId, PropagationPhase),
}

/// 元素树上的事件记录
#[derive(Default)]
pub(in crate::tree) struct Log {
    on: Cell<bool>,
    next: Cell<u64>,
    events: RefCell<VecDeque<Raw>>,
}

impl Log {
    pub(super) fn set_on(&self, on: bool) {
        self.on.set(on);
        if !on {
            self.events.borrow_mut().clear();
        }
    }

    fn push(&self, mut raw: Raw) {
        let mut events = self.events.borrow_mut();
        // 一连串的指针移动：目标、经过的处理器都一样时合成一条
        if raw.kind == EventType::PointerMove
            && let Some(last) = events.back_mut()
            && last.kind == EventType::PointerMove
            && last.path == raw.path
            && last.steps == raw.steps
            && last.stopped == raw.stopped
        {
            last.repeats += 1;
            last.time = raw.time;
            last.writes[1] = raw.writes[1];
            last.fields = std::mem::take(&mut raw.fields);
            return;
        }
        if events.len() >= MAX_EVENTS {
            events.pop_front();
        }
        let seq = self.next.get() + 1;
        self.next.set(seq);
        raw.seq = seq;
        events.push_back(raw);
    }

    /// 取走记下的，写成文字（元素的名字按此刻的树）
    pub(super) fn take(&self, tree: &Tree) -> Vec<TracedEvent> {
        let raws: Vec<Raw> = self.events.borrow_mut().drain(..).collect();
        raws.into_iter()
            .map(|r| TracedEvent {
                seq: r.seq,
                time: r.time,
                kind: event_name(r.kind),
                category: EventCategory::of(r.kind),
                path: r.path.iter().map(|&id| TracedNode { id: raw(id), label: tree.inspect_label(id) }).collect(),
                propagates: r.propagates,
                steps: r
                    .steps
                    .into_iter()
                    .map(|s| TracedStep {
                        node: raw(s.node),
                        phase: s.phase,
                        handlers: s.handlers.into_iter().map(|(origin, builtin, stopped)| TracedHandler { location: origin.location().map(SourceLine::of), builtin, stopped }).collect(),
                    })
                    .collect(),
                stopped: r.stopped.map(|s| match s {
                    RawStop::Handler(node, phase, origin) => TraceStop::Handler { node: raw(node), phase, location: origin.location().map(SourceLine::of) },
                    RawStop::Builtin(node, phase) => TraceStop::Builtin { node: raw(node), phase },
                }),
                fields: r.fields,
                repeats: r.repeats,
                writes: r.writes,
            })
            .collect()
    }
}

thread_local! {
    /// 只走了捕获的处理器的分发（[`super::super::route`] 的 `dispatch_capture`），等着接下来的 `dispatch` 接着记
    static CARRY: RefCell<Option<Box<Raw>>> = const { RefCell::new(None) };
}

/// 一次分发的记录：开发工具没在看时什么都不记（不分配）
pub(in crate::tree) struct Trace(Option<Box<Raw>>);

impl Trace {
    /// 开始记一次分发。`carried`：接着上一次只走了捕获的（[`Trace::carry`]）
    pub(in crate::tree) fn begin<E: Routed>(tree: &TreeRef, kind: EventType, path: &[NodeId], event: &E, carried: bool) -> Self {
        let t = tree.borrow();
        if !t.inspector.trace.on.get() {
            return Self(None);
        }
        if carried && let Some(raw) = CARRY.with(|c| c.borrow_mut().take()) {
            return Self(Some(raw));
        }
        Self::flush_carry(&t);
        let time = crate::timer::now();
        let count = reactive::inspect::write_count();
        Self(Some(Box::new(Raw {
            seq: 0,
            time,
            kind,
            path: path.to_vec(),
            propagates: path.len() > 1 || carried,
            steps: Vec::new(),
            stopped: None,
            fields: event.fields(),
            repeats: 1,
            writes: [count, count],
        })))
    }

    /// 在记
    pub(in crate::tree) fn on(&self) -> bool {
        self.0.is_some()
    }

    /// 传到 `node` 的 `phase` 那一段：记下要执行的处理器（`stage` 那一段的，顺序同调用的顺序）
    pub(in crate::tree) fn step<E: Routed>(&mut self, node: NodeId, phase: PropagationPhase, handlers: &HandlerList, kind: EventType, stage: PropagationPhase) {
        let Some(raw) = &mut self.0 else { return };
        let entries = handlers.phase_entries(kind, stage).filter(|e| E::pick(&e.handler).is_some()).map(|e| (e.origin, e.builtin, false)).collect();
        raw.steps.push(RawStep { node, phase, handlers: entries });
    }

    /// 这一步的第 `index` 个处理器停止了传播
    pub(in crate::tree) fn stopped_by_handler(&mut self, index: usize) {
        let Some(raw) = &mut self.0 else { return };
        let Some(step) = raw.steps.last_mut() else { return };
        if let Some(handler) = step.handlers.get_mut(index) {
            handler.2 = true;
            raw.stopped = Some(RawStop::Handler(step.node, step.phase, handler.0));
        }
    }

    /// `node` 的内置行为停止了传播
    pub(in crate::tree) fn stopped_by_builtin(&mut self, node: NodeId, phase: PropagationPhase) {
        if let Some(raw) = &mut self.0
            && raw.stopped.is_none()
        {
            raw.stopped = Some(RawStop::Builtin(node, phase));
        }
    }

    /// 这次只走了捕获的处理器，接下来的 `dispatch` 接着记（被停止了就直接记下）
    pub(in crate::tree) fn carry(self, tree: &TreeRef) {
        let Some(raw) = self.0 else { return };
        if raw.stopped.is_some() {
            return Self(Some(raw)).finish(tree);
        }
        CARRY.with(|c| *c.borrow_mut() = Some(raw));
    }

    /// 记完
    pub(in crate::tree) fn finish(self, tree: &TreeRef) {
        let Some(mut raw) = self.0 else { return };
        // 处理器写的信号、绑定的副作用都在这之前做完了
        raw.writes[1] = reactive::inspect::write_count();
        let Ok(t) = tree.try_borrow() else { return };
        t.inspector.trace.push(*raw);
    }

    /// 上一次只走了捕获的、后面没有接着分发的：先记下
    fn flush_carry(t: &Tree) {
        if let Some(raw) = CARRY.with(|c| c.borrow_mut().take()) {
            t.inspector.trace.push(*raw);
        }
    }
}

impl Tree {
    /// 开发工具的时间线开着时：没人听的指针移动也分发一次，记下经过了谁
    pub(in crate::tree) fn tracing_events(&self) -> bool {
        self.inspector.trace.on.get()
    }

    /// 刚记下的只发给元素自己的事件补上内容（得到还是失去焦点、进入还是离开）
    pub(in crate::tree) fn trace_fields(&self, id: NodeId, kind: EventType, fields: impl FnOnce() -> Vec<(&'static str, String)>) {
        let log = &self.inspector.trace;
        if !log.on.get() {
            return;
        }
        if let Some(last) = log.events.borrow_mut().back_mut()
            && last.kind == kind
            && last.path == [id]
            && last.fields.is_empty()
        {
            last.fields = fields();
        }
    }

    /// 只发给元素自己的事件：取出处理器时记一条（`tree/interaction.rs` 的 `handlers_of`）
    pub(in crate::tree) fn trace_direct(&self, id: NodeId, kind: EventType, handlers: &HandlerList) {
        let log = &self.inspector.trace;
        if !log.on.get() || !handlers.listens(kind) {
            return;
        }
        let entries: Vec<(Origin, bool, bool)> = handlers.entries(kind).map(|e| (e.origin, e.builtin, false)).collect();
        if entries.is_empty() {
            return;
        }
        Trace::flush_carry(self);
        log.push(Raw {
            seq: 0,
            time: crate::timer::now(),
            kind,
            path: vec![id],
            propagates: false,
            steps: vec![RawStep { node: id, phase: PropagationPhase::Target, handlers: entries }],
            stopped: None,
            fields: Vec::new(),
            repeats: 1,
            writes: [reactive::inspect::write_count(); 2],
        });
    }
}
