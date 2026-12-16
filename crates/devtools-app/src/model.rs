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
    /// 展开着的：CPU、显存
    pub perf_open: Signal<[bool; 2]>,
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
            perf_open: signal([false, false]),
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

    // ---- 指认 ----

    /// 选中一个：元素、事件、帧、动画、信号
    pub fn select(&self, selection: Selection) {
        let before = self.selection.get_untracked();
        // 选中的不在这一页看：换到它那一页（这一页选中的记下，切回来时接着看）
        if let Some(page) = Left::of(selection)
            && page != self.left.get_untracked()
        {
            self.remember_page_selection();
            self.left.set(page);
            if page == Left::Console {
                self.console_unseen.set(0);
            }
        }
        batch(|| {
            self.selection.set(selection);
            self.editing.set(None);
            self.signal_editing.set(false);
            if !matches!(selection, Selection::Element(_)) {
                self.computed_filter.set(String::new());
            }
        });
        let element = |s: Selection| if let Selection::Element(id) = s { Some(id) } else { None };
        let animation = |s: Selection| if let Selection::Animation(seq) = s { Some(seq) } else { None };
        let signal = |s: Selection| if let Selection::Signal(id) = s { Some(id) } else { None };
        if let Selection::Write(seq) = selection
            && selection != before
        {
            self.write_effects.set(None);
            self.send(&Request::WriteEffects { seq });
        }
        if element(selection) != element(before) {
            self.why_open.set(None);
        }
        if element(selection) != element(before) || element(selection).is_some() {
            if element(selection) != element(before) {
                self.detail.set(None);
            }
            self.send(&Request::Select { node: element(selection) });
        }
        if animation(selection) != animation(before) {
            self.curve.set(None);
            self.send(&Request::SelectAnimation { seq: animation(selection) });
        }
        if signal(selection) != signal(before) {
            self.signal_detail.set(None);
            self.signal_detail_at.set(None);
            self.send(&Request::SelectSignal { id: signal(selection) });
        }
    }

    // ---- 控制台 ----

    fn add_console(&self, entries: Vec<ConsoleEntry>, watches: Vec<WatchInfo>, dropped: u64) {
        if !entries.is_empty() {
            let errors = entries.iter().filter(|e| e.level == ConsoleLevel::Error).count() as u32;
            if errors > 0 && self.left.get_untracked() != Left::Console {
                self.console_unseen.update(|n| *n += errors);
            }
            self.console.update(|all| {
                let all = Rc::make_mut(all);
                let known = all.back().map_or(0, |e| e.seq);
                all.extend(entries.into_iter().filter(|e| e.seq > known).map(Rc::new));
                while all.len() > MAX_CONSOLE {
                    all.pop_front();
                }
            });
        }
        if !watches.is_empty() {
            self.watches.update(|all| {
                let all = Rc::make_mut(all);
                for w in watches {
                    match all.iter_mut().find(|x| x.info.id == w.id) {
                        Some(x) => {
                            if x.info.value != w.value {
                                x.history.push((w.time, w.value.clone()));
                                if x.history.len() > MAX_WATCH_HISTORY {
                                    x.history.remove(0);
                                }
                            }
                            x.info = w;
                        }
                        None => {
                            if all.len() >= MAX_WATCHES {
                                all.remove(0);
                            }
                            all.push(Watch { history: vec![(w.time, w.value.clone())], info: w });
                        }
                    }
                }
            });
        }
        if self.console_dropped.get_untracked() != dropped {
            self.console_dropped.set(dropped);
        }
    }

    /// 清空控制台：只清工具里的，应用、终端里的不动；之后打的接着来
    pub fn clear_console(&self) {
        batch(|| {
            self.console.set(Rc::default());
            self.console_open.set(Rc::default());
            self.console_unseen.set(0);
            if matches!(self.selection.get_untracked(), Selection::Console(_)) {
                self.selection.set(Selection::None);
            }
        });
    }

    /// 点一行前面的 ▶：展开、收起它下面的详情
    pub fn toggle_console_detail(&self, seq: u64) {
        self.toggle_console_open(&format!("d{seq}"));
    }

    /// 时间线上点了一条：展开它的详情、滚过去
    pub fn reveal_console(&self, seq: u64) {
        let key = format!("d{seq}");
        if !self.console_open.with_untracked(|o| o.contains(&key)) {
            self.toggle_console_open(&key);
        }
        self.console_reveal.set(Some(seq));
        self.select(Selection::Console(seq));
    }

    /// 展开、收起控制台里的一个值
    pub fn toggle_console_open(&self, key: &str) {
        self.console_open.update(|open| {
            let open = Rc::make_mut(open);
            if !open.remove(key) {
                open.insert(key.to_owned());
            }
        });
    }

    /// 控制台里的一条（编号）
    pub fn console_entry(&self, seq: u64) -> Option<Rc<ConsoleEntry>> {
        self.console.with(|all| {
            let i = all.partition_point(|e| e.seq < seq);
            all.get(i).filter(|e| e.seq == seq).cloned()
        })
    }

    /// 换一页（标题栏的页签）：这一页选中的记下，那一页上次选中的接着看
    pub fn show_page(&self, page: Left) {
        if page == self.left.get_untracked() {
            return;
        }
        self.remember_page_selection();
        let back = self.page_selections.with(|s| s[page as usize]);
        self.left.set(page);
        if page == Left::Console {
            self.console_unseen.set(0);
        }
        self.select(back);
    }

    fn remember_page_selection(&self) {
        let (page, now) = (self.left.get_untracked(), self.selection.get_untracked());
        self.page_selections.update(|s| s[page as usize] = now);
    }

    /// 这一页左栏的宽（控制台、性能没有检查器，用不到）
    pub fn page_left_width(&self) -> Signal<f32> {
        match self.left.get() {
            Left::Signals => self.signals_left_width,
            Left::Tree | Left::Console | Left::Performance => self.left_width,
        }
    }

    // ---- 性能 ----

    /// 应用发来一次读数：太老的不要
    fn add_perf(&self, sample: PerfSample) {
        let newest = sample.time;
        self.perf.update(|all| {
            let all = Rc::make_mut(all);
            all.push_back(sample);
            while all.front().is_some_and(|s| s.time < newest - PERF_KEEP) {
                all.pop_front();
            }
        });
    }

    /// 换成这一套模拟，告诉应用
    pub fn set_simulation(&self, simulation: Simulation) {
        if self.simulation.get_untracked() != simulation {
            self.simulation.set(simulation);
            self.send(&Request::Simulate { simulation });
        }
    }

    /// 暂停、接着看性能的曲线（读数照收）
    pub fn toggle_perf_pause(&self) {
        let latest = self.perf.with_untracked(|all| all.back().map(|s| s.time));
        self.perf_frozen.set(if self.perf_frozen.get_untracked().is_some() { None } else { latest });
    }

    /// 选中一个元素，结构里滚到它
    pub fn select_element(&self, id: u64) {
        batch(|| {
            self.reveal_node(id);
            self.select(Selection::Element(id));
        });
    }

    /// 选中的那个所在的元素：选中的元素、事件的目标、动画所在的元素
    pub fn selected_element(&self) -> Option<u64> {
        match self.selection.get() {
            Selection::Element(id) => Some(id),
            Selection::Event(seq) => self.events.with(|all| all.iter().find(|e| e.seq == seq).and_then(|e| e.path.first().map(|p| p.id))),
            Selection::Animation(seq) => self.animations.with(|all| all.iter().find(|a| a.seq == seq).map(|a| a.node)),
            _ => None,
        }
    }

    /// 应用的窗口里该画什么：只在鼠标指着左栏结构里的一行时框出那个元素（别的时候不画，免得挡住在调的样子）；
    /// 另外是自己打开的轮廓、重画的地方闪一下、合成层。选取时应用自己画指针下的元素
    pub fn highlight_wanted(&self) -> Highlight {
        if self.connected.with(Option::is_none) {
            return Highlight::default();
        }
        Highlight {
            hover: self.hover.get(),
            outlines: self.outlines.get(),
            layout: self.layout_hint(),
            repaints: self.repaints.get(),
            layers: self.layers.get(),
            ..Highlight::default()
        }
    }

    /// 指着选中的元素的一个布局属性：画哪一块、标签上写什么（`.padding(5 6)`）
    fn layout_hint(&self) -> Option<LayoutHint> {
        let name = self.layout_hover.with(|v| v.last().cloned())?;
        let Selection::Element(node) = self.selection.get() else { return None };
        let (part, sides) = layout_part(&name)?;
        let value = self.detail.with(|d| d.as_ref().filter(|d| d.id == node).and_then(|d| d.props.iter().find(|p| p.name == name)).map(|p| p.value.clone()));
        let label = match value {
            _ if name == "content" => "内容".to_owned(),
            Some(value) => format!(".{name}({value})"),
            None => format!(".{name}"),
        };
        Some(LayoutHint { node, part, sides, label })
    }

    /// 指着（`inside`）、离开一个布局属性的一行
    pub fn point_layout(&self, name: &str, inside: bool) {
        self.layout_hover.update(|v| {
            v.retain(|n| n != name);
            if inside {
                v.push(name.to_owned());
            }
        });
    }

    // ---- 过渡 ----

    /// 换掉（或者加上）一条过渡的曲线：应用里马上用上
    pub fn set_transition(&self, node: u64, name: &str, curve: CurveInfo) {
        self.send(&Request::SetTransition { node, name: name.to_owned(), curve });
    }

    /// 撤掉对一条过渡的改动：换回原来的曲线，加的撤掉
    pub fn restore_transition(&self, node: u64, name: &str) {
        if self.curve_editing.with_untracked(|e| e.as_ref().is_some_and(|(n, p)| *n == node && p == name)) {
            self.curve_editing.set(None);
        }
        self.send(&Request::RestoreTransition { node, name: name.to_owned() });
    }

    /// 在应用里放一遍一条过渡
    pub fn play_transition(&self, node: u64, name: &str) {
        self.send(&Request::PlayTransition { node, name: name.to_owned() });
    }

    /// 指着一个元素（离开时传 `None`）
    pub fn point_at(&self, node: Option<u64>) {
        if self.hover.get_untracked() != node {
            self.hover.set(node);
        }
    }

    /// 开始、结束在应用里选取
    pub fn set_picking(&self, on: bool) {
        if self.connected.with_untracked(Option::is_none) {
            return;
        }
        self.picking.set(on);
        self.send(&Request::Pick { on });
    }

    // ---- 结构 ----

    /// 结构滚到这个元素，路上折着的都展开
    pub fn reveal_node(&self, node: u64) {
        let ancestors = self.ancestors_of(node);
        let defaults = self.default_collapsed();
        self.toggled.update(|t| {
            let t = Rc::make_mut(t);
            for key in ancestors {
                let collapsed = defaults.contains(&key) != t.contains(&key);
                if collapsed && !t.remove(&key) {
                    t.insert(key);
                }
            }
        });
        // 折在"还有几行"里的：这一组全部显示
        let group = self.group_of(node);
        if let Some(group) = group {
            self.expand_group(group);
        }
        self.reveal.set(Some(node));
    }

    /// 折起、展开一行
    pub fn toggle(&self, key: u64) {
        self.toggled.update(|t| {
            let t = Rc::make_mut(t);
            if !t.remove(&key) {
                t.insert(key);
            }
        });
    }

    /// 动态的一组显示全部
    pub fn expand_group(&self, group: u64) {
        if self.expanded_groups.with_untracked(|g| g.contains(&group)) {
            return;
        }
        self.expanded_groups.update(|g| {
            Rc::make_mut(g).insert(group);
        });
    }

    /// 元素树里一个元素
    pub fn node(&self, id: u64) -> Option<NodeInfo> {
        self.nodes.with(|nodes| nodes.iter().find(|n| n.id == id).cloned())
    }

    /// 元素显示的名字：`button “添加”`、`row #toolbar`
    pub fn element_label(&self, id: u64) -> String {
        self.node(id).map_or_else(|| "（已经不在了）".to_owned(), |n| node_label(&n))
    }

    /// 每一行的 key（元素是编号，动态的一组另算）和它的父行
    fn keyed(nodes: &[NodeInfo]) -> Vec<(u64, Option<usize>)> {
        let mut out = Vec::with_capacity(nodes.len());
        let mut stack: Vec<usize> = Vec::new();
        let mut ordinal: HashMap<u64, u64> = HashMap::new();
        for (i, node) in nodes.iter().enumerate() {
            while let Some(&top) = stack.last() {
                if nodes[top].depth >= node.depth {
                    stack.pop();
                } else {
                    break;
                }
            }
            let parent = stack.last().copied();
            let key = if node.id != 0 {
                node.id
            } else {
                // 同一个父元素下的第几组
                let parent_key = parent.map_or(0, |p| out.get(p).map_or(0, |(k, _): &(u64, Option<usize>)| *k));
                let n = ordinal.entry(parent_key).or_insert(0);
                *n += 1;
                GROUP_KEY | (parent_key.wrapping_mul(64).wrapping_add(*n) & !(GROUP_KEY | MORE_KEY))
            };
            out.push((key, parent));
            stack.push(i);
        }
        out
    }

    /// 默认折着的行：动态的一组里每一项（有子元素的）先折着，看得清一组有几项；基础控件（按钮、复选框……）
    /// 里面是控件自己的结构，也先折着
    fn default_collapsed(&self) -> HashSet<u64> {
        self.nodes.with_untracked(|nodes| folded_by_default(nodes, &Self::keyed(nodes)))
    }

    fn ancestors_of(&self, node: u64) -> Vec<u64> {
        self.nodes.with_untracked(|nodes| {
            let keyed = Self::keyed(nodes);
            let Some(mut index) = nodes.iter().position(|n| n.id == node) else { return Vec::new() };
            let mut out = Vec::new();
            while let Some(parent) = keyed[index].1 {
                out.push(keyed[parent].0);
                index = parent;
            }
            out
        })
    }

    /// 这个元素是不是动态的一组里的一项：是的话那一组的 key
    fn group_of(&self, node: u64) -> Option<u64> {
        self.nodes.with_untracked(|nodes| {
            let keyed = Self::keyed(nodes);
            let index = nodes.iter().position(|n| n.id == node)?;
            let mut at = index;
            while let Some(parent) = keyed[at].1 {
                if nodes[parent].group.is_some() {
                    return Some(keyed[parent].0);
                }
                at = parent;
            }
            None
        })
    }

    /// 从根到它的父元素
    pub fn path_of(&self, node: u64) -> Vec<u64> {
        self.nodes.with(|nodes| {
            let keyed = Self::keyed(nodes);
            let Some(mut index) = nodes.iter().position(|n| n.id == node) else { return Vec::new() };
            let mut out = Vec::new();
            while let Some(parent) = keyed[index].1 {
                if nodes[parent].id != 0 {
                    out.push(nodes[parent].id);
                }
                index = parent;
            }
            out.reverse();
            out
        })
    }

    /// 结构里的父元素、第一个子元素、前一个、后一个兄弟（方向键走）
    pub fn neighbor(&self, node: u64, step: Step) -> Option<u64> {
        self.nodes.with_untracked(|nodes| {
            let index = nodes.iter().position(|n| n.id == node)?;
            let depth = nodes[index].depth;
            // 动态的一组那一行不是元素：跳过它往里、往外找
            let real = |i: usize| nodes[i].id != 0;
            match step {
                Step::Parent => nodes[..index].iter().rposition(|n| n.depth < depth && n.id != 0).map(|i| nodes[i].id),
                Step::Child => nodes[index + 1..].iter().take_while(|n| n.depth > depth).find(|n| n.id != 0).map(|n| n.id),
                Step::Next | Step::Previous => {
                    let parent_depth = nodes[..index].iter().rposition(|n| n.depth < depth && n.id != 0).map(|i| nodes[i].depth);
                    let siblings: Vec<usize> = (0..nodes.len())
                        .filter(|&i| real(i) && parent_depth.is_none_or(|d| nodes[i].depth > d))
                        .filter(|&i| {
                            let parent = nodes[..i].iter().rposition(|n| n.depth < nodes[i].depth && n.id != 0);
                            let mine = nodes[..index].iter().rposition(|n| n.depth < depth && n.id != 0);
                            parent == mine
                        })
                        .collect();
                    let at = siblings.iter().position(|&i| i == index)?;
                    let next = if step == Step::Next { siblings.get(at + 1) } else { at.checked_sub(1).and_then(|p| siblings.get(p)) };
                    next.map(|&i| nodes[i].id)
                }
            }
        })
    }

    /// 结构里看得见的行：折着的子孙不显示；找的时候显示对得上的和它们的祖先
    pub fn visible_rows(&self) -> Vec<TreeRow> {
        let search = self.tree_filter.get().trim().to_lowercase();
        let toggled = self.toggled.get();
        let expanded = self.expanded_groups.get();
        self.nodes.with(|nodes| {
            let keyed = Self::keyed(nodes);
            let defaults = folded_by_default(nodes, &keyed);
            let collapsed = |key: u64| defaults.contains(&key) != toggled.contains(&key);
            if !search.is_empty() {
                let mut keep = vec![false; nodes.len()];
                for (i, node) in nodes.iter().enumerate() {
                    if matches(node, &search) {
                        let mut at = Some(i);
                        while let Some(index) = at {
                            if keep[index] {
                                break;
                            }
                            keep[index] = true;
                            at = keyed[index].1;
                        }
                    }
                }
                return nodes
                    .iter()
                    .enumerate()
                    .filter(|(i, _)| keep[*i])
                    .map(|(i, n)| TreeRow { key: keyed[i].0, depth: n.depth, node: Some(n.clone()), has_children: n.child_count > 0, collapsed: false, more: None })
                    .collect();
            }
            let mut rows = Vec::new();
            // 折着的行的深度：比它深的跳过
            let mut hidden_below: Option<u32> = None;
            // 每一组已经显示了几个；超过的折成"还有几行"
            let mut groups: Vec<(u32, u64, usize, usize)> = Vec::new();
            for (i, node) in nodes.iter().enumerate() {
                if let Some(depth) = hidden_below {
                    if node.depth > depth {
                        continue;
                    }
                    hidden_below = None;
                }
                while groups.last().is_some_and(|(depth, ..)| node.depth <= *depth) {
                    groups.pop();
                }
                // 组里的直接子项：超过预览的个数时折成一行
                if let Some((depth, group, shown, total)) = groups.last_mut()
                    && node.depth == *depth + 1
                {
                    if *shown >= GROUP_PREVIEW && !expanded.contains(group) {
                        if *shown == GROUP_PREVIEW {
                            rows.push(TreeRow { key: MORE_KEY | (*group & !GROUP_KEY), depth: node.depth, node: None, has_children: false, collapsed: false, more: Some((*total - GROUP_PREVIEW, *group)) });
                            *shown += 1;
                        }
                        // 这一项和它的子孙都不显示
                        hidden_below = Some(node.depth);
                        continue;
                    }
                    *shown += 1;
                }
                let key = keyed[i].0;
                let has_children = node.child_count > 0;
                let folded = has_children && collapsed(key);
                rows.push(TreeRow { key, depth: node.depth, node: Some(node.clone()), has_children, collapsed: folded, more: None });
                if node.group.is_some() {
                    groups.push((node.depth, key, 0, node.child_count as usize));
                }
                if folded {
                    hidden_below = Some(node.depth);
                }
            }
            rows
        })
    }

    // ---- 改元素 ----

    /// 现场改属性
    pub fn set_property(&self, node: u64, name: &str, value: &str) {
        if name == "text" && self.edited_texts.with_untracked(|e| !e.contains(&node)) {
            self.edited_texts.update(|e| e.push(node));
        }
        self.sending_value(ValueKey::new(node, None, name), value);
        self.send(&Request::SetProperty { node, name: name.to_owned(), value: value.to_owned() });
    }

    /// 现场改样式对象在一个状态（空的是平时）下给这个元素的值
    pub fn set_style_property(&self, node: u64, name: &str, state: &str, value: &str) {
        self.sending_value(ValueKey::new(node, Some(state), name), value);
        self.send(&Request::SetStyleProperty { node, name: name.to_owned(), state: state.to_owned(), value: value.to_owned() });
    }

    /// 在元素上的状态那一节里改一个值：记下它是在这里加的（列在这一节，不算改样式对象）
    pub fn set_own_state_value(&self, node: u64, name: &str, state: &str, value: &str) {
        if !self.own_state_values.with_untracked(|v| v.iter().any(|(n, s, p)| *n == node && s == state && p == name)) {
            self.own_state_values.update(|v| v.push((node, state.to_owned(), name.to_owned())));
        }
        self.set_style_property(node, name, state, value);
    }

    /// 这个状态下的值是在元素上的状态那一节里加的
    pub fn is_own_state_value(&self, node: u64, state: &str, name: &str) -> bool {
        self.own_state_values.with(|v| v.iter().any(|(n, s, p)| *n == node && s == state && p == name))
    }

    /// 还原样式对象在一个状态下改过的值
    pub fn restore_style_property(&self, node: u64, name: &str, state: &str) {
        self.drop_invalid(node, Some(state), name);
        if self.own_state_values.with_untracked(|v| v.iter().any(|(n, s, p)| *n == node && s == state && p == name)) {
            self.own_state_values.update(|v| v.retain(|(n, s, p)| !(*n == node && s == state && p == name)));
        }
        self.send(&Request::RestoreStyleProperty { node, name: name.to_owned(), state: state.to_owned() });
    }

    /// 还原现场改过的属性（`None` 是这个元素上全部的：删掉的、换了名字的、加的状态一起）
    pub fn restore_property(&self, node: u64, name: Option<&str>) {
        if name.is_none_or(|n| n == "text") && self.edited_texts.with_untracked(|e| e.contains(&node)) {
            self.edited_texts.update(|e| e.retain(|n| *n != node));
        }
        match name {
            Some(name) => self.drop_invalid(node, None, name),
            None => {
                self.renamed.update(|r| r.retain(|(n, ..)| *n != node));
                self.element_states.update(|s| s.retain(|(n, _)| *n != node));
                self.own_state_values.update(|v| v.retain(|(n, ..)| *n != node));
                self.invalid.update(|v| v.retain(|i| i.key.node != node));
            }
        }
        self.send(&Request::RestoreProperty { node, name: name.map(str::to_owned) });
    }

    /// 元素上一个值清空了：这一行不要了。代码里设的删掉（划掉，能还原），开发工具加的撤掉
    pub fn clear_property(&self, node: u64, name: &str) {
        self.drop_invalid(node, None, name);
        let in_code = self.detail.with_untracked(|d| {
            d.as_ref().filter(|d| d.id == node).and_then(|d| d.props.iter().find(|p| p.name == name)).is_some_and(|p| p.in_code && p.removed.is_none())
        });
        if in_code { self.remove_property(node, name) } else { self.restore_property(node, Some(name)) }
    }

    /// 写错了的值：元素上的 `state` 是 `None`
    pub fn invalid_value(&self, node: u64, state: Option<&str>, name: &str) -> Option<Invalid> {
        let key = ValueKey::new(node, state, name);
        self.invalid.with(|v| v.iter().find(|i| i.key == key).cloned())
    }

    /// 不管写错的那一行了：回到应用里此刻的值
    pub fn drop_invalid(&self, node: u64, state: Option<&str>, name: &str) {
        let key = ValueKey::new(node, state, name);
        if self.invalid.with_untracked(|v| v.iter().any(|i| i.key == key)) {
            self.invalid.update(|v| v.retain(|i| i.key != key));
        }
    }

    /// 要发一个值：先不算写错（改对了就没了），记下最后发的是什么
    fn sending_value(&self, key: ValueKey, value: &str) {
        self.drop_invalid(key.node, key.state.as_deref(), &key.name);
        self.sent_values.update(|sent| {
            sent.retain(|(k, _)| *k != key);
            sent.push((key, value.to_owned()));
            if sent.len() > 64 {
                sent.remove(0);
            }
        });
    }

    /// 应用说这个值没改成：是这个值最后一次发的，就当写错的留着（划掉）
    fn value_failed(&self, edit: FailedEdit, message: String) {
        let key = ValueKey::new(edit.node, edit.state.as_deref(), &edit.name);
        let latest = self.sent_values.with(|sent| sent.iter().any(|(k, v)| *k == key && *v == edit.value));
        if !latest {
            return;
        }
        self.invalid.update(|v| {
            v.retain(|i| i.key != key);
            v.push(Invalid { key, value: edit.value, message });
        });
    }

    /// 删掉元素上的一个属性：元素回到没写它的样子（样式对象给了值的用样式对象的，不然继承或者默认值）
    pub fn remove_property(&self, node: u64, name: &str) {
        self.send(&Request::RemoveProperty { node, name: name.to_owned() });
    }

    /// 元素上的属性换个名字，`to` 是空的时是删掉：代码里设的删掉、开发工具加的撤掉，新名字接过它此刻的值。
    /// 换过一次再换，"从哪个改来"还是最早的那个
    pub fn rename_property(&self, node: u64, from: &str, to: &str) {
        if from == to {
            return;
        }
        let Some(prop) = self.detail.with_untracked(|d| d.as_ref().filter(|d| d.id == node).and_then(|d| d.props.iter().find(|p| p.name == from).cloned())) else { return };
        let earlier = self.renamed.with_untracked(|r| r.iter().find(|(n, _, t)| *n == node && t == from).map(|(_, f, _)| f.clone()));
        if earlier.is_some() || !prop.in_code {
            self.restore_property(node, Some(from));
        } else {
            self.remove_property(node, from);
        }
        self.renamed.update(|r| r.retain(|(n, _, t)| !(*n == node && t == from)));
        if to.is_empty() {
            return;
        }
        self.set_property(node, to, &prop.value);
        if let Some(original) = earlier.or_else(|| prop.in_code.then(|| from.to_owned())) {
            self.renamed.update(|r| r.push((node, original, to.to_owned())));
        }
    }

    /// 撤掉换名字：新的撤掉，原来的回来
    pub fn undo_rename(&self, node: u64, to: &str) {
        let Some(from) = self.renamed.with_untracked(|r| r.iter().find(|(n, _, t)| *n == node && t == to).map(|(_, f, _)| f.clone())) else { return };
        self.renamed.update(|r| r.retain(|(n, _, t)| !(*n == node && t == to)));
        self.restore_property(node, Some(to));
        self.restore_property(node, Some(&from));
    }

    /// 删掉的属性回来（它换了名字的，新的那个一起撤掉）
    pub fn restore_removed(&self, node: u64, name: &str) {
        let renamed_to = self.renamed.with_untracked(|r| r.iter().find(|(n, f, _)| *n == node && f == name).map(|(_, _, t)| t.clone()));
        match renamed_to {
            Some(to) => self.undo_rename(node, &to),
            None => self.restore_property(node, Some(name)),
        }
    }

    /// 元素上加一个状态（还没有值，先列出来写）
    pub fn add_element_state(&self, node: u64, state: &str) {
        if self.element_states.with_untracked(|s| !s.iter().any(|(n, st)| *n == node && st == state)) {
            self.element_states.update(|s| s.push((node, state.to_owned())));
        }
    }

    /// 去掉元素上加的一个状态：这个状态下在这一节里加的值都撤掉（样式对象那一块里改的不动）
    pub fn remove_element_state(&self, node: u64, state: &str) {
        let names: Vec<String> = untracked(|| self.section_values(node, state));
        for name in names {
            self.restore_style_property(node, &name, state);
        }
        self.element_states.update(|s| s.retain(|(n, st)| !(*n == node && st == state)));
    }

    /// 元素上的状态那一节列哪些值：这个状态下开发工具设的值里，样式对象在这个状态下没写的，和在这一节里加的
    pub fn section_values(&self, node: u64, state: &str) -> Vec<String> {
        self.detail.with(|d| {
            let Some(d) = d.as_ref().filter(|d| d.id == node) else { return Vec::new() };
            let declared = |name: &str| d.styles.iter().any(|s| s.declarations.iter().any(|x| x.state == state && x.name == name));
            d.state_edits.iter().filter(|e| e.state == state && (!declared(&e.name) || self.is_own_state_value(node, state, &e.name))).map(|e| e.name.clone()).collect()
        })
    }

    /// 切换一个强制的状态
    pub fn toggle_state(&self, name: &str) {
        let Some(detail) = self.detail.get_untracked() else { return };
        let mut states: Vec<String> = detail.states.iter().filter(|s| s.forced).map(|s| s.name.clone()).collect();
        match states.iter().position(|s| s == name) {
            Some(index) => {
                states.remove(index);
            }
            None => states.push(name.to_owned()),
        }
        self.send(&Request::ForceStates { node: detail.id, states });
    }

    // ---- 时间线 ----

    fn add_events(&self, events: Vec<EventRecord>) {
        if events.is_empty() {
            return;
        }
        self.events.update(|all| {
            let all = Rc::make_mut(all);
            for event in events {
                // 合并的事件（一串移动）同一个编号再来一次：换成新的
                match all.back_mut() {
                    Some(last) if last.seq == event.seq => *last = event,
                    _ => all.push_back(event),
                }
            }
            while all.len() > MAX_EVENTS {
                all.pop_front();
            }
        });
    }

    fn add_frames(&self, frames: Vec<FrameSample>) {
        if frames.is_empty() {
            return;
        }
        let mut next = self.next_frame.get_untracked();
        self.frames.update(|all| {
            let all = Rc::make_mut(all);
            for frame in frames {
                all.push_back((next, frame));
                next += 1;
            }
            while all.len() > MAX_FRAMES {
                all.pop_front();
            }
        });
        self.next_frame.set(next);
    }

    fn merge_animations(&self, latest: Vec<AnimationInfo>) {
        let changed = self.animations.with_untracked(|all| latest.iter().any(|a| !all.iter().any(|b| b == a)));
        if !changed {
            return;
        }
        self.animations.update(|all| {
            let all = Rc::make_mut(all);
            for a in latest {
                match all.iter_mut().rev().find(|b| b.seq == a.seq) {
                    Some(b) => *b = a,
                    None => all.push(a),
                }
            }
            all.sort_by_key(|a| a.seq);
            if all.len() > MAX_ANIMATIONS {
                let excess = all.len() - MAX_ANIMATIONS;
                all.drain(..excess);
            }
        });
    }

    fn add_writes(&self, writes: Vec<SignalWrite>) {
        if writes.is_empty() {
            return;
        }
        self.last_writes.update(|last| {
            let last = Rc::make_mut(last);
            for write in &writes {
                last.insert(write.signal, write.time);
            }
        });
        self.signal_slots.with(|slots| {
            for write in &writes {
                if let Some(slot) = slots.get(&write.signal) {
                    slot.write_pulse.update(|n| *n = n.wrapping_add(1));
                }
            }
        });
        self.writes.update(|all| {
            let all = Rc::make_mut(all);
            all.extend(writes);
            while all.len() > MAX_WRITES {
                all.pop_front();
            }
        });
    }

    /// 元素 `node` 的那一行颜色（`line` 是那一行的名目，见 [`color_line`]）显示成什么写法
    pub fn color_format(&self, node: u64, line: &str) -> ColorFormat {
        self.color_formats.with(|f| f.get(&color_line(node, line)).copied().unwrap_or_default())
    }

    /// 换一行颜色的写法：只换这一行，选中的元素的详细信息按新的写法改写
    pub fn set_color_format(&self, node: u64, line: &str, format: ColorFormat) {
        let key = color_line(node, line);
        if self.color_formats.with_untracked(|f| f.get(&key).copied().unwrap_or_default()) == format {
            return;
        }
        self.color_formats.update(|f| {
            f.insert(key, format);
        });
        if self.detail.with_untracked(|d| d.as_ref().is_some_and(|d| d.id == node))
            && let Some(raw) = self.detail_raw.get()
        {
            self.detail.set(Some(self.colors_written(&raw)));
        }
    }

    /// 在一行颜色里打了一个颜色：按打的写法记下这一行的写法（`rgb(…)`、`rgba(…)`、`#…`）
    pub fn note_typed_color(&self, node: u64, line: &str, text: &str) {
        let t = text.trim();
        if color::Rgba::parse(t).is_none() {
            return;
        }
        let format = if t.starts_with('#') {
            ColorFormat::Hex
        } else if t.to_ascii_lowercase().starts_with("rgba") {
            ColorFormat::Rgba
        } else {
            ColorFormat::Rgb
        };
        self.set_color_format(node, line, format);
    }

    /// 详细信息里的颜色按每一行记的写法改写：属性的值、删掉前的值、继承来的值（跟着元素上那一行）、
    /// 样式对象各状态下的值、元素状态那一节里的值、最近的变化（跟着元素上那一行）
    fn colors_written(&self, detail: &ElementDetail) -> Rc<ElementDetail> {
        let mut d = detail.clone();
        let node = d.id;
        let formats = self.color_formats.get_untracked();
        let format = |line: &str| formats.get(&color_line(node, line)).copied().unwrap_or_default();
        let fix = |v: &mut String, line: &str| {
            let f = format(line);
            if f != ColorFormat::Hex {
                *v = color::shown(v, f);
            }
        };
        for p in &mut d.props {
            let line = format!("元素 {}", p.name);
            fix(&mut p.value, &line);
            if let Some(v) = p.removed.as_mut() {
                fix(v, &line);
            }
            if let Some(i) = p.inherited.as_mut() {
                fix(&mut i.value, &line);
            }
        }
        for (index, s) in d.styles.iter_mut().enumerate() {
            for decl in &mut s.declarations {
                let line = format!("样式 {index} {} {}", decl.state, decl.name);
                if let Some(v) = decl.value.as_mut() {
                    fix(v, &line);
                }
                if let Some(v) = decl.edited.as_mut() {
                    fix(v, &line);
                }
            }
        }
        for e in &mut d.state_edits {
            let line = format!("状态 {} {}", e.state, e.name);
            fix(&mut e.value, &line);
        }
        for c in &mut d.changes {
            let line = format!("元素 {}", c.property);
            fix(&mut c.from, &line);
            fix(&mut c.to, &line);
        }
        Rc::new(d)
    }

    /// 元素 `node` 的那一行嵌套的值展开着
    pub fn nested_is_open(&self, node: u64, line: &str) -> bool {
        self.nested_open.with(|o| o.contains(&color_line(node, line)))
    }

    /// 展开、收起一行嵌套的值
    pub fn toggle_nested(&self, node: u64, line: &str) {
        let key = color_line(node, line);
        self.nested_open.update(|o| {
            let o = Rc::make_mut(o);
            if !o.remove(&key) {
                o.insert(key);
            }
        });
    }

    /// 打开、关上一行的颜色选择器（`key` 认是哪一行）；打开时要一份应用里用到的颜色
    pub fn toggle_color(&self, key: &str) {
        let open = self.color_editing.with_untracked(|k| k.as_deref() == Some(key));
        if open {
            self.color_editing.set(None);
            return;
        }
        batch(|| {
            self.editing.set(None);
            self.color_editing.set(Some(key.to_owned()));
        });
        self.send(&Request::UsedColors);
    }

    /// 选中的元素的一个属性最近的变化，最新的在前面
    pub fn changes_of(&self, name: &str) -> Vec<ChangeInfo> {
        self.detail.with(|d| d.as_ref().map(|d| d.changes.iter().filter(|c| c.property == name).cloned().collect()).unwrap_or_default())
    }

    /// 写信号的那一次是处理哪个事件时写的：事件记着它写的范围；只发给元素自己的事件不知道范围，
    /// 按时刻找写之前最近的一个（50 毫秒以内）
    pub fn event_of_write(&self, seq: u64, time: f64) -> Option<EventRecord> {
        self.events.with(|events| {
            events.iter().find(|e| e.writes[0] < seq && seq <= e.writes[1]).cloned().or_else(|| {
                events.iter().rev().find(|e| e.writes[0] == e.writes[1] && e.time <= time + 0.001 && time - e.time < 0.05 && e.kind != "pointer_move").cloned()
            })
        })
    }

    /// 应用此刻的宿主时间（按最近一批的读数往后推）
    pub fn app_now(&self) -> Option<f64> {
        self.app_clock.get().map(|c| c.now + c.elapsed())
    }

    /// 时间线的右边：暂停时停在暂停的那一刻，平时是此刻
    pub fn timeline_end(&self) -> Option<f64> {
        self.frozen.get().or_else(|| self.app_now())
    }

    /// 暂停、继续应用的动画；暂停时时间线停在这一刻
    pub fn toggle_pause(&self) {
        if self.connected.with_untracked(Option::is_none) {
            return;
        }
        if self.frozen.get_untracked().is_some() {
            batch(|| {
                self.frozen.set(None);
                self.scrub.set(None);
                self.clock.update(|c| c.paused = false);
            });
            self.send(&Request::Clock { op: ClockOp::Resume });
        } else {
            let now = untracked(|| self.app_now());
            batch(|| {
                self.frozen.set(now);
                self.scrub.set(None);
                self.clock.update(|c| c.paused = true);
            });
            self.send(&Request::Clock { op: ClockOp::Pause });
        }
    }

    /// 暂停着时拖到时间线上的一刻：应用的动画拨回那时的样子
    pub fn scrub_to(&self, time: f64) {
        let Some(end) = self.frozen.get_untracked() else { return };
        let span = self.span.get_untracked();
        let time = time.clamp(end - span, end);
        self.scrub.set(Some(time));
        self.send(&Request::Clock { op: ClockOp::SeekHost { time } });
    }

    /// 倍速
    pub fn set_speed(&self, speed: f64) {
        self.clock.update(|c| c.speed = speed);
        self.send(&Request::Clock { op: ClockOp::Speed { speed } });
    }

    /// 从头再放；`curve` 给了时先改曲线
    pub fn replay(&self, seq: u64, curve: Option<CurveEdit>) {
        if self.frozen.get_untracked().is_some() {
            self.toggle_pause();
        }
        self.send(&Request::ReplayAnimation { seq, curve });
    }

    /// 一帧的预算（毫秒）：按窗口所在显示器的刷新率，不知道时按 60Hz
    pub fn budget(&self) -> f32 {
        let window = self.window.get();
        let hz = self.windows.with(|w| w.iter().find(|w| Some(w.id) == window).and_then(|w| w.refresh_hz)).unwrap_or(60.0);
        1000.0 / hz.max(1.0)
    }

    /// 选中的事件
    pub fn event(&self, seq: u64) -> Option<EventRecord> {
        self.events.with(|all| all.iter().rev().find(|e| e.seq == seq).cloned())
    }

    /// 选中的帧
    pub fn frame(&self, n: u64) -> Option<FrameSample> {
        self.frames.with(|all| all.iter().rev().find(|(m, _)| *m == n).map(|(_, f)| f.clone()))
    }

    /// 一段动画
    pub fn animation(&self, seq: u64) -> Option<AnimationInfo> {
        self.animations.with(|all| all.iter().rev().find(|a| a.seq == seq).cloned())
    }

    /// 上一个、下一个超出预算的帧（从选中的那帧算起）
    pub fn step_over_budget(&self, forward: bool) {
        let budget = untracked(|| self.budget());
        let current = match self.selection.get_untracked() {
            Selection::Frame(n) => Some(n),
            _ => None,
        };
        let found = self.frames.with_untracked(|all| {
            let over: Vec<u64> = all.iter().filter(|(_, f)| frame_total(f) > budget).map(|(n, _)| *n).collect();
            match (current, forward) {
                (Some(c), true) => over.into_iter().find(|n| *n > c),
                (Some(c), false) => over.into_iter().rev().find(|n| *n < c),
                (None, _) => over.last().copied(),
            }
        });
        if let Some(n) = found {
            self.select(Selection::Frame(n));
        }
    }

    // ---- 信号 ----

    /// 显示、不显示框架内部的
    pub fn set_internals(&self, on: bool) {
        self.internals.set(on);
        self.send(&Request::SignalFilter { internals: on });
    }

    /// 按文字改信号的值
    pub fn set_signal(&self, id: u64, value: &str) {
        self.send(&Request::SetSignal { id, value: value.to_owned() });
    }

    /// 信号的名字：读源码那一行（`let draft = signal(..)` 里的 `draft`）；读不到时是 `None`
    pub fn signal_name(&self, location: Option<&SourceLocation>) -> Option<String> {
        let cwd = self.connected.with(|c| c.as_ref().map(|c| c.cwd.clone()))?;
        source::name_at(&cwd, location?)
    }

    /// 信号显示的名字：读到的名字，读不到时是类型
    pub fn signal_title(&self, info: &SignalInfo) -> String {
        self.signal_name(info.location.as_ref()).unwrap_or_else(|| short_type(info.type_name.as_deref().unwrap_or("副作用")))
    }

    /// 同步信号行级槽位：仅在单条信号变化时更新对应槽位，移除已消失信号并释放其槽位信号
    fn sync_signal_slots(&self, nodes: &[SignalInfo]) {
        let live: HashSet<u64> = nodes.iter().map(|n| n.id).collect();
        self.signal_slots.update(|slots| {
            slots.retain(|id, slot| {
                let keep = live.contains(id);
                if !keep {
                    slot.info.dispose();
                    slot.write_pulse.dispose();
                }
                keep
            });
            for info in nodes {
                match slots.get(&info.id) {
                    Some(slot) => {
                        if slot.info.with_untracked(|cur| cur != info) {
                            slot.info.set(info.clone());
                        }
                    }
                    None => {
                        slots.insert(info.id, SignalSlot { info: signal(info.clone()), write_pulse: signal(0) });
                    }
                }
            }
        });
    }

    fn clear_signal_slots(&self) {
        self.signal_slots.update(|slots| {
            for (_, slot) in slots.drain() {
                slot.info.dispose();
                slot.write_pulse.dispose();
            }
        });
    }

    /// 取单个信号的行级细粒度槽位
    pub fn signal_slot(&self, id: u64) -> Option<SignalSlot> {
        self.signal_slots.with(|slots| slots.get(&id).copied())
    }

    /// 一个信号的概况（列表里的）
    pub fn signal(&self, id: u64) -> Option<SignalInfo> {
        self.signals.with(|all| all.iter().find(|s| s.id == id).cloned()).or_else(|| self.signal_detail.with(|d| d.as_ref().filter(|d| d.info.id == id).map(|d| d.info.clone())))
    }

    /// 筛过的信号，按创建的文件分组：(文件, 信号)
    pub fn signal_groups(&self) -> Vec<(String, Vec<SignalInfo>)> {
        let search = self.signal_filter.get().trim().to_lowercase();
        let kind = self.signal_kind.get();
        self.signals.with(|all| {
            let mut groups: Vec<(String, Vec<SignalInfo>)> = Vec::new();
            for signal in all.iter().filter(|s| kind.is_none_or(|k| s.kind == k)) {
                let file = signal.location.as_ref().map_or_else(|| "（不知道在哪）".to_owned(), |l| short_file(&l.file));
                if !search.is_empty() {
                    let name = self.signal_name(signal.location.as_ref()).unwrap_or_default();
                    let at = signal.location.as_ref().map(SourceLocation::short).unwrap_or_default();
                    let hay = format!("{name} {at} {} {}", signal.type_name.as_deref().unwrap_or_default(), signal.value.as_deref().unwrap_or_default()).to_lowercase();
                    if !hay.contains(&search) {
                        continue;
                    }
                }
                match groups.iter_mut().find(|(f, _)| *f == file) {
                    Some((_, list)) => list.push(signal.clone()),
                    None => groups.push((file, vec![signal.clone()])),
                }
            }
            // 应用自己的在前面，框架的在后面
            groups.sort_by_key(|(file, list)| (list.first().and_then(|s| s.location.as_ref()).is_some_and(|l| l.framework), file.clone()));
            groups
        })
    }

    // ---- 在编辑器里打开、复制 ----

    /// 在编辑器里打开源码的这一行
    pub fn open_source(&self, location: &SourceLocation) {
        let cwd = self.connected.with_untracked(|c| c.as_ref().map(|c| c.cwd.clone())).unwrap_or_default();
        let message = match source::open(&cwd, location) {
            Ok(()) => format!("在编辑器里打开了 {}", location.short()),
            Err(error) => error,
        };
        self.notice.set(Some(message));
    }

    /// 选中的元素设过的属性写成链式方法，复制
    pub fn copy_element_code(&self) {
        let Selection::Element(id) = self.selection.get_untracked() else { return };
        let Some(detail) = self.detail.get_untracked().filter(|d| d.id == id) else { return };
        let node = untracked(|| self.node(id));
        let kind = node.as_ref().map_or_else(|| detail.kind.clone(), display_kind);
        let summary = node.and_then(|n| n.summary);
        self.copy(crate::code::element_code(&detail, &kind, summary.as_deref()), "复制了这个元素的链式写法");
    }

    /// 复制到剪贴板，告诉用户
    pub fn copy(&self, text: String, done: &str) {
        aureole::clipboard::write_text(text);
        self.notice.set(Some(done.to_owned()));
    }

    // ---- ⌘K ----

    /// 打开、关上 ⌘K
    pub fn set_palette(&self, open: bool) {
        batch(|| {
            self.palette.set(open);
            self.palette_query.set(String::new());
            self.palette_index.set(0);
        });
    }

    /// ⌘K 里对得上的：元素、信号、命令
    pub fn palette_items(&self) -> Vec<PaletteItem> {
        let query = self.palette_query.get().trim().to_lowercase();
        let paused = self.frozen.get().is_some();
        let mut items: Vec<PaletteItem> = Vec::new();
        self.nodes.with(|nodes| {
            for n in nodes.iter().filter(|n| n.id != 0) {
                items.push(PaletteItem {
                    kind: "元素",
                    title: node_label(n),
                    note: n.location.as_ref().map(SourceLocation::short).unwrap_or_default(),
                    action: PaletteAction::Element(n.id),
                });
            }
        });
        self.signals.with(|signals| {
            for s in signals.iter() {
                let name = self.signal_title(s);
                let ty = s.type_name.as_deref().map(short_type).unwrap_or_default();
                items.push(PaletteItem {
                    kind: "信号",
                    title: if ty.is_empty() || ty == name { name } else { format!("{name}  {ty}") },
                    note: s.location.as_ref().map(SourceLocation::short).unwrap_or_default(),
                    action: PaletteAction::Signal(s.id),
                });
            }
        });
        let commands = [
            ("在应用里选取", "⇧⌘C", PaletteAction::Pick),
            (if paused { "继续应用的动画" } else { "暂停应用的动画" }, "空格", PaletteAction::TogglePause),
            ("慢放 0.25×", "", PaletteAction::Speed(25)),
            ("正常速度", "", PaletteAction::Speed(100)),
            (if self.outlines.get() { "收起轮廓" } else { "在应用里画出所有元素的轮廓" }, "", PaletteAction::Outlines),
            (if self.repaints.get() { "重画的地方不再闪" } else { "在应用里重画的地方闪一下" }, "", PaletteAction::Repaints),
            (if self.layers.get() { "收起合成层" } else { "在应用里画出合成层" }, "", PaletteAction::Layers),
        ];
        items.extend(commands.into_iter().map(|(title, note, action)| PaletteItem { kind: "命令", title: title.to_owned(), note: note.to_owned(), action }));
        if matches!(self.selection.get(), Selection::Element(_)) {
            items.push(PaletteItem { kind: "命令", title: "复制选中的元素的代码".to_owned(), note: String::new(), action: PaletteAction::CopyCode });
        }
        if query.is_empty() {
            // 没输入时命令在前面
            items.sort_by_key(|i| i.kind != "命令");
            return items;
        }
        items.retain(|i| format!("{} {} {}", i.kind, i.title, i.note).to_lowercase().contains(&query));
        items
    }

    /// 选了 ⌘K 里的一项
    pub fn run_palette(&self, action: PaletteAction) {
        self.set_palette(false);
        match action {
            PaletteAction::Element(id) => self.select_element(id),
            PaletteAction::Signal(id) => self.select(Selection::Signal(id)),
            PaletteAction::Pick => self.set_picking(true),
            PaletteAction::TogglePause => self.toggle_pause(),
            PaletteAction::Speed(percent) => self.set_speed(f64::from(percent) / 100.0),
            PaletteAction::Outlines => self.outlines.update(|o| *o = !*o),
            PaletteAction::Repaints => self.repaints.update(|o| *o = !*o),
            PaletteAction::Layers => self.layers.update(|o| *o = !*o),
            PaletteAction::CopyCode => self.copy_element_code(),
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
