//! 连接：后台线程隔一秒扫发现目录并尝试建连（主线程零文件/网络阻塞 I/O），读消息与写请求均在后台线程，
//! 经 `MainThreadSender` 投递回主线程更新 [`Model`]。

use std::cell::{Cell, RefCell};
use std::io::{self, BufReader, Write};
use std::net::{Shutdown, TcpStream};
use std::rc::Rc;
use std::sync::mpsc::{self, SyncSender};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::Duration;

use aureole::prelude::*;
use devtools::discovery::{self, AppEntry};
use devtools::protocol::{MAX_MESSAGE_LINE, Message, Request, VERSION, read_line_limited};

use crate::model::Model;

/// 多久看一眼有哪些应用
const SCAN: Duration = Duration::from_secs(1);
/// 连本机很快；连不上的是崩溃后留下的发现文件
const CONNECT_TIMEOUT: Duration = Duration::from_millis(300);
/// 发往应用请求的待发队列上限，避免应用卡住时积压内存
const SEND_QUEUE: usize = 256;

thread_local! {
    static CURRENT: RefCell<Option<Rc<Session>>> = const { RefCell::new(None) };
}

// 窗口会话和 TCP 连接是两层生命周期。新窗口的连接代数会从零开始。
struct Session {
    model: Model,
    coord: Arc<Coordinator>,
    generation: Cell<u64>,
    continuous: bool,
}

fn current() -> Option<Rc<Session>> {
    CURRENT.with(|slot| slot.borrow().clone())
}

fn install(model: Model, continuous: bool) -> Rc<Session> {
    let coord = Coordinator::new(model.wanted_app.get_untracked());
    let session = Rc::new(Session { model, coord: coord.clone(), generation: Cell::new(0), continuous });
    if let Some(old) = CURRENT.with(|slot| slot.replace(Some(session.clone()))) {
        old.coord.stop();
        old.model.clear_sink();
    }
    aureole::on_cleanup(move || {
        if current().is_some_and(|s| Arc::ptr_eq(&s.coord, &coord)) {
            CURRENT.with(|slot| slot.take());
            coord.stop();
            model.clear_sink();
        }
    });
    session
}

/// 扫描后选出的连接目标
#[derive(Clone, Debug, PartialEq, Eq)]
enum PickOutcome {
    /// 协议兼容，可直接尝试连接
    Connect(AppEntry),
    /// 选中的或仅剩的应用协议版本不兼容
    VersionMismatch(Vec<AppEntry>),
    /// 暂无可连接的应用
    Idle,
}

/// 后台发现与连接协调状态
struct CoordState {
    wanted: Option<u32>,
    generation: u64,
    active: Option<(u64, TcpStream)>,
    scan_now: bool,
    stopped: bool,
}

struct Coordinator {
    state: Mutex<CoordState>,
    wake: Condvar,
}

impl Coordinator {
    fn new(wanted: Option<u32>) -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(CoordState { wanted, generation: 0, active: None, scan_now: true, stopped: false }),
            wake: Condvar::new(),
        })
    }

    // 先验证窗口身份，再触碰模型。后台线程、在途连接和已经排队的消息都可能比窗口活得久。
    fn post(self: &Arc<Self>, main: &aureole::MainThreadSender, job: impl FnOnce(&Session) + Send + 'static) {
        let owner = self.clone();
        main.send(move || {
            if let Some(session) = current()
                && Arc::ptr_eq(&session.coord, &owner)
            {
                job(&session);
            }
        });
    }

    fn trigger_scan(&self) {
        let mut state = self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        state.scan_now = true;
        self.wake.notify_all();
    }

    fn set_wanted(&self, wanted: Option<u32>, disconnect_current: bool) {
        let old = {
            let mut state = self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            state.wanted = wanted;
            state.scan_now = true;
            let old = if disconnect_current {
                state.generation = state.generation.wrapping_add(1);
                state.active.take().map(|(_, s)| s)
            } else {
                None
            };
            self.wake.notify_all();
            old
        };
        if let Some(stream) = old {
            let _ = stream.shutdown(Shutdown::Both);
        }
    }

    fn mark_closed(&self, generation: u64) {
        let old = {
            let mut state = self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let old = if state.active.as_ref().is_some_and(|(g, _)| *g == generation) {
                state.active.take().map(|(_, s)| s)
            } else {
                None
            };
            state.scan_now = true;
            self.wake.notify_all();
            old
        };
        if let Some(stream) = old {
            let _ = stream.shutdown(Shutdown::Both);
        }
    }

    fn stop(&self) {
        let old = {
            let mut state = self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            state.stopped = true;
            let old = state.active.take().map(|(_, s)| s);
            self.wake.notify_all();
            old
        };
        if let Some(stream) = old {
            let _ = stream.shutdown(Shutdown::Both);
        }
    }
}

/// 过滤掉工具进程自身
fn filter_apps(apps: Vec<AppEntry>, self_pid: u32) -> Vec<AppEntry> {
    apps.into_iter().filter(|app| app.pid != self_pid).collect()
}

/// 从已发现的应用列表中选出连接目标
fn choose_target(apps: &[AppEntry], wanted: Option<u32>, protocol: u32) -> PickOutcome {
    if apps.is_empty() {
        return PickOutcome::Idle;
    }
    if let Some(pid) = wanted
        && let Some(app) = apps.iter().find(|a| a.pid == pid)
    {
        return if app.protocol == protocol { PickOutcome::Connect(app.clone()) } else { PickOutcome::VersionMismatch(vec![app.clone()]) };
    }
    if let Some(app) = apps.iter().find(|a| a.protocol == protocol) {
        return PickOutcome::Connect(app.clone());
    }
    PickOutcome::VersionMismatch(apps.to_vec())
}

fn version_mismatch_notice(app: &AppEntry, protocol: u32) -> String {
    format!("{} 的协议版本是 {}，这个工具是 {protocol}。用同一个版本的框架编译工具", app.app, app.protocol)
}

/// 一直保持连着：后台线程周期扫描发现目录并建连，不阻塞主线程。在主线程上调用
pub fn keep_connected(model: Model) {
    let session = install(model, true);
    let coord = session.coord.clone();
    let main = aureole::main_thread_sender();
    let worker = coord.clone();
    let _ = thread::Builder::new().name("devtools-discovery".into()).spawn(move || discovery_loop(worker, main));
    // 用户换了要连的应用：通知后台断开当前连接并立即重连，主线程不做阻塞 I/O
    Effect::new(move || {
        if !current().is_some_and(|s| Arc::ptr_eq(&s.coord, &coord)) {
            return;
        }
        let wanted = model.wanted_app.get();
        let current = model.connected.with_untracked(|c| c.as_ref().map(|c| c.pid));
        let switch = wanted.is_some() && wanted != current && current.is_some();
        coord.set_wanted(wanted, switch);
        if switch {
            session.generation.set(session.generation.get().wrapping_add(1));
            model.disconnected();
        }
    });
}

/// 触发一次异步发现与连接检查（不阻塞主线程）。在主线程上调用
pub fn connect_if_needed(model: Model) {
    let session = current().filter(|s| s.model.apps == model.apps).unwrap_or_else(|| install(model, false));
    if session.continuous {
        session.coord.trigger_scan();
        return;
    }
    let coord = session.coord.clone();
    let main = aureole::main_thread_sender();
    let _ = thread::Builder::new().name("devtools-scan-once".into()).spawn(move || {
        scan_once(&coord, &main, std::process::id());
    });
}

fn discovery_loop(coord: Arc<Coordinator>, main: aureole::MainThreadSender) {
    let self_pid = std::process::id();
    loop {
        {
            let mut state = coord.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            if state.stopped {
                return;
            }
            if !state.scan_now {
                let (next, _) = coord.wake.wait_timeout(state, SCAN).unwrap_or_else(std::sync::PoisonError::into_inner);
                state = next;
                if state.stopped {
                    return;
                }
            }
            state.scan_now = false;
        }
        scan_once(&coord, &main, self_pid);
    }
}

fn scan_once(coord: &Arc<Coordinator>, main: &aureole::MainThreadSender, self_pid: u32) {
    let apps = filter_apps(discovery::list(), self_pid);

    let (wanted, has_active, stopped) = {
        let state = coord.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        (state.wanted, state.active.is_some(), state.stopped)
    };
    if stopped {
        return;
    }
    let apps_for_ui = apps.clone();
    coord.post(main, move |s| s.update_apps(apps_for_ui));
    if has_active {
        return;
    }

    match choose_target(&apps, wanted, VERSION) {
        PickOutcome::Idle => {}
        PickOutcome::VersionMismatch(candidates) => {
            if let Some(pid) = wanted
                && let Some(app) = candidates.iter().find(|a| a.pid == pid)
            {
                let msg = version_mismatch_notice(app, VERSION);
                coord.post(main, move |s| s.model.notice.set(Some(msg)));
                return;
            }
            let live = candidates.iter().find(|app| {
                let ok = reachable(app);
                if !ok {
                    discovery::remove(app.pid);
                }
                ok
            });
            if let Some(app) = live {
                let msg = version_mismatch_notice(app, VERSION);
                coord.post(main, move |s| s.model.notice.set(Some(msg)));
            }
        }
        PickOutcome::Connect(app) => {
            match dial_and_handshake(&app) {
                Ok((stream, reader, writer)) => {
                    let accepted = {
                        let mut state = coord.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                        if state.stopped || state.active.is_some() || (state.wanted.is_some() && state.wanted != Some(app.pid)) {
                            None
                        } else {
                            state.generation = state.generation.wrapping_add(1);
                            let generation = state.generation;
                            state.active = Some((generation, stream));
                            Some(generation)
                        }
                    };
                    let Some(generation) = accepted else { return };
                    let (tx, rx) = mpsc::sync_channel::<String>(SEND_QUEUE);
                    if thread::Builder::new().name("devtools-send".into()).spawn(move || send_loop(writer, rx)).is_err() {
                        coord.mark_closed(generation);
                        return;
                    }
                    // 先投递发送端，避免读线程先收到 Welcome。
                    coord.post(main, move |s| s.attach_connection(generation, tx));
                    let coord_for_read = coord.clone();
                    let main_for_read = main.clone();
                    if thread::Builder::new()
                        .name("devtools-read".into())
                        .spawn(move || {
                            read_loop(reader, MAX_MESSAGE_LINE, |message| {
                                coord_for_read.post(&main_for_read, move |s| s.deliver(generation, message));
                            });
                            coord_for_read.mark_closed(generation);
                            coord_for_read.post(&main_for_read, move |s| s.closed(generation));
                        })
                        .is_err()
                    {
                        coord.mark_closed(generation);
                        coord.post(main, move |s| s.closed(generation));
                    }
                }
                Err(_) => {
                    // 连不上：崩溃后留下的发现文件
                    discovery::remove(app.pid);
                }
            }
        }
    }
}

/// 建立本机连接并发送第一行握手令牌（在后台线程上运行）
fn dial_and_handshake(app: &AppEntry) -> io::Result<(TcpStream, TcpStream, TcpStream)> {
    let address = ("127.0.0.1", app.port);
    let addr = std::net::ToSocketAddrs::to_socket_addrs(&address)?.next().ok_or_else(|| io::Error::other("没有地址"))?;
    let stream = TcpStream::connect_timeout(&addr, CONNECT_TIMEOUT)?;
    let _ = stream.set_nodelay(true);
    stream.set_write_timeout(Some(CONNECT_TIMEOUT))?;
    let mut writer = stream.try_clone()?;
    let hello = serde_json::to_string(&Request::Hello { token: app.token.clone(), protocol: VERSION }).map_err(io::Error::other)?;
    writeln!(writer, "{hello}")?;
    let reader = stream.try_clone()?;
    Ok((stream, reader, writer))
}

fn send_loop(mut writer: TcpStream, rx: mpsc::Receiver<String>) {
    while let Ok(mut line) = rx.recv() {
        line.push('\n');
        if writer.write_all(line.as_bytes()).is_err() {
            let _ = writer.shutdown(Shutdown::Both);
            return;
        }
    }
    let _ = writer.shutdown(Shutdown::Write);
}

fn read_loop(reader: TcpStream, max_line_bytes: usize, mut on_message: impl FnMut(Message)) {
    let mut reader = BufReader::new(reader);
    let mut raw = Vec::new();
    while let Ok(true) = read_line_limited(&mut reader, &mut raw, max_line_bytes) {
        if let Ok(message) = serde_json::from_slice::<Message>(&raw) {
            on_message(message);
        }
    }
}

/// 应用还开着：它的端口连得上（连上马上断开，不打招呼）
fn reachable(app: &AppEntry) -> bool {
    std::net::ToSocketAddrs::to_socket_addrs(&("127.0.0.1", app.port))
        .ok()
        .and_then(|mut addresses| addresses.next())
        .and_then(|address| TcpStream::connect_timeout(&address, CONNECT_TIMEOUT).ok())
        .map(|stream| {
            let _ = stream.shutdown(Shutdown::Both);
        })
        .is_some()
}

impl Session {
    fn update_apps(&self, apps: Vec<AppEntry>) {
        if self.model.apps.try_with(|known| *known != apps) == Some(true) {
            self.model.apps.set(apps);
        }
    }

    fn attach_connection(&self, generation: u64, tx: SyncSender<String>) {
        if generation < self.generation.get() {
            return;
        }
        self.generation.set(generation);
        self.model.set_sink(move |request| {
            if let Ok(line) = serde_json::to_string(request) {
                let _ = tx.try_send(line);
            }
        });
    }

    fn deliver(&self, generation: u64, message: Message) {
        if generation == self.generation.get() {
            self.model.apply(message);
        }
    }

    fn closed(&self, generation: u64) {
        if generation == self.generation.get() {
            self.generation.set(generation.wrapping_add(1));
            self.model.disconnected();
        }
    }
}
