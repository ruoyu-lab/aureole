//! 开发工具和应用之间的协议：每行一个 JSON 对象，走本机回环的连接，第一条是带令牌的 [`Request::Hello`]。
//! 工具发 [`Request`]，应用里的代理发 [`Message`]。两边用同一个版本的框架时才保证读得懂（[`VERSION`]）。
//!
//! 工具说要哪些数据（[`Request::Subscribe`]）：左栏在看结构时要元素树，在看信号时要信号；时间线要帧、输入、
//! 动画、信号的写，攒成一批（[`Message::Timeline`]）一起发。不要的代理不读、不记。
//!
//! 时刻都是应用的宿主时间（统一时钟的秒数）：事件、帧、动画开始、信号的写、打印对得上，画在同一条时间线上。
//!
//! 控制台：应用打印的（标准输出、标准错误、`tracing`、panic、`aureole::console`）代理都留一份，
//! 工具要了（`Subscribe` 的 `console`）先发留着的全部，之后新打的、盯着的值变了的一批批发（[`Message::Console`]）。
//!
//! 性能：工具要了（`Subscribe` 的 `performance`）代理在后台线程上每 0.5 秒读一次本进程的资源用量，
//! 发一条 [`Message::Performance`]；[`Request::Simulate`] 让应用像在慢的机器上跑，工具断开时还原。

use std::io;

use serde::{Deserialize, Serialize};

/// 协议的版本：两端不一样时不连（改了消息就加一）
pub const VERSION: u32 = 18;

/// 单条工具发往应用的请求允许的最大字节长度（防止异常或恶意超大单行耗尽内存）
pub const MAX_REQUEST_LINE: usize = 1024 * 1024;

/// 单条应用发往工具的消息允许的最大字节长度（容纳大型树/信号快照的同时防止无限增长）
pub const MAX_MESSAGE_LINE: usize = 32 * 1024 * 1024;

/// 按行读取且严格限制单行最大字节数（含换行符），超过 `max_bytes` 立即返回 `InvalidData` 而不继续分配。
/// 返回 `Ok(true)` 表示读到一行（已去掉末尾 `\n` / `\r\n`），`Ok(false)` 表示到达流末尾（EOF）。
pub fn read_line_limited<R: io::BufRead>(reader: &mut R, out: &mut Vec<u8>, max_bytes: usize) -> io::Result<bool> {
    out.clear();
    loop {
        let available = reader.fill_buf()?;
        if available.is_empty() {
            return Ok(!out.is_empty());
        }
        if let Some(pos) = available.iter().position(|&b| b == b'\n') {
            let take = pos + 1;
            if out.len().saturating_add(take) > max_bytes {
                reader.consume(take);
                return Err(io::Error::new(io::ErrorKind::InvalidData, format!("协议单行长度超过上限（{max_bytes} 字节）")));
            }
            out.extend_from_slice(&available[..pos]);
            if out.last() == Some(&b'\r') {
                out.pop();
            }
            reader.consume(take);
            return Ok(true);
        }
        let len = available.len();
        if out.len().saturating_add(len) > max_bytes {
            reader.consume(len);
            return Err(io::Error::new(io::ErrorKind::InvalidData, format!("协议单行长度超过上限（{max_bytes} 字节）")));
        }
        out.extend_from_slice(available);
        reader.consume(len);
    }
}

/// 动画时钟的操作
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum ClockOp {
    /// 暂停
    Pause,
    /// 继续
    Resume,
    /// 倍速
    Speed {
        /// 倍数（1 是正常）
        speed: f64,
    },
    /// 跳到这一刻（动画时间，秒）
    Seek {
        /// 秒
        time: f64,
    },
    /// 暂停着时：动画拨回应用的宿主时刻 `time` 那时的样子（拖时间线）。继续时回到暂停的那一刻接着走
    SeekHost {
        /// 宿主时间，秒
        time: f64,
    },
}

/// 改一段动画的曲线：给了的才改
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct CurveEdit {
    /// 弹簧的响应时间，毫秒
    pub response_ms: Option<f64>,
    /// 弹簧的阻尼比
    pub damping_ratio: Option<f32>,
    /// 补间的时长，毫秒
    pub duration_ms: Option<f64>,
}

/// 工具发给应用的
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Request {
    /// 连接的第一条：发现文件里的令牌和协议版本
    Hello {
        /// 令牌
        token: String,
        /// 工具的协议版本
        protocol: u32,
    },
    /// 看哪个窗口
    SelectWindow {
        /// 窗口的编号
        window: u64,
    },
    /// 要哪些数据：代理只为要的干活
    Subscribe {
        /// 元素树（左栏在看结构）
        tree: bool,
        /// 信号的列表（左栏在看信号）
        signals: bool,
        /// 时间线：帧、输入、动画、信号的写
        timeline: bool,
        /// 控制台：打印的和盯着的值
        console: bool,
        /// 性能：每 0.5 秒一次资源用量
        performance: bool,
    },
    /// 在当前窗口跟踪布局，切换到帧检查器时仍保留目标。
    WatchLayout {
        /// 目标节点，空值停止跟踪。
        node: Option<u64>,
    },
    /// 选中一个元素：之后它变了就发 [`Message::Detail`]。不碰应用的窗口
    Select {
        /// 元素的编号；`None` 不选中
        node: Option<u64>,
        /// 打开布局图时请求从指定下标开始的一页直接子项。其他页不采集。
        layout_start: Option<usize>,
    },
    /// 应用的窗口里画什么（[`Highlight`]）：工具指着、看着的元素。点选时代理自己再加上指针下的那个
    Highlight {
        /// 画什么
        highlight: Highlight,
    },
    /// 开始、结束在应用的窗口里点选元素
    Pick {
        /// 开始
        on: bool,
    },
    /// 现场改属性（覆盖层：信号变了也不会盖回去）
    SetProperty {
        /// 元素的编号
        node: u64,
        /// 属性名
        name: String,
        /// 新的值，写成文字
        value: String,
    },
    /// 换掉（或者加上）元素上一条过渡的曲线：只在应用里临时生效，[`Request::RestoreTransition`] 还原，工具断开时全部还原
    SetTransition {
        /// 元素的编号
        node: u64,
        /// 属性名（能做动画的）
        name: String,
        /// 新的曲线
        curve: CurveInfo,
    },
    /// 撤掉开发工具对一条过渡的改动：换回原来的曲线，加的撤掉
    RestoreTransition {
        /// 元素的编号
        node: u64,
        /// 属性名
        name: String,
    },
    /// 应用里用到的颜色（颜色选择器里列出来点了直接用）：回 [`Message::UsedColors`]
    UsedColors,
    /// 第 `seq` 次写信号引起了哪些属性的变化（时间线上点一次写）：回 [`Message::WriteEffects`]
    WriteEffects {
        /// 第几次写（[`SignalWrite::seq`]）
        seq: u64,
    },
    /// 在应用里放一遍这条过渡：这个属性动过的，按此刻的曲线从头放最近那一次；没动过、别的状态下值不一样的，
    /// 强制那个状态，放完再撤掉（来回各过渡一次）。都没有时回 [`Message::Failed`]
    PlayTransition {
        /// 元素的编号
        node: u64,
        /// 属性名
        name: String,
    },
    /// 删掉元素上的一个属性：元素回到没写它的样子（样式对象给了值的用样式对象的，不然继承或者默认值）。
    /// [`Request::RestoreProperty`] 回到原来的
    RemoveProperty {
        /// 元素的编号
        node: u64,
        /// 属性名
        name: String,
    },
    /// 还原现场改过的属性：`name` 是 `None` 时还原这个元素上全部的（各状态下改的、删掉的也还原）
    RestoreProperty {
        /// 元素的编号
        node: u64,
        /// 属性名
        name: Option<String>,
    },
    /// 现场改样式对象在一个状态下给这个元素的值：只在元素处在那个状态时用（平时的值 `state` 是空的）
    SetStyleProperty {
        /// 元素的编号
        node: u64,
        /// 属性名
        name: String,
        /// 状态（`hovered`、`checked+hovered`）；平时的是空的
        state: String,
        /// 新的值，写成文字
        value: String,
    },
    /// 还原 [`Request::SetStyleProperty`] 改的值
    RestoreStyleProperty {
        /// 元素的编号
        node: u64,
        /// 属性名
        name: String,
        /// 状态；平时的是空的
        state: String,
    },
    /// 强制元素的状态，只影响样式对象、按状态改的值读到的状态（元素没记的状态现补上）
    ForceStates {
        /// 元素的编号
        node: u64,
        /// 强制哪些状态（[`StateInfo::name`]）
        states: Vec<String>,
    },
    /// 动画的时钟：暂停、继续、倍速、跳到某一刻（所有窗口）
    Clock {
        /// 操作
        op: ClockOp,
    },
    /// 选中一段动画：之后发它按曲线算出来的值（[`Message::Curve`]）
    SelectAnimation {
        /// 动画的编号；`None` 不选中
        seq: Option<u64>,
    },
    /// 从头再放一遍这段动画；`curve` 给了时先改曲线
    ReplayAnimation {
        /// 动画的编号
        seq: u64,
        /// 改曲线
        curve: Option<CurveEdit>,
    },
    /// 信号的列表里列不列框架内部的节点（基础控件、内置的绑定）
    SignalFilter {
        /// 显示
        internals: bool,
    },
    /// 选中一个信号：之后它变了就发 [`Message::SignalDetail`]
    SelectSignal {
        /// 节点的编号；`None` 不选中
        id: Option<u64>,
    },
    /// 按文字改信号的值
    SetSignal {
        /// 节点的编号
        id: u64,
        /// 新的值
        value: String,
    },
    /// 模拟慢的机器（整个应用）：换成这一套，默认的是不模拟。工具断开时还原
    Simulate {
        /// 模拟什么
        simulation: Simulation,
    },
}

/// 应用发给工具的
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Message {
    /// 令牌对了：应用的信息
    Welcome {
        /// 应用的协议版本
        protocol: u32,
        /// 应用的名字
        app: String,
        /// 进程号
        pid: u32,
        /// 应用的工作目录：源码的相对路径从这里找（在编辑器里打开、读信号的名字）
        cwd: String,
        /// 开着的窗口
        windows: Vec<WindowInfo>,
    },
    /// 令牌或者版本不对，连接要关了
    Refused {
        /// 原因
        reason: String,
    },
    /// 开着的窗口变了
    Windows {
        /// 开着的窗口
        windows: Vec<WindowInfo>,
    },
    /// 元素树：按树的顺序，父元素在前，子元素紧跟其后
    Tree {
        /// 窗口的编号
        window: u64,
        /// 元素
        nodes: Vec<NodeInfo>,
    },
    /// 选中的元素的详细信息；元素已经卸载时是 `None`
    Detail {
        /// 详细信息
        detail: Option<Box<ElementDetail>>,
    },
    /// 在应用的窗口里点选了元素
    Picked {
        /// 窗口的编号
        window: u64,
        /// 元素的编号
        node: u64,
    },
    /// 点选结束了（用户在应用里按 Esc 或点击空白未命中元素）
    PickCancelled,
    /// 时间线的一批：上一批以后的帧、事件、信号的写，和变了的动画
    Timeline {
        /// 窗口的编号
        window: u64,
        /// 应用此刻的宿主时间：工具按它推时间线的右边
        now: f64,
        /// 动画时钟
        clock: ClockInfo,
        /// 事件，按发生的顺序
        events: Vec<EventRecord>,
        /// 帧，按发生的顺序
        frames: Vec<FrameSample>,
        /// 动画：变了时是正在动的和最近放完的全部（按开始的先后），没变是 `None`
        animations: Option<Vec<AnimationInfo>>,
        /// 应用自己的信号的写，按先后
        writes: Vec<SignalWrite>,
    },
    /// 选中的动画按曲线算出来的值；没了时是 `None`
    Curve {
        /// 曲线
        curve: Option<Box<TrackInfo>>,
    },
    /// 信号、派生值、副作用
    Signals {
        /// 节点，按创建的先后
        nodes: Vec<SignalInfo>,
        /// 一共有几个（框架内部的没发时也算上）
        total: u32,
    },
    /// 选中的信号；释放了时是 `None`
    SignalDetail {
        /// 详细信息
        detail: Option<Box<SignalDetail>>,
    },
    /// 控制台的一批：新打的（按先后）、变了的盯着的值。工具刚要时是应用里留着的全部
    Console {
        /// 打印的
        entries: Vec<ConsoleEntry>,
        /// 变了的盯着的值（第一次的也在）
        watches: Vec<WatchInfo>,
        /// 应用里因为留得太多一共丢掉了几条（最老的先丢）
        dropped: u64,
    },
    /// 性能的一次读数（要了性能时每 0.5 秒一条）
    Performance {
        /// 读数
        sample: Box<PerfSample>,
    },
    /// 应用里用到的颜色（回 [`Request::UsedColors`]），用得多的在前面
    UsedColors {
        /// `#rrggbb` 的写法
        colors: Vec<String>,
    },
    /// 一次写信号引起的属性变化（回 [`Request::WriteEffects`]）
    WriteEffects {
        /// 第几次写
        seq: u64,
        /// 跟着变了的属性，按先后
        changes: Vec<ChangeInfo>,
    },
    /// 请求没做成
    Failed {
        /// 原因
        message: String,
        /// 是改属性的值没改成时：改的是哪个（工具把写错的那一行划掉，不用还原）
        #[serde(default, skip_serializing_if = "Option::is_none")]
        edit: Option<FailedEdit>,
    },
}

/// 没改成的值：[`Request::SetProperty`]、[`Request::SetStyleProperty`] 写的
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FailedEdit {
    /// 元素
    pub node: u64,
    /// 属性名（可能是写错的、没有这个属性）
    pub name: String,
    /// 状态：元素上的值是 `None`，样式对象（各状态下）的值是状态名（平时是空的）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<String>,
    /// 写的值
    pub value: String,
}

/// 应用的窗口里画什么：工具指认元素的时候才画，用户回到应用里用它时是干净的
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Highlight {
    /// 指着的（左栏的一行、时间线上的一个记号、检查器里的一个链接）：浅色的底，标签写着名字、大小、代码的位置
    pub hover: Option<u64>,
    /// 选中的：实线的框和内边距。工具只在鼠标停在它的窗口里时给
    pub selected: Option<u64>,
    /// 画出每个元素的轮廓
    pub outlines: bool,
    /// 红框标出的（选中的帧重新布局了的元素）
    pub warn: Vec<u64>,
    /// 红框旁边的话
    pub warn_note: Option<String>,
    /// 布局的一部分（指着内外边距、间距、宽高这些属性时）：画出它占的那块
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub layout: Option<LayoutHint>,
    /// 重画的地方闪一下：只补了几块的绿色，整份重建时整个窗口一圈红、引起它的元素标红
    pub repaints: bool,
    /// 画出合成层和为什么成层
    pub layers: bool,
}

/// 应用的窗口里画出元素布局的一部分
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LayoutHint {
    /// 元素的编号
    pub node: u64,
    /// 哪一部分
    pub part: LayoutPartInfo,
    /// 外边距、内边距的哪几边（上 1、右 2、下 4、左 8），间距的哪个方向（左右之间 16、上下之间 32）
    pub sides: u8,
    /// 标签上写的（`.padding(5 6)`）
    pub label: String,
}

/// 布局的哪一部分
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LayoutPartInfo {
    /// 外边距：橙色
    Margin,
    /// 内边距：绿色
    Padding,
    /// 子元素之间的间距：紫色
    Gap,
    /// 内容：蓝色
    Content,
}

/// 一次写信号
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SignalWrite {
    /// 第几次写（只往上数）
    pub seq: u64,
    /// 宿主时刻（秒）
    pub time: f64,
    /// 信号的编号
    pub signal: u64,
    /// 写的那一行
    pub location: SourceLocation,
}

/// 一个窗口
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct WindowInfo {
    /// 编号
    pub id: u64,
    /// 标题
    pub title: String,
    /// 显示器的刷新率（赫兹）：一帧的预算。不知道时是 `None`
    pub refresh_hz: Option<f32>,
}

/// 源码里的一个位置
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceLocation {
    /// 文件
    pub file: String,
    /// 行
    pub line: u32,
    /// 列
    pub column: u32,
    /// 在框架自己的代码里（控件里、内置的处理器）
    pub framework: bool,
}

impl SourceLocation {
    /// `文件:行`
    pub fn short(&self) -> String {
        let name = self.file.rsplit(['/', '\\']).next().unwrap_or(&self.file);
        format!("{name}:{}", self.line)
    }
}

/// 元素上的标记（[`NodeInfo::flags`] 的位）
pub mod flags {
    /// 有焦点
    pub const FOCUSED: u16 = 1;
    /// 指针在上面
    pub const HOVERED: u16 = 1 << 1;
    /// 正在动画
    pub const ANIMATING: u16 = 1 << 2;
    /// 有处理器
    pub const LISTENING: u16 = 1 << 3;
    /// 有开发工具改过的属性
    pub const EDITED: u16 = 1 << 4;
    /// 正在退场
    pub const EXITING: u16 = 1 << 5;
    /// 是合成层
    pub const COMPOSITED: u16 = 1 << 6;
    /// 裁掉超出的部分
    pub const CLIPPED: u16 = 1 << 7;
    /// 禁用
    pub const DISABLED: u16 = 1 << 8;
}

/// 元素树里的一行
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct NodeInfo {
    /// 编号：元素卸载以后失效；动态的一组那一行是 0
    pub id: u64,
    /// 深度，根元素是 0
    pub depth: u32,
    /// 种类名
    pub kind: String,
    /// 起的名字
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// 简短的说明：文字的内容、图片的来源
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    /// 无障碍的角色（`Button`、`CheckBox`……）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    /// 子元素个数
    pub child_count: u32,
    /// 动态的一组（`each`、`child_when`、`child_keyed`）那一行：哪一种
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
    /// 建它的源码位置
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub location: Option<SourceLocation>,
    /// 标记（[`flags`]）
    pub flags: u16,
    /// 是合成层时：为什么成层
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub layer: Option<String>,
    /// 最近一秒里它引起了几次整份重建、被补了几次
    #[serde(default, skip_serializing_if = "is_zero_pair")]
    pub repaints: [u16; 2],
}

fn is_zero_pair(pair: &[u16; 2]) -> bool {
    *pair == [0, 0]
}

/// 路径上的一个元素
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PathItem {
    /// 编号
    pub id: u64,
    /// 显示的名字
    pub label: String,
}

/// 属性的值来自哪里
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Source {
    /// 链式方法设的静态值
    Static,
    /// 跟着信号的（闭包、信号、派生值）
    Bound,
    /// 样式对象设的
    Style,
    /// 从祖先继承的
    Inherited,
    /// 没设，是默认值
    Default,
    /// 正在动画
    Animated,
    /// 开发工具改过
    Edited,
}

/// 一个属性此刻的样子
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PropInfo {
    /// 属性名（也是链式方法的名字）
    pub name: String,
    /// 值，写成文字
    pub value: String,
    /// 值的类型
    pub value_type: String,
    /// 来源
    pub source: Source,
    /// 有对应的链式方法
    pub has_method: bool,
    /// 能现场改
    pub editable: bool,
    /// 能写的全部值（对齐、方向、开关这些只有几个固定写法的）：改值时列出来选；别的是空的
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub choices: Vec<String>,
    /// 继承来的：从哪个祖先（编号）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inherited_from: Option<u64>,
    /// 能继承的属性：最近的设了它的祖先和那里的值。元素自己设了、把它盖掉了时也有
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inherited: Option<InheritedValue>,
    /// 元素在代码里设了它（链式方法、绑定；样式对象的不算）：开发工具改了是"改过"，没设过的是"加的"
    pub in_code: bool,
    /// 开发工具删掉了它（[`Request::RemoveProperty`]）：删掉前元素上的值
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub removed: Option<String>,
    /// 能做动画（能加过渡）
    #[serde(default)]
    pub animatable: bool,
}

/// 祖先给的、能继承的值
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct InheritedValue {
    /// 祖先的编号
    pub from: u64,
    /// 那里的值
    pub value: String,
}

/// 开发工具给元素在一个状态下设的值（[`Request::SetStyleProperty`] 设的；样式对象在这个状态下也写了这个属性的，同时也在 [`DeclarationInfo::edited`]）
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct StateEditInfo {
    /// 属性名
    pub name: String,
    /// 状态（`hovered`、`checked+hovered`）
    pub state: String,
    /// 值，写成文字
    pub value: String,
}

/// 元素用了的一个样式对象
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct StyleInfo {
    /// 建它的那一行（`Style::new()`）
    pub location: Option<SourceLocation>,
    /// 它设的值：平时的在前，各状态的在后
    pub declarations: Vec<DeclarationInfo>,
    /// 它写的过渡
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub transitions: Vec<StyleTransitionInfo>,
}

/// 样式对象里写的一条过渡
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct StyleTransitionInfo {
    /// 属性名
    pub name: String,
    /// 写的曲线
    pub curve: CurveInfo,
    /// 被元素上写的、后面的样式对象写的盖掉了
    #[serde(default)]
    pub overridden: bool,
}

/// 元素此刻的一条过渡
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TransitionInfo {
    /// 属性名
    pub name: String,
    /// 此刻用的曲线
    pub curve: CurveInfo,
    /// 写在第几个用了的样式对象里（和 [`ElementDetail::styles`] 的下标一样）；元素上写的、开发工具加的是 `None`
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub style: Option<usize>,
    /// 开发工具改过曲线
    #[serde(default)]
    pub edited: bool,
    /// 开发工具加的
    #[serde(default)]
    pub added: bool,
}

/// 样式对象里的一个值
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeclarationInfo {
    /// 属性名
    pub name: String,
    /// 在什么状态下（`hovered`、`checked+hovered`）；平时的是空的
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub state: String,
    /// 值；跟着信号的是 `None`
    pub value: Option<String>,
    /// 被后面的样式对象、链式方法、开发工具改的值盖掉了
    pub overridden: bool,
    /// 开发工具在这个元素上把它改成的值
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub edited: Option<String>,
}

/// 一个能强制的状态
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StateInfo {
    /// 状态的名字：`hovered`、`pressed`、`focused`、`disabled`
    pub name: String,
    /// 此刻是不是
    pub active: bool,
    /// 样式对象用到了它：强制才有效果
    pub tracked: bool,
    /// 正在强制
    pub forced: bool,
}

/// 元素上登记的一个处理器
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HandlerInfo {
    /// 事件的名字（`click`、`key_down`……）
    pub event: String,
    /// 捕获阶段的
    pub capture: bool,
    /// 框架内置的
    pub builtin: bool,
    /// 登记它的那一行
    pub location: SourceLocation,
}

/// 选中元素内由应用解释的对象。坐标使用元素局部的逻辑像素。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct InspectionInfo {
    /// 宿主提供的对象名
    pub title: String,
    /// 直接在应用中点选的位置；从树里选中时为空
    pub point: Option<[f32; 2]>,
    /// 对象范围，依次为左、上、宽、高
    pub bounds: Option<[f32; 4]>,
    /// 按显示顺序排列的名称和值
    pub fields: Vec<(String, String)>,
}

/// 当前选区的局部布局图，数据来源为布局引擎已计算的逻辑像素。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LayoutMap {
    /// 此节点最近一次实际放置是否使用了简化路径。
    pub simplified: bool,
    /// 选区未变换的外框宽高。
    pub size: [f32; 2],
    /// 窗口逻辑宽高。
    pub viewport: [f32; 2],
    /// 物理与逻辑像素之比。
    pub scale: f32,
    /// 布局方式。
    pub mode: String,
    /// 本节点声明的查询容器。
    pub container: Option<String>,
    /// 最近的祖先容器编号、名称与宽高。
    pub ancestor: Option<(u64, String, [f32; 2])>,
    /// 直接子项总数。
    pub total: usize,
    /// 本页起点。
    pub start: usize,
    /// 每个直接子项的编号及相对位置和尺寸，顺序为 x、y、宽、高。
    pub children: Vec<(u64, [f32; 4])>,
}

/// 预览源码位置。不在协议里发送文件正文。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeclarationSite {
    /// 文件位置。
    pub location: SourceLocation,
    /// 属性名。空字符串表示元素本身。
    pub property: String,
    /// 值在文件中的 UTF-8 字节区间。
    pub range: [usize; 2],
    /// 预览对应文件的版本。
    pub stamp: u64,
    /// 只有直接声明的字面量可替换。
    pub writable: bool,
    /// 直接写在元素上的属性，组合值需要用引号包围。
    pub attribute: bool,
}

/// 选中的元素的详细信息
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ElementDetail {
    /// 选中元素的视图和样式声明位置。
    pub sources: Vec<DeclarationSite>,
    /// 仅在布局页按需返回。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub layout: Option<LayoutMap>,
    /// 应用提供的自定义检查结果，无结果时省略此字段
    #[serde(skip_serializing_if = "Option::is_none")]
    pub inspection: Option<InspectionInfo>,
    /// 编号
    pub id: u64,
    /// 种类名
    pub kind: String,
    /// 起的名字
    pub name: Option<String>,
    /// 简短的说明
    pub summary: Option<String>,
    /// 无障碍的角色
    pub role: Option<String>,
    /// 建它的源码位置
    pub location: Option<SourceLocation>,
    /// 从根到父元素
    pub path: Vec<PathItem>,
    /// 窗口里的位置和大小：x、y、宽、高，逻辑像素
    pub bounds: [f32; 4],
    /// 外边距：上、右、下、左
    pub margin: [f32; 4],
    /// 边框：上、右、下、左
    pub border: [f32; 4],
    /// 内边距：上、右、下、左
    pub padding: [f32; 4],
    /// 标记（[`flags`]）
    pub flags: u16,
    /// 能强制的状态
    pub states: Vec<StateInfo>,
    /// 适用于这个元素的属性
    pub props: Vec<PropInfo>,
    /// 登记了的处理器
    pub handlers: Vec<HandlerInfo>,
    /// 这个元素上正在动、刚放完的动画
    pub animations: Vec<AnimationInfo>,
    /// 按顺序用了的样式对象
    #[serde(default)]
    pub styles: Vec<StyleInfo>,
    /// 开发工具给元素在各状态下设的值，全部的（工具按自己是在哪里改的决定列在哪）
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub state_edits: Vec<StateEditInfo>,
    /// 声明的过渡（此刻用的曲线、从哪来的）
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub transitions: Vec<TransitionInfo>,
    /// 属性最近的变化和它们从哪来的，最新的在前面（每个属性最多几次）
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub changes: Vec<ChangeInfo>,
}

/// 一次属性的变化
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ChangeInfo {
    /// 第几次
    pub seq: u64,
    /// 元素的编号
    pub node: u64,
    /// 元素显示的名字
    pub label: String,
    /// 属性名
    pub property: String,
    /// 什么时候（宿主时刻）
    pub time: f64,
    /// 之前的值
    pub from: String,
    /// 新的值
    pub to: String,
    /// 最初写的信号在最前面，然后是一路的派生值
    pub links: Vec<CauseLinkInfo>,
    /// 引起它的那次写
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub write: Option<CauseWriteInfo>,
    /// 读的是元素自己的状态时：此刻是哪个状态（`悬停`、`平时`）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<String>,
}

/// 来龙去脉上的一个信号、派生值
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CauseLinkInfo {
    /// 编号（和信号的列表里的一样）
    pub id: u64,
    /// 是派生值（不然是信号）
    pub memo: bool,
    /// 创建的那一行
    pub location: SourceLocation,
}

/// 引起变化的那次写
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CauseWriteInfo {
    /// 第几次写（和 [`SignalWrite::seq`] 一样）
    pub seq: u64,
    /// 什么时候（宿主时刻）
    pub time: f64,
    /// 写的那一行
    pub location: SourceLocation,
}

/// 传播的哪一段
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    /// 从外往里
    Capture,
    /// 在目标上
    Target,
    /// 从里往外
    Bubble,
}

/// 事件的大类
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Category {
    /// 指针、点击、滚轮、手势、悬停
    Pointer,
    /// 按键、输入框的改动和提交
    Keyboard,
    /// 焦点
    Focus,
    /// 拖放
    DragDrop,
    /// 别的
    Other,
}

/// 执行了的一个处理器
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HandlerRun {
    /// 登记它的那一行
    pub location: Option<SourceLocation>,
    /// 框架内置的
    pub builtin: bool,
    /// 它停止了传播
    pub stopped: bool,
}

/// 传到一个元素、执行了处理器
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EventStep {
    /// 元素的编号
    pub node: u64,
    /// 哪一段
    pub phase: Phase,
    /// 执行了的处理器
    pub handlers: Vec<HandlerRun>,
}

/// 传播停在哪
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StopInfo {
    /// 元素的编号
    pub node: u64,
    /// 哪一段
    pub phase: Phase,
    /// 是元素的内置行为停止的（不是处理器）
    pub builtin: bool,
    /// 停止它的处理器登记的那一行
    pub location: Option<SourceLocation>,
}

/// 分发过的一个事件
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct EventRecord {
    /// 第几个
    pub seq: u64,
    /// 发生的时刻（秒）
    pub time: f64,
    /// 事件的名字
    pub kind: String,
    /// 大类
    pub category: Category,
    /// 传播路径，从目标往外
    pub path: Vec<PathItem>,
    /// 会传播（有捕获和冒泡）
    pub propagates: bool,
    /// 执行了处理器的那几步
    pub steps: Vec<EventStep>,
    /// 传播停在哪
    pub stopped: Option<StopInfo>,
    /// 事件的内容：名字和值
    pub fields: Vec<(String, String)>,
    /// 合进这一条的次数
    pub repeats: u32,
    /// 处理它时写的信号：第几次写之后（不含）到第几次写（含）；两个数一样是不知道（只发给元素自己的事件）
    #[serde(default)]
    pub writes: [u64; 2],
}

/// 动画的曲线
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum CurveInfo {
    /// 弹簧
    Spring {
        /// 响应时间，毫秒
        response_ms: f64,
        /// 阻尼比
        damping_ratio: f32,
    },
    /// 补间
    Tween {
        /// 时长，毫秒
        duration_ms: f64,
        /// 缓动的写法
        easing: String,
        /// 循环：`once`、`forever`、`alternate`
        repeat: String,
    },
}

/// 动画时钟此刻的样子
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct ClockInfo {
    /// 动画时间，秒
    pub time: f64,
    /// 倍速
    pub speed: f64,
    /// 暂停着
    pub paused: bool,
}

/// 一段动画
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AnimationInfo {
    /// 编号
    pub seq: u64,
    /// 元素的编号
    pub node: u64,
    /// 元素显示的名字
    pub label: String,
    /// 属性名
    pub property: String,
    /// 曲线
    pub curve: CurveInfo,
    /// 起点
    pub from: String,
    /// 终点
    pub to: String,
    /// 开始的时刻（动画时间，秒）
    pub start: f64,
    /// 停下的时刻；一直在动的是 `None`
    pub end: Option<f64>,
    /// 开始的宿主时刻（秒）：时间线上画在这里
    pub host_start: f64,
    /// 停下的宿主时刻（按开始时的倍速算的）；一直在动的是 `None`
    pub host_end: Option<f64>,
    /// 还在动
    pub running: bool,
    /// 被后来的目标打断了
    pub interrupted: bool,
    /// 合成层上，渲染线程推进
    pub compositor: bool,
}

/// 时间轴上的一段：动画和按曲线算出来的值
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TrackInfo {
    /// 动画
    pub animation: AnimationInfo,
    /// (时刻, 值)：时刻是动画时间（秒）
    pub points: Vec<(f64, f32)>,
    /// 值的范围：最小、最大
    pub range: [f32; 2],
}

/// 主线程上一帧的各段，毫秒
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct MainPhases {
    /// 一共（不含两帧之间处理输入）
    pub total: f32,
    /// 上一帧之后处理输入：事件、处理器和它们触发的副作用
    pub input: f32,
    /// 收后台线程交回的结果
    pub tasks: f32,
    /// 推进动画
    pub animate: f32,
    /// 布局
    pub layout: f32,
    /// 生成显示列表
    pub paint: f32,
    /// 写回信号和它们触发的副作用
    pub effects: f32,
    /// 交给渲染线程和系统
    pub submit: f32,
}

/// 模拟慢的机器：默认的是不模拟
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Simulation {
    /// CPU 慢几倍：主线程、渲染线程每一帧、后台线程池每一件活干完，按用的时间多等几倍
    pub cpu: f32,
    /// GPU 慢几倍：渲染线程按量到的 GPU 时间多等几倍再交下一帧
    pub gpu: f32,
    /// 每秒最多出几帧；`None` 跟着显示器
    pub max_fps: Option<f32>,
    /// 显存紧：渲染器不留分组缓存
    pub tight_vram: bool,
    /// 当作开着低电量模式（帧时钟最多 60 帧，应用读 `is_low_power_mode` 是开着）
    pub low_power: bool,
    /// 当作系统打开了"减少动态效果"
    pub reduced_motion: bool,
}

impl Default for Simulation {
    fn default() -> Self {
        Self { cpu: 1.0, gpu: 1.0, max_fps: None, tight_vram: false, low_power: false, reduced_motion: false }
    }
}

impl Simulation {
    /// 什么都没模拟
    pub fn is_off(&self) -> bool {
        *self == Self::default()
    }

    /// 写成一行：`CPU 4× · GPU 2× · 30 帧`；没模拟时是空的
    pub fn summary(&self) -> String {
        let mut parts = Vec::new();
        if self.cpu > 1.0 {
            parts.push(format!("CPU {}×", self.cpu));
        }
        if self.gpu > 1.0 {
            parts.push(format!("GPU {}×", self.gpu));
        }
        if let Some(fps) = self.max_fps {
            parts.push(format!("{fps} 帧"));
        }
        if self.tight_vram {
            parts.push("显存紧".to_owned());
        }
        if self.low_power {
            parts.push("低电量".to_owned());
        }
        if self.reduced_motion {
            parts.push("减少动态效果".to_owned());
        }
        parts.join(" · ")
    }
}

/// 本次采样中一个阶段的实测分布。不含模拟等待，样本数为零表示没有读数。
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct FrameDistribution {
    /// 实际纳入统计的样本数
    pub count: usize,
    /// 第 95 百分位（毫秒）
    pub p95_ms: f32,
    /// 峰值（毫秒）
    pub peak_ms: f32,
    /// 单独这一阶段就超过帧预算的次数
    pub over_budget: usize,
}

/// 性能的一次读数：上一次以来（约 0.5 秒）的平均。CPU 的百分数以一个核占满为 100
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PerfSample {
    /// 宿主时刻（秒）
    pub time: f64,
    /// 这一段多长（秒）
    pub span: f64,
    /// 在看的窗口这一段出了几帧
    pub frames: u32,
    /// 连着出帧时没赶上的帧
    pub dropped: u32,
    /// 主线程、渲染线程、GPU 的分布，分开采样，不能逐帧相加。
    pub stages: [FrameDistribution; 3],
    /// 每秒最多出几帧（显示器的刷新率，模拟着时是模拟的上限）
    pub max_fps: f32,
    /// 主线程平均每帧多少毫秒（不含模拟多等的）
    pub main_ms: f32,
    /// 渲染线程平均每帧多少毫秒（不含模拟多等的）
    pub render_ms: f32,
    /// GPU 平均每帧多少毫秒；量不到（设备不支持时间戳）时是 `None`
    pub gpu_ms: Option<f32>,
    /// CPU：主线程、渲染线程、后台线程池、别的线程
    pub cpu: CpuUsage,
    /// 我们画图让 GPU 忙了百分之几（在看的窗口）
    pub gpu: Option<f32>,
    /// 模拟让 GPU 多占的百分数
    pub gpu_simulated: f32,
    /// 整块 GPU 多忙（所有进程）；读不到是 `None`
    pub gpu_all: Option<f32>,
    /// 内存：物理内存占用（读不到时是常驻内存），字节
    pub memory: Option<u64>,
    /// 显存
    pub vram: VramUsage,
    /// 这时在模拟什么
    pub simulation: Simulation,
    /// 渲染用的 GPU：名字、图形接口、种类（"Apple M4 Pro（Metal，集成显卡）"）；还没选时是空的
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub adapter: String,
}

/// CPU 的百分数（一个核占满为 100）：真用的和模拟多等的分开
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct CpuUsage {
    /// 主线程
    pub main: f32,
    /// 渲染线程（每个窗口一个，合起来）
    pub render: f32,
    /// 后台线程池（任务、解码）
    pub workers: f32,
    /// 后台线程池此刻有几个线程
    pub worker_threads: u32,
    /// 别的线程（系统、字体、开发工具的代理）
    pub other: f32,
    /// 模拟多等的：主线程、渲染线程、后台线程池
    pub simulated: [f32; 3],
}

impl CpuUsage {
    /// 一共（含模拟的）
    pub fn total(&self) -> f32 {
        self.main + self.render + self.workers + self.other + self.simulated.iter().sum::<f32>()
    }
}

/// 显存，字节
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct VramUsage {
    /// 渲染器自己记的：图集（字、路径、小图）、图片（放不进图集的大图）、离屏（分组、模糊）、缓存（内容没变的分组）、缓冲区
    pub parts: [u64; 5],
    /// 系统看到的本进程一共分配的（含交换链、驱动自己的）；读不到是 `None`
    pub system: Option<u64>,
    /// 系统给的上限
    pub budget: Option<u64>,
}

impl VramUsage {
    /// 渲染器记的合计
    pub fn total(&self) -> u64 {
        self.parts.iter().sum()
    }
}

/// 渲染线程上一帧的各段，毫秒
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct RenderPhases {
    /// 一共（不含等交换链给纹理）
    pub total: f32,
    /// 上传显示列表、图集
    pub upload: f32,
    /// 推进合成层的动画
    pub composite: f32,
    /// 编码和提交给显卡
    pub encode: f32,
    /// 呈现
    pub present: f32,
    /// 画进离屏纹理的分组（内容变了，重画的）
    #[serde(default)]
    pub groups_drawn: u32,
    /// 直接用缓存的纹理合成的分组
    #[serde(default)]
    pub cache_hits: u32,
}

/// 为什么布局
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LayoutInfo {
    /// 前几个原因
    pub causes: Vec<CauseInfo>,
    /// 原因一共有几个
    pub total: u32,
    /// 重新量了几个带内容的元素
    pub measured: u32,
}

/// 一个布局的原因
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CauseInfo {
    /// 哪个元素
    pub node: Option<u64>,
    /// 元素显示的名字
    pub label: String,
    /// 原因
    pub why: String,
}

/// 一帧中的局部布局。首项为跟踪目标，随后是父节点和至多 16 个同级节点。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LayoutSnapshot {
    /// 父节点编号。
    pub parent: Option<u64>,
    /// 未采集的同级节点数。
    pub omitted: usize,
    /// 仅包含几何和源码位置。
    pub boxes: Vec<LayoutBox>,
}

/// 取整后的布局与求解时的约束。不含内容、名称、信号或合成层变换。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LayoutBox {
    /// 带代际的节点编号。
    pub id: u64,
    /// 相对父节点的 x、y、宽、高。
    pub rect: [f32; 4],
    /// 样式宽、高。
    pub size: [String; 2],
    /// 主轴起始尺寸。
    pub basis: String,
    /// 增长、收缩系数。
    pub factors: [f32; 2],
    /// 主轴是否水平。
    pub row: bool,
    /// Flex 分配前后的主轴尺寸，未取整。没有求解数据时不推测。
    pub allocation: Option<[f32; 2]>,
    /// 创建位置。
    pub source: Option<SourceLocation>,
}

/// 一帧
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FrameSample {
    /// 仅在明确开启跟踪后随主线程帧发送。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub geometry: Option<LayoutSnapshot>,
    /// 宿主时刻（秒）
    pub time: f64,
    /// 主线程的各段；只有渲染线程画了的帧（合成层的动画）是 `None`
    pub main: Option<MainPhases>,
    /// 渲染线程的各段；这一帧没交给渲染线程（画面没变）时是 `None`
    pub render: Option<RenderPhases>,
    /// 重新布局了
    pub laid_out: bool,
    /// 显示列表变了
    pub repainted: bool,
    /// 图元数
    pub quads: u32,
    /// 合成层数
    pub layers: u32,
    /// 这一帧结束时还在动的动画数
    pub animations: u32,
    /// 为什么布局
    pub layout: Option<LayoutInfo>,
    /// 为什么重画（显示列表变了才有）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paint: Option<PaintInfo>,
}

/// 为什么重画
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PaintInfo {
    /// 整份重建了；假的是只补了几块图元
    pub rebuilt: bool,
    /// 前几个原因（补的时候是补了的元素和属性）
    pub causes: Vec<PaintCauseInfo>,
    /// 原因一共有几个
    pub total: u32,
}

impl PaintInfo {
    /// 只是开发工具画框、闪一下引起的整份重建（顺带画了的能补的改动不算）
    pub fn is_inspector_only(&self) -> bool {
        self.rebuilt && self.causes.iter().any(|c| c.inspector) && self.causes.iter().all(|c| c.inspector || c.patch)
    }
}

/// 一个重画的原因
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PaintCauseInfo {
    /// 哪个元素；重新布局了这类不属于元素的是 `None`
    pub node: Option<u64>,
    /// 元素显示的名字
    pub label: String,
    /// 变了的属性
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub property: Option<String>,
    /// 原因
    pub why: String,
    /// 开发工具自己画框引起的
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub inspector: bool,
    /// 能补的改动：只补了几块的帧里是补了的；整份重建的帧里它不是原因，顺带画了
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub patch: bool,
}

impl FrameSample {
    /// 这一帧会交给渲染线程：显示列表变了，或者还有动画在动
    pub(crate) fn has_render_work(&self) -> bool {
        self.repainted || self.animations > 0 || self.laid_out
    }
}

/// 信号、派生值、副作用的种类
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SignalKind {
    /// 信号
    Signal,
    /// 派生值
    Memo,
    /// 副作用
    Effect,
    /// 存值
    Stored,
}

/// 属性绑定：绑在哪个元素的哪个属性上
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BindingInfo {
    /// 元素的编号
    pub element: u64,
    /// 元素显示的名字（在看的窗口里找不到时是空的）
    pub label: String,
    /// 属性名
    pub what: String,
}

/// 一个信号、派生值、副作用
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SignalInfo {
    /// 编号
    pub id: u64,
    /// 种类
    pub kind: SignalKind,
    /// 创建的那一行
    pub location: Option<SourceLocation>,
    /// 值的类型
    pub type_name: Option<String>,
    /// 值（类型登记过才有）
    pub value: Option<String>,
    /// 能改值
    pub editable: bool,
    /// 属性绑定
    pub binding: Option<BindingInfo>,
    /// 读它的有几个
    pub readers: u32,
    /// 写过几次
    pub writes: u64,
    /// 重新计算过几次
    pub runs: u64,
}

/// 读它的、它读的
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SignalLink {
    /// 编号
    pub id: u64,
    /// 种类
    pub kind: SignalKind,
    /// 创建的那一行
    pub location: Option<SourceLocation>,
    /// 属性绑定
    pub binding: Option<BindingInfo>,
}

/// 一次写
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct WriteInfo {
    /// 写的那一行
    pub location: SourceLocation,
    /// 多少秒以前
    pub ago: f64,
}

/// 直接关系之外的一条依赖边，方向始终是数据源到读取者。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SignalEdge {
    /// 距离选中节点的层数。
    pub depth: u8,
    /// 选中节点的下游。
    pub downstream: bool,
    /// 被读取的信号或派生值。
    pub source: SignalLink,
    /// 读它的派生值、副作用或绑定。
    pub reader: SignalLink,
}

/// 选中的信号和一次快照中采集的依赖路径。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SignalDetail {
    /// 第二至第四层的依赖边。直接关系由 sources 和 readers 给出。
    pub edges: Vec<SignalEdge>,
    /// 达到层数或边数上限，还有未显示的关系。
    pub truncated: bool,
    /// 概况（值是完整的）
    pub info: SignalInfo,
    /// 读它的
    pub readers: Vec<SignalLink>,
    /// 它读的
    pub sources: Vec<SignalLink>,
    /// 最近几次写，最新的在前面
    pub recent_writes: Vec<WriteInfo>,
}

/// 打印的级别
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConsoleLevel {
    /// 错误（panic、`tracing::error!`）
    Error,
    /// 警告
    Warn,
    /// 信息（标准输出、标准错误、`console::log!` 都算这一级）
    Info,
    /// 调试
    Debug,
    /// 追踪
    Trace,
}

/// 打印从哪来
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConsoleSource {
    /// 标准输出（`println!`）
    Stdout,
    /// 标准错误（`eprintln!`、`dbg!`）
    Stderr,
    /// 标准输出和标准错误写到同一个地方（同一个终端，或者都没地方去）时合成一路，按写的先后
    Terminal,
    /// `tracing`
    Tracing,
    /// `aureole::console`（`log!`、`trace!`、`stopwatch`）
    Console,
    /// panic
    Panic,
}

/// 打印的一条
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ConsoleEntry {
    /// 第几条（从 1 起，应用里递增）
    pub seq: u64,
    /// 时刻（宿主时间）。计时是结束的时刻
    pub time: f64,
    /// 级别
    pub level: ConsoleLevel,
    /// 从哪来
    pub source: ConsoleSource,
    /// 文字：可以有好几行（`{:#?}` 打的一个值合成一条）、终端颜色的转义码；`console::link` 的链接写成
    /// `\u{E000}` 种类和编号 `\u{E001}` 显示的字 `\u{E002}`（种类 `s` 是信号）
    pub text: String,
    /// `dbg!` 打的表达式（文字只是值）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expression: Option<String>,
    /// `tracing` 的目标（模块路径）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    /// 打印的那一行（标准输出、标准错误的没有，`dbg!` 的从字里读出来）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub location: Option<SourceLocation>,
    /// 所在的函数（`console::log!`、`console::trace!`）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub function: Option<String>,
    /// `tracing` 带的字段：名字和值
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fields: Vec<(String, String)>,
    /// `console::log!` 的位置参数：表达式和类型名
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub types: Vec<(String, String)>,
    /// 调用栈（panic、`console::trace!`），最里面的在前面
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub stack: Vec<StackFrame>,
    /// 计时：名字和用了多少毫秒
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stopwatch: Option<(String, f64)>,
    /// 在主线程上、在派生值或副作用重新计算时打的：引起它的信号一路下来
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cause: Vec<CauseLinkInfo>,
    /// 不在主线程上打的：线程的名字（没名字的写编号）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread: Option<String>,
}

/// 调用栈的一层
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct StackFrame {
    /// 函数（`playground::list::task_row::{{closure}}`）
    pub function: String,
    /// 在哪一行（没有调试信息时没有）
    pub location: Option<SourceLocation>,
    /// 应用自己的代码（不是框架、标准库、别的库的）
    pub app: bool,
}

/// `console::watch` 盯着的一个值
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct WatchInfo {
    /// 编号
    pub id: u64,
    /// 名字
    pub name: String,
    /// 现在的值（调试格式）
    pub value: String,
    /// 变了几次（第一次不算）
    pub changes: u64,
    /// 最近一次变的时刻（宿主时间）
    pub time: f64,
    /// 调用 `watch` 的那一行
    pub location: SourceLocation,
    /// 盯着的信号（和信号的列表里的编号一样）
    pub signal: Option<u64>,
}
