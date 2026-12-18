//! 手机上的网页视图：iOS 的 WebKit、Android 的系统 WebView 盖在元素的位置上（原生视图，不进框架的合成：
//! 圆角裁剪、透明度、变换对它无效，框架的浮层压不到它上面）。接口和桌面的同名、同用法，先有常用的一部分：
//! 加载、前进后退、标题地址、执行脚本、页面和应用互发消息、页面调应用的函数、自定义协议、透明的底色。
//!
//! - 页面里的 `window.aureole` 和桌面是同一份脚本（`bridge_js`），只是三个发送函数换成系统网页组件的消息通道；
//!   页面一开始（文档建好之前）注入，自定义协议的页面在答复的 HTML 前面也带上（Android 没有在文档开始时注入的接口）。
//! - 系统网页组件的回调在系统的界面线程上，经主线程的发送器交给主线程（`event`）；页面的状态都在主线程的信号里。
//! - 元素声明了要知道位置（`KindHooks::PLACEMENT`）：布局、滚动以后把原生视图挪到元素在窗口里的位置，
//!   按祖先的裁剪切掉看不见的部分；卸载时藏起来（网页不关），控制器放掉时关掉。

#[cfg_attr(target_os = "ios", path = "ios.rs")]
#[cfg_attr(target_os = "android", path = "android.rs")]
mod native;

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::fmt::Display;
use std::future::Future;
use std::rc::{Rc, Weak};
use std::sync::{Arc, OnceLock, PoisonError, RwLock, mpsc};
use std::time::Duration;

use aureole::{Color, Element, Signal, signal};
use aureole_core::Rect;
use aureole_core::kinds::{AvailableSpace, ElementKind, ElementPlacement, KindHooks, MeasureContext, PaintContext, UnmountContext};
use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::error::{ScriptError, WebError};
use crate::origin::origin_of;
use crate::reply::{Reply, Responder, reply};

/// 没指定大小时的大小，逻辑像素（和桌面一样）
const DEFAULT_SIZE: [f32; 2] = [300.0, 150.0];
/// 自定义协议的答复最多等多久（Android 在系统的线程上等）
const SCHEME_WAIT: Duration = Duration::from_secs(30);

thread_local! {
    /// 主线程上打开着的网页：系统网页组件交来的事按编号找到它
    static PAGES: RefCell<HashMap<u64, Weak<Page>>> = RefCell::new(HashMap::new());
}

/// 页面里的脚本一开始就有的 `window.aureole`：桌面的那份脚本，发送函数换成系统网页组件的消息通道，
/// 内部函数放在 `window.__aureole` 上（应用答复调用、发事件、拿执行脚本的结果用）
pub(crate) fn bootstrap_script() -> String {
    format!(
        r#"(function () {{
  if (window.__aureole) return;
  const send = (message) => {{
    const text = JSON.stringify(message);
    if (window.webkit && window.webkit.messageHandlers && window.webkit.messageHandlers.aureole) window.webkit.messageHandlers.aureole.postMessage(text);
    else if (window.AureoleBridge) window.AureoleBridge.postMessage(text);
  }};
  const internal = ({bridge})(
    (json) => send({{ t: 'post', json: json }}),
    (id, name, json) => send({{ t: 'invoke', id: id, name: name, json: json }}),
    (id, ok, text) => send({{ t: 'evaluated', id: id, ok: ok, text: text }}));
  Object.defineProperty(window, '__aureole', {{ value: internal, enumerable: false, configurable: false, writable: false }});
  const report = () => send({{ t: 'state', title: document.title, url: location.href }});
  const watch = () => {{
    // 页面没写视口时按手机的宽度排（和桌面一样页面的一个像素就是一个逻辑像素），不按 980 宽排完再缩小
    if (!document.querySelector('meta[name=viewport]') && document.head) {{
      const viewport = document.createElement('meta');
      viewport.name = 'viewport';
      viewport.content = 'width=device-width, initial-scale=1';
      document.head.prepend(viewport);
    }}
    report();
    const title = document.querySelector('title');
    if (title) new MutationObserver(report).observe(title, {{ childList: true, characterData: true, subtree: true }});
  }};
  if (document.readyState === 'loading') document.addEventListener('DOMContentLoaded', watch, {{ once: true }}); else watch();
}})();"#,
        bridge = crate::bridge_js::BRIDGE
    )
}

// ---- 框架 ----

/// 框架的编号（手机上只认主框架）
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct FrameId(String);

impl FrameId {
    /// 编号的文字
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// 一个框架此刻的样子（手机上消息、调用都算主框架发的）
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct WebFrame {
    /// 编号
    pub id: FrameId,
    /// 嵌进来的框架的名字；主框架是空的
    pub name: String,
    /// 现在的地址
    pub url: String,
    /// 来源（[`origin_of`]）
    pub origin: String,
    /// 是主框架
    pub main: bool,
    /// 包着它的框架；主框架是 `None`
    pub parent: Option<FrameId>,
}

impl WebFrame {
    fn main(url: &str) -> Self {
        Self { id: FrameId("main".into()), name: String::new(), url: url.to_owned(), origin: origin_of(url), main: true, parent: None }
    }
}

// ---- 页面和应用说话 ----

/// 哪些框架发来的消息、调用算数（[`Bridge::set_policy`]）
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BridgePolicy {
    /// 嵌进来的框架也算（手机上分不出框架，消息都按主框架算）
    pub subframes: bool,
    /// 只有这些来源算；空的是什么来源都算
    pub origins: Vec<String>,
}

impl BridgePolicy {
    /// 只有这些来源的主框架算
    pub fn origins<S: Into<String>>(origins: impl IntoIterator<Item = S>) -> Self {
        Self { subframes: false, origins: origins.into_iter().map(Into::into).collect() }
    }

    /// `frame` 算不算
    pub fn allows(&self, frame: &WebFrame) -> bool {
        (frame.main || self.subframes) && (self.origins.is_empty() || self.origins.contains(&frame.origin))
    }
}

/// 页面发来的一条消息（`aureole.postMessage(值)`，[`Bridge::on_message`]）
#[derive(Clone, Debug, PartialEq)]
pub struct WebMessage {
    data: serde_json::Value,
    frame: WebFrame,
}

impl WebMessage {
    /// 消息的值
    pub fn data(&self) -> &serde_json::Value {
        &self.data
    }

    /// 转成 `T`
    pub fn json<T: DeserializeOwned>(&self) -> Result<T, WebError> {
        serde_json::from_value(self.data.clone()).map_err(|e| WebError::Data(e.to_string()))
    }

    /// 发消息的框架
    pub fn frame(&self) -> &WebFrame {
        &self.frame
    }

    /// 发消息的框架的来源
    pub fn origin(&self) -> &str {
        &self.frame.origin
    }
}

type Answer = Result<serde_json::Value, String>;
type Handler = Rc<dyn Fn(&str, WebFrame) -> Pending>;

enum Pending {
    Ready(Answer),
    Later(std::pin::Pin<Box<dyn Future<Output = Answer>>>),
}

fn settled<R: Serialize, E: Display>(result: Result<R, E>) -> Answer {
    result.map_err(|e| e.to_string()).and_then(|value| serde_json::to_value(value).map_err(|e| format!("结果转不成 JSON：{e}")))
}

#[derive(Default)]
struct BridgeState {
    policy: BridgePolicy,
    handlers: HashMap<String, Handler>,
    listeners: Vec<Rc<dyn Fn(WebMessage)>>,
}

/// 页面和应用互相说话（[`WebController::bridge`]）：页面里 `aureole.postMessage`、`aureole.invoke`，
/// 应用这边 [`Bridge::on_message`]、[`Bridge::handle`]、[`Bridge::post`]、[`Bridge::emit`]
#[derive(Clone)]
pub struct Bridge {
    page: Rc<Page>,
}

impl Bridge {
    /// 现在的规矩
    pub fn policy(&self) -> BridgePolicy {
        self.page.bridge.borrow().policy.clone()
    }

    /// 换规矩：哪些来源的页面发来的算数
    pub fn set_policy(&self, policy: BridgePolicy) {
        self.page.bridge.borrow_mut().policy = policy;
    }

    /// 页面发来消息（`aureole.postMessage(值)`）时交给 `handler`（主线程上）
    pub fn on_message(&self, handler: impl Fn(WebMessage) + 'static) {
        self.page.bridge.borrow_mut().listeners.push(Rc::new(handler));
    }

    /// 登记页面能调的函数 `name`：页面里 `await aureole.invoke(name, 参数)` 得到 `function` 的返回值，
    /// 返回错误时 Promise 被拒绝。在主线程上调用，同名的换掉
    pub fn handle<A, R, E>(&self, name: &str, function: impl Fn(A, &WebFrame) -> Result<R, E> + 'static)
    where
        A: DeserializeOwned,
        R: Serialize,
        E: Display,
    {
        let handler: Handler = Rc::new(move |json, frame| {
            Pending::Ready(match serde_json::from_str::<A>(json) {
                Ok(arg) => settled(function(arg, &frame)),
                Err(error) => Err(format!("参数不对：{error}")),
            })
        });
        self.page.bridge.borrow_mut().handlers.insert(name.to_owned(), handler);
    }

    /// 同 [`Bridge::handle`]，函数要等：返回的 future 在主线程上执行，完成时答复页面
    pub fn handle_async<A, R, E, F>(&self, name: &str, function: impl Fn(A, WebFrame) -> F + 'static)
    where
        A: DeserializeOwned,
        R: Serialize,
        E: Display,
        F: Future<Output = Result<R, E>> + 'static,
    {
        let handler: Handler = Rc::new(move |json, frame| match serde_json::from_str::<A>(json) {
            Ok(arg) => {
                let future = function(arg, frame);
                Pending::Later(Box::pin(async move { settled(future.await) }))
            }
            Err(error) => Pending::Ready(Err(format!("参数不对：{error}"))),
        });
        self.page.bridge.borrow_mut().handlers.insert(name.to_owned(), handler);
    }

    /// 去掉函数 `name`
    pub fn remove_handler(&self, name: &str) {
        self.page.bridge.borrow_mut().handlers.remove(name);
    }

    /// 发消息给页面：页面里 `aureole.onmessage`、`addEventListener('message', ..)` 收到 `event.data`
    pub fn post(&self, value: &impl Serialize) -> Result<(), WebError> {
        self.deliver("", value)
    }

    /// 发名字是 `event` 的事件给页面：页面里 `aureole.addEventListener(event, fn)` 收到
    pub fn emit(&self, event: &str, value: &impl Serialize) -> Result<(), WebError> {
        self.deliver(event, value)
    }

    fn deliver(&self, event: &str, value: &impl Serialize) -> Result<(), WebError> {
        let json = serde_json::to_string(value).map_err(|e| WebError::Data(e.to_string()))?;
        let script = format!("window.__aureole && window.__aureole.deliver({}, {});", quote(event), quote(&json));
        self.page.run(&script)
    }
}

/// 字符串写成脚本里的字面量
fn quote(text: &str) -> String {
    serde_json::to_string(text).unwrap_or_else(|_| "\"\"".into())
}

// ---- 自定义协议 ----

/// 页面发来的请求（自定义协议）
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct WebRequest {
    /// 地址
    pub url: String,
    /// 方法（`GET`、`POST`……）
    pub method: String,
    /// 请求头
    pub headers: Vec<(String, String)>,
    /// 请求体
    pub body: Option<Vec<u8>>,
}

/// 给页面的答复（自定义协议）
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WebResponse {
    /// 状态码
    pub status: u16,
    /// 内容的类型
    pub mime_type: String,
    /// 别的响应头
    pub headers: Vec<(String, String)>,
    /// 内容
    pub body: Vec<u8>,
}

impl WebResponse {
    /// 200，内容是 `body`，类型是 `mime_type`
    pub fn new(body: impl Into<Vec<u8>>, mime_type: impl Into<String>) -> Self {
        Self { status: 200, mime_type: mime_type.into(), headers: Vec::new(), body: body.into() }
    }

    /// 状态码是 `status`、没有内容的答复（`404` 这类）
    pub fn status(status: u16) -> Self {
        Self { status, mime_type: "text/plain".into(), headers: Vec::new(), body: Vec::new() }
    }

    /// 加一个响应头
    pub fn header(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.headers.push((name.into(), value.into()));
        self
    }
}

/// 答复自定义协议的请求的一方：可以在别的线程上、晚点答复；没答复就放掉时答复 404
pub struct SchemeResponder {
    done: Option<Box<dyn FnOnce(WebResponse) + Send>>,
}

impl SchemeResponder {
    /// 答复
    pub fn send(mut self, response: WebResponse) {
        if let Some(done) = self.done.take() {
            done(response);
        }
    }
}

impl Drop for SchemeResponder {
    fn drop(&mut self) {
        if let Some(done) = self.done.take() {
            done(WebResponse::status(404));
        }
    }
}

type SchemeHandler = dyn Fn(WebRequest, SchemeResponder) + Send + Sync;
static SCHEMES: RwLock<Vec<(String, Arc<SchemeHandler>)>> = RwLock::new(Vec::new());

/// 登记自定义协议 `name`（`app` 是 `app://…`）：页面请求这种地址时交给 `handler`（在别的线程上调用）。
/// 要在打开网页之前登记（iOS 建网页组件时就要定下有哪些协议）
pub fn register_scheme(name: &str, handler: impl Fn(WebRequest, SchemeResponder) + Send + Sync + 'static) -> Result<(), WebError> {
    let name = name.to_ascii_lowercase();
    let valid = name.chars().next().is_some_and(|c| c.is_ascii_alphabetic()) && name.chars().all(|c| c.is_ascii_alphanumeric() || "+-.".contains(c));
    if !valid || matches!(name.as_str(), "http" | "https" | "file" | "data" | "about" | "javascript" | "blob") {
        return Err(WebError::Refused(format!("{name} 不能当协议名")));
    }
    let mut schemes = SCHEMES.write().unwrap_or_else(PoisonError::into_inner);
    schemes.retain(|(n, _)| *n != name);
    schemes.push((name, Arc::new(handler)));
    Ok(())
}

/// 登记了的协议名
pub(crate) fn schemes() -> Vec<String> {
    SCHEMES.read().unwrap_or_else(PoisonError::into_inner).iter().map(|(n, _)| n.clone()).collect()
}

/// 自定义协议的请求交给应用；答复了（可能在别的线程上、晚点）调 `done`。不是登记了的协议时是 `false`。
/// HTML 的答复前面带上 `window.aureole` 的脚本（Android 没有在文档开始时注入的接口）
pub(crate) fn serve(request: WebRequest, done: impl FnOnce(WebResponse) + Send + 'static) -> bool {
    let scheme = request.url.split(':').next().unwrap_or_default().to_ascii_lowercase();
    let handler = SCHEMES.read().unwrap_or_else(PoisonError::into_inner).iter().find(|(n, _)| *n == scheme).map(|(_, h)| h.clone());
    let Some(handler) = handler else { return false };
    let inject = cfg!(target_os = "android");
    let responder = SchemeResponder {
        done: Some(Box::new(move |mut response: WebResponse| {
            if inject && response.mime_type.starts_with("text/html") {
                let mut body = format!("<script>{}</script>", bootstrap_script()).into_bytes();
                body.extend_from_slice(&response.body);
                response.body = body;
            }
            done(response);
        })),
    };
    handler(request, responder);
    true
}

/// 同 [`serve`]，在这条线程上等答复（Android：系统在自己的线程上问，要马上给）
#[cfg_attr(target_os = "ios", allow(dead_code))]
pub(crate) fn serve_blocking(request: WebRequest) -> Option<WebResponse> {
    let (tx, rx) = mpsc::sync_channel(1);
    if !serve(request, move |response| {
        let _ = tx.send(response);
    }) {
        return None;
    }
    Some(rx.recv_timeout(SCHEME_WAIT).unwrap_or_else(|_| WebResponse::status(504)))
}

// ---- 网页 ----

/// 系统网页组件交来的事（可能在别的线程上）
#[derive(Debug)]
pub(crate) enum Event {
    /// 开始、停止加载
    Loading(bool),
    /// 地址和能不能后退、前进
    Navigated { url: String, back: bool, forward: bool },
    /// 页面的脚本发来的（`window.aureole` 的消息、调用、执行脚本的结果，标题变了）
    Script(String),
}

/// 主线程的收件箱。`main_thread_sender()` 拿的是调用它的线程的收件箱，系统交事来的线程（Android 的脚本接口、
/// 应用在别的线程上答复的自定义协议）上取不到主线程的，所以在主线程上建控制器时先取好
static MAIN: OnceLock<aureole_core::MainThreadSender> = OnceLock::new();

/// 在主线程上做 `f`（任何线程都能调）
pub(crate) fn on_main(f: impl FnOnce() + Send + 'static) {
    let _ = MAIN.get_or_init(aureole_core::main_thread_sender).send(f);
}

/// 交给主线程上的那个网页
pub(crate) fn event(id: u64, event: Event) {
    on_main(move || {
        if let Some(page) = PAGES.with(|pages| pages.borrow().get(&id).and_then(Weak::upgrade)) {
            page.handle(event);
        }
    });
}

struct Page {
    id: u64,
    url: Signal<String>,
    title: Signal<String>,
    loading: Signal<bool>,
    can_go_back: Signal<bool>,
    can_go_forward: Signal<bool>,
    /// 要打开的地址（网页组件建好以前）
    start: RefCell<String>,
    /// 底色 `0xAARRGGBB`
    background: Cell<u32>,
    /// 网页组件建好了
    created: Cell<bool>,
    bridge: RefCell<BridgeState>,
    evaluating: RefCell<HashMap<u64, Responder<serde_json::Value>>>,
    next_eval: Cell<u64>,
}

impl Page {
    fn ensure_created(&self) {
        if !self.created.replace(true) {
            native::create(self.id, self.background.get(), &self.start.borrow(), &bootstrap_script(), &schemes());
        }
    }

    /// 执行一段脚本（不要结果）；网页组件还没建时是 [`WebError::NotOpen`]
    fn run(&self, script: &str) -> Result<(), WebError> {
        if !self.created.get() {
            return Err(WebError::NotOpen);
        }
        native::evaluate(self.id, script);
        Ok(())
    }

    fn handle(self: &Rc<Self>, event: Event) {
        match event {
            Event::Loading(loading) => {
                self.loading.set_if_changed(loading);
            }
            Event::Navigated { url, back, forward } => {
                self.url.set_if_changed(url);
                self.can_go_back.set_if_changed(back);
                self.can_go_forward.set_if_changed(forward);
            }
            Event::Script(text) => self.script_message(&text),
        }
    }

    fn script_message(self: &Rc<Self>, text: &str) {
        let Ok(message) = serde_json::from_str::<serde_json::Value>(text) else { return };
        let field = |name: &str| message.get(name).and_then(|v| v.as_str()).unwrap_or_default().to_owned();
        let frame = WebFrame::main(&self.url.get_untracked());
        match message.get("t").and_then(|t| t.as_str()) {
            Some("state") => {
                self.title.set_if_changed(field("title"));
                let url = field("url");
                if !url.is_empty() {
                    self.url.set_if_changed(url);
                }
            }
            Some("post") => {
                if !self.bridge.borrow().policy.allows(&frame) {
                    return;
                }
                let data = serde_json::from_str(&field("json")).unwrap_or(serde_json::Value::Null);
                let listeners = self.bridge.borrow().listeners.clone();
                for listener in listeners {
                    listener(WebMessage { data: data.clone(), frame: frame.clone() });
                }
            }
            Some("invoke") => {
                let id = message.get("id").and_then(|v| v.as_i64()).unwrap_or_default();
                let name = field("name");
                let handler = if self.bridge.borrow().policy.allows(&frame) { self.bridge.borrow().handlers.get(&name).cloned() } else { None };
                let Some(handler) = handler else {
                    self.settle(id, Err(format!("没有叫 {name} 的函数（或者这个页面不能调）")));
                    return;
                };
                match handler(&field("json"), frame) {
                    Pending::Ready(answer) => self.settle(id, answer),
                    Pending::Later(future) => {
                        let page = Rc::downgrade(self);
                        aureole::spawn_local(async move {
                            let answer = future.await;
                            if let Some(page) = page.upgrade() {
                                page.settle(id, answer);
                            }
                        });
                    }
                }
            }
            Some("evaluated") => {
                let id = message.get("id").and_then(|v| v.as_u64()).unwrap_or_default();
                let Some(responder) = self.evaluating.borrow_mut().remove(&id) else { return };
                let ok = message.get("ok").and_then(|v| v.as_bool()).unwrap_or(false);
                let text = field("text");
                responder.respond(if ok {
                    serde_json::from_str(&text).map_err(|e| WebError::Data(e.to_string()))
                } else {
                    Err(WebError::Script(ScriptError { message: text, url: "aureole://evaluate".into(), line: 0, column: 0 }))
                });
            }
            _ => {}
        }
    }

    /// 答复页面的调用
    fn settle(&self, id: i64, answer: Answer) {
        let (ok, text) = match answer {
            Ok(value) => (true, serde_json::to_string(&value).unwrap_or_else(|_| "null".into())),
            Err(message) => (false, message),
        };
        let _ = self.run(&format!("window.__aureole && window.__aureole.settle({id}, {ok}, {});", quote(&text)));
    }
}

impl Drop for Page {
    fn drop(&mut self) {
        PAGES.with(|pages| pages.borrow_mut().remove(&self.id));
        if self.created.get() {
            native::destroy(self.id);
        }
    }
}

/// 一个网页：地址、标题、加载状态是信号；在元素上显示（[`web_view`]）。可以复制，复制出来的是同一个网页。
/// 控制器和显示它的元素都放掉时网页关掉
#[derive(Clone)]
pub struct WebController {
    page: Rc<Page>,
}

impl WebController {
    /// 打开 `url` 的网页（显示它的元素第一次有位置时才真的建网页组件）
    pub fn new(url: impl Into<String>) -> Self {
        MAIN.get_or_init(aureole_core::main_thread_sender);
        // 原生覆盖层的编号统一发，和别的功能（相机画面）不撞
        let id = aureole_platform::overlay::next_id();
        let url = url.into();
        let page = Rc::new(Page {
            id,
            url: signal(url.clone()),
            title: signal(String::new()),
            loading: signal(false),
            can_go_back: signal(false),
            can_go_forward: signal(false),
            start: RefCell::new(url),
            background: Cell::new(0xffff_ffff),
            created: Cell::new(false),
            bridge: RefCell::new(BridgeState::default()),
            evaluating: RefCell::new(HashMap::new()),
            next_eval: Cell::new(1),
        });
        PAGES.with(|pages| pages.borrow_mut().insert(id, Rc::downgrade(&page)));
        Self { page }
    }

    /// 现在的地址
    pub fn url(&self) -> Signal<String> {
        self.page.url
    }

    /// 页面的标题
    pub fn title(&self) -> Signal<String> {
        self.page.title
    }

    /// 正在加载
    pub fn loading(&self) -> Signal<bool> {
        self.page.loading
    }

    /// 能后退
    pub fn can_go_back(&self) -> Signal<bool> {
        self.page.can_go_back
    }

    /// 能前进
    pub fn can_go_forward(&self) -> Signal<bool> {
        self.page.can_go_forward
    }

    /// 打开 `url`
    pub fn load(&self, url: impl Into<String>) {
        let url = url.into();
        if self.page.created.get() {
            native::load(self.page.id, &url);
        } else {
            *self.page.start.borrow_mut() = url.clone();
        }
        self.page.url.set_if_changed(url);
    }

    /// 重新加载
    pub fn reload(&self) {
        if self.page.created.get() {
            native::navigate(self.page.id, native::Navigate::Reload);
        }
    }

    /// 停止加载
    pub fn stop(&self) {
        if self.page.created.get() {
            native::navigate(self.page.id, native::Navigate::Stop);
        }
    }

    /// 后退
    pub fn back(&self) {
        if self.page.created.get() {
            native::navigate(self.page.id, native::Navigate::Back);
        }
    }

    /// 前进
    pub fn forward(&self) {
        if self.page.created.get() {
            native::navigate(self.page.id, native::Navigate::Forward);
        }
    }

    /// 页面的底色：页面自己没画底色的地方用它；透明（`Color::TRANSPARENT`）时透出元素后面框架画的东西。
    /// 要在网页组件建好以前设（第一次显示以前）
    pub fn set_background(&self, color: Color) {
        let [r, g, b, a] = color.0;
        self.page.background.set(u32::from_be_bytes([a, r, g, b]));
    }

    /// 页面和应用说话
    pub fn bridge(&self) -> Bridge {
        Bridge { page: self.page.clone() }
    }

    /// 在主框架里执行脚本，不要结果
    pub fn run_script(&self, script: &str) {
        let _ = self.page.run(script);
    }

    /// 在主框架里执行脚本，得到结果（转成 JSON 的值；是 Promise 时等它完成）
    pub fn evaluate(&self, script: &str) -> Reply<serde_json::Value> {
        if !self.page.created.get() {
            return Reply::ready(Err(WebError::NotOpen));
        }
        let id = self.page.next_eval.get();
        self.page.next_eval.set(id + 1);
        let (reply, responder) = reply();
        self.page.evaluating.borrow_mut().insert(id, responder);
        let script = format!(
            "(function () {{ const run = window.__aureole && window.__aureole.evaluate; if (!run) return; let value; try {{ value = (0, eval)({}); }} catch (error) {{ value = Promise.reject(error); }} run({id}, value); }})();",
            quote(script)
        );
        native::evaluate(self.page.id, &script);
        reply
    }
}

// ---- 元素 ----

struct MobileWebView {
    page: Rc<Page>,
}

impl ElementKind for MobileWebView {
    fn name(&self) -> &'static str {
        "web_view"
    }

    fn hooks(&self) -> KindHooks {
        KindHooks::PLACEMENT
    }

    fn measure(&mut self, _: &mut MeasureContext, known: [Option<f32>; 2], _: [AvailableSpace; 2]) -> [f32; 2] {
        [known[0].unwrap_or(DEFAULT_SIZE[0]), known[1].unwrap_or(DEFAULT_SIZE[1])]
    }

    /// 原生视图盖在上面，框架这边不画
    fn paint(&mut self, _cx: &mut PaintContext) {}

    fn placed(&mut self, placement: ElementPlacement) {
        if placement.visible.is_some() {
            self.page.ensure_created();
        }
        if self.page.created.get() {
            native::place(self.page.id, placement.frame, placement.visible);
        }
    }

    /// 网页不关，藏起来
    fn unmount(&mut self, _cx: &mut UnmountContext) {
        if self.page.created.get() {
            native::place(self.page.id, Rect { x: 0.0, y: 0.0, width: 0.0, height: 0.0 }, None);
        }
    }
}

/// 显示 `controller` 管着的网页的元素：手机上是盖在元素位置上的系统网页组件（见模块说明）
pub fn web_view(controller: &WebController) -> Element {
    Element::from_kind(MobileWebView { page: controller.page.clone() })
}
