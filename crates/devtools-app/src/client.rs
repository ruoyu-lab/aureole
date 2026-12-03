//! 连接：隔一秒看一眼有哪些应用，没连着就连上。读消息在后台线程，投递回主线程写进 [`Model`]。

use std::cell::{Cell, RefCell};
use std::io::{self, BufRead, BufReader, Write};
use std::net::{Shutdown, TcpStream};
use std::thread;
use std::time::Duration;

use aureole::prelude::*;
use devtools::discovery::{self, AppEntry};
use devtools::protocol::{Message, Request, VERSION};

use crate::model::Model;

/// 多久看一眼有哪些应用
const SCAN: Duration = Duration::from_secs(1);
/// 连本机很快；连不上的是崩溃后留下的发现文件
const CONNECT_TIMEOUT: Duration = Duration::from_millis(300);

thread_local! {
    /// 主线程上现在的模型（消息从后台线程投递回来时找到它）和连接的代数（旧连接的消息不要了）
    static CURRENT: RefCell<Option<Model>> = const { RefCell::new(None) };
    static GENERATION: Cell<u64> = const { Cell::new(0) };
    static STREAM: RefCell<Option<TcpStream>> = const { RefCell::new(None) };
}

/// 一直保持连着：隔一秒看一眼，没连着就连第一个（或者用户选的那个）。在主线程上调用
pub fn keep_connected(model: Model) {
    connect_if_needed(model);
    aureole::every(SCAN, move || connect_if_needed(model));
    // 用户换了要连的应用：断开现在的，下一轮连上
    Effect::new(move || {
        let wanted = model.wanted_app.get();
        let current = model.connected.with_untracked(|c| c.as_ref().map(|c| c.pid));
        if wanted.is_some() && wanted != current && current.is_some() {
            close();
            model.disconnected();
        }
    });
}

/// 看一眼有哪些应用；没连着时连上一个。在主线程上调用
pub fn connect_if_needed(model: Model) {
    CURRENT.with(|current| *current.borrow_mut() = Some(model));
    let apps: Vec<AppEntry> = discovery::list().into_iter().filter(|app| app.pid != std::process::id()).collect();
    if model.apps.with_untracked(|known| *known != apps) {
        model.apps.set(apps.clone());
    }
    if model.connected.with_untracked(Option::is_some) || STREAM.with(|s| s.borrow().is_some()) {
        return;
    }
    // 用户选的那个；没选时是协议版本一样的里面第一个（版本不一样的多半是别的版本编译的、或者早就退出了的）
    let wanted = model.wanted_app.get_untracked();
    let target = apps.iter().find(|app| Some(app.pid) == wanted).or_else(|| apps.iter().find(|app| app.protocol == VERSION));
    let Some(app) = target else {
        // 只有版本不一样的：连不上的是被强行结束的进程留下的发现文件，删掉；还开着的说清楚
        let live = apps.iter().find(|app| {
            let reachable = reachable(app);
            if !reachable {
                discovery::remove(app.pid);
            }
            reachable
        });
        if let Some(app) = live {
            model.notice.set(Some(format!("{} 的协议版本是 {}，这个工具是 {VERSION}。用同一个版本的框架编译工具", app.app, app.protocol)));
        }
        return;
    };
    // 用户选了版本不一样的：不用连，说清楚
    if app.protocol != VERSION {
        model.notice.set(Some(format!("{} 的协议版本是 {}，这个工具是 {VERSION}。用同一个版本的框架编译工具", app.app, app.protocol)));
        return;
    }
    // 连不上：崩溃后留下的发现文件
    if connect(model, app).is_err() {
        discovery::remove(app.pid);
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

/// 断开现在的连接
fn close() {
    GENERATION.with(|g| g.set(g.get() + 1));
    STREAM.with(|stream| {
        if let Some(stream) = stream.borrow_mut().take() {
            let _ = stream.shutdown(Shutdown::Both);
        }
    });
}

fn connect(model: Model, app: &AppEntry) -> io::Result<()> {
    close();
    let address = ("127.0.0.1", app.port);
    let stream = std::net::ToSocketAddrs::to_socket_addrs(&address)?.next().ok_or_else(|| io::Error::other("没有地址"))?;
    let stream = TcpStream::connect_timeout(&stream, CONNECT_TIMEOUT)?;
    let _ = stream.set_nodelay(true);
    // 发请求在主线程上：应用卡住、连接满了也不能让工具跟着卡
    stream.set_write_timeout(Some(CONNECT_TIMEOUT))?;
    let writer = stream.try_clone()?;
    let hello = serde_json::to_string(&Request::Hello { token: app.token.clone(), protocol: VERSION }).map_err(io::Error::other)?;
    writeln!(&writer, "{hello}")?;
    let reader = stream.try_clone()?;
    STREAM.with(|s| *s.borrow_mut() = Some(stream));
    let generation = GENERATION.with(Cell::get);
    let main = aureole::main_thread_sender();
    thread::Builder::new().name("devtools-read".into()).spawn(move || {
        for line in BufReader::new(reader).lines() {
            let Ok(line) = line else { break };
            let Ok(message) = serde_json::from_str::<Message>(&line) else { continue };
            main.send(move || deliver(generation, message));
        }
        main.send(move || closed(generation));
    })?;
    model.set_sink(move |request| {
        if let Ok(line) = serde_json::to_string(request) {
            let _ = writeln!(&writer, "{line}");
        }
    });
    Ok(())
}

/// 消息回到主线程
fn deliver(generation: u64, message: Message) {
    if generation == GENERATION.with(Cell::get)
        && let Some(model) = CURRENT.with(|c| *c.borrow())
    {
        model.apply(message);
    }
}

/// 连接断了（应用退出、换成新程序）：下一轮再连
fn closed(generation: u64) {
    if generation == GENERATION.with(Cell::get) {
        close();
        if let Some(model) = CURRENT.with(|c| *c.borrow()) {
            model.disconnected();
        }
    }
}
