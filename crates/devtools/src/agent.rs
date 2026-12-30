//! 应用里的代理：后台线程收发消息，读、改元素树都投递回主线程做。
//!
//! 没有工具连着时什么都不做；连着时也不轮询：有请求才唤醒主线程，帧、事件攒着，隔一小段时间（`BATCH`）才发一批。
//! 只为工具要的干活（[`Request::Subscribe`]）：元素树、信号的列表读快照，时间线记分发、每帧的分段、动画和信号的写。
//! 发送是非阻塞的：工具读得慢时丢掉这一批，主线程不会等它。
//! 元素树、信号很多时读快照也要时间，所以读完按这次用的时间拉开下一次的间隔，读快照最多占主线程的 5%。
//!
//! 应用的窗口里只画工具要画的框（[`Highlight`]），点选时再加上指针下的元素；工具断开时现场改的属性、强制的状态、
//! 框、动画时钟都还原。
//!
//! 控制台（内部的 `console` 模块）在代理启动时就接管打印，留着最近的；工具要了才发，新打的叫醒主线程过一会儿发一批。
//!
//! 性能（[`crate::perf`]）：工具要了时后台线程每 0.5 秒读一次直接发，不叫醒主线程；模拟慢的机器时应用的窗口右上角
//! 写着"模拟中"，工具断开时还原。

use std::cell::{Cell, RefCell};
use std::io::{self, BufReader, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Sender, SyncSender};
use std::thread;
use std::time::{Duration, Instant};

use aureole_core::host::WeakWindowTree;
use aureole_core::internal::{
    EventCategory, FramePhases, HighlightBox, InspectedChange, HighlightStyle, HighlightTag, Highlights, LayoutPart, Sides, InspectedAnimation, InspectedElement, InspectedNode, NodeFlags, SourceLine, TraceStop, TracedEvent,
    TreeInspector, host_now, is_framework_source, register_value_formats,
};
use aureole_core::property::ValueSource;
use aureole_core::{Curve, MainThreadSender, PropagationPhase, animation_clock, main_thread_sender};

use crate::discovery::{self, AppEntry};
use crate::protocol::*;
use crate::render;

/// 帧和事件攒多久发一批
const BATCH: Duration = Duration::from_millis(100);
/// 元素树、信号至少隔这么久才读一次快照
const MIN_SNAPSHOT_INTERVAL: Duration = Duration::from_millis(250);
/// 读快照用的时间乘这个数，是到下一次的最短间隔
const SNAPSHOT_BACKOFF: u32 = 20;
/// 等着发的消息最多这么多条，再多就丢
const OUTBOX: usize = 256;
/// 连接的第一行最长这么多字节
const MAX_HELLO: usize = 4096;
/// 等第一行最多这么久
const HELLO_TIMEOUT: Duration = Duration::from_secs(2);
/// 一段曲线取几个点
const CURVE_SAMPLES: usize = 120;
/// 信号的列表最多发这么多个节点
const MAX_SIGNALS: usize = 5000;
/// 一批里最多这么多次写信号（一下子写了很多次时只发最近的）
const MAX_WRITES: usize = 400;
/// 颜色选择器里列出应用里用到的颜色，最多这么多个
const MAX_COLORS: usize = 16;
/// 元素的详情里每个属性带最近几次变化
const CHANGES_PER_PROPERTY: usize = 6;
/// 主线程的帧等渲染线程交回分段最多等这么久（秒）
const RENDER_WAIT: f64 = 0.05;
/// 控制台一条消息最多带这么多条打印（连上时留着的全部分几次发）
const CONSOLE_CHUNK: usize = 500;
/// 主线程 panic 时等这么久，让最后一批发出去
const PANIC_SEND_WAIT: Duration = Duration::from_millis(150);
/// 动画时钟可跳越的最大秒数（避免极大浮点使 `Duration` 溢出）
const MAX_SEEK_SECS: f64 = 365.0 * 24.0 * 3600.0 * 100.0;

fn seek_duration(seconds: f64) -> Option<Duration> {
    if !seconds.is_finite() {
        return None;
    }
    Duration::try_from_secs_f64(seconds.clamp(0.0, MAX_SEEK_SECS)).ok()
}

/// 窗口系统的指针事件，代理的点选模式用
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PointerInput {
    /// 移动到（物理像素）
    Moved(f32, f32),
    /// 按下
    Pressed,
    /// 松开
    Released,
    /// 别的指针事件：进入、离开、滚轮
    Other,
}

struct OpenWindow {
    id: u64,
    title: String,
    refresh_hz: Option<f32>,
    tree: WeakWindowTree,
    /// 布局或绘制过，元素树的快照可能变了
    dirty: bool,
}

impl OpenWindow {
    fn inspector(&self) -> Option<TreeInspector> {
        self.tree.upgrade().map(|tree| TreeInspector::new(&tree))
    }

    fn info(&self) -> WindowInfo {
        WindowInfo { id: self.id, title: self.title.clone(), refresh_hz: self.refresh_hz }
    }
}

/// 工具要哪些数据
#[derive(Clone, Copy, Default, PartialEq, Eq)]
struct Wanted {
    tree: bool,
    signals: bool,
    timeline: bool,
    console: bool,
    performance: bool,
}

/// 暂停那一刻：拖时间线时按它把宿主时刻换成动画时间
#[derive(Clone, Copy)]
struct Paused {
    host: f64,
    time: f64,
    speed: f64,
    /// 拖过：继续时先回到暂停的那一刻
    moved: bool,
}

struct Agent {
    app: String,
    windows: Vec<OpenWindow>,
    /// 现在的连接和它发消息的队列
    connection: Option<(u64, SyncSender<String>)>,
    /// 会话代际：断开、换连接或代理停掉时加一，防止旧定时器在断开后把强制状态写回应用
    session: Rc<Cell<u64>>,
    window: Option<u64>,
    wanted: Wanted,
    /// 选中的元素
    node: Option<u64>,
    layout_start: Option<usize>,
    /// 工具要在应用的窗口里画的
    highlight: Highlight,
    /// 点选时指针在哪个窗口的哪个元素上（可能不是在看的那个窗口）
    pick_window: Option<u64>,
    pick_hover: Option<u64>,
    /// 指针位置和最后一次点选结果都归此会话，跨窗口时用窗口号区分相同的节点编号。
    pick_point: Option<[f32; 2]>,
    picked: Option<(u64, u64, [f32; 2])>,
    /// 点选时在别的窗口里画着框：那个窗口
    other_window: Option<u64>,
    /// 上次交给元素树的框
    painted: Highlights,
    /// 上次发的，没变不再发
    last_tree: Option<(u64, Vec<NodeInfo>)>,
    last_detail: Option<Option<Box<ElementDetail>>>,
    last_animations: Option<Vec<AnimationInfo>>,
    last_curve: Option<Option<Box<TrackInfo>>>,
    last_signals: Option<(Vec<SignalInfo>, u32)>,
    last_signal_detail: Option<Option<Box<SignalDetail>>>,
    detail_revision: Option<u64>,
    /// 读元素树、信号的快照前至少等到这时候
    next_snapshot: Instant,
    /// 上次读信号时运行时的修订号
    signals_revision: Option<u64>,
    /// 时间线读到了第几次写信号
    write_seq: u64,
    picking: bool,
    /// 点选时按下被吃掉了，松开也要吃掉
    eat_release: bool,
    animation: Option<u64>,
    internals: bool,
    signal: Option<u64>,
    /// 动过动画时钟：断开时还原
    clock_touched: bool,
    paused: Option<Paused>,
    /// 主线程的帧里刚画完、渲染线程还没交回分段的：等下一批一起发
    pending_frames: Vec<FrameSample>,
    layout_watch: Option<u64>,
    /// 控制台发到了第几条、盯着的值发到了哪个修订号
    console_sent: u64,
    watches_sent: u64,
    /// 叫后台线程过一会儿回来发一批
    flusher: Sender<()>,
    flush_pending: bool,
}

thread_local! {
    static AGENT: RefCell<Option<Agent>> = const { RefCell::new(None) };
}

fn with_agent<R>(f: impl FnOnce(&mut Agent) -> R) -> Option<R> {
    AGENT.with(|agent| agent.try_borrow_mut().ok()?.as_mut().map(f))
}

/// 启动代理：开始监听、放上发现文件。这个线程上已经有代理时什么都不做。在主线程上调用
pub fn start(app: String) -> io::Result<()> {
    if with_agent(|_| ()).is_some() {
        return Ok(());
    }
    let listener = TcpListener::bind(("127.0.0.1", 0))?;
    let port = listener.local_addr()?.port();
    let token = new_token();
    discovery::publish(&AppEntry { pid: std::process::id(), port, token: token.clone(), app: app.clone(), protocol: VERSION })?;
    // 框架自己的类型（颜色、长度……）当信号的值时按属性的写法显示
    register_value_formats();
    let main = main_thread_sender();
    // 控制台：从现在起接管打印。新打的叫醒主线程（工具要了控制台时）
    let waker = std::sync::Mutex::new(main.clone());
    crate::console::install(move || {
        if let Ok(main) = waker.lock() {
            main.send(|| {
                with_agent(Agent::console_ready);
            });
        }
    });
    let (flusher, wanted) = mpsc::channel();
    let to_main = main.clone();
    thread::Builder::new().name("aureole-devtools-flush".into()).spawn(move || {
        while wanted.recv().is_ok() {
            thread::sleep(BATCH);
            to_main.send(|| {
                with_agent(Agent::flush);
            });
        }
    })?;
    thread::Builder::new().name("aureole-devtools-listen".into()).spawn(move || accept(listener, token, main))?;
    AGENT.with(|agent| {
        *agent.borrow_mut() = Some(Agent {
            app,
            windows: Vec::new(),
            connection: None,
            session: Rc::new(Cell::new(0)),
            window: None,
            wanted: Wanted::default(),
            node: None,
            layout_start: None,
            highlight: Highlight::default(),
            pick_window: None,
            pick_hover: None,
            pick_point: None,
            picked: None,
            other_window: None,
            painted: Highlights::default(),
            last_tree: None,
            last_detail: None,
            last_animations: None,
            last_curve: None,
            last_signals: None,
            last_signal_detail: None,
            detail_revision: None,
            next_snapshot: Instant::now(),
            signals_revision: None,
            write_seq: 0,
            picking: false,
            eat_release: false,
            animation: None,
            internals: false,
            signal: None,
            clock_touched: false,
            paused: None,
            pending_frames: Vec::new(),
            layout_watch: None,
            console_sent: 0,
            watches_sent: 0,
            flusher,
            flush_pending: false,
        });
    });
    Ok(())
}

/// 应用退出：拿掉发现文件
pub fn stop() {
    discovery::remove(std::process::id());
    AGENT.with(|agent| agent.borrow_mut().take());
}

/// 一个窗口打开了
pub fn add_window(id: u64, title: String, refresh_hz: Option<f32>, tree: WeakWindowTree) {
    with_agent(|agent| {
        agent.windows.push(OpenWindow { id, title, refresh_hz, tree, dirty: true });
        agent.prune_windows();
        agent.send_windows();
    });
}

/// 窗口推进完一帧
pub fn frame_end(window: u64, laid_out: bool, repainted: bool) {
    with_agent(|agent| agent.frame_end(window, laid_out, repainted));
}

/// 窗口系统交来一个输入事件：时间线开着时过一会儿发一批（只发给元素自己的事件不一定带来新的一帧）
pub fn input_seen() {
    with_agent(|agent| {
        if agent.wanted.timeline {
            agent.schedule();
        }
    });
}

/// 窗口系统交来指针事件。返回 `true` 表示点选模式把它吃掉了，元素树不要收到
pub fn pointer(window: u64, input: PointerInput) -> bool {
    with_agent(|agent| agent.pointer(window, input)).unwrap_or(false)
}

/// 结束点选（用户在应用里按了 Esc）：告诉工具
pub fn cancel_pick() {
    with_agent(|agent| {
        if agent.picking {
            agent.picking = false;
            agent.pick_hover = None;
            agent.pick_window = None;
            agent.paint_highlights();
            agent.send(&Message::PickCancelled);
        }
    });
}

/// 主线程上 panic 了：控制台的最后一批马上发，等一下让它写出去（应用多半要退出）
pub(crate) fn flush_console_now() {
    let sent = with_agent(|agent| {
        if agent.connection.is_some() && agent.wanted.console {
            agent.send_console();
            true
        } else {
            false
        }
    });
    if sent == Some(true) {
        thread::sleep(PANIC_SEND_WAIT);
    }
}

/// 令牌：系统的随机数种子算两遍。只防本机别的进程乱连，不是加密用的
fn new_token() -> String {
    use std::hash::{BuildHasher, Hasher};
    let part = || std::collections::hash_map::RandomState::new().build_hasher().finish();
    format!("{:016x}{:016x}", part(), part())
}

fn accept(listener: TcpListener, token: String, main: MainThreadSender) {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    for stream in listener.incoming().flatten() {
        let (token, main) = (token.clone(), main.clone());
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let _ = thread::Builder::new().name("aureole-devtools-client".into()).spawn(move || {
            if let Err(error) = serve(stream, id, &token, &main) {
                tracing::debug!("开发工具的连接结束了：{error}");
            }
            main.send(move || {
                with_agent(|agent| agent.disconnected(id));
            });
        });
    }
}

/// 一条连接：先看第一行的令牌，再把请求一条条交给主线程
fn serve(stream: TcpStream, id: u64, token: &str, main: &MainThreadSender) -> io::Result<()> {
    let _ = stream.set_nodelay(true);
    // 读超时设在读的那一份上：Windows 上 try_clone 出来的套接字各有各的超时，在原来那份上去掉，读的那份照样过 2 秒就报超时
    let reading = stream.try_clone()?;
    reading.set_read_timeout(Some(HELLO_TIMEOUT))?;
    let mut reader = BufReader::new(reading);
    let mut raw = Vec::new();
    let refusal = match read_line_limited(&mut reader, &mut raw, MAX_HELLO) {
        Ok(true) => match serde_json::from_slice::<Request>(&raw) {
            Ok(Request::Hello { token: given, protocol }) if given == token && protocol == VERSION => None,
            Ok(Request::Hello { token: given, protocol }) if given == token => Some(format!("协议版本不一样：应用是 {VERSION}，工具是 {protocol}。用同一个版本的框架编译工具")),
            _ => Some("令牌不对".to_owned()),
        },
        Ok(false) => Some("令牌不对".to_owned()),
        Err(err) if err.kind() == io::ErrorKind::InvalidData => Some("握手消息超过长度上限".to_owned()),
        Err(err) => return Err(err),
    };
    if let Some(reason) = refusal {
        let mut writer = stream;
        let line = serde_json::to_string(&Message::Refused { reason }).map_err(io::Error::other)?;
        writeln!(writer, "{line}")?;
        return Ok(());
    }
    reader.get_ref().set_read_timeout(None)?;
    let (out, queue) = mpsc::sync_channel::<String>(OUTBOX);
    let writer = stream.try_clone()?;
    thread::Builder::new().name("aureole-devtools-send".into()).spawn(move || send_lines(writer, queue))?;
    main.send(move || {
        with_agent(|agent| agent.connected(id, out));
    });
    while read_line_limited(&mut reader, &mut raw, MAX_REQUEST_LINE)? {
        match serde_json::from_slice::<Request>(&raw) {
            Ok(request) => {
                main.send(move || {
                    with_agent(|agent| agent.handle(id, request));
                });
            }
            Err(error) => tracing::warn!("开发工具发来读不懂的消息：{error}"),
        }
    }
    Ok(())
}

fn send_lines(mut stream: TcpStream, queue: mpsc::Receiver<String>) {
    while let Ok(mut line) = queue.recv() {
        line.push('\n');
        if stream.write_all(line.as_bytes()).is_err() {
            break;
        }
    }
    // 队列关了：换了新的连接，或者代理停了
    let _ = stream.shutdown(Shutdown::Both);
}

// ---- 核心的记录换成协议里的样子 ----

fn location(line: SourceLine) -> SourceLocation {
    SourceLocation { file: line.file.to_owned(), line: line.line, column: line.column, framework: is_framework_source(line.file) }
}

fn raw_location(at: &'static std::panic::Location<'static>) -> SourceLocation {
    SourceLocation { file: at.file().to_owned(), line: at.line(), column: at.column(), framework: is_framework_source(at.file()) }
}

fn node_flags(f: NodeFlags) -> u16 {
    [
        (f.focused, flags::FOCUSED),
        (f.hovered, flags::HOVERED),
        (f.animating, flags::ANIMATING),
        (f.listening, flags::LISTENING),
        (f.edited, flags::EDITED),
        (f.exiting, flags::EXITING),
        (f.composited, flags::COMPOSITED),
        (f.clipped, flags::CLIPPED),
        (f.disabled, flags::DISABLED),
    ]
    .into_iter()
    .filter(|(on, _)| *on)
    .fold(0, |bits, (_, bit)| bits | bit)
}

fn source(source: ValueSource) -> Source {
    match source {
        ValueSource::Static => Source::Static,
        ValueSource::Bound => Source::Bound,
        ValueSource::Style => Source::Style,
        ValueSource::Inherited => Source::Inherited,
        ValueSource::Animated => Source::Animated,
        ValueSource::Override => Source::Edited,
        _ => Source::Default,
    }
}

fn phase(phase: PropagationPhase) -> Phase {
    match phase {
        PropagationPhase::Capture => Phase::Capture,
        PropagationPhase::Target => Phase::Target,
        _ => Phase::Bubble,
    }
}

fn node_info(n: InspectedNode) -> NodeInfo {
    NodeInfo {
        id: n.id,
        depth: u32::try_from(n.depth).unwrap_or(u32::MAX),
        kind: n.kind.to_owned(),
        name: n.name,
        summary: n.summary,
        role: n.role,
        child_count: u32::try_from(n.child_count).unwrap_or(u32::MAX),
        group: n.group.map(|g| g.kind.to_owned()),
        location: n.location.map(location),
        flags: node_flags(n.flags),
        layer: n.layer,
        repaints: n.repaints,
    }
}

pub(crate) fn curve_info(curve: Curve) -> CurveInfo {
    let ms = |d: Duration| d.as_secs_f64() * 1000.0;
    match curve {
        Curve::Spring(spring) => CurveInfo::Spring { response_ms: ms(spring.response), damping_ratio: spring.damping_ratio },
        Curve::Tween(tween) => {
            let easing = match tween.easing {
                aureole_core::Easing::Linear => "linear".to_owned(),
                aureole_core::Easing::CubicBezier(a, b, c, d) => format!("cubic_bezier({a}, {b}, {c}, {d})"),
                #[allow(unreachable_patterns, reason = "缓动以后可能加种类")]
                other => format!("{other:?}"),
            };
            let repeat = match tween.repeat {
                animation::Repeat::Once => "once",
                animation::Repeat::Forever => "forever",
                _ => "alternate",
            };
            CurveInfo::Tween { duration_ms: ms(tween.duration), easing, repeat: repeat.to_owned() }
        }
        #[allow(unreachable_patterns, reason = "曲线以后可能加种类")]
        _ => CurveInfo::Tween { duration_ms: 0.0, easing: "?".to_owned(), repeat: "once".to_owned() },
    }
}

/// 按工具改的参数换一条曲线（给了的才改）
pub(crate) fn edit_curve(curve: Curve, edit: CurveEdit) -> Curve {
    let duration = |ms: f64| if ms.is_finite() { Duration::try_from_secs_f64((ms / 1000.0).clamp(0.0, 60.0)).unwrap_or(Duration::ZERO) } else { Duration::ZERO };
    match curve {
        Curve::Spring(mut spring) => {
            if let Some(ms) = edit.response_ms {
                spring.response = duration(ms);
            }
            if let Some(ratio) = edit.damping_ratio {
                spring.damping_ratio = ratio.clamp(0.0, 4.0);
            }
            Curve::Spring(spring)
        }
        Curve::Tween(mut tween) => {
            if let Some(ms) = edit.duration_ms {
                tween.duration = duration(ms);
            }
            Curve::Tween(tween)
        }
        #[allow(unreachable_patterns, reason = "曲线以后可能加种类")]
        other => other,
    }
}

/// 一段动画；`speed` 是动画时钟此刻的倍速，按它把停下的动画时间换成宿主时间
fn animation_info(a: InspectedAnimation, speed: f64) -> AnimationInfo {
    let host_end = a.end.map(|end| a.host_start + (end - a.start).max(0.0) / speed.max(0.01));
    AnimationInfo {
        seq: a.seq,
        node: a.node,
        label: a.label,
        property: a.property.to_owned(),
        curve: curve_info(a.curve),
        from: a.from,
        to: a.to,
        start: a.start,
        end: a.end,
        host_start: a.host_start,
        host_end,
        running: a.running,
        interrupted: a.interrupted,
        compositor: a.compositor,
    }
}

// 详情由应用按需产生，单个过大的调试值不能撑破整条消息。裁剪时保留 UTF-8 边界。
fn inspection_info(mut info: aureole_core::Inspection, point: Option<[f32; 2]>) -> InspectionInfo {
    fn limit(text: &mut String, bytes: usize) {
        if text.len() > bytes {
            text.truncate(text.floor_char_boundary(bytes - '…'.len_utf8()));
            text.push('…');
        }
    }

    limit(&mut info.title, 512);
    info.fields.truncate(64);
    for (name, value) in &mut info.fields {
        limit(name, 256);
        limit(value, 4096);
    }
    let bounds = info.bounds.map(|r| [r.x, r.y, r.width, r.height])
        .filter(|rect| rect.iter().all(|v| v.is_finite()) && rect[2] >= 0. && rect[3] >= 0.);
    InspectionInfo { title: info.title, point, bounds, fields: info.fields }
}

fn detail(e: InspectedElement, speed: f64) -> ElementDetail {
    let b = e.bounds;
    ElementDetail {
        sources: e.sources.into_iter().map(|s| DeclarationSite {
            location: SourceLocation { file: s.file.to_string(), line: s.line, column: s.column, framework: false },
            property: s.property, range: s.range, stamp: s.stamp, writable: s.writable, attribute: s.attribute,
        }).collect(),
        layout: None,
        inspection: None,
        id: e.id,
        kind: e.kind.to_owned(),
        name: e.name,
        summary: e.summary,
        role: e.role,
        location: e.location.map(location),
        path: e.path.into_iter().map(|(id, label)| PathItem { id, label }).collect(),
        bounds: [b.x, b.y, b.width, b.height],
        margin: e.margin,
        border: e.border,
        padding: e.padding,
        flags: node_flags(e.flags),
        states: e.states.into_iter().map(|s| StateInfo { name: s.name.to_owned(), active: s.active, tracked: s.tracked, forced: s.forced }).collect(),
        props: e
            .props
            .into_iter()
            .map(|p| PropInfo {
                name: p.name.to_owned(),
                value: p.value,
                value_type: p.value_type.to_owned(),
                source: source(p.source),
                has_method: p.has_method,
                editable: p.editable,
                choices: p.choices.iter().map(|c| (*c).to_owned()).collect(),
                inherited_from: p.inherited_from,
                inherited: p.inherited.map(|(from, value)| InheritedValue { from, value }),
                in_code: p.in_code,
                removed: p.removed,
                animatable: aureole_core::property::PropId::from_name(p.name).is_some_and(|id| id.metadata().animation.is_some()),
            })
            .collect(),
        handlers: e.handlers.into_iter().map(|h| HandlerInfo { event: h.event.to_owned(), capture: h.capture, builtin: h.builtin, location: location(h.location) }).collect(),
        animations: e.animations.into_iter().map(|a| animation_info(a, speed)).collect(),
        styles: e
            .styles
            .into_iter()
            .map(|s| StyleInfo {
                location: s.location.map(location),
                declarations: s
                    .declarations
                    .into_iter()
                    .map(|d| DeclarationInfo { name: d.name.to_owned(), state: d.state, value: d.value, overridden: d.overridden, edited: d.edited })
                    .collect(),
                transitions: s.transitions.into_iter().map(|t| StyleTransitionInfo { name: t.name.to_owned(), curve: curve_info(t.curve), overridden: t.overridden }).collect(),
            })
            .collect(),
        state_edits: e.state_edits.into_iter().map(|x| StateEditInfo { name: x.name.to_owned(), state: x.state, value: x.value }).collect(),
        transitions: e
            .transitions
            .into_iter()
            .map(|t| TransitionInfo { name: t.name.to_owned(), curve: curve_info(t.curve), style: t.style, edited: t.edited.is_some(), added: matches!(t.edited, Some(None)) })
            .collect(),
        changes: Vec::new(),
    }
}

/// 工具给的曲线换成框架的：弹簧的响应时间、阻尼比；补间的时长、缓动（`linear`、`cubic_bezier(a, b, c, d)`）、循环
pub(crate) fn curve_from_info(info: &CurveInfo) -> Result<Curve, String> {
    let duration = |ms: f64| if ms.is_finite() { Duration::try_from_secs_f64((ms / 1000.0).clamp(0.0, 60.0)).unwrap_or(Duration::ZERO) } else { Duration::ZERO };
    match info {
        CurveInfo::Spring { response_ms, damping_ratio } => Ok(Curve::Spring(aureole_core::Spring::new(duration(*response_ms), damping_ratio.clamp(0.01, 4.0)))),
        CurveInfo::Tween { duration_ms, easing, repeat } => {
            let easing = match easing.trim() {
                "linear" => aureole_core::Easing::Linear,
                other => {
                    let inside = other.strip_prefix("cubic_bezier(").and_then(|s| s.strip_suffix(')')).ok_or_else(|| format!("缓动读不懂“{other}”"))?;
                    let n: Vec<f32> = inside.split(',').map(|v| v.trim().parse::<f32>()).collect::<Result<_, _>>().map_err(|_| format!("缓动读不懂“{other}”"))?;
                    let [a, b, c, d] = n[..] else { return Err(format!("缓动要四个数：“{other}”")) };
                    aureole_core::Easing::CubicBezier(a.clamp(0.0, 1.0), b, c.clamp(0.0, 1.0), d)
                }
            };
            let tween = aureole_core::Tween::new(duration(*duration_ms)).easing(easing);
            let tween = match repeat.as_str() {
                "forever" => tween.forever(),
                "alternate" => tween.forever().alternate(true),
                _ => tween,
            };
            Ok(Curve::Tween(tween))
        }
    }
}

/// 一条曲线大约多久走完（放一遍时等它走完再撤掉强制的状态）：补间是时长，弹簧按阻尼估一个
fn settle_time(curve: Curve) -> Duration {
    match curve {
        Curve::Tween(tween) => tween.duration,
        Curve::Spring(spring) => spring.response.mul_f32(if spring.damping_ratio < 1.0 { 2.5 / spring.damping_ratio.max(0.2) } else { 2.0 * spring.damping_ratio }).min(Duration::from_secs(4)),
        #[allow(unreachable_patterns, reason = "曲线以后可能加种类")]
        _ => Duration::from_millis(400),
    }
}

fn event_record(e: TracedEvent) -> EventRecord {
    let category = match e.category {
        EventCategory::Pointer => Category::Pointer,
        EventCategory::Keyboard => Category::Keyboard,
        EventCategory::Focus => Category::Focus,
        EventCategory::DragDrop => Category::DragDrop,
        _ => Category::Other,
    };
    EventRecord {
        seq: e.seq,
        time: e.time,
        kind: e.kind.to_owned(),
        category,
        path: e.path.into_iter().map(|n| PathItem { id: n.id, label: n.label }).collect(),
        propagates: e.propagates,
        steps: e
            .steps
            .into_iter()
            .map(|s| EventStep {
                node: s.node,
                phase: phase(s.phase),
                handlers: s.handlers.into_iter().map(|h| HandlerRun { location: h.location.map(location), builtin: h.builtin, stopped: h.stopped }).collect(),
            })
            .collect(),
        stopped: e.stopped.map(|s| match s {
            TraceStop::Handler { node, phase: p, location: l } => StopInfo { node, phase: phase(p), builtin: false, location: l.map(location) },
            TraceStop::Builtin { node, phase: p } => StopInfo { node, phase: phase(p), builtin: true, location: None },
        }),
        fields: e.fields.into_iter().map(|(k, v)| (k.to_owned(), v)).collect(),
        repeats: e.repeats,
        writes: e.writes,
    }
}

/// 一次属性的变化（`label` 是元素显示的名字）
fn change_info(c: InspectedChange, label: String) -> ChangeInfo {
    ChangeInfo {
        seq: c.seq,
        node: c.node,
        label,
        property: c.property.to_owned(),
        time: c.time,
        from: c.from,
        to: c.to,
        links: c.cause.links.into_iter().map(|l| CauseLinkInfo { id: l.node, memo: l.memo, location: location(l.location) }).collect(),
        write: c.cause.write.map(|w| CauseWriteInfo { seq: w.seq, time: w.time, location: location(w.location) }),
        state: c.cause.state,
    }
}

fn ms(d: Duration) -> f32 {
    d.as_secs_f32() * 1000.0
}

fn frame_sample(f: FramePhases) -> FrameSample {
    FrameSample {
        time: f.time,
        main: Some(MainPhases {
            total: ms(f.total),
            input: ms(f.input),
            tasks: ms(f.tasks),
            animate: ms(f.animate),
            layout: ms(f.layout),
            paint: ms(f.paint),
            effects: ms(f.effects),
            submit: ms(f.submit),
        }),
        render: None,
        laid_out: f.laid_out,
        repainted: f.repainted,
        quads: f.quads,
        layers: f.layers,
        animations: f.animations,
        geometry: f.geometry.map(|g| LayoutSnapshot {
            parent: g.parent,
            omitted: g.omitted,
            boxes: g.boxes.into_iter().map(|b| LayoutBox {
                id: b.id,
                rect: b.rect,
                size: b.size,
                basis: b.basis,
                factors: b.factors,
                row: b.row,
                allocation: b.allocation,
                source: b.source.map(location),
            }).collect(),
        }),
        layout: f.layout_reason.map(|r| LayoutInfo {
            causes: r.causes.into_iter().map(|c| CauseInfo { node: c.node, label: c.label, why: c.why.to_owned() }).collect(),
            total: r.total_causes,
            measured: r.measured,
        }),
        paint: f.paint_reason.map(|r| PaintInfo {
            rebuilt: r.rebuilt,
            causes: r
                .causes
                .into_iter()
                .map(|c| PaintCauseInfo { inspector: c.is_from_inspector(), patch: c.patch, node: c.node, label: c.label, property: c.property.map(str::to_owned), why: c.why.to_owned() })
                .collect(),
            total: r.total_causes,
        }),
    }
}

/// 主线程的帧和渲染线程的帧按宿主时刻对上；渲染线程自己画的（合成层的动画）单独一条
fn merge_frames(main: Vec<FrameSample>, rendered: Vec<render::RenderSample>) -> Vec<FrameSample> {
    let mut frames = main;
    for sample in rendered {
        match frames.iter_mut().find(|f| f.main.is_some() && f.render.is_none() && (f.time - sample.time).abs() < 1e-6) {
            Some(frame) => frame.render = Some(sample.phases),
            None => frames.push(FrameSample {
                geometry: None,
                time: sample.time,
                main: None,
                render: Some(sample.phases),
                laid_out: false,
                repainted: false,
                quads: 0,
                layers: 0,
                animations: 0,
                layout: None,
                paint: None,
            }),
        }
    }
    frames.sort_by(|a, b| a.time.total_cmp(&b.time));
    frames
}

fn signal_kind(kind: reactive::inspect::NodeKind) -> SignalKind {
    match kind {
        reactive::inspect::NodeKind::Signal => SignalKind::Signal,
        reactive::inspect::NodeKind::Memo => SignalKind::Memo,
        reactive::inspect::NodeKind::Effect => SignalKind::Effect,
        _ => SignalKind::Stored,
    }
}

/// 宿主时间和信号的写记的时间（进程开始以来的秒数）差多少：两个钟起点不同，走得一样快
fn signal_clock_offset() -> f64 {
    host_now() - reactive::inspect::now()
}

/// 应用自己创建的信号（不是控件里的、不是属性绑定）
fn app_signal(id: u64) -> bool {
    reactive::inspect::origin(id).is_some_and(|(at, label)| label.is_none() && !is_framework_source(at.file()))
}

/// 标签上的名字和代码的位置
fn tag_of(inspector: &TreeInspector, node: u64, note: bool) -> HighlightTag {
    let (title, at) = inspector.tag(node).unwrap_or_default();
    let note = if note { at.map(|l| location(l).short()).unwrap_or_default() } else { String::new() };
    HighlightTag { title, size: true, note }
}

impl Drop for Agent {
    fn drop(&mut self) {
        self.session.set(self.session.get().wrapping_add(1));
    }
}

/// 比较两次信号详情的实质内容（忽略随时间增长的 `ago`，避免每批都全量重发）
fn signal_detail_same(a: &Option<Box<SignalDetail>>, b: &Option<Box<SignalDetail>>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(a), Some(b)) => {
            a.info == b.info
                && a.readers == b.readers
                && a.sources == b.sources
                && a.truncated == b.truncated
                && a.edges == b.edges
                && a.recent_writes.len() == b.recent_writes.len()
                && a.recent_writes.iter().zip(&b.recent_writes).all(|(x, y)| x.location == y.location)
        }
        _ => false,
    }
}

impl Agent {
    /// 发一条；返回发出去了没有
    fn send(&mut self, message: &Message) -> bool {
        let Some((_, out)) = &self.connection else { return false };
        let Ok(line) = serde_json::to_string(message) else { return false };
        // 工具读得慢：这一批不要了（快照下次变了还会发）
        if out.try_send(line).is_err() {
            tracing::debug!("开发工具读得慢，丢掉一条消息");
            self.forget_sent();
            return false;
        }
        true
    }

    /// 忘掉上次发了什么：下一批全都重新发
    fn forget_sent(&mut self) {
        self.last_tree = None;
        self.last_detail = None;
        self.last_animations = None;
        self.last_curve = None;
        self.last_signals = None;
        self.last_signal_detail = None;
        self.signals_revision = None;
    }

    fn prune_windows(&mut self) {
        self.windows.retain(|w| w.tree.upgrade().is_some());
    }

    fn send_windows(&mut self) {
        let windows = self.windows.iter().map(OpenWindow::info).collect();
        self.send(&Message::Windows { windows });
    }

    fn inspector(&self) -> Option<TreeInspector> {
        let id = self.window?;
        self.windows.iter().find(|w| w.id == id)?.inspector()
    }

    fn connected(&mut self, id: u64, out: SyncSender<String>) {
        // 旧的连接让位：工具重启时旧连接可能还没断
        self.reset_session();
        self.connection = Some((id, out));
        self.prune_windows();
        let windows = self.windows.iter().map(OpenWindow::info).collect();
        let (app, pid) = (self.app.clone(), std::process::id());
        let cwd = std::env::current_dir().map(|d| d.display().to_string()).unwrap_or_default();
        self.send(&Message::Welcome { protocol: VERSION, app, pid, cwd, windows });
    }

    fn disconnected(&mut self, id: u64) {
        if self.connection.as_ref().is_some_and(|(current, _)| *current == id) {
            self.connection = None;
            self.reset_session();
        }
    }

    /// 工具走了：现场改的属性、强制的状态、框、记录、动画时钟都还原
    fn reset_session(&mut self) {
        self.session.set(self.session.get().wrapping_add(1));
        for window in &self.windows {
            if let Some(inspector) = window.inspector() {
                inspector.set_highlights(Highlights::default());
                inspector.release_states();
                inspector.restore_all();
                inspector.set_tracing(false);
                inspector.watch_layout(None);
                inspector.set_frame_recording(false);
                inspector.set_heat_recording(false);
                inspector.set_change_recording(false);
            }
        }
        render::watch(None);
        if std::mem::take(&mut self.clock_touched) {
            let clock = animation_clock();
            if let Some(paused) = self.paused.take().filter(|p| p.moved)
                && let Some(target) = seek_duration(paused.time)
            {
                clock.seek(target);
            }
            clock.set_speed(1.0);
            clock.resume();
        }
        self.paused = None;
        self.window = None;
        self.picked = None;
        let was_performance = self.wanted.performance;
        self.wanted = Wanted::default();
        self.node = None;
        self.layout_start = None;
        self.layout_watch = None;
        self.highlight = Highlight::default();
        self.pick_hover = None;
        self.pick_window = None;
        self.other_window = None;
        self.painted = Highlights::default();
        self.picking = false;
        self.eat_release = false;
        self.animation = None;
        self.signal = None;
        self.internals = false;
        self.pending_frames.clear();
        self.console_sent = 0;
        self.watches_sent = 0;
        crate::console::set_wanted(false);
        crate::console::prune_dead_watches();
        if was_performance {
            crate::perf::stop();
        }
        if !crate::perf::simulation().is_off() {
            crate::perf::simulate(Simulation::default());
        }
        self.forget_sent();
    }

    fn handle(&mut self, connection: u64, request: Request) {
        if !self.connection.as_ref().is_some_and(|(current, _)| *current == connection) {
            return;
        }
        match request {
            // 连接的线程已经看过了
            Request::Hello { .. } => {}
            Request::SelectWindow { window } => self.select_window(window),
            Request::Subscribe { tree, signals, timeline, console, performance } => self.subscribe(Wanted { tree, signals, timeline, console, performance }),
            Request::WatchLayout { node } => {
                self.layout_watch = node;
                if self.wanted.timeline && let Some(inspector) = self.inspector() {
                    inspector.watch_layout(node);
                }
            }
            Request::Select { node, layout_start } => {
                self.layout_start = layout_start;
                // Picked 会收到一次同节点的 Select 回应，保留刚选中的局部点。
                self.picked = self.picked.filter(|(w, n, _)| Some(*w) == self.window && Some(*n) == node);
                self.node = node;
                self.last_detail = None;
                self.send_detail();
            }
            Request::Highlight { highlight } => {
                self.highlight = highlight;
                self.paint_highlights();
            }
            Request::Pick { on } => {
                self.picking = on;
                self.pick_point = None;
                self.pick_hover = None;
                self.pick_window = None;
                self.paint_highlights();
            }
            Request::SetProperty { node, name, value } => {
                let result = self.inspector().map(|inspector| inspector.set_property(node, &name, &value));
                if let Some(Err(message)) = result {
                    self.send(&Message::Failed { message, edit: Some(FailedEdit { node, name, state: None, value }) });
                }
                self.after_change();
            }
            Request::SetStyleProperty { node, name, state, value } => {
                let result = self.inspector().map(|inspector| inspector.set_style_property(node, &name, &state, &value));
                if let Some(Err(message)) = result {
                    self.send(&Message::Failed { message, edit: Some(FailedEdit { node, name, state: Some(state), value }) });
                }
                self.after_change();
            }
            Request::RestoreStyleProperty { node, name, state } => {
                if let Some(inspector) = self.inspector() {
                    inspector.restore_style_property(node, &name, Some(&state));
                }
                self.after_change();
            }
            Request::SetTransition { node, name, curve } => {
                let result = curve_from_info(&curve).and_then(|curve| self.inspector().map_or(Ok(()), |inspector| inspector.set_transition(node, &name, curve)));
                if let Err(message) = result {
                    self.send(&Message::Failed { message, edit: None });
                }
                self.after_change();
            }
            Request::RestoreTransition { node, name } => {
                if let Some(inspector) = self.inspector() {
                    inspector.restore_transition(node, &name);
                }
                self.after_change();
            }
            Request::UsedColors => {
                let colors = self.inspector().map(|inspector| inspector.colors_in_use(MAX_COLORS)).unwrap_or_default();
                self.send(&Message::UsedColors { colors });
            }
            Request::WriteEffects { seq } => {
                let changes = self
                    .inspector()
                    .map(|inspector| {
                        inspector
                            .changes_by_write(seq)
                            .into_iter()
                            .map(|c| {
                                let label = tag_of(&inspector, c.node, false).title;
                                change_info(c, label)
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                self.send(&Message::WriteEffects { seq, changes });
            }
            Request::PlayTransition { node, name } => {
                if let Err(message) = self.play_transition(node, &name) {
                    self.send(&Message::Failed { message, edit: None });
                }
                self.last_animations = None;
                self.schedule();
            }
            Request::RemoveProperty { node, name } => {
                if let Some(Err(message)) = self.inspector().map(|inspector| inspector.remove_property(node, &name)) {
                    self.send(&Message::Failed { message, edit: None });
                }
                self.after_change();
            }
            Request::RestoreProperty { node, name } => {
                if let Some(inspector) = self.inspector() {
                    match name {
                        Some(name) => {
                            inspector.restore_property(node, &name);
                            inspector.restore_style_property(node, &name, None);
                        }
                        None => {
                            let element = inspector.element(node);
                            let edited: Vec<String> = element.iter().flat_map(|e| e.props.iter()).filter(|p| p.source == ValueSource::Override).map(|p| p.name.to_owned()).collect();
                            for name in edited {
                                inspector.restore_property(node, &name);
                            }
                            let styled: Vec<String> = element
                                .iter()
                                .flat_map(|e| e.styles.iter().flat_map(|s| s.declarations.iter()).filter(|d| d.edited.is_some()).map(|d| d.name).chain(e.state_edits.iter().map(|x| x.name)))
                                .map(str::to_owned)
                                .collect();
                            for name in styled {
                                inspector.restore_style_property(node, &name, None);
                            }
                        }
                    }
                }
                self.after_change();
            }
            Request::ForceStates { node, states } => {
                if let Some(Err(message)) = self.inspector().map(|inspector| inspector.force_states(node, &states)) {
                    self.send(&Message::Failed { message, edit: None });
                }
                self.after_change();
            }
            Request::Clock { op } => self.clock(op),
            Request::SelectAnimation { seq } => {
                self.animation = seq;
                self.last_curve = None;
                self.send_curve();
            }
            Request::ReplayAnimation { seq, curve } => {
                if let Some(inspector) = self.inspector() {
                    let edited = curve.and_then(|edit| {
                        let current = inspector.animations(None).into_iter().find(|a| a.seq == seq)?.curve;
                        Some(edit_curve(current, edit))
                    });
                    if let Err(message) = inspector.replay_animation(seq, edited) {
                        self.send(&Message::Failed { message, edit: None });
                    }
                }
                self.last_animations = None;
                self.last_curve = None;
                self.schedule();
            }
            Request::SignalFilter { internals } => {
                self.internals = internals;
                self.last_signals = None;
                self.signals_revision = None;
                self.next_snapshot = Instant::now();
                self.send_signals();
            }
            Request::SelectSignal { id } => {
                self.signal = id;
                self.last_signal_detail = None;
                self.send_signal_detail();
            }
            Request::SetSignal { id, value } => {
                if let Err(message) = reactive::inspect::set_value(id, &value) {
                    self.send(&Message::Failed { message, edit: None });
                }
                self.last_signal_detail = None;
                self.schedule();
            }
            Request::Simulate { simulation } => {
                crate::perf::simulate(simulation);
                self.paint_highlights();
            }
        }
    }

    /// 动画时钟：暂停时记下那一刻，拖时间线按它换算，继续时回到那一刻接着走
    fn clock(&mut self, op: ClockOp) {
        let clock = animation_clock();
        match op {
            ClockOp::Pause => {
                if !clock.is_paused() {
                    self.paused = Some(Paused { host: host_now(), time: clock.time().as_secs_f64(), speed: clock.speed(), moved: false });
                }
                clock.pause();
            }
            ClockOp::Resume => {
                if let Some(paused) = self.paused.take().filter(|p| p.moved)
                    && let Some(target) = seek_duration(paused.time)
                {
                    clock.seek(target);
                }
                clock.resume();
            }
            ClockOp::Speed { speed } => {
                if speed.is_finite() {
                    clock.set_speed(speed.clamp(0.01, 10.0));
                }
            }
            ClockOp::Seek { time } => {
                if let Some(target) = seek_duration(time) {
                    clock.seek(target);
                }
            }
            ClockOp::SeekHost { time } => {
                if time.is_finite()
                    && let Some(paused) = &mut self.paused
                {
                    let delta = (paused.host - time).max(0.0);
                    let back = (delta * paused.speed).min(paused.time.max(0.0));
                    if let Some(target) = seek_duration(paused.time - back) {
                        paused.moved = true;
                        clock.seek(target);
                    }
                }
            }
        }
        self.clock_touched = true;
        self.last_animations = None;
        self.last_curve = None;
        self.schedule();
    }

    /// 按工具要的开关记录：事件、帧只记在看的窗口上
    fn configure(&mut self) {
        let timeline = self.wanted.timeline;
        let selected = self.window;
        for window in &self.windows {
            if let Some(inspector) = window.inspector() {
                let here = Some(window.id) == selected && timeline;
                inspector.set_tracing(here);
                inspector.set_frame_recording(here);
                inspector.watch_layout(if here { self.layout_watch } else { None });
                // 元素树里标最近一秒谁在重画，记属性为什么变了
                let watching = Some(window.id) == selected && self.wanted.tree;
                inspector.set_heat_recording(watching);
                inspector.set_change_recording(watching);
            }
        }
        render::watch(selected.filter(|_| timeline));
    }

    fn subscribe(&mut self, wanted: Wanted) {
        let starting = wanted.timeline && !self.wanted.timeline;
        if wanted.console && !self.wanted.console {
            // 刚要控制台：先发留着的全部
            self.console_sent = 0;
            self.watches_sent = 0;
        }
        crate::console::set_wanted(wanted.console);
        if wanted.performance != self.wanted.performance {
            if wanted.performance {
                self.watch_performance();
                if let Some((_, out)) = &self.connection {
                    crate::perf::start(out.clone());
                }
            } else {
                crate::perf::stop();
            }
        }
        self.wanted = wanted;
        if starting {
            // 时间线从此刻开始：之前的写不要
            self.write_seq = reactive::inspect::write_count();
            self.pending_frames.clear();
        }
        self.configure();
        self.forget_sent();
        self.next_snapshot = Instant::now();
        if let Some(w) = self.windows.iter_mut().find(|w| Some(w.id) == self.window) {
            w.dirty = true;
        }
        self.flush();
    }

    fn select_window(&mut self, window: u64) {
        if let Some(inspector) = self.inspector() {
            inspector.set_highlights(Highlights::default());
        }
        if self.window != Some(window) {
            self.picked = None;
        }
        self.window = Some(window);
        self.node = None;
        self.layout_start = None;
        self.layout_watch = None;
        self.highlight = Highlight::default();
        self.pick_hover = None;
        self.painted = Highlights::default();
        self.animation = None;
        self.pending_frames.clear();
        self.forget_sent();
        self.next_snapshot = Instant::now();
        if let Some(w) = self.windows.iter_mut().find(|w| w.id == window) {
            w.dirty = true;
        }
        if self.wanted.performance {
            self.watch_performance();
        }
        self.configure();
        self.flush();
    }

    /// 性能页看在看的窗口的帧（按它所在显示器的刷新率算掉帧）
    fn watch_performance(&self) {
        let window = self.window.and_then(|id| self.windows.iter().find(|w| w.id == id));
        crate::perf::watch(window.map(|w| (w.id, w.refresh_hz)));
    }

    /// 改了什么：下一批带上新的快照
    fn after_change(&mut self) {
        if let Some(w) = self.windows.iter_mut().find(|w| Some(w.id) == self.window) {
            w.dirty = true;
        }
        self.last_detail = None;
        self.next_snapshot = Instant::now();
        self.schedule();
    }

    /// 放一遍一条过渡：这个属性动过的，按此刻的曲线从头放最近那一次；没动过的找一个让它的值不一样的状态，
    /// 强制那个状态（原来强制着的照样强制），走完再撤掉，来回各过渡一次
    fn play_transition(&mut self, node: u64, name: &str) -> Result<(), String> {
        let inspector = self.inspector().ok_or_else(|| "应用的窗口已经关了".to_owned())?;
        let element = inspector.element(node).ok_or_else(|| "元素已经卸载了".to_owned())?;
        let curve = element.transitions.iter().find(|t| t.name == name).map(|t| t.curve).ok_or_else(|| format!("{name} 没有过渡"))?;
        if let Some(last) = inspector.animations(Some(node)).into_iter().rev().find(|a| a.property == name) {
            return inspector.replay_animation(last.seq, Some(curve));
        }
        let state = element
            .styles
            .iter()
            .flat_map(|s| s.declarations.iter())
            .filter(|d| d.name == name && !d.state.is_empty())
            .map(|d| d.state.clone())
            .chain(element.state_edits.iter().filter(|e| e.name == name).map(|e| e.state.clone()))
            .next()
            .ok_or_else(|| format!("{name} 还没动过，别的状态下也没有不一样的值：在应用里让它变一次，或者给它加一个状态下的值"))?;
        let before: Vec<String> = element.states.iter().filter(|s| s.forced).map(|s| s.name.to_owned()).collect();
        let mut forced = before.clone();
        forced.extend(state.split('+').map(str::to_owned).filter(|s| !before.contains(s)));
        inspector.force_states(node, &forced)?;
        let session = self.session.clone();
        let generation = session.get();
        // 走过去、停一下、再走回来；工具断开或换连接后不再写回
        aureole_core::after(settle_time(curve) + Duration::from_millis(350), move || {
            if session.get() == generation {
                let _ = inspector.force_states(node, &before);
            }
        });
        Ok(())
    }

    /// 工具要画的、点选时指针下的，交给元素树画（没变时不动它）
    fn paint_highlights(&mut self) {
        // 点选时指针在别的窗口：那个窗口只画指针下的那个
        let elsewhere = self.pick_window.filter(|&w| self.picking && Some(w) != self.window);
        if self.other_window != elsewhere
            && let Some(old) = self.other_window.take()
            && let Some(inspector) = self.windows.iter().find(|w| w.id == old).and_then(OpenWindow::inspector)
        {
            inspector.set_highlights(Highlights::default());
        }
        if let Some(window) = elsewhere
            && let Some(inspector) = self.windows.iter().find(|w| w.id == window).and_then(OpenWindow::inspector)
        {
            let boxes = self.pick_hover.map(|node| HighlightBox { node, style: HighlightStyle::Hovered, tag: Some(tag_of(&inspector, node, true)) }).into_iter().collect();
            inspector.set_highlights(Highlights { boxes, ..Highlights::default() });
            self.other_window = Some(window);
        }
        let Some(inspector) = self.inspector() else { return };
        let h = &self.highlight;
        let mut boxes = Vec::new();
        for (i, &node) in h.warn.iter().enumerate() {
            let tag = (i == 0).then(|| h.warn_note.clone()).flatten().map(|note| HighlightTag { title: String::new(), size: false, note });
            boxes.push(HighlightBox { node, style: HighlightStyle::Warning, tag });
        }
        let hover = if self.picking { self.pick_hover.filter(|_| self.pick_window == self.window) } else { h.hover };
        if let Some(selected) = h.selected.filter(|&s| Some(s) != hover) {
            boxes.push(HighlightBox { node: selected, style: HighlightStyle::Selected, tag: Some(tag_of(&inspector, selected, false)) });
        }
        if let Some(hover) = hover {
            boxes.push(HighlightBox { node: hover, style: HighlightStyle::Hovered, tag: Some(tag_of(&inspector, hover, true)) });
        }
        // 指着内外边距、间距、宽高这些属性：画出它占的那块
        if let Some(l) = h.layout.as_ref().filter(|_| !self.picking) {
            let part = match l.part {
                LayoutPartInfo::Margin => LayoutPart::Margin,
                LayoutPartInfo::Padding => LayoutPart::Padding,
                LayoutPartInfo::Gap => LayoutPart::Gap,
                LayoutPartInfo::Content => LayoutPart::Content,
            };
            let tag = HighlightTag { title: l.label.clone(), size: false, note: String::new() };
            boxes.push(HighlightBox { node: l.node, style: HighlightStyle::Layout { part, sides: Sides(l.sides) }, tag: Some(tag) });
        }
        // 在模拟慢的机器：右上角写着，免得忘了
        let simulation = crate::perf::simulation();
        let banner = (!simulation.is_off()).then(|| format!("开发工具在模拟：{}", simulation.summary()));
        let wanted = Highlights { boxes, outlines: h.outlines, repaints: h.repaints, layers: h.layers, banner };
        if wanted != self.painted {
            inspector.set_highlights(wanted.clone());
            self.painted = wanted;
        }
    }

    fn frame_end(&mut self, window: u64, laid_out: bool, repainted: bool) {
        if self.connection.is_none() {
            return;
        }
        let selected = self.window == Some(window);
        let Some(w) = self.windows.iter_mut().find(|w| w.id == window) else { return };
        if laid_out || repainted {
            w.dirty = true;
        }
        if self.other_window == Some(window)
            && let Some(inspector) = w.inspector()
        {
            inspector.refresh_highlights();
        }
        if !selected {
            return;
        }
        if !self.painted.is_empty()
            && let Some(inspector) = self.inspector()
        {
            inspector.refresh_highlights();
        }
        let changed = laid_out || repainted;
        if self.wanted.timeline || (changed && (self.wanted.tree || self.node.is_some())) || self.animation.is_some() {
            self.schedule();
        }
    }

    fn schedule(&mut self) {
        if !self.flush_pending && self.connection.is_some() {
            self.flush_pending = true;
            let _ = self.flusher.send(());
        }
    }

    /// 发一批：工具要的
    fn flush(&mut self) {
        self.flush_pending = false;
        if self.connection.is_none() {
            return;
        }
        let open = self.windows.len();
        self.prune_windows();
        if self.windows.len() != open {
            self.send_windows();
        }
        if self.wanted.console {
            self.send_console();
        }
        let Some(window) = self.window else { return };
        let dirty = self.windows.iter().any(|w| w.id == window && w.dirty);
        if self.wanted.tree && (dirty || self.last_tree.is_none()) {
            if Instant::now() >= self.next_snapshot {
                self.send_tree();
            } else {
                // 还没到下一次读快照的时候：过一会儿再看
                self.schedule();
            }
        } else if dirty && !self.wanted.tree
            && let Some(w) = self.windows.iter_mut().find(|w| w.id == window)
        {
            w.dirty = false;
        }
        if dirty || self.last_detail.is_none() {
            self.send_detail();
        }
        if self.wanted.signals {
            self.send_signals();
        }
        self.send_signal_detail();
        if self.wanted.timeline {
            self.send_timeline(window);
        }
        self.send_curve();
    }

    /// 控制台：新打的、变了的盯着的值，留着的很多时分几条发
    fn send_console(&mut self) {
        crate::console::prune_dead_watches();
        let (entries, watches, last, revision, dropped) = crate::console::take(self.console_sent, self.watches_sent);
        if entries.is_empty() && watches.is_empty() {
            return;
        }
        let mut chunks: Vec<Vec<ConsoleEntry>> = entries.chunks(CONSOLE_CHUNK).map(<[ConsoleEntry]>::to_vec).collect();
        if chunks.is_empty() {
            chunks.push(Vec::new());
        }
        let count = chunks.len();
        for (i, entries) in chunks.into_iter().enumerate() {
            let end = entries.last().map(|e| e.seq);
            let watches = if i + 1 == count { watches.clone() } else { Vec::new() };
            if !self.send(&Message::Console { entries, watches, dropped }) {
                // 工具读得慢：没发出去的下一批再发
                self.schedule();
                return;
            }
            if let Some(end) = end {
                self.console_sent = end;
            }
        }
        self.console_sent = self.console_sent.max(last);
        self.watches_sent = revision;
    }

    /// 控制台有新打的（后台线程叫醒的）：工具要着时过一会儿发一批
    fn console_ready(&mut self) {
        if self.wanted.console {
            self.schedule();
        }
    }

    /// 读元素树的快照，变了才发。拉开到下一次的间隔
    fn send_tree(&mut self) {
        let Some(window) = self.window else { return };
        let Some(inspector) = self.inspector() else { return };
        let start = Instant::now();
        let nodes: Vec<NodeInfo> = inspector.nodes().into_iter().map(node_info).collect();
        if let Some(w) = self.windows.iter_mut().find(|w| w.id == window) {
            w.dirty = false;
        }
        let changed = !self.last_tree.as_ref().is_some_and(|(id, last)| *id == window && *last == nodes);
        if changed {
            self.send(&Message::Tree { window, nodes: nodes.clone() });
            self.last_tree = Some((window, nodes));
        }
        self.next_snapshot = Instant::now() + MIN_SNAPSHOT_INTERVAL.max(start.elapsed() * SNAPSHOT_BACKOFF);
    }

    /// 选中的元素的详细信息，变了才发
    fn send_detail(&mut self) {
        let Some(node) = self.node else {
            if self.last_detail.take().is_some_and(|d| d.is_some()) {
                self.send(&Message::Detail { detail: None });
            }
            return;
        };
        let Some(inspector) = self.inspector() else { return };
        let speed = animation_clock().speed();
        let detail = inspector
            .element(node)
            .map(|e| {
                let mut d = detail(e, speed);
                d.layout = self.layout_start.and_then(|start| inspector.layout_map(node, start)).map(|m| LayoutMap {
                    simplified: m.simplified, size: m.size, viewport: m.viewport, scale: m.scale, mode: m.mode.to_owned(), container: m.container,
                    ancestor: m.ancestor, total: m.total, start: m.start, children: m.children,
                });
                let point = self.picked.map(|(_, _, at)| at);
                d.inspection = inspector.inspection(node, point).map(|info| inspection_info(info, point));
                // 每个属性最近几次变化和它们从哪来的
                d.changes = inspector.changes_of(node, CHANGES_PER_PROPERTY).into_iter().map(|c| change_info(c, String::new())).collect();
                d
            })
            .map(Box::new);
        if self.last_detail.as_ref() != Some(&detail) {
            self.send(&Message::Detail { detail: detail.clone() });
            self.last_detail = Some(detail);
        }
    }

    fn clock_info(&self) -> ClockInfo {
        let clock = animation_clock();
        ClockInfo { time: clock.time().as_secs_f64(), speed: clock.speed(), paused: clock.is_paused() }
    }

    /// 时间线的一批：取走记下的事件、帧、写，动画变了才带上
    fn send_timeline(&mut self, window: u64) {
        let Some(inspector) = self.inspector() else { return };
        let events: Vec<EventRecord> = inspector.take_events().into_iter().map(event_record).collect();
        // 帧：最近一小段里交给了渲染线程、分段还没回来的留到下一批（不然它会被当成两帧）
        let mut main = std::mem::take(&mut self.pending_frames);
        main.extend(inspector.take_frames().into_iter().map(frame_sample));
        let mut frames = merge_frames(main, render::take(window));
        let newest = frames.iter().map(|f| f.time).fold(f64::NEG_INFINITY, f64::max);
        let (wait, ready): (Vec<FrameSample>, Vec<FrameSample>) =
            frames.drain(..).partition(|f| f.main.is_some() && f.render.is_none() && f.has_render_work() && newest - f.time < RENDER_WAIT);
        self.pending_frames = wait;
        if !self.pending_frames.is_empty() {
            self.schedule();
        }
        let clock = self.clock_info();
        let all: Vec<AnimationInfo> = inspector.animations(None).into_iter().map(|a| animation_info(a, clock.speed)).collect();
        let animations = (self.last_animations.as_ref() != Some(&all)).then(|| {
            self.last_animations = Some(all.clone());
            all
        });
        // 信号的写：只要应用自己的信号，时刻换成宿主时间
        let offset = signal_clock_offset();
        let mut writes: Vec<SignalWrite> = reactive::inspect::writes_since(self.write_seq)
            .into_iter()
            .inspect(|w| self.write_seq = self.write_seq.max(w.seq))
            .filter(|w| app_signal(w.node))
            .map(|w| SignalWrite { seq: w.seq, time: w.write.time + offset, signal: w.node, location: raw_location(w.write.location) })
            .collect();
        if writes.len() > MAX_WRITES {
            writes.drain(..writes.len() - MAX_WRITES);
        }
        self.send(&Message::Timeline { window, now: host_now(), clock, events, frames: ready, animations, writes });
    }

    /// 选中的动画按曲线算出来的值，变了才发
    fn send_curve(&mut self) {
        let Some(seq) = self.animation else {
            if self.last_curve.take().is_some_and(|c| c.is_some()) {
                self.send(&Message::Curve { curve: None });
            }
            return;
        };
        let Some(inspector) = self.inspector() else { return };
        let speed = animation_clock().speed();
        let curve = inspector.animations(None).into_iter().find(|a| a.seq == seq).map(|a| {
            let (points, range) = inspector.animation_curve(seq, CURVE_SAMPLES).map_or((Vec::new(), [0.0, 0.0]), |c| (c.points, c.range));
            Box::new(TrackInfo { animation: animation_info(a, speed), points, range })
        });
        if self.last_curve.as_ref() != Some(&curve) {
            self.send(&Message::Curve { curve: curve.clone() });
            self.last_curve = Some(curve);
        }
    }

    /// 属性绑定：在看的窗口里这个元素显示的名字
    fn binding(&self, inspector: Option<&TreeInspector>, label: reactive::inspect::Label) -> BindingInfo {
        let name = inspector.and_then(|i| i.label(label.element)).unwrap_or_default();
        BindingInfo { element: label.element, label: name, what: label.what.to_owned() }
    }

    fn signal_info(&self, inspector: Option<&TreeInspector>, n: &reactive::inspect::NodeInfo) -> SignalInfo {
        SignalInfo {
            id: n.id,
            kind: signal_kind(n.kind),
            location: n.location.map(raw_location),
            type_name: n.type_name.map(str::to_owned),
            value: n.value.clone(),
            editable: n.editable,
            binding: n.label.map(|l| self.binding(inspector, l)),
            readers: u32::try_from(n.readers.len()).unwrap_or(u32::MAX),
            writes: n.write_count,
            runs: n.runs,
        }
    }

    /// 信号、派生值、副作用：运行时变了、到了读快照的时候才读，变了才发
    fn send_signals(&mut self) {
        let revision = reactive::inspect::revision();
        if self.signals_revision == Some(revision) {
            return;
        }
        if Instant::now() < self.next_snapshot {
            self.schedule();
            return;
        }
        let start = Instant::now();
        let inspector = self.inspector();
        let internals = self.internals;
        let (all, total) = reactive::inspect::filtered_nodes(MAX_SIGNALS, |location, label| {
            internals || (label.is_none() && !is_framework_source(location.file()))
        });
        let total = u32::try_from(total).unwrap_or(u32::MAX);
        let nodes: Vec<SignalInfo> = all.iter()
            .map(|n| self.signal_info(inspector.as_ref(), n))
            .collect();
        if self.last_signals.as_ref().is_some_and(|(old, count)| *count == total && *old == nodes)
            || self.send(&Message::Signals { nodes: nodes.clone(), total })
        {
            self.signals_revision = Some(revision);
            self.last_signals = Some((nodes, total));
        } else {
            self.schedule();
        }
        self.next_snapshot = Instant::now() + MIN_SNAPSHOT_INTERVAL.max(start.elapsed() * SNAPSHOT_BACKOFF);
    }

    /// 选中的信号，实质内容变了才发
    fn send_signal_detail(&mut self) {
        let Some(id) = self.signal else {
            if self.last_signal_detail.take().is_some_and(|d| d.is_some()) {
                self.send(&Message::SignalDetail { detail: None });
            }
            return;
        };
        let revision = reactive::inspect::revision();
        if self.last_signal_detail.is_some() && self.detail_revision == Some(revision) { return; }
        let inspector = self.inspector();
        let detail = reactive::inspect::node(id).map(|n| {
            let link = |id: u64| {
                reactive::inspect::description(id).map(|(kind, location, label)| SignalLink {
                    id, kind: signal_kind(kind), location: Some(raw_location(location)),
                    binding: label.map(|l| self.binding(inspector.as_ref(), l)),
                })
            };
            let mut edges = Vec::new();
            let mut truncated = false;
            let mut side = |downstream| {
                let (paths, more) = reactive::inspect::dependency_edges(id, downstream, 4, 48);
                truncated |= more;
                let mut direct = Vec::new();
                for (parent, next, depth) in paths {
                    let Some(node) = link(next) else { continue };
                    if depth == 1 {
                        direct.push(node);
                    } else if let Some(previous) = link(parent) {
                        let (source, reader) = if downstream { (previous, node) } else { (node, previous) };
                        edges.push(SignalEdge { depth, downstream, source, reader });
                    }
                }
                direct
            };
            let sources = side(false);
            let readers = side(true);
            let now = reactive::inspect::now();
            Box::new(SignalDetail {
                info: self.signal_info(inspector.as_ref(), &n),
                readers, sources, edges, truncated,
                recent_writes: n.writes.iter().rev().map(|w| WriteInfo { location: raw_location(w.location), ago: (now - w.time).max(0.0) }).collect(),
            })
        });
        if !self.last_signal_detail.as_ref().is_some_and(|last| signal_detail_same(last, &detail)) {
            let message = Message::SignalDetail { detail: detail.clone() };
            if !self.send(&message) {
                self.schedule();
                return;
            }
            self.last_signal_detail = Some(detail);
        }
        self.detail_revision = Some(revision);
    }

    fn pointer(&mut self, window: u64, input: PointerInput) -> bool {
        if !self.picking {
            return match input {
                PointerInput::Released if self.eat_release => {
                    self.eat_release = false;
                    true
                }
                _ => false,
            };
        }
        let Some(inspector) = self.windows.iter().find(|w| w.id == window).and_then(OpenWindow::inspector) else { return false };
        match input {
            PointerInput::Moved(x, y) => {
                let scale = inspector.scale();
                let hit = inspector.hit(x / scale, y / scale);
                self.pick_point = Some([x / scale, y / scale]);
                if self.pick_window != Some(window) || self.pick_hover != hit {
                    self.pick_window = Some(window);
                    self.pick_hover = hit;
                    self.paint_highlights();
                }
            }
            PointerInput::Pressed => {
                self.picking = false;
                self.eat_release = true;
                let hit = self.pick_window.take().zip(self.pick_hover.take()).zip(self.pick_point.take());
                if let Some(((at_window, node), point)) = hit
                    && at_window == window
                    && let Some(local) = inspector.local_point(node, point)
                {
                    if self.window != Some(at_window) {
                        self.select_window(at_window);
                    }
                    self.picked = Some((at_window, node, local));
                    self.node = Some(node);
                    self.last_detail = None;
                    self.send(&Message::Picked { window: at_window, node });
                    self.send_detail();
                } else {
                    self.send(&Message::PickCancelled);
                }
                self.paint_highlights();
            }
            PointerInput::Released | PointerInput::Other => {}
        }
        true
    }
}
