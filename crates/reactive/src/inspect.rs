//! 开发工具看信号：每个信号、派生值、副作用是在哪创建的、值是什么类型、谁在读、
//! 最近几次是谁在哪写的；能显示的值写成文字，能改的从文字解析后写回去（和 `set` 一样通知下游）。
//!
//! 值是擦掉类型的，运行时不知道怎么显示它。常见的类型（文字、数、布尔、字符和它们的 `Option`、`Vec`）这里认得；
//! 应用自己的类型用 [`show_value`] 登记一次（要求 `Debug`），能从文字解析的用 [`edit_value`]。
//! 界面里的属性绑定（副作用）带着它绑在哪个元素的哪个属性上（[`labeled`]），开发工具据此说"谁在读"。
//!
//! 写信号往下游标记时，每个被标记的派生值、副作用记下是谁标记的它、那是第几次写；它重新计算时顺着这些记录往上走，
//! 一路到最初写的那个信号（[`running_cause`]）：属性绑定据此说"这个属性为什么变了"。
//!
//! 没开这个特性时这些代码都不存在；开着时每个节点多一条小记录，写信号时多记一个位置。

use std::any::{Any, TypeId};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::fmt::Debug;
use std::panic::Location;
use std::rc::Rc;
use std::str::FromStr;
use std::sync::{OnceLock, RwLock};
use std::time::Instant;

use arena::Table;

use crate::runtime::{NodeId, Runtime, Value, with_runtime};

/// 每个信号最多记几次写
const MAX_WRITES: usize = 6;
/// 所有信号合起来最近的这么多次写（开发工具的时间线）
const LOG: usize = 1024;
/// 列表里的值最多这么多个字
const SHORT: usize = 120;

/// 节点的种类
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NodeKind {
    /// 信号
    Signal,
    /// 派生值
    Memo,
    /// 副作用
    Effect,
    /// 存值（不订阅、不通知）
    Stored,
}

/// 界面里的属性绑定：绑在哪个元素的哪个属性上（元素的编号是开发工具认元素用的那个）
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Label {
    /// 元素的编号
    pub element: u64,
    /// 属性名，或者别的说明（`each`、`child_when`……）
    pub what: &'static str,
}

/// 一次写
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WriteRecord {
    /// 写的那一行
    pub location: &'static Location<'static>,
    /// 什么时候（进程开始以来的秒数）
    pub time: f64,
}

/// 时间线上的一次写：所有信号的写按先后排着
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LoggedWrite {
    /// 第几次写：从 1 开始一直往上数，读过的不用再读（[`writes_since`]）
    pub seq: u64,
    /// 写的哪个信号
    pub node: u64,
    /// 写的那一行、什么时候
    pub write: WriteRecord,
}

/// 所有信号最近的写：环形的固定大小，创建运行时的时候分配好，写信号时不分配
struct WriteLog {
    ring: Vec<LoggedWrite>,
    /// 一共写过几次
    count: u64,
}

impl Default for WriteLog {
    fn default() -> Self {
        Self { ring: Vec::with_capacity(LOG), count: 0 }
    }
}

impl WriteLog {
    fn push(&mut self, node: u64, write: WriteRecord) {
        self.count += 1;
        let entry = LoggedWrite { seq: self.count, node, write };
        if self.ring.len() < LOG {
            self.ring.push(entry);
        } else {
            let slot = ((self.count - 1) % LOG as u64) as usize;
            self.ring[slot] = entry;
        }
    }

    /// 第 `after` 次以后的，按先后
    fn since(&self, after: u64) -> Vec<LoggedWrite> {
        let mut out: Vec<LoggedWrite> = self.ring.iter().filter(|w| w.seq > after).copied().collect();
        out.sort_by_key(|w| w.seq);
        out
    }
}

/// 一个派生值、副作用这一次为什么重新计算：从最初写的那个信号往下，经过的派生值
#[derive(Clone, Debug, PartialEq)]
pub struct Cause {
    /// 最初写的信号在最前面，然后是一路的派生值（不含重新计算的那个自己）
    pub links: Vec<CauseLink>,
    /// 引起它的那次写（时间线上的那一次；太早的已经不在记录里了是 `None`）
    pub write: Option<LoggedWrite>,
}

/// 来龙去脉上的一个信号、派生值
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CauseLink {
    /// 编号
    pub node: u64,
    /// 种类
    pub kind: NodeKind,
    /// 创建的那一行
    pub location: &'static Location<'static>,
}

/// 一个节点
#[derive(Clone, Debug, PartialEq)]
pub struct NodeInfo {
    /// 编号
    pub id: u64,
    /// 种类
    pub kind: NodeKind,
    /// 创建的那一行
    pub location: Option<&'static Location<'static>>,
    /// 值的类型（副作用没有）
    pub type_name: Option<&'static str>,
    /// 值写成文字：类型登记过才有；列表里是截短的一行，详情里是完整的
    pub value: Option<String>,
    /// 能改值（信号，类型登记过解析）
    pub editable: bool,
    /// 属性绑定
    pub label: Option<Label>,
    /// 读它的（派生值、副作用）
    pub readers: Vec<u64>,
    /// 它读的（派生值、副作用才有）
    pub sources: Vec<u64>,
    /// 最近几次写，最新的在后面（信号才有）
    pub writes: Vec<WriteRecord>,
    /// 一共写过几次
    pub write_count: u64,
    /// 重新计算过几次（派生值、副作用）
    pub runs: u64,
}

/// 节点上开发工具记的
struct Meta {
    kind: NodeKind,
    location: &'static Location<'static>,
    value_type: Option<(TypeId, &'static str)>,
    label: Option<Label>,
    /// 最近几次写：环形的固定大小，写信号时不分配
    writes: [Option<WriteRecord>; MAX_WRITES],
    write_count: u64,
    runs: u64,
    /// 上一次被标记要重新计算时：谁标记的、那时一共写过几次
    cause: Option<(NodeId, u64)>,
}

impl Meta {
    /// 最近几次写，最新的在后面
    fn recent_writes(&self) -> Vec<WriteRecord> {
        let n = self.write_count as usize;
        let start = n.saturating_sub(MAX_WRITES);
        (start..n).filter_map(|i| self.writes[i % MAX_WRITES]).collect()
    }
}

/// 运行时上开发工具的记录
#[derive(Default)]
pub(crate) struct Records {
    meta: RefCell<Table<NodeId, Meta>>,
    /// 写、创建、释放、重新计算过几次：变了开发工具才重读
    revision: Cell<u64>,
    /// 所有信号最近的写
    log: RefCell<WriteLog>,
}

thread_local! {
    /// 下一个创建的节点是这个绑定（[`labeled`]）
    static NEXT_LABEL: Cell<Option<Label>> = const { Cell::new(None) };
}

fn started() -> Instant {
    static START: OnceLock<Instant> = OnceLock::new();
    *START.get_or_init(Instant::now)
}

fn bump(records: &Records) {
    records.revision.set(records.revision.get().wrapping_add(1));
}

impl Runtime {
    /// 刚创建了节点（在构造函数里调用，`location` 是调用构造函数的那一行）
    pub(crate) fn note_created(&self, id: NodeId, kind: NodeKind, location: &'static Location<'static>, value_type: Option<(TypeId, &'static str)>) {
        let label = NEXT_LABEL.with(Cell::take);
        let records = self.records();
        records.meta.borrow_mut().insert(id, Meta { kind, location, value_type, label, writes: [None; MAX_WRITES], write_count: 0, runs: 0, cause: None });
        bump(records);
    }

    /// 信号被写了（`location` 是调用 `set`、`update` 的那一行）
    pub(crate) fn note_write(&self, id: NodeId, location: &'static Location<'static>) {
        let records = self.records();
        let write = WriteRecord { location, time: started().elapsed().as_secs_f64() };
        if let Some(meta) = records.meta.borrow_mut().get_mut(id) {
            let slot = (meta.write_count as usize) % MAX_WRITES;
            meta.writes[slot] = Some(write);
            meta.write_count += 1;
        }
        records.log.borrow_mut().push(raw(id), write);
        bump(records);
    }

    /// 写信号往下游标记时，`id` 被 `by`（写的信号，或者上游的派生值）标记要重新计算
    pub(crate) fn note_marked(&self, id: NodeId, by: NodeId) {
        let records = self.records();
        let count = records.log.borrow().count;
        if let Some(meta) = records.meta.borrow_mut().get_mut(id) {
            meta.cause = Some((by, count));
        }
    }

    /// 正在重新计算的节点这一次是谁引起的：顺着标记的记录往上走到最初写的那个信号
    pub(crate) fn cause_of(&self, id: NodeId) -> Option<Cause> {
        let records = self.records();
        let metas = records.meta.borrow();
        let mut links = Vec::new();
        let mut current = metas.get(id)?.cause;
        // 派生值读派生值不会很深：防着记录成环
        for _ in 0..32 {
            let (by, count) = current?;
            let meta = metas.get(by)?;
            links.push(CauseLink { node: raw(by), kind: meta.kind, location: meta.location });
            match meta.kind {
                NodeKind::Signal => {
                    let log = records.log.borrow();
                    let write = log.ring.iter().find(|w| w.seq == count && w.node == raw(by)).copied();
                    links.reverse();
                    return Some(Cause { links, write });
                }
                NodeKind::Memo => current = meta.cause,
                NodeKind::Effect | NodeKind::Stored => return None,
            }
        }
        None
    }

    /// 派生值、副作用重新计算了一次
    pub(crate) fn note_run(&self, id: NodeId) {
        let records = self.records();
        if let Some(meta) = records.meta.borrow_mut().get_mut(id) {
            meta.runs += 1;
            bump(records);
        }
    }

    /// 节点释放了：记录一起去掉
    pub(crate) fn note_disposed(&self, id: NodeId) {
        let records = self.records();
        records.meta.borrow_mut().remove(id);
        bump(records);
    }

    fn info(&self, id: NodeId, full: bool) -> Option<NodeInfo> {
        let records = self.records();
        let metas = records.meta.borrow();
        let meta = metas.get(id)?;
        let (observers, sources, value) = self.links(id)?;
        let formats = formats().read().unwrap_or_else(|e| e.into_inner());
        let format = meta.value_type.and_then(|(type_id, _)| formats.get(&type_id).copied());
        let text = match (&value, format) {
            (Some(value), Some(format)) => (format.show)(&**value, full).map(|t| if full { t } else { short(&t) }),
            _ => None,
        };
        Some(NodeInfo {
            id: raw(id),
            kind: meta.kind,
            location: Some(meta.location),
            type_name: meta.value_type.map(|(_, name)| name),
            value: text,
            editable: meta.kind == NodeKind::Signal && format.is_some_and(|f| f.parse.is_some()),
            label: meta.label,
            readers: observers.into_iter().filter(|&o| metas.get(o).is_some()).map(raw).collect(),
            sources: sources.into_iter().filter(|&s| metas.get(s).is_some()).map(raw).collect(),
            writes: meta.recent_writes(),
            write_count: meta.write_count,
            runs: meta.runs,
        })
    }

    fn set_text(&self, id: NodeId, text: &str, at: &'static Location<'static>) -> Result<(), String> {
        let type_id = {
            let metas = self.records().meta.borrow();
            let meta = metas.get(id).ok_or("这个信号已经释放了")?;
            if meta.kind != NodeKind::Signal {
                return Err("只有信号能改值".to_owned());
            }
            meta.value_type.ok_or("不知道值的类型")?.0
        };
        let parse = formats().read().unwrap_or_else(|e| e.into_inner()).get(&type_id).and_then(|f| f.parse).ok_or("这个类型没有登记解析（aureole::devtools::edit_value）")?;
        let value = parse(text)?;
        if !self.replace_value(id, value) {
            return Err("这个信号已经释放了".to_owned());
        }
        self.note_write(id, at);
        self.notify(id);
        Ok(())
    }
}

fn raw(id: NodeId) -> u64 {
    id.raw()
}

fn node_id(id: u64) -> NodeId {
    NodeId::from_raw(id)
}

fn short(text: &str) -> String {
    let line: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if line.chars().count() <= SHORT {
        return line;
    }
    let mut cut: String = line.chars().take(SHORT).collect();
    cut.push('…');
    cut
}

/// 接下来在 `f` 里创建的第一个节点是绑在 `element` 的 `what` 上的（界面的属性绑定用）；
/// 若 `f` 发生 panic，RAII 守卫确保线程局部标记仍会清空，不污染后续创建的节点
pub fn labeled<R>(element: u64, what: &'static str, f: impl FnOnce() -> R) -> R {
    struct ClearLabel;
    impl Drop for ClearLabel {
        fn drop(&mut self) {
            NEXT_LABEL.with(|l| l.set(None));
        }
    }
    NEXT_LABEL.with(|l| l.set(Some(Label { element, what })));
    let _guard = ClearLabel;
    f()
}

/// 接下来创建的第一个节点是绑在 `element` 的 `what` 上的（创建节点的地方离这里远、不好包成闭包时用）
pub fn label_next(element: u64, what: &'static str) {
    NEXT_LABEL.with(|l| l.set(Some(Label { element, what })));
}

/// 所有的信号、派生值、副作用（列表里的值是截短的一行）
pub fn nodes() -> Vec<NodeInfo> {
    with_runtime(|rt| {
        let ids: Vec<NodeId> = rt.records().meta.borrow().keys().collect();
        ids.into_iter().filter_map(|id| rt.info(id, false)).collect()
    })
}

/// 先按创建位置和绑定过滤，再格式化最多 `limit` 项。第二个返回值包含被过滤的节点。
/// 过滤函数在读取元数据时执行，应当是纯函数。
pub fn filtered_nodes(limit: usize, mut include: impl FnMut(&Location<'static>, Option<Label>) -> bool) -> (Vec<NodeInfo>, usize) {
    with_runtime(|rt| {
        let metas = rt.records().meta.borrow();
        let total = metas.keys().count();
        let ids = metas.iter().filter(|(_, m)| include(m.location, m.label)).take(limit).map(|(id, _)| id).collect::<Vec<_>>();
        drop(metas);
        (ids.into_iter().filter_map(|id| rt.info(id, false)).collect(), total)
    })
}

/// 依赖图节点，不读取或格式化信号的值。
pub fn description(id: u64) -> Option<(NodeKind, &'static Location<'static>, Option<Label>)> {
    with_runtime(|rt| rt.records().meta.borrow().get(node_id(id)).map(|m| (m.kind, m.location, m.label)))
}

/// 逐层查找上游或下游的边。返回（父节点、相邻节点、深度）及是否截断。
/// 叶子之外的节点只展开一次，保留汇合到同一节点的多条边。
pub fn dependency_edges(id: u64, downstream: bool, depth: u8, limit: usize) -> (Vec<(u64, u64, u8)>, bool) {
    use std::collections::{HashSet, VecDeque};
    with_runtime(|rt| {
        let mut seen = HashSet::from([id]);
        let mut queue = VecDeque::from([(id, 0u8)]);
        let mut edges = Vec::new();
        while let Some((parent, level)) = queue.pop_front() {
            let ids = rt.neighbors(node_id(parent), downstream, limit.saturating_sub(edges.len()).saturating_add(1));
            if level == depth {
                if !ids.is_empty() { return (edges, true); }
                continue;
            }
            for next in ids {
                if edges.len() == limit { return (edges, true); }
                let next = raw(next);
                edges.push((parent, next, level + 1));
                if seen.insert(next) { queue.push_back((next, level + 1)); }
            }
        }
        (edges, false)
    })
}

/// 一个节点（值是完整的）；释放了是 `None`
pub fn node(id: u64) -> Option<NodeInfo> {
    with_runtime(|rt| rt.info(node_id(id), true))
}

/// 一个节点是在哪创建的、是不是属性绑定（不读值，很快）；释放了是 `None`
pub fn origin(id: u64) -> Option<(&'static Location<'static>, Option<Label>)> {
    with_runtime(|rt| rt.records().meta.borrow().get(node_id(id)).map(|m| (m.location, m.label)))
}

/// 第 `after` 次写以后所有信号的写，按先后（最多最近的 1024 次）。`after` 传上次读到的最后一个的 [`LoggedWrite::seq`]，第一次传 0
pub fn writes_since(after: u64) -> Vec<LoggedWrite> {
    with_runtime(|rt| rt.records().log.borrow().since(after))
}

/// 一共写过几次（所有信号）：只要以后的写时，先记下它，之后从它开始读
pub fn write_count() -> u64 {
    with_runtime(|rt| rt.records().log.borrow().count)
}

/// 正在重新计算的派生值、副作用（在它的计算里调用）这一次是谁引起的：从最初写的信号一路下来。
/// 第一次计算、不是因为写信号重新计算时是 `None`
pub fn running_cause() -> Option<Cause> {
    with_runtime(|rt| rt.owner().and_then(|id| rt.cause_of(id)))
}

/// 此刻（进程开始以来的秒数，和 [`WriteRecord::time`] 同一个钟）
pub fn now() -> f64 {
    started().elapsed().as_secs_f64()
}

/// 写、创建、释放、重新计算过几次：变了才要重读
pub fn revision() -> u64 {
    with_runtime(|rt| rt.records().revision.get())
}

/// 按文字改信号的值（类型要登记过解析），和 `set` 一样通知下游。记下的写的位置是调用它的那一行
#[track_caller]
pub fn set_value(id: u64, text: &str) -> Result<(), String> {
    let at = Location::caller();
    with_runtime(|rt| rt.set_text(node_id(id), text, at))
}

/// 把值写成文字：第二个参数为真时是完整的多行写法
pub type ShowValue = fn(&dyn Any, bool) -> Option<String>;
/// 从文字读出值
pub type ParseValue = fn(&str) -> Result<Rc<dyn Any>, String>;

/// 一种值怎么显示、怎么从文字读
#[derive(Clone, Copy)]
struct Format {
    show: ShowValue,
    parse: Option<ParseValue>,
}

fn formats() -> &'static RwLock<HashMap<TypeId, Format>> {
    static FORMATS: OnceLock<RwLock<HashMap<TypeId, Format>>> = OnceLock::new();
    FORMATS.get_or_init(|| RwLock::new(builtin()))
}

fn show_debug<T: Debug + 'static>(value: &dyn Any, pretty: bool) -> Option<String> {
    let value = value.downcast_ref::<T>()?;
    Some(if pretty { format!("{value:#?}") } else { format!("{value:?}") })
}

fn parse_from_str<T: FromStr + 'static>(text: &str) -> Result<Value, String>
where
    T::Err: std::fmt::Display,
{
    text.trim().parse::<T>().map(|v| Rc::new(v) as Value).map_err(|e| format!("“{text}”读不成 {}：{e}", std::any::type_name::<T>()))
}

fn parse_string(text: &str) -> Result<Value, String> {
    Ok(Rc::new(text.to_owned()))
}

fn shown<T: Debug + 'static>() -> (TypeId, Format) {
    (TypeId::of::<T>(), Format { show: show_debug::<T>, parse: None })
}

fn editable<T: Debug + FromStr + 'static>() -> (TypeId, Format)
where
    T::Err: std::fmt::Display,
{
    (TypeId::of::<T>(), Format { show: show_debug::<T>, parse: Some(parse_from_str::<T>) })
}

/// 框架认得的类型：数、布尔、字符、文字能显示也能改；它们的 `Option`、`Vec` 能显示
fn builtin() -> HashMap<TypeId, Format> {
    macro_rules! scalars {
        ($($ty:ty),*) => {
            [$(editable::<$ty>(), shown::<Option<$ty>>(), shown::<Vec<$ty>>(),)*]
        };
    }
    let mut map: HashMap<TypeId, Format> = HashMap::new();
    map.extend(scalars!(bool, char, i8, i16, i32, i64, i128, isize, u8, u16, u32, u64, u128, usize, f32, f64));
    map.insert(TypeId::of::<String>(), Format { show: show_debug::<String>, parse: Some(parse_string) });
    map.extend([shown::<Option<String>>(), shown::<Vec<String>>(), shown::<&'static str>(), shown::<Option<&'static str>>(), shown::<()>()]);
    map.extend([shown::<Rc<str>>(), shown::<Option<Rc<str>>>(), shown::<std::time::Duration>(), shown::<Option<std::time::Duration>>()]);
    map
}

/// 登记一种值怎么显示（调试格式）：之后开发工具能显示这种类型的值
pub fn show_value<T: Debug + 'static>() {
    let (id, format) = shown::<T>();
    let mut formats = formats().write().unwrap_or_else(|e| e.into_inner());
    formats.entry(id).or_insert(format);
}

/// 登记一种值怎么显示、怎么从文字读：之后开发工具能显示，也能直接改这种类型的信号
pub fn edit_value<T: Debug + FromStr + 'static>()
where
    T::Err: std::fmt::Display,
{
    let (id, format) = editable::<T>();
    formats().write().unwrap_or_else(|e| e.into_inner()).insert(id, format);
}

/// 登记一种值，显示和读文字自己给（框架里有自己写法的类型用：颜色、长度……）
pub fn register_value<T: 'static>(show: ShowValue, parse: Option<ParseValue>) {
    formats().write().unwrap_or_else(|e| e.into_inner()).insert(TypeId::of::<T>(), Format { show, parse });
}
