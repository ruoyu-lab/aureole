//! 界面看的状态：都是信号。[`Model::apply`] 把应用发来的消息写进信号，界面上的操作改信号、发请求。
//!
//! 只有一个"选中的"（[`Selection`]）：元素、事件、帧、动画、信号里的一个，检查器看它。左栏的结构、时间线上的记号、
//! 检查器里的链接都是选它。应用的窗口里画什么（[`Model::highlight_wanted`]）也从这里算出来。

use std::cell::RefCell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::rc::Rc;

use aureole::prelude::*;
use devtools::discovery::AppEntry;
use devtools::protocol::{
    AnimationInfo, ChangeInfo, ClockInfo, ClockOp, ConsoleEntry, ConsoleLevel, WatchInfo, CurveEdit, CurveInfo, ElementDetail, EventRecord, FailedEdit, FrameSample, LayoutHint, LayoutPartInfo, Highlight, Message, NodeInfo, PerfSample, Request, SignalDetail, SignalInfo, SignalKind, SignalWrite, Simulation, SourceLocation, TrackInfo,
    WindowInfo, flags,
};

use crate::color::{self, ColorFormat};
use crate::source;

mod inspector;
mod elements;
mod timeline;
pub use timeline::SlowCause;
mod actions;

/// 时间线上的事件留这么多条
const MAX_EVENTS: usize = 3000;
/// 帧留这么多
const MAX_FRAMES: usize = 3000;
/// 动画留这么多段
const MAX_ANIMATIONS: usize = 800;
/// 信号的写留这么多次
const MAX_WRITES: usize = 3000;
/// 控制台留这么多条（和应用里留的一样多）
pub const MAX_CONSOLE: usize = 5000;
/// 性能的读数留这么久（秒）：最长看 5 分钟
const PERF_KEEP: f64 = 310.0;
/// 盯着的值每个留这么多次变化
const MAX_WATCH_HISTORY: usize = 200;
/// 盯着的值最多保留这么多条（与服务端上限对齐）
const MAX_WATCHES: usize = 256;
/// 动态的一组子元素默认先显示这么多个，别的折成一行"还有几行"
pub const GROUP_PREVIEW: usize = 3;
/// 动态的一组那一行的 key：最高位置 1，和元素的编号分开
const GROUP_KEY: u64 = 1 << 63;
/// "还有几行"那一行的 key
const MORE_KEY: u64 = 1 << 62;
/// 时间线默认显示最近这么多秒
pub const DEFAULT_SPAN: f64 = 6.0;
/// 时间线跟着此刻走时多久重画一次
const TICK: std::time::Duration = std::time::Duration::from_millis(33);

/// 连着的应用
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Connected {
    /// 名字
    pub app: String,
    /// 进程号
    pub pid: u32,
    /// 工作目录：源码的相对路径从这里找
    pub cwd: String,
}

/// 看哪一页：结构、信号、控制台、性能是独立的页（标题栏的页签切换），结构/信号页各有各的选中的和左栏的宽
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Left {
    /// 元素的结构：左栏是结构，检查器看元素、事件、帧、动画
    #[default]
    Tree,
    /// 信号：左栏是信号，检查器看信号
    Signals,
    /// 控制台：全宽日志列表（可选左侧观察栏），没有独立检查器
    Console,
    /// 性能：CPU、内存、GPU、显存的曲线，左边是模拟慢的机器（没有检查器）
    Performance,
}

impl Left {
    /// 选中的这个在哪一页看（没选中时不换页）
    pub fn of(selection: Selection) -> Option<Self> {
        match selection {
            Selection::None | Selection::Write(_) => None,
            Selection::Signal(_) => Some(Left::Signals),
            Selection::Console(_) => Some(Left::Console),
            _ => Some(Left::Tree),
        }
    }
}

/// 元素检查器的页
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ElementTab {
    /// 按来源分块的代码、强制状态
    #[default]
    Styles,
    /// 当前容器和子项的局部布局图
    Layout,
    /// 大小、每个属性最后的值
    Computed,
    /// 自己登记的事件
    Events,
}

/// 检查器在看的那一个
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Selection {
    /// 什么都没选
    #[default]
    None,
    /// 元素（编号）
    Element(u64),
    /// 事件（第几个）
    Event(u64),
    /// 帧（工具里的编号）
    Frame(u64),
    /// 动画（编号）
    Animation(u64),
    /// 信号（编号）
    Signal(u64),
    /// 一次写信号（第几次写）：谁跟着变了
    Write(u64),
    /// 控制台的一条打印（第几条；合在一起的几条是第一条）：点开的那一行
    Console(u64),
}

/// 要应用发哪些数据（按当前页签与时间线开关动态决定）
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Subscription {
    tree: bool,
    signals: bool,
    timeline: bool,
    console: bool,
    performance: bool,
}

impl Subscription {
    fn request(self) -> Request {
        Request::Subscribe { tree: self.tree, signals: self.signals, timeline: self.timeline, console: self.console, performance: self.performance }
    }
}

/// 盯着的一个值和它变过的样子
#[derive(Clone, Debug, PartialEq)]
pub struct Watch {
    /// 现在的
    pub info: WatchInfo,
    /// 每次变化的时刻和值，最老的在前面（第一次的也在）
    pub history: Vec<(f64, String)>,
}

/// 元素树里显示的一行
#[derive(Clone, Debug, PartialEq)]
pub struct TreeRow {
    /// 列表里认这一行：元素是它的编号，动态的一组和"还有几行"另算
    pub key: u64,
    /// 缩进
    pub depth: u32,
    /// 这一行的元素（动态的一组那一行是它自己的信息，`id` 是 0）；"还有几行"那一行是 `None`
    pub node: Option<NodeInfo>,
    /// 有子元素（显示折叠的三角）
    pub has_children: bool,
    /// 折着
    pub collapsed: bool,
    /// "还有几行"：折起来的个数和属于哪一组
    pub more: Option<(usize, u64)>,
}

/// ⌘K 里的一项
#[derive(Clone, Debug, PartialEq)]
pub struct PaletteItem {
    /// 种类：元素、信号、命令
    pub kind: &'static str,
    /// 名字
    pub title: String,
    /// 右边淡色的（代码的位置、快捷键）
    pub note: String,
    /// 选了以后做什么
    pub action: PaletteAction,
}

/// ⌘K 里选了一项以后做什么
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PaletteAction {
    /// 选中元素
    Element(u64),
    /// 选中信号
    Signal(u64),
    /// 在应用里选取
    Pick,
    /// 暂停、继续
    TogglePause,
    /// 慢放
    Speed(u8),
    /// 轮廓
    Outlines,
    /// 重画的地方闪一下
    Repaints,
    /// 合成层
    Layers,
    /// 复制选中的元素的代码
    CopyCode,
}

/// 单个信号的行级细粒度响应式槽位（仅该信号变更或写入时通知对应行，不牵连其他行）
#[derive(Clone, Copy)]
pub struct SignalSlot {
    /// 信号最新概况
    pub info: Signal<SignalInfo>,
    /// 该信号最近一次写入脉冲（每次写入加一）
    pub write_pulse: Signal<u64>,
}

/// 发请求的地方：连接换了就换一个
type Sink = Rc<dyn Fn(&Request)>;

/// 应用此刻的宿主时间：最近一批带来的读数和收到它的时刻
#[derive(Clone, Copy, Debug)]
pub struct AppClock {
    /// 读数（秒）
    pub now: f64,
    /// 收到的时刻（工具自己的统一时钟，秒）：测试工具里是虚拟时间，时间线不会在算位置和点下去之间按真实时间挪动
    pub at: f64,
}

impl AppClock {
    /// 收到以后过了多久（秒）
    pub fn elapsed(&self) -> f64 {
        (aureole::host::clock::now() - self.at).max(0.0)
    }
}

/// 界面看的状态。句柄是 `Copy` 的
#[derive(Clone, Copy)]
pub struct Model {
    pub(crate) history: Signal<crate::writeback::History>,
    // ---- 连接 ----
    /// 找到的应用
    pub apps: Signal<Vec<AppEntry>>,
    /// 现在连着的应用
    pub connected: Signal<Option<Connected>>,
    /// 用户选了连哪个应用（进程号）；`None` 是连第一个
    pub wanted_app: Signal<Option<u32>>,
    /// 应用开着的窗口
    pub windows: Signal<Vec<WindowInfo>>,
    /// 在看的窗口
    pub window: Signal<Option<u64>>,
    /// 要告诉用户的话：请求没做成、复制好了
    pub notice: Signal<Option<String>>,

    // ---- 指认 ----
    /// 检查器在看的
    pub selection: Signal<Selection>,
    /// 鼠标指着的结构里的一行：应用的窗口里框出它
    pub hover: Signal<Option<u64>>,
    /// 正在应用的窗口里选取
    pub picking: Signal<bool>,
    /// 应用的窗口里画出每个元素的轮廓
    pub outlines: Signal<bool>,
    /// 应用的窗口里重画的地方闪一下
    pub repaints: Signal<bool>,
    /// 应用的窗口里画出合成层
    pub layers: Signal<bool>,
    /// 底下的时间线显示着（标题栏的按钮、⌘J 收起和显示）
    pub timeline_shown: Signal<bool>,

    // ---- 页 ----
    /// 当前所在的页（结构、信号、控制台或性能）
    pub left: Signal<Left>,
    /// 结构页左栏的宽（拖中间的分界线改；结构页左栏宽、检查器窄，信号页反过来，两页分开记）
    pub left_width: Signal<f32>,
    /// 信号页左栏的宽
    pub signals_left_width: Signal<f32>,
    /// 找元素的字
    pub tree_filter: Signal<String>,
    /// 找信号的字
    pub signal_filter: Signal<String>,
    /// 信号那一栏只看哪一种（`None` 是全部）
    pub signal_kind: Signal<Option<SignalKind>>,
    /// 元素树
    pub nodes: Signal<Rc<Vec<NodeInfo>>>,
    /// 用户点过三角的行（和默认的折叠相反）
    pub toggled: Signal<Rc<HashSet<u64>>>,
    /// 展开了全部的动态的一组
    pub expanded_groups: Signal<Rc<HashSet<u64>>>,
    /// 结构要滚到这个元素
    pub reveal: Signal<Option<u64>>,

    // ---- 元素 ----
    /// 选中的元素的详细信息（颜色已经按选的写法改写，见 [`crate::color`]）
    pub detail: Signal<Option<Rc<ElementDetail>>>,
    /// 应用发来的详细信息（颜色是十六进制）：换写法时按它重新改写
    detail_raw: StoredValue<Option<Rc<ElementDetail>>>,
    /// 每一行颜色显示成什么写法（键是 [`color_line`]，没记的是十六进制）：在那一行的选择器里切、在那一行打了
    /// `rgb(…)` 时记下，只换那一行
    pub color_formats: Signal<HashMap<String, ColorFormat>>,
    /// 开着颜色选择器的那一行（和 [`Self::editing`] 一样按行认）
    pub color_editing: Signal<Option<String>>,
    /// 展开着的嵌套的值（焦点环、几层投影……）：键同 [`color_line`]，切回这个元素还是那样
    pub nested_open: Signal<Rc<HashSet<String>>>,
    /// 应用里用到的颜色（颜色选择器里列出来）
    pub used_colors: Signal<Vec<String>>,
    /// 正在改的属性
    pub editing: Signal<Option<String>>,
    /// 改属性的输入框里的字
    pub draft: Signal<String>,
    /// 元素检查器在看哪一页：样式、已计算、事件
    pub element_tab: Signal<ElementTab>,
    /// 现场改过文字的元素（按钮的字在它里面的文字元素上，按钮的详细信息里看不到，工具自己记着）
    pub edited_texts: Signal<Vec<u64>>,
    /// 元素上加了、还没写值的状态（"+ 添加状态"选的）：元素和状态
    pub element_states: Signal<Vec<(u64, String)>>,
    /// 换了名字的属性：元素、原来的名字、换成的名字（新的那一行写"从 height 改来"，还原时两个一起）
    pub renamed: Signal<Vec<(u64, String, String)>>,
    /// 写错了、应用没收的值（属性名不对、值读不懂）：那一行划掉留着，点了接着改，不还原
    pub invalid: Signal<Vec<Invalid>>,
    /// 在元素上的状态那一节里加的值：元素、状态、属性名（样式对象在这个状态下也写了这个属性时，靠它分清列在哪）
    pub own_state_values: Signal<Vec<(u64, String, String)>>,
    /// 打开着改曲线的浮层：元素、属性名
    pub curve_editing: Signal<Option<(u64, String)>>,
    /// 指着的布局属性（内外边距、间距、宽高；里外几层都指着时最里面的在最后）：应用里画出它占的那块
    pub layout_hover: Signal<Vec<String>>,
    /// 指着过渡那一行：它管的那个属性的一行一起亮
    pub lit_prop: Signal<Option<String>>,
    /// "计算后"里找属性的字
    pub computed_filter: Signal<String>,

    // ---- 时间线 ----
    /// 事件，最新的在后面
    pub events: Signal<Rc<VecDeque<EventRecord>>>,
    /// 帧：编号和帧，最新的在后面
    pub frames: Signal<Rc<VecDeque<(u64, FrameSample)>>>,
    /// 采样目标独立于当前检查器，选中帧时不停止。
    pub layout_watch: Signal<Option<u64>>,
    /// 固定的参考帧，时间线滚出时也可继续比较。
    pub layout_base: Signal<Option<(u64, devtools::protocol::LayoutSnapshot)>>,
    next_frame: Signal<u64>,
    /// 动画，按开始的先后（应用那边忘了的这里还留着）
    pub animations: Signal<Rc<Vec<AnimationInfo>>>,
    /// 信号的写，最新的在后面
    pub writes: Signal<Rc<VecDeque<SignalWrite>>>,
    /// 动画时钟
    pub clock: Signal<ClockInfo>,
    /// 应用此刻的宿主时间
    pub app_clock: Signal<Option<AppClock>>,
    /// 时间线显示多少秒
    pub span: Signal<f64>,
    /// 暂停时时间线停在哪（宿主时间）；`None` 是跟着此刻走
    pub frozen: Signal<Option<f64>>,
    /// 暂停后拖到了哪（宿主时间）
    pub scrub: Signal<Option<f64>>,
    /// 选中的动画按曲线算出来的值
    pub curve: Signal<Option<Rc<TrackInfo>>>,
    /// 选中的一次写引起的属性变化（第几次写，变化）
    pub write_effects: Signal<Option<(u64, Rc<Vec<ChangeInfo>>)>>,
    /// 元素检查器里展开着"为什么"的属性和看的是它的哪一次变化
    pub why_open: Signal<Option<(String, u64)>>,
    /// 时间线跟着此刻走时隔一小会儿变一次：画时间线、曲线上此刻的竖线的读它
    pub tick: Signal<u64>,
    /// 1Hz 低频节拍：供“多久前”等相对时间文字刷新，避免 30Hz 频繁重算
    pub slow_tick: Signal<u64>,

    // ---- 信号 ----
    /// 信号
    pub signals: Signal<Rc<Vec<SignalInfo>>>,
    /// 按信号编号索引的行级细粒度槽位（供信号列表原地更新值与写入闪动，避免整表重建）
    signal_slots: StoredValue<HashMap<u64, SignalSlot>>,
    /// 一共有几个（框架内部的没发时也算上）
    pub signal_total: Signal<u32>,
    /// 显示框架内部的
    pub internals: Signal<bool>,
    /// 每个信号最近一次写的宿主时刻（信号那一栏里写了的那一行闪一下）
    pub last_writes: Signal<Rc<HashMap<u64, f64>>>,
    /// 选中的信号的详细信息
    pub signal_detail: Signal<Option<Rc<SignalDetail>>>,
    /// 收到当前 `signal_detail` 的本地统一时钟时刻（秒），配合 `slow_tick` 推算相对时间
    pub signal_detail_at: Signal<Option<f64>>,
    /// 正在改信号的值
    pub signal_editing: Signal<bool>,
    /// 改值的输入框里的字
    pub signal_draft: Signal<String>,

    // ---- 控制台 ----
    /// 应用打印的，按先后（最多 [`MAX_CONSOLE`] 条；断开后留着，应用崩了也看得到最后几行）
    pub console: Signal<Rc<VecDeque<Rc<ConsoleEntry>>>>,
    /// 应用里因为留得太多丢掉了几条
    pub console_dropped: Signal<u64>,
    /// 盯着的值
    pub watches: Signal<Rc<Vec<Watch>>>,
    /// 按级别筛：错误、警告、信息、调试（追踪算调试）
    pub console_levels: Signal<[bool; 4]>,
    /// 按文字筛
    pub console_filter: Signal<String>,
    /// 展开着的值：`第几条:第几个值.路径`
    pub console_open: Signal<Rc<HashSet<String>>>,
    /// 不在控制台页时新来的错误几条（页签上标红色的数）
    pub console_unseen: Signal<u32>,
    /// 时间线上点了一条打印：列表滚到它（在列表里点的不滚）
    pub console_reveal: Signal<Option<u64>>,
    /// 控制台左边（盯着的值）开着
    pub console_sidebar: Signal<bool>,

    // ---- 性能 ----
    /// 读数，最老的在前面（留 `PERF_KEEP` 秒）
    pub perf: Signal<Rc<VecDeque<PerfSample>>>,
    /// 看最近多少秒
    pub perf_range: Signal<f64>,
    /// 暂停着：停在这一刻（读数照收）
    pub perf_frozen: Signal<Option<f64>>,
    /// 钉住的那一刻
    pub perf_pin: Signal<Option<f64>>,
    /// 展开着的：CPU、显存、帧率
    pub perf_open: Signal<[bool; 3]>,
    /// 左边（模拟慢的机器）开着
    pub perf_sidebar: Signal<bool>,
    /// 在模拟什么（工具发出去的；新连上时应用那边是不模拟）
    pub simulation: Signal<Simulation>,

    // ---- ⌘K ----
    /// 开着
    pub palette: Signal<bool>,
    /// 输入的字
    pub palette_query: Signal<String>,
    /// 选着第几项
    pub palette_index: Signal<usize>,

    sink: Signal<Option<Sink>>,
    /// 上次发的：没变不再发
    sent_highlight: StoredValue<Highlight>,
    sent_subscription: StoredValue<Option<Subscription>>,
    /// 每一页离开时选中的（结构、信号、控制台、性能）：切回来时接着看
    page_selections: StoredValue<[Selection; 4]>,
    /// 每个值最后一次发出去写的是什么（没改成的消息回来时，只认最后这一次的）
    sent_values: StoredValue<Vec<(ValueKey, String)>>,
}

impl Default for Model {
    fn default() -> Self {
        Self::new()
    }
}

impl Model {
    /// 还没连上的状态
    pub fn new() -> Self {
        Self {
            apps: signal(Vec::new()),
            connected: signal(None),
            wanted_app: signal(None),
            windows: signal(Vec::new()),
            window: signal(None),
            notice: signal(None),
            history: signal(crate::writeback::History::default()),
            selection: signal(Selection::None),
            hover: signal(None),
            picking: signal(false),
            outlines: signal(false),
            repaints: signal(false),
            layers: signal(false),
            timeline_shown: signal(true),
            left: signal(Left::Tree),
            left_width: signal(crate::ui::LEFT_WIDTH),
            signals_left_width: signal(crate::ui::SIGNALS_LEFT_WIDTH),
            page_selections: stored_value([Selection::None; 4]),
            console: signal(Rc::default()),
            console_dropped: signal(0),
            watches: signal(Rc::default()),
            console_levels: signal([true, true, true, false]),
            console_filter: signal(String::new()),
            console_open: signal(Rc::default()),
            console_unseen: signal(0),
            console_reveal: signal(None),
            console_sidebar: signal(false),
            perf: signal(Rc::default()),
            perf_range: signal(60.0),
            perf_frozen: signal(None),
            perf_pin: signal(None),
            perf_open: signal([false; 3]),
            perf_sidebar: signal(true),
            simulation: signal(Simulation::default()),
            tree_filter: signal(String::new()),
            signal_filter: signal(String::new()),
            signal_kind: signal(None),
            nodes: signal(Rc::default()),
            toggled: signal(Rc::default()),
            expanded_groups: signal(Rc::default()),
            reveal: signal(None),
            detail: signal(None),
            detail_raw: stored_value(None),
            color_formats: signal(HashMap::new()),
            nested_open: signal(Rc::new(HashSet::new())),
            color_editing: signal(None),
            used_colors: signal(Vec::new()),
            editing: signal(None),
            draft: signal(String::new()),
            element_tab: signal(ElementTab::Styles),
            edited_texts: signal(Vec::new()),
            element_states: signal(Vec::new()),
            renamed: signal(Vec::new()),
            invalid: signal(Vec::new()),
            own_state_values: signal(Vec::new()),
            curve_editing: signal(None),
            layout_hover: signal(Vec::new()),
            lit_prop: signal(None),
            sent_values: stored_value(Vec::new()),
            computed_filter: signal(String::new()),
            events: signal(Rc::default()),
            layout_watch: signal(None),
            layout_base: signal(None),
            frames: signal(Rc::default()),
            next_frame: signal(1),
            animations: signal(Rc::default()),
            writes: signal(Rc::default()),
            clock: signal(ClockInfo { time: 0.0, speed: 1.0, paused: false }),
            app_clock: signal(None),
            span: signal(DEFAULT_SPAN),
            frozen: signal(None),
            scrub: signal(None),
            curve: signal(None),
            write_effects: signal(None),
            why_open: signal(None),
            tick: signal(0),
            slow_tick: signal(0),
            signals: signal(Rc::default()),
            signal_slots: stored_value(HashMap::new()),
            signal_total: signal(0),
            internals: signal(false),
            last_writes: signal(Rc::default()),
            signal_detail: signal(None),
            signal_detail_at: signal(None),
            signal_editing: signal(false),
            signal_draft: signal(String::new()),
            palette: signal(false),
            palette_query: signal(String::new()),
            palette_index: signal(0),
            sink: signal(None),
            sent_highlight: stored_value(Highlight::default()),
            sent_subscription: stored_value(None),
        }
    }

    /// 换发请求的地方：连上时调用
    pub fn set_sink(&self, sink: impl Fn(&Request) + 'static) {
        let sink: Sink = Rc::new(sink);
        self.sink.set(Some(sink));
    }

    pub(crate) fn clear_sink(&self) {
        self.sink.set(None);
    }

    /// 发一个请求。没连着时什么都不做
    pub fn send(&self, request: &Request) {
        if let Some(sink) = self.sink.get_untracked() {
            sink(request);
        }
    }

    /// 界面建好以后调用一次：要的数据、应用的窗口里画什么跟着状态变，变了就告诉应用
    pub fn start_effects(&self) {
        let model = *self;
        // 时间线跟着此刻往前走（暂停着、没连上时不动）
        aureole::every(TICK, move || {
            if model.frozen.get_untracked().is_none() && model.app_clock.with_untracked(Option::is_some) {
                model.tick.update(|t| *t = t.wrapping_add(1));
            }
        });
        // 1Hz 低频节拍：仅在查看信号详情时刷新“多久前”相对时间
        aureole::every(std::time::Duration::from_secs(1), move || {
            if matches!(model.selection.get_untracked(), Selection::Signal(_)) && model.signal_detail.with_untracked(Option::is_some) {
                model.slow_tick.update(|t| *t = t.wrapping_add(1));
            }
        });
        Effect::new(move || {
            let wanted = model.window.get().is_some().then(|| model.subscription());
            if let Some(wanted) = wanted
                && model.sent_subscription.get() != Some(wanted)
            {
                model.sent_subscription.set(Some(wanted));
                model.send(&wanted.request());
            }
        });
        Effect::new(move || {
            let highlight = model.highlight_wanted();
            if model.sent_highlight.with(|sent| *sent != highlight) {
                model.sent_highlight.set(highlight.clone());
                model.send(&Request::Highlight { highlight });
            }
        });
    }

    /// 要哪些数据：左栏看的那一种，⌘K 开着时两种都要；时间线在显示着时要，控制台在控制台页或时间线显示着时要，性能只在那一页开着时要
    fn subscription(&self) -> Subscription {
        let left = self.left.get();
        let palette = self.palette.get();
        let timeline = self.timeline_shown.get();
        Subscription {
            tree: left == Left::Tree || palette,
            signals: left == Left::Signals || palette,
            timeline,
            console: left == Left::Console || timeline,
            performance: left == Left::Performance,
        }
    }

    /// 连接断了：回到还没连上的样子，用户的设置（左栏看什么、筛选、时间线的长度）留着
    pub fn disconnected(&self) {
        batch(|| {
            self.sink.set(None);
            self.connected.set(None);
            self.windows.set(Vec::new());
            self.window.set(None);
            self.clear_window_state();
            self.signals.set(Rc::default());
            self.clear_signal_slots();
            self.signal_detail.set(None);
            self.signal_detail_at.set(None);
            self.clock.set(ClockInfo { time: 0.0, speed: 1.0, paused: false });
            self.app_clock.set(None);
        });
        self.sent_highlight.set(Highlight::default());
        self.sent_subscription.set(None);
    }

    /// 换窗口、断开时：这个窗口的东西都不要了
    fn clear_window_state(&self) {
        self.history.set(Default::default());
        self.nodes.set(Rc::default());
        self.selection.set(Selection::None);
        self.hover.set(None);
        self.picking.set(false);
        self.detail.set(None);
        self.editing.set(None);
        self.invalid.set(Vec::new());
        self.own_state_values.set(Vec::new());
        self.curve_editing.set(None);
        self.layout_hover.set(Vec::new());
        self.events.set(Rc::default());
        self.layout_watch.set(None);
        self.layout_base.set(None);
        self.frames.set(Rc::default());
        self.animations.set(Rc::default());
        self.writes.set(Rc::default());
        self.curve.set(None);
        self.frozen.set(None);
        self.scrub.set(None);
    }

    /// 应用发来一条消息
    pub fn apply(&self, message: Message) {
        match message {
            Message::Welcome { app, pid, cwd, windows, .. } => {
                // 新连上：应用会先发它留着的全部
                self.clear_console();
                self.watches.set(Rc::default());
                self.console_dropped.set(0);
                // 新连上的应用没在模拟，读数从头记
                self.perf.set(Rc::default());
                self.perf_frozen.set(None);
                self.perf_pin.set(None);
                self.simulation.set(Simulation::default());
                self.connected.set(Some(Connected { app, pid, cwd }));
                self.notice.set(None);
                self.sent_subscription.set(None);
                self.sent_highlight.set(Highlight::default());
                self.set_windows(windows);
            }
            Message::Refused { reason } => self.notice.set(Some(reason)),
            Message::Windows { windows } => self.set_windows(windows),
            Message::Tree { window, mut nodes } => {
                if self.window.get_untracked() == Some(window) {
                    fill_control_labels(&mut nodes);
                    // 还没选过：选中根元素，检查器不留空
                    let first = nodes.iter().find(|n| n.id != 0).map(|n| n.id);
                    let lost = match self.selection.get_untracked() {
                        Selection::None => true,
                        Selection::Element(id) => !nodes.iter().any(|n| n.id == id),
                        _ => false,
                    };
                    self.nodes.set(Rc::new(nodes));
                    if lost && let Some(first) = first {
                        self.select(Selection::Element(first));
                    }
                }
            }
            Message::Detail { detail } => {
                if let Some(d) = &detail { self.reconcile_write(d); }
                let raw = detail.map(Rc::from);
                self.detail_raw.set(raw.clone());
                self.detail.set(raw.map(|d| self.colors_written(&d)));
            }
            Message::UsedColors { colors } => self.used_colors.set(colors),
            Message::Console { entries, watches, dropped } => batch(|| self.add_console(entries, watches, dropped)),
            Message::Performance { sample } => self.add_perf(*sample),
            Message::WriteEffects { seq, changes } => self.write_effects.set(Some((seq, Rc::new(changes)))),
            Message::Picked { window, node } => {
                if self.window.get_untracked() != Some(window) {
                    self.set_window(Some(window));
                }
                batch(|| {
                    self.picking.set(false);
                    self.reveal_node(node);
                    self.select(Selection::Element(node));
                });
            }
            Message::PickCancelled => self.picking.set(false),
            Message::Timeline { window, now, clock, events, frames, animations, writes } => {
                if self.window.get_untracked() == Some(window) {
                    batch(|| {
                        self.app_clock.set(Some(AppClock { now, at: aureole::host::clock::now() }));
                        if self.clock.get_untracked() != clock {
                            self.clock.set(clock);
                        }
                        self.add_events(events);
                        self.add_frames(frames);
                        if let Some(animations) = animations {
                            self.merge_animations(animations);
                        }
                        self.add_writes(writes);
                    });
                }
            }
            Message::Curve { curve } => self.curve.set(curve.map(Rc::from)),
            Message::Signals { nodes, total } => {
                self.sync_signal_slots(&nodes);
                self.signals.set(Rc::new(nodes));
                self.signal_total.set(total);
            }
            Message::SignalDetail { detail } => {
                self.signal_detail_at.set(Some(aureole::host::clock::now()));
                self.signal_detail.set(detail.map(Rc::from));
            }
            Message::Failed { message, edit: Some(edit) } => self.value_failed(edit, message),
            Message::Failed { message, edit: None } => self.notice.set(Some(message)),
        }
    }

    fn set_windows(&self, windows: Vec<WindowInfo>) {
        let current = self.window.get_untracked();
        let keep = current.filter(|id| windows.iter().any(|w| w.id == *id));
        let first = windows.first().map(|w| w.id);
        self.windows.set(windows);
        if keep.is_none() {
            self.set_window(first);
        }
    }

    /// 看另一个窗口
    pub fn set_window(&self, window: Option<u64>) {
        batch(|| {
            self.window.set(window);
            self.clear_window_state();
        });
        self.sent_subscription.set(None);
        self.sent_highlight.set(Highlight::default());
        if let Some(window) = window {
            self.send(&Request::SelectWindow { window });
            let wanted = untracked(|| self.subscription());
            self.sent_subscription.set(Some(wanted));
            self.send(&wanted.request());
        }
    }
}

/// 布局属性画哪一块、哪几边：内外边距（`padding_left` 只是左边，`padding_x` 是左右），间距（`gap_x` 是左右挨着的之间），
/// 宽高是内容。别的属性是 `None`
pub fn layout_part(name: &str) -> Option<(LayoutPartInfo, u8)> {
    const TOP: u8 = 1;
    const RIGHT: u8 = 2;
    const BOTTOM: u8 = 4;
    const LEFT: u8 = 8;
    let sides = |suffix: &str| match suffix {
        "" => Some(TOP | RIGHT | BOTTOM | LEFT),
        "_top" => Some(TOP),
        "_right" => Some(RIGHT),
        "_bottom" => Some(BOTTOM),
        "_left" => Some(LEFT),
        "_x" => Some(LEFT | RIGHT),
        "_y" => Some(TOP | BOTTOM),
        _ => None,
    };
    if let Some(rest) = name.strip_prefix("padding") {
        return Some((LayoutPartInfo::Padding, sides(rest)?));
    }
    if let Some(rest) = name.strip_prefix("margin") {
        return Some((LayoutPartInfo::Margin, sides(rest)?));
    }
    match name {
        "gap" => Some((LayoutPartInfo::Gap, 16 | 32)),
        "gap_x" => Some((LayoutPartInfo::Gap, 16)),
        "gap_y" => Some((LayoutPartInfo::Gap, 32)),
        "width" | "height" | "min_width" | "max_width" | "min_height" | "max_height" | "content" => Some((LayoutPartInfo::Content, TOP | RIGHT | BOTTOM | LEFT)),
        _ => None,
    }
}

/// 一个值是哪个：元素、状态（元素上的是 `None`，样式对象各状态下的是状态名，平时是空的）、属性名
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ValueKey {
    /// 元素
    pub node: u64,
    /// 状态：元素上的是 `None`
    pub state: Option<String>,
    /// 属性名
    pub name: String,
}

impl ValueKey {
    /// 拼一个
    pub fn new(node: u64, state: Option<&str>, name: &str) -> Self {
        Self { node, state: state.map(str::to_owned), name: name.to_owned() }
    }
}

/// 写错了、应用没收的值：那一行划掉留着
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Invalid {
    /// 哪个值
    pub key: ValueKey,
    /// 写的值
    pub value: String,
    /// 应用说的原因（指着划掉的那一行时显示）
    pub message: String,
}

/// 结构里走一步
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// 父元素
    Parent,
    /// 第一个子元素
    Child,
    /// 后一个兄弟
    Next,
    /// 前一个兄弟
    Previous,
}

thread_local! {
    /// 信号的名字：读过的源码行不再读
    static NAMES: RefCell<HashMap<(String, u32, u32), Option<String>>> = RefCell::new(HashMap::new());
}

/// 默认折着的行（见 [`Model::default_collapsed`]）
fn folded_by_default(nodes: &[NodeInfo], keyed: &[(u64, Option<usize>)]) -> HashSet<u64> {
    nodes
        .iter()
        .enumerate()
        .filter(|(i, n)| n.id != 0 && n.child_count > 0 && (n.role.is_some() || keyed[*i].1.is_some_and(|p| nodes[p].group.is_some())))
        .map(|(i, _)| keyed[i].0)
        .collect()
}

/// 基础控件（有无障碍的角色、没起名字、自己没有文字）：用它里面第一段文字当说明，读起来像 `button “添加”`
fn fill_control_labels(nodes: &mut [NodeInfo]) {
    for i in 0..nodes.len() {
        if nodes[i].role.is_none() || nodes[i].summary.is_some() || nodes[i].id == 0 {
            continue;
        }
        let depth = nodes[i].depth;
        let found = nodes[i + 1..].iter().take_while(|n| n.depth > depth).find_map(|n| n.summary.clone().filter(|_| n.kind == "text"));
        nodes[i].summary = found;
    }
}

/// 一帧一共多久：主线程和渲染线程里长的那个
pub fn frame_total(frame: &FrameSample) -> f32 {
    let main = frame.main.map_or(0.0, |m| m.total + m.input);
    let render = frame.render.map_or(0.0, |r| r.total);
    main.max(render)
}

/// 找元素：名字、种类、文字、角色、代码的行里有这个词
fn matches(node: &NodeInfo, search: &str) -> bool {
    let has = |s: &Option<String>| s.as_deref().is_some_and(|s| s.to_lowercase().contains(search));
    let at = node.location.as_ref().map(|l| l.short().to_lowercase()).unwrap_or_default();
    display_kind(node).contains(search) || node.kind.to_lowercase().contains(search) || has(&node.name) || has(&node.summary) || has(&node.role) || at.contains(search)
}

/// 元素在列表、标题里显示的种类名：基础控件按无障碍的角色认（button、checkbox……），别的是元素的种类
pub fn display_kind(node: &NodeInfo) -> String {
    if let Some(group) = &node.group {
        return group.clone();
    }
    match node.role.as_deref() {
        Some("Button") => "button".to_owned(),
        Some("CheckBox") => "checkbox".to_owned(),
        Some("Switch") => "switch".to_owned(),
        Some("Slider") => "slider".to_owned(),
        Some("RadioButton") => "radio".to_owned(),
        Some("ComboBox") => "select".to_owned(),
        Some("ProgressIndicator") => "progress".to_owned(),
        Some("Tab") => "tab".to_owned(),
        Some("Link") => "link".to_owned(),
        _ => node.kind.clone(),
    }
}

/// 元素在列表里种类名后面的那一段：起了名字是名字，文字是引号里的内容
pub fn display_label(node: &NodeInfo) -> Option<String> {
    if let Some(group) = &node.group {
        let unit = if group == "each" { "行" } else { "个" };
        return Some(format!("{} {unit}", node.child_count));
    }
    if let Some(name) = &node.name {
        return Some(format!("#{name}"));
    }
    node.summary.as_ref().map(|s| format!("\u{201c}{}\u{201d}", one_line(s, 40)))
}

/// 种类和名字：`button “添加”`
pub fn node_label(node: &NodeInfo) -> String {
    match display_label(node) {
        Some(label) => format!("{} {label}", display_kind(node)),
        None => display_kind(node),
    }
}

/// 一行、最多这么多个字
pub fn one_line(text: &str, max: usize) -> String {
    let line: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if line.chars().count() <= max {
        return line;
    }
    let mut cut: String = line.chars().take(max).collect();
    cut.push('…');
    cut
}

/// 元素在应用里有焦点、悬停这些标记
pub fn has_flag(bits: u16, flag: u16) -> bool {
    bits & flag != 0
}

/// 元素的标记写成几个字（标题下面那一行）
pub fn flag_words(bits: u16) -> Vec<&'static str> {
    [
        (flags::HOVERED, "悬停"),
        (flags::FOCUSED, "有焦点"),
        (flags::DISABLED, "禁用"),
        (flags::ANIMATING, "正在动画"),
        (flags::EXITING, "正在退场"),
        (flags::EDITED, "改过"),
        (flags::COMPOSITED, "合成层"),
    ]
    .into_iter()
    .filter(|(bit, _)| bits & bit != 0)
    .map(|(_, word)| word)
    .collect()
}

/// 路径里的文件名（`src/ui/main.rs` → `main.rs`）
pub fn short_file(file: &str) -> String {
    file.rsplit(['/', '\\']).next().unwrap_or(file).to_owned()
}

/// 类型去掉路径：`alloc::vec::Vec<demo::Task>` → `Vec<Task>`
pub fn short_type(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    let mut word = String::new();
    for c in name.chars() {
        if c.is_alphanumeric() || c == '_' || c == ':' {
            word.push(c);
        } else {
            out.push_str(word.rsplit("::").next().unwrap_or(&word));
            word.clear();
            out.push(c);
        }
    }
    out.push_str(word.rsplit("::").next().unwrap_or(&word));
    out
}

/// 信号的名字缓存（[`source::name_at`] 用）
pub(crate) fn cached_name(key: (String, u32, u32), read: impl FnOnce() -> Option<String>) -> Option<String> {
    if let Some(found) = NAMES.with(|names| names.borrow().get(&key).cloned()) {
        return found;
    }
    let name = read();
    NAMES.with(|names| names.borrow_mut().insert(key, name.clone()));
    name
}

/// 颜色写法按行记的键：元素和那一行的名目（`元素 background`、`状态 hovered background`、`样式 0 hovered background`）
pub fn color_line(node: u64, line: &str) -> String {
    format!("{node} {line}")
}
