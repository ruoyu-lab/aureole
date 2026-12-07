//! DevTools 协议（[`Devtools`]）：发命令、等结果、收事件，不用打开开发者工具；还有开发者工具的窗口。
//!
//! 每个网页建好时装一个消息的观察者（`attach`），命令按自己分配的编号发出去（[`FIRST_ID`] 起，不和内核自己分配的撞），
//! 结果按编号回来交给等着的人。应用的命令（[`Devtools::call`]）和框架自己的（用户脚本、截图、背景色、
//! User-Agent）走同一条路。事件要先开对应的域（`Network.enable` 这类）才有；框架自己开着 `Page` 域。
//!
//! 内核的界面线程上才能发（Windows 上不是主线程，投递过去）；结果、事件在界面线程上收到，转到主线程交出去。
//! 网页关掉时还在等的命令答复 [`WebError::Closed`]。

use std::collections::HashMap;
use std::os::raw::c_int;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicI32, Ordering};

use cef::rc::Rc as _;
use cef::{Browser, CefString, DevToolsMessageObserver, ImplBrowser, ImplBrowserHost, ImplDevToolsMessageObserver, WrapDevToolsMessageObserver, wrap_dev_tools_message_observer};

use crate::reply::{Reply, Responder, reply};
use crate::state::{Page, Shared};
use crate::{WebController, WebError};

/// 命令的编号从这里起
const FIRST_ID: i32 = 1 << 24;
static NEXT_ID: AtomicI32 = AtomicI32::new(FIRST_ID);

/// 框架自己等结果的函数（主线程上调）
type Then = Box<dyn FnOnce(&Rc<Shared>, Result<serde_json::Value, WebError>)>;

/// 等结果的一方
enum Waiting {
    /// 应用在等
    Reply(Responder<serde_json::Value>),
    /// 框架自己在等
    Internal(Then),
}

type Listener = Rc<dyn Fn(&serde_json::Value)>;

/// 一个网页的 DevTools 状态（在 `Shared` 里，主线程上）
#[derive(Default)]
pub(crate) struct DevtoolsState {
    waiting: HashMap<i32, Waiting>,
    listeners: Vec<(u64, String, Listener)>,
    next_listener: u64,
    /// 消息的观察者：留着它才一直收
    observer: Option<cef::Registration>,
}

/// 事件的监听（[`Devtools::on_event`]），[`Devtools::remove_listener`] 撤掉
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct DevtoolsListener(u64);

/// 一个网页的 DevTools 协议（[`WebController::devtools`]）。克隆出来的是同一个网页的
#[derive(Clone)]
pub struct Devtools {
    shared: Rc<Shared>,
}

impl WebController {
    /// 这个网页的 DevTools 协议和开发者工具
    pub fn devtools(&self) -> Devtools {
        Devtools { shared: self.shared.clone() }
    }
}

impl Devtools {
    /// 发命令 `method`（`Page.reload`、`Network.getCookies`……），`params` 是参数（没有时 `serde_json::Value::Null`），
    /// 等它的结果。命令和参数见 DevTools 协议的文档。网页没打开时是 [`WebError::NotOpen`]，命令出错是 [`WebError::Protocol`]
    pub fn call(&self, method: &str, params: serde_json::Value) -> Reply<serde_json::Value> {
        let (reply, responder) = reply();
        send(&self.shared, method, params, Waiting::Reply(responder));
        reply
    }

    /// 事件 `method`（`Network.requestWillBeSent` 这类）来了交给 `handler`（主线程上，参数是事件的 `params`）。
    /// 要先开对应的域（`call("Network.enable", ..)`）才有事件
    pub fn on_event(&self, method: &str, handler: impl Fn(&serde_json::Value) + 'static) -> DevtoolsListener {
        let mut state = self.shared.devtools.borrow_mut();
        state.next_listener += 1;
        let id = state.next_listener;
        state.listeners.push((id, method.to_owned(), Rc::new(handler)));
        DevtoolsListener(id)
    }

    /// 撤掉 [`Devtools::on_event`] 加的监听
    pub fn remove_listener(&self, listener: DevtoolsListener) {
        self.shared.devtools.borrow_mut().listeners.retain(|(id, ..)| *id != listener.0);
    }

    /// 打开开发者工具（单独的窗口）
    pub fn show(&self) {
        open_window(&self.shared, None);
    }

    /// 打开开发者工具，选中页面里 `at`（网页视图内容区里的位置，逻辑像素）处的元素
    pub fn inspect(&self, at: [f32; 2]) {
        open_window(&self.shared, Some(cef::Point { x: at[0].floor() as c_int, y: at[1].floor() as c_int }));
    }

    /// 关掉开发者工具
    pub fn close(&self) {
        if let Some(host) = host(&self.shared) {
            host.close_dev_tools();
        }
    }

    /// 开发者工具开着
    pub fn is_open(&self) -> bool {
        host(&self.shared).is_some_and(|host| host.has_dev_tools() != 0)
    }
}

fn host(shared: &Shared) -> Option<cef::BrowserHost> {
    shared.browser.borrow().as_ref().and_then(ImplBrowser::host)
}

/// 框架自己发命令：结果在主线程上交给 `then`（网页没打开时马上以 [`WebError::NotOpen`] 调）
pub(crate) fn call(
    shared: &Shared,
    method: &str,
    params: serde_json::Value,
    then: impl FnOnce(&Rc<Shared>, Result<serde_json::Value, WebError>) + 'static,
) {
    send(shared, method, params, Waiting::Internal(Box::new(then)));
}

/// 框架自己发命令，不要结果
pub(crate) fn command(shared: &Shared, method: &str, params: serde_json::Value) {
    call(shared, method, params, |_, result| {
        if let Err(error) = result {
            tracing::debug!("{error}");
        }
    });
}

/// 发送守卫：无论是 `send_dev_tools_message` 返回 0，还是投递到界面线程本身失败而丢弃闭包，
/// 析构时都会回到主线程清理 `waiting` 并以错误结束等待方，避免永久挂起
struct SendGuard {
    page: Arc<Page>,
    id: i32,
    sent: bool,
}

impl SendGuard {
    fn new(page: Arc<Page>, id: i32) -> Self {
        Self { page, id, sent: false }
    }

    fn finish(mut self, accepted: bool) {
        if accepted {
            self.sent = true;
        }
    }
}

impl Drop for SendGuard {
    fn drop(&mut self) {
        if !self.sent {
            tracing::debug!("内核没收下 DevTools 命令");
            let id = self.id;
            self.page.on_main(move |shared| fail_send(shared, id));
        }
    }
}

fn send(shared: &Shared, method: &str, params: serde_json::Value, waiting: Waiting) {
    let Some(host) = host(shared) else {
        return match waiting {
            Waiting::Reply(responder) => responder.respond(Err(WebError::NotOpen)),
            Waiting::Internal(then) => {
                if let Some(shared) = crate::state::find(shared.page.id()) {
                    then(&shared, Err(WebError::NotOpen));
                }
            }
        };
    };
    let (id, bytes) = enqueue_command(shared, method, params, waiting);
    let guard = SendGuard::new(shared.page.clone(), id);
    crate::engine::on_ui(move || {
        guard.finish(host.send_dev_tools_message(Some(&bytes)) != 0);
    });
}

fn enqueue_command(shared: &Shared, method: &str, params: serde_json::Value, waiting: Waiting) -> (i32, Vec<u8>) {
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    let mut message = serde_json::json!({ "id": id, "method": method });
    if !params.is_null() {
        message["params"] = params;
    }
    shared.devtools.borrow_mut().waiting.insert(id, waiting);
    (id, message.to_string().into_bytes())
}

fn fail_send(shared: &Rc<Shared>, id: i32) {
    let Some(waiting) = shared.devtools.borrow_mut().waiting.remove(&id) else { return };
    answer(shared, waiting, Err(WebError::Refused("内核没收下 DevTools 命令".into())));
}

fn answer(shared: &Rc<Shared>, waiting: Waiting, result: Result<serde_json::Value, WebError>) {
    match waiting {
        Waiting::Reply(responder) => responder.respond(result),
        Waiting::Internal(then) => then(shared, result),
    }
}

/// 网页建好了（`engine::created`）：装上消息的观察者，开 `Page` 域（用户脚本要它开着才往新文档里注入）
pub(crate) fn attach(shared: &Shared, host: &cef::BrowserHost) {
    let mut observer = Observer::new(shared.page.clone());
    let registration = host.add_dev_tools_message_observer(Some(&mut observer));
    shared.devtools.borrow_mut().observer = registration;
    command(shared, "Page.enable", serde_json::Value::Null);
}

/// 网页关了（主线程上）：还在等的命令都等不到了，应用在等的答复 [`WebError::Closed`]，框架自己等的不再管
/// （下次打开时重新来）。应用的监听留着，再打开时的事件照样交
pub(crate) fn detach(shared: &Shared) {
    let waiting = {
        let mut state = shared.devtools.borrow_mut();
        state.observer = None;
        std::mem::take(&mut state.waiting)
    };
    // 放掉就是答复"网页关了"
    drop(waiting);
}

/// 结果回来了（主线程上）
fn resulted(shared: &Rc<Shared>, id: c_int, success: bool, result: &[u8]) {
    let Some(waiting) = shared.devtools.borrow_mut().waiting.remove(&id) else { return };
    let value = serde_json::from_slice::<serde_json::Value>(result).map_err(WebError::from);
    let result = match value {
        Ok(value) if success => Ok(value),
        Ok(error) => Err(WebError::Protocol {
            code: error.get("code").and_then(serde_json::Value::as_i64).unwrap_or_default(),
            message: error.get("message").and_then(serde_json::Value::as_str).unwrap_or_default().to_owned(),
        }),
        Err(error) => Err(error),
    };
    answer(shared, waiting, result);
}

/// 事件来了（主线程上）：有人监听才解析
fn evented(shared: &Shared, method: &str, params: &[u8]) {
    let listeners: Vec<Listener> = shared.devtools.borrow().listeners.iter().filter(|(_, m, _)| m == method).map(|(.., l)| l.clone()).collect();
    if listeners.is_empty() {
        return;
    }
    let params = serde_json::from_slice(params).unwrap_or(serde_json::Value::Null);
    for listener in listeners {
        listener(&params);
    }
}

/// 开发者工具的窗口：只能用内核默认的样式（不是网页视图用的离屏方式）
fn open_window(shared: &Shared, at: Option<cef::Point>) {
    let Some(host) = host(shared) else { return };
    #[cfg(target_os = "windows")]
    let window = cef::WindowInfo::default().set_as_popup(cef::sys::HWND(std::ptr::null_mut()), "开发者工具");
    #[cfg(not(target_os = "windows"))]
    let window = cef::WindowInfo::default();
    host.show_dev_tools(Some(&window), None, Some(&cef::BrowserSettings::default()), at.as_ref());
}

wrap_dev_tools_message_observer! {
    struct Observer {
        page: Arc<Page>,
    }

    impl DevToolsMessageObserver {
        fn on_dev_tools_method_result(&self, _browser: Option<&mut Browser>, message_id: c_int, success: c_int, result: Option<&[u8]>) {
            // 不是这里发的（编号对不上）的不管
            if message_id < FIRST_ID {
                return;
            }
            let result = result.unwrap_or_default().to_vec();
            self.page.on_main(move |shared| resulted(shared, message_id, success != 0, &result));
        }

        fn on_dev_tools_event(&self, _browser: Option<&mut Browser>, method: Option<&CefString>, params: Option<&[u8]>) {
            let method = method.map(CefString::to_string).unwrap_or_default();
            let params = params.unwrap_or_default().to_vec();
            self.page.on_main(move |shared| evented(shared, &method, &params));
        }
    }
}
