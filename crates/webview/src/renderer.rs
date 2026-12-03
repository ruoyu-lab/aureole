//! 渲染进程里（子进程程序）：每个框架的脚本环境建好时（页面自己的脚本还没跑）建好 `window.aureole` 和一份
//! 页面碰不到的内部函数，接应用发来的消息（[`crate::ipc::Message`]）：执行脚本、交消息和事件、答复页面的调用。
//!
//! 页面里的 `window.aureole`：
//!
//! ```text
//! aureole.postMessage(值)                    // 发给应用（值转成 JSON）
//! await aureole.invoke('名字', 参数)          // 调应用登记的函数，得到它的返回值；应用那边出错时 Promise 被拒绝
//! aureole.onmessage = (event) => event.data    // 应用发来的消息
//! aureole.addEventListener('message', fn)      // 同上
//! aureole.addEventListener('名字', fn)         // 应用发来的这个名字的事件（event.type、event.data）
//! ```
//!
//! 每个框架里都有 `window.aureole`；哪些框架、哪些来源发的算数由应用定（浏览器进程里查，见 `bridge`），
//! 应用发给页面的也带着允许的来源，这里按框架此刻的来源再查一遍再交。
//!
//! 内部函数在页面的脚本跑之前取好要用的内置对象（`JSON`、`Promise` 的方法），页面之后改了它们也不受影响；
//! 内部函数本身只有这里拿着，不放在页面能找到的地方。执行脚本用内核直接编译（不经页面的 `eval`，页面的
//! 内容安全策略不拦它）。
//!
//! 子进程程序的应用对象（[`helper_app`]）同时登记自定义协议：要在每个进程里、启动之前登记，名字从命令行来
//! （浏览器进程启动子进程时加上，见 `network::scheme`）。

use std::cell::RefCell;
use std::os::raw::c_int;

use cef::rc::Rc as _;
use cef::sys::cef_process_id_t;
use cef::{
    App, Browser, CefString, Frame, ImplApp, ImplFrame, ImplRenderProcessHandler, ImplV8Context, ImplV8Exception, ImplV8Handler, ImplV8Value,
    ProcessId, ProcessMessage, RenderProcessHandler, SchemeRegistrar, V8Context, V8Handler, V8Value, WrapApp, WrapRenderProcessHandler, WrapV8Handler,
    wrap_app, wrap_render_process_handler, wrap_v8_handler,
};

use crate::ipc::{Message, Outcome};

/// 建 `window.aureole` 和内部函数的脚本：参数是三个发送函数，返回内部函数
const BRIDGE: &str = r#"(function (post, invoke, finished) {
  'use strict';
  const stringify = JSON.stringify, parse = JSON.parse;
  const resolve = Promise.resolve.bind(Promise);
  const then = Function.prototype.call.bind(Promise.prototype.then);
  const PromiseType = Promise, ErrorType = Error, freeze = Object.freeze, create = Object.create;
  const later = typeof setTimeout === 'function' ? setTimeout : (f) => f();
  const encode = (value) => {
    const text = stringify(value === undefined ? null : value);
    return text === undefined ? 'null' : text;
  };
  const describe = (error) => {
    if (error !== null && typeof error === 'object' && typeof error.message === 'string') {
      return typeof error.name === 'string' && error.name !== 'Error' ? error.name + ': ' + error.message : error.message;
    }
    try { return String(error); } catch (_) { return 'error'; }
  };
  const messageListeners = [];
  const eventListeners = create(null);
  const pending = create(null);
  let next = 1;
  const listenersOf = (type, make) => {
    if (type === 'message') return messageListeners;
    if (!eventListeners[type] && make) eventListeners[type] = [];
    return eventListeners[type];
  };
  const dispatch = (list, event) => {
    const copy = list.slice();
    for (let i = 0; i < copy.length; i++) {
      try { copy[i].call(bridge, event); } catch (error) { later(() => { throw error; }); }
    }
  };
  const bridge = {
    onmessage: null,
    postMessage(value) { post(encode(value)); },
    invoke(name, arg) {
      return new PromiseType((ok, fail) => {
        const id = next++;
        pending[id] = [ok, fail];
        try { invoke(id, String(name), encode(arg)); } catch (error) { delete pending[id]; fail(error); }
      });
    },
    addEventListener(type, listener) {
      if (typeof listener !== 'function') return;
      const list = listenersOf(String(type), true);
      if (list.indexOf(listener) < 0) list.push(listener);
    },
    removeEventListener(type, listener) {
      const list = listenersOf(String(type), false);
      const index = list ? list.indexOf(listener) : -1;
      if (index >= 0) list.splice(index, 1);
    },
  };
  Object.defineProperty(window, 'aureole', { value: bridge, enumerable: false, configurable: false, writable: false });
  return {
    deliver(type, json) {
      const event = freeze({ type: type || 'message', data: parse(json) });
      if (!type) {
        if (typeof bridge.onmessage === 'function') {
          try { bridge.onmessage(event); } catch (error) { later(() => { throw error; }); }
        }
        dispatch(messageListeners, event);
      } else if (eventListeners[type]) {
        dispatch(eventListeners[type], event);
      }
    },
    settle(id, ok, text) {
      const entry = pending[id];
      if (!entry) return;
      delete pending[id];
      if (ok) entry[0](parse(text)); else entry[1](new ErrorType(text));
    },
    evaluate(id, value) {
      then(resolve(value), (result) => {
        let text;
        try { text = encode(result); } catch (error) { finished(id, false, describe(error)); return; }
        finished(id, true, text);
      }, (error) => finished(id, false, describe(error)));
    },
  };
})"#;

/// 执行的脚本的地址（出错时报出来的）
const EVALUATE_URL: &str = "aureole://evaluate";

/// 一个框架的脚本环境和它的内部函数
struct Context {
    context: V8Context,
    deliver: V8Value,
    settle: V8Value,
    evaluate: V8Value,
    /// 还没出结果的脚本的编号：环境放掉时告诉应用等不到了
    evaluating: Vec<i32>,
}

thread_local! {
    /// 这个渲染进程里所有框架的脚本环境（渲染进程的主线程上）
    static CONTEXTS: RefCell<Vec<Context>> = const { RefCell::new(Vec::new()) };
}

/// 子进程程序的应用对象：登记自定义协议；渲染进程里给每个框架建 `window.aureole`、接应用发来的消息
pub(crate) fn helper_app() -> App {
    HelperApp::new(Renderer::new())
}

wrap_app! {
    struct HelperApp {
        renderer: RenderProcessHandler,
    }

    impl App {
        fn on_register_custom_schemes(&self, registrar: Option<&mut SchemeRegistrar>) {
            crate::network::scheme::register_in_child(registrar);
        }

        fn render_process_handler(&self) -> Option<RenderProcessHandler> {
            Some(self.renderer.clone())
        }
    }
}

wrap_render_process_handler! {
    struct Renderer;

    impl RenderProcessHandler {
        fn on_context_created(&self, _browser: Option<&mut Browser>, frame: Option<&mut Frame>, context: Option<&mut V8Context>) {
            let (Some(frame), Some(context)) = (frame, context) else { return };
            created(frame, context);
        }

        fn on_context_released(&self, _browser: Option<&mut Browser>, _frame: Option<&mut Frame>, context: Option<&mut V8Context>) {
            if let Some(context) = context {
                released(context);
            }
        }

        fn on_process_message_received(
            &self,
            _browser: Option<&mut Browser>,
            frame: Option<&mut Frame>,
            _source_process: ProcessId,
            message: Option<&mut ProcessMessage>,
        ) -> c_int {
            let (Some(frame), Some(message)) = (frame, message) else { return 0 };
            let Some(message) = Message::from_cef(message) else { return 0 };
            received(frame, message);
            1
        }
    }
}

/// 框架的脚本环境建好了：建 `window.aureole`，留下内部函数
fn created(_frame: &Frame, context: &mut V8Context) {
    let natives = [Native::Post, Native::Invoke, Native::Finished].map(|native| {
        let name = CefString::from(native.name());
        cef::v8_value_create_function(Some(&name), Some(&mut Sender::new(native)))
    });
    let mut factory = None;
    let mut exception = None;
    let source = CefString::from("aureole://bridge");
    if context.eval(Some(&CefString::from(BRIDGE)), Some(&source), 1, Some(&mut factory), Some(&mut exception)) == 0 {
        let message = exception.map(|e| CefString::from(&e.message()).to_string()).unwrap_or_default();
        eprintln!("aureole：建不了 window.aureole：{message}");
        return;
    }
    let Some(internals) = factory.and_then(|factory| factory.execute_function_with_context(Some(context), None, Some(&natives))) else { return };
    let function = |name: &str| internals.value_bykey(Some(&CefString::from(name)));
    let (Some(deliver), Some(settle), Some(evaluate)) = (function("deliver"), function("settle"), function("evaluate")) else { return };
    let entry = Context { context: context.clone(), deliver, settle, evaluate, evaluating: Vec::new() };
    CONTEXTS.with_borrow_mut(|contexts| {
        contexts.retain(|c| c.context.is_valid() != 0);
        contexts.push(entry);
    });
}

/// 框架的脚本环境要放掉了（换文档、关掉）：还没出结果的脚本告诉应用等不到了
fn released(context: &mut V8Context) {
    let gone = CONTEXTS.with_borrow_mut(|contexts| {
        let index = contexts.iter().position(|c| same(&c.context, context))?;
        Some(contexts.remove(index))
    });
    let Some(gone) = gone else { return };
    if let Some(frame) = gone.context.frame() {
        for id in gone.evaluating {
            send(&frame, &Message::Finished { id, outcome: Outcome::Gone });
        }
    }
}

fn same(a: &V8Context, b: &V8Context) -> bool {
    a.is_same(Some(&mut b.clone())) != 0
}

/// 应用发来的消息
fn received(frame: &Frame, message: Message) {
    match message {
        Message::Evaluate { id, script } => evaluate(frame, id, &script),
        Message::Deliver { event, json, origins } => {
            let origin = crate::frames::origin_of(&CefString::from(&frame.url()).to_string());
            if origins.is_empty() || origins.contains(&origin) {
                call(frame, |c| &c.deliver, |_| [string(&event), string(&json)].to_vec());
            }
        }
        Message::Settle { id, ok, text } => {
            call(frame, |c| &c.settle, |_| [cef::v8_value_create_int(id), cef::v8_value_create_bool(c_int::from(ok)), string(&text)].to_vec());
        }
        // 应用那边的消息，不会发到渲染进程
        Message::Post { .. } | Message::Invoke { .. } | Message::Finished { .. } => {}
    }
}

/// 在框架此刻的脚本环境里调内部函数 `pick`；参数由 `args` 给（在环境里面建）
fn call(frame: &Frame, pick: impl Fn(&Context) -> &V8Value, args: impl FnOnce(&V8Context) -> Vec<Option<V8Value>>) -> bool {
    let Some(mut context) = frame.v8_context() else { return false };
    let function = CONTEXTS.with_borrow(|contexts| contexts.iter().find(|c| same(&c.context, &context)).map(|c| pick(c).clone()));
    let Some(function) = function else { return false };
    if context.enter() == 0 {
        return false;
    }
    let args = args(&context);
    function.execute_function_with_context(Some(&mut context), None, Some(&args));
    context.exit();
    true
}

/// 执行脚本：内核直接编译执行；要结果的（`id` 不是 0）交给内部函数等它（是 Promise 的等它兑现）、转成 JSON 再回
fn evaluate(frame: &Frame, id: i32, script: &str) {
    let Some(context) = frame.v8_context() else {
        if id != 0 {
            send(frame, &Message::Finished { id, outcome: Outcome::Gone });
        }
        return;
    };
    let mut value = None;
    let mut exception = None;
    let source = CefString::from(EVALUATE_URL);
    let ok = context.eval(Some(&CefString::from(script)), Some(&source), 1, Some(&mut value), Some(&mut exception)) != 0;
    if id == 0 {
        return;
    }
    if !ok {
        let error = match exception {
            Some(e) => crate::ScriptError {
                message: CefString::from(&e.message()).to_string(),
                url: CefString::from(&e.script_resource_name()).to_string(),
                line: e.line_number().max(0) as u32,
                column: e.start_column().max(0) as u32 + 1,
            },
            None => crate::ScriptError { message: "脚本执行失败".into(), ..Default::default() },
        };
        send(frame, &Message::Finished { id, outcome: Outcome::Error(error) });
        return;
    }
    let value = value.or_else(cef::v8_value_create_null);
    let tracked = CONTEXTS.with_borrow_mut(|contexts| match contexts.iter_mut().find(|c| same(&c.context, &context)) {
        Some(entry) => {
            entry.evaluating.push(id);
            true
        }
        None => false,
    });
    if !tracked || !call(frame, |c| &c.evaluate, |_| vec![cef::v8_value_create_int(id), value]) {
        send(frame, &Message::Finished { id, outcome: Outcome::Gone });
    }
}

fn string(text: &str) -> Option<V8Value> {
    cef::v8_value_create_string(Some(&CefString::from(text)))
}

/// 发给浏览器进程（这个框架的）
fn send(frame: &Frame, message: &Message) {
    if let Some(mut message) = message.to_cef() {
        frame.send_process_message(ProcessId::from(cef_process_id_t::PID_BROWSER), Some(&mut message));
    }
}

/// 发送函数是哪一个
#[derive(Clone, Copy)]
enum Native {
    /// `post(json)`
    Post,
    /// `invoke(id, name, json)`
    Invoke,
    /// `finished(id, ok, text)`
    Finished,
}

impl Native {
    fn name(self) -> &'static str {
        match self {
            Self::Post => "post",
            Self::Invoke => "invoke",
            Self::Finished => "finished",
        }
    }
}

wrap_v8_handler! {
    struct Sender {
        native: Native,
    }

    impl V8Handler {
        fn execute(
            &self,
            _name: Option<&CefString>,
            _object: Option<&mut V8Value>,
            arguments: Option<&[Option<V8Value>]>,
            _retval: Option<&mut Option<V8Value>>,
            exception: Option<&mut CefString>,
        ) -> c_int {
            let args = arguments.unwrap_or_default();
            let arg = |index: usize| args.get(index).and_then(Option::as_ref);
            let text = |index: usize| arg(index).filter(|v| v.is_string() != 0).map(|v| CefString::from(&v.string_value()).to_string());
            let int = |index: usize| arg(index).filter(|v| v.is_int() != 0 || v.is_uint() != 0 || v.is_double() != 0).map(|v| v.int_value());
            let message = match self.native {
                Native::Post => text(0).map(|json| Message::Post { json }),
                Native::Invoke => match (int(0), text(1), text(2)) {
                    (Some(id), Some(name), Some(json)) => Some(Message::Invoke { id, name, json }),
                    _ => None,
                },
                Native::Finished => match (int(0), arg(1).map(|v| v.bool_value() != 0), text(2)) {
                    (Some(id), Some(true), Some(json)) => Some(Message::Finished { id, outcome: Outcome::Value(json) }),
                    (Some(id), Some(false), Some(message)) => {
                        Some(Message::Finished { id, outcome: Outcome::Error(crate::ScriptError { message, ..Default::default() }) })
                    }
                    _ => None,
                },
            };
            let Some(message) = message else {
                if let Some(exception) = exception {
                    *exception = CefString::from("aureole：参数不对");
                }
                return 1;
            };
            let Some(context) = cef::v8_context_get_current_context() else { return 1 };
            if let Message::Finished { id, .. } = &message {
                CONTEXTS.with_borrow_mut(|contexts| {
                    if let Some(entry) = contexts.iter_mut().find(|c| same(&c.context, &context)) {
                        entry.evaluating.retain(|pending| pending != id);
                    }
                });
            }
            if let Some(frame) = context.frame() {
                send(&frame, &message);
            }
            1
        }
    }
}
