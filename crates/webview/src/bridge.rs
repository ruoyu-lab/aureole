//! 页面和应用互相说话（浏览器进程这边，[`Bridge`]）：页面发来的消息、页面调应用登记的函数、应用发给页面的消息和事件。
//! 页面那边的 `window.aureole` 见 `renderer`。
//!
//! 来的都带着是哪个框架发的（[`WebFrame`]：地址、来源、是不是主框架），这些是浏览器进程在收到时按内核的框架读的，
//! 页面改不了。哪些框架、哪些来源算数由 [`BridgePolicy`] 定：默认只有主框架、什么来源都算；不算的消息丢掉，
//! 调用被拒绝。应用发给页面的也只交给算数的框架（渲染进程按框架此刻的来源再查一遍：页面刚跳到别的网站时不会收到）。
//!
//! 值是 JSON：应用这边用 `serde` 转（[`WebMessage::json`]、登记函数时的参数和返回值），页面那边是普通的值。

use std::collections::HashMap;
use std::fmt::Display;
use std::future::Future;
use std::pin::Pin;
use std::rc::Rc;
use std::sync::Arc;

use cef::sys::cef_process_id_t;
use cef::{ImplFrame, ProcessId};
use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::frames::{FrameId, WebFrame};
use crate::ipc::Message;
use crate::state::{Page, Shared};
use crate::{WebController, WebError};

/// 哪些框架发来的消息、调用算数，应用发的交给哪些框架（[`Bridge::set_policy`]）
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BridgePolicy {
    /// 嵌进来的框架（`<iframe>`）也算；默认只有主框架
    pub subframes: bool,
    /// 只有这些来源（[`crate::origin_of`] 那样写：`https://example.com`、`app://local`）算；空的是什么来源都算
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
    /// 发来的值
    pub fn data(&self) -> &serde_json::Value {
        &self.data
    }

    /// 发来的值转成 `T`
    pub fn json<T: DeserializeOwned>(&self) -> Result<T, WebError> {
        Ok(T::deserialize(&self.data)?)
    }

    /// 是哪个框架发的
    pub fn frame(&self) -> &WebFrame {
        &self.frame
    }

    /// 发消息的框架的来源
    pub fn origin(&self) -> &str {
        &self.frame.origin
    }
}

/// 登记的函数算出来的结果：返回值的 JSON，或者错误的说明
type Settled = Result<String, String>;

/// 登记的函数：收到参数的 JSON 和调用的框架
type Handler = Rc<dyn Fn(&str, WebFrame) -> Pending>;

/// 登记的函数马上算完的，或者要等的
enum Pending {
    Ready(Settled),
    Later(Pin<Box<dyn Future<Output = Settled>>>),
}

/// 一个网页这边的状态（在 `Shared` 里，主线程上）
#[derive(Default)]
pub(crate) struct BridgeState {
    policy: BridgePolicy,
    message: Option<Rc<dyn Fn(WebMessage)>>,
    handlers: HashMap<String, Handler>,
}

/// 页面和应用互相说话（[`WebController::bridge`]）。克隆出来的是同一个网页的
#[derive(Clone)]
pub struct Bridge {
    pub(crate) shared: Rc<Shared>,
}

impl WebController {
    /// 页面和应用互相说话：收页面的消息、登记页面能调的函数、发消息和事件给页面
    pub fn bridge(&self) -> Bridge {
        Bridge { shared: self.shared.clone() }
    }
}

impl Bridge {
    /// 哪些框架发来的算数、应用发的交给哪些框架
    pub fn policy(&self) -> BridgePolicy {
        self.shared.bridge.borrow().policy.clone()
    }

    /// 换掉 [`Bridge::policy`]：之后收到的、发出的都按新的
    pub fn set_policy(&self, policy: BridgePolicy) {
        self.shared.bridge.borrow_mut().policy = policy;
    }

    /// 页面发来消息（`aureole.postMessage(值)`）时交给 `handler`（主线程上）。只交 [`Bridge::policy`] 算数的框架发的
    pub fn on_message(&self, handler: impl Fn(WebMessage) + 'static) {
        self.shared.bridge.borrow_mut().message = Some(Rc::new(handler));
    }

    /// 登记页面能调的函数 `name`：页面里 `await aureole.invoke(name, 参数)` 得到 `function` 的返回值，
    /// `function` 返回错误时 Promise 被拒绝（`Error` 的 `message` 是错误的文字）。参数转不成 `A` 时也被拒绝。
    /// 在主线程上调用，同名的换掉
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
        self.shared.bridge.borrow_mut().handlers.insert(name.to_owned(), handler);
    }

    /// 同 [`Bridge::handle`]，函数要等（读文件、请求网络）：返回的 future 在主线程上执行（`spawn_local`），完成时答复页面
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
        self.shared.bridge.borrow_mut().handlers.insert(name.to_owned(), handler);
    }

    /// 撤掉登记的函数 `name`：之后页面调它被拒绝
    pub fn remove_handler(&self, name: &str) {
        self.shared.bridge.borrow_mut().handlers.remove(name);
    }

    /// 发消息给主框架：页面里 `aureole.onmessage`、`addEventListener('message', ..)` 收到 `event.data`（`value` 转成的值）。
    /// 主框架不算数（[`Bridge::policy`]）、网页没打开时是 [`WebError::NotOpen`]
    pub fn post(&self, value: &impl Serialize) -> Result<(), WebError> {
        self.deliver(None, String::new(), value)
    }

    /// 同 [`Bridge::post`]，发给编号是 `frame` 的框架
    pub fn post_to(&self, frame: &FrameId, value: &impl Serialize) -> Result<(), WebError> {
        self.deliver(Some(frame), String::new(), value)
    }

    /// 发名字是 `event` 的事件给主框架：页面里 `aureole.addEventListener(event, fn)` 收到，`event.data` 是 `value` 转成的值
    pub fn emit(&self, event: &str, value: &impl Serialize) -> Result<(), WebError> {
        self.deliver(None, event.to_owned(), value)
    }

    /// 同 [`Bridge::emit`]，发给编号是 `frame` 的框架
    pub fn emit_to(&self, frame: &FrameId, event: &str, value: &impl Serialize) -> Result<(), WebError> {
        self.deliver(Some(frame), event.to_owned(), value)
    }

    fn deliver(&self, frame: Option<&FrameId>, event: String, value: &impl Serialize) -> Result<(), WebError> {
        if event == "message" {
            return Err(WebError::Refused("事件名 message 留给消息用（Bridge::post）".into()));
        }
        let json = serde_json::to_string(value)?;
        let target = crate::frames::find(&self.shared, frame).ok_or(WebError::NotOpen)?;
        let policy = self.policy();
        if !policy.allows(&WebFrame::of(&target)) {
            return Err(WebError::Refused("这个框架不算数（Bridge::policy）".into()));
        }
        send(&target, &Message::Deliver { event, json, origins: policy.origins });
        Ok(())
    }
}

/// 函数的结果转成答复页面的
fn settled<R: Serialize, E: Display>(result: Result<R, E>) -> Settled {
    match result {
        Ok(value) => serde_json::to_string(&value).map_err(|error| format!("返回值转不成 JSON：{error}")),
        Err(error) => Err(error.to_string()),
    }
}

/// 发给框架所在的渲染进程
pub(crate) fn send(frame: &cef::Frame, message: &Message) {
    if let Some(mut message) = message.to_cef() {
        frame.send_process_message(ProcessId::from(cef_process_id_t::PID_RENDERER), Some(&mut message));
    }
}

/// 浏览器进程收到渲染进程的消息（客户端的回调，内核的界面线程上）：是这里的消息时返回真
pub(crate) fn received(page: &Arc<Page>, frame: Option<&mut cef::Frame>, message: Option<&mut cef::ProcessMessage>) -> bool {
    let (Some(frame), Some(message)) = (frame, message) else { return false };
    let Some(message) = Message::from_cef(message) else { return false };
    // 框架是谁、在哪个来源，在这里按内核的框架读（页面改不了）
    let source = WebFrame::of(frame);
    match message {
        Message::Post { json } => page.on_main(move |shared| posted(shared, source, &json)),
        Message::Invoke { id, name, json } => page.on_main(move |shared| invoked(shared, source, id, &name, &json)),
        Message::Finished { id, outcome } => page.on_main(move |shared| crate::script::finished(shared, id, outcome)),
        // 发给渲染进程的，不会回到这里
        Message::Settle { .. } | Message::Deliver { .. } | Message::Evaluate { .. } => {}
    }
    true
}

/// 页面发来的消息（主线程上）
fn posted(shared: &Shared, frame: WebFrame, json: &str) {
    let (policy, handler) = {
        let state = shared.bridge.borrow();
        (state.policy.clone(), state.message.clone())
    };
    if !policy.allows(&frame) {
        tracing::debug!(origin = %frame.origin, main = frame.main, "页面发来的消息不算数，丢掉");
        return;
    }
    let Some(handler) = handler else { return };
    match serde_json::from_str(json) {
        Ok(data) => handler(WebMessage { data, frame }),
        Err(error) => tracing::warn!("页面发来的消息不是 JSON：{error}"),
    }
}

/// 页面调应用的函数（主线程上）：不算数、没有这个函数时拒绝；算完了答复调用的那个框架
fn invoked(shared: &Rc<Shared>, frame: WebFrame, id: i32, name: &str, json: &str) {
    let (allowed, handler) = {
        let state = shared.bridge.borrow();
        (state.policy.allows(&frame), state.handlers.get(name).cloned())
    };
    let target = frame.id.clone();
    let pending = match (allowed, handler) {
        (false, _) => Pending::Ready(Err(format!("{} 不能调应用的函数", frame.origin))),
        (true, None) => Pending::Ready(Err(format!("应用没有登记 {name}"))),
        (true, Some(handler)) => handler(json, frame),
    };
    match pending {
        Pending::Ready(result) => settle(shared, &target, id, result),
        Pending::Later(future) => {
            let shared = Rc::downgrade(shared);
            aureole_core::spawn_local(async move {
                let result = future.await;
                if let Some(shared) = shared.upgrade() {
                    settle(&shared, &target, id, result);
                }
            });
        }
    }
}

/// 答复页面的调用：框架已经没了时丢掉
fn settle(shared: &Shared, frame: &FrameId, id: i32, result: Settled) {
    let Some(frame) = crate::frames::find(shared, Some(frame)) else { return };
    let (ok, text) = match result {
        Ok(json) => (true, json),
        Err(error) => (false, error),
    };
    send(&frame, &Message::Settle { id, ok, text });
}
