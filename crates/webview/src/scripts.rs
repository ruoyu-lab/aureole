//! 用户脚本（[`crate::UserScript`]）：在浏览器进程这边经 DevTools 协议注册（`Page.addScriptToEvaluateOnNewDocument`）。
//!
//! 注册跟着页面走：跳到别的网站、换了渲染进程也照样在每个新文档开始时跑（不能放在渲染进程里记：跨站跳转换进程时，
//! 新进程只拿得到建页面时的那一份）。内核给每段注册的脚本一个编号（命令的结果，经 DevTools 消息的观察者交回来），
//! 改了、删了的按编号撤掉再注册。
//!
//! 页面刚建好时注册：建页面时已经有脚本的，先加载空页面（`about:blank`），注册的结果都回来了再加载要去的地址
//! （命令是异步的，发出去就加载的话主框架的文档会先建好），第一个文档也赶得上；结果一直不来时最多等 [`READY_TIMEOUT`]；
//! 内核替页面开的新窗口一建好就在加载，注册时让脚本在已经有的文档里也跑一次。
//!
//! 只在主框架里跑的脚本外面包一层判断；文档解析完时跑的包在一个函数里，等 `DOMContentLoaded`。
//! 和页面同一个渲染进程的框架都跑得到，不同进程的（跨站的 iframe）跑不到。

use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use cef::{CefString, ImplBrowser};
use serde_json::json;

use crate::profile::{ScriptTime, UserScript};
use crate::state::Shared;

/// 注册过的一段脚本
pub(crate) struct Registered {
    script: UserScript,
    /// 注册的编号（等结果用）
    ticket: u64,
    /// 内核给的编号（结果回来以前没有）
    identifier: Option<String>,
    /// 结果回来以前就不要了：回来时撤掉
    dropped: bool,
}

static NEXT_TICKET: AtomicU64 = AtomicU64::new(1);

/// 先建成空页面的，最多等注册的结果这么久就加载
const READY_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(1);

/// 页面要的用户脚本：配置的，加上页面自己的（同名时用页面的）
pub(crate) fn wanted(shared: &Shared) -> Vec<UserScript> {
    crate::profile::scripts_for(shared.page.profile(), &shared.page.scripts())
}

/// 包好的源码：只在主框架里跑的加判断，文档解析完时跑的等 `DOMContentLoaded`
fn wrapped(script: &UserScript) -> String {
    let source = match script.time() {
        ScriptTime::DocumentStart => script.source().to_owned(),
        ScriptTime::DocumentEnd => format!(
            "(function () {{ const run = () => {{\n{}\n}}; if (document.readyState === 'loading') document.addEventListener('DOMContentLoaded', run, {{ once: true }}); else run(); }})();",
            script.source()
        ),
    };
    if script.is_all_frames() { source } else { format!("if (window === window.top) {{\n{source}\n}}") }
}

/// 页面建好了（`engine::created`，DevTools 的观察者已经装好）：注册脚本。`immediately` 时让脚本在已经有的文档里也跑一次
/// （内核替页面开的新窗口：一建好就在加载）
pub(crate) fn attach(shared: &Rc<Shared>, immediately: bool) {
    shared.scripts_registered.borrow_mut().clear();
    sync_with(shared, immediately);
    if shared.initial_load.borrow().is_some() {
        load_when_ready(shared);
        // 结果一直不来时也加载
        let page = Arc::downgrade(&shared.page);
        aureole::after(READY_TIMEOUT, move || {
            if let Some(page) = page.upgrade() {
                page.on_main(|shared| {
                    if let Some(url) = shared.initial_load.borrow_mut().take() {
                        tracing::debug!("等不到用户脚本注册的结果，照样加载");
                        load(shared, &url);
                    }
                });
            }
        });
    }
}

/// 先建成空页面的：注册的结果都回来了就加载要去的地址
fn load_when_ready(shared: &Shared) {
    let ready = shared.scripts_registered.borrow().iter().all(|r| r.identifier.is_some() || r.dropped);
    if !ready {
        return;
    }
    let url = shared.initial_load.borrow_mut().take();
    if let Some(url) = url {
        load(shared, &url);
    }
}

fn load(shared: &Shared, url: &str) {
    let frame = shared.browser.borrow().as_ref().and_then(ImplBrowser::main_frame);
    if let Some(frame) = frame {
        cef::ImplFrame::load_url(&frame, Some(&CefString::from(url)));
    }
}

/// 用户脚本改了（主线程上）：撤掉不要的、注册新的
pub(crate) fn sync(shared: &Rc<Shared>) {
    sync_with(shared, false);
}

fn sync_with(shared: &Rc<Shared>, immediately: bool) {
    if shared.browser.borrow().is_none() {
        return;
    }
    let wanted = wanted(shared);
    let mut removals = Vec::new();
    let mut additions = Vec::new();
    {
        let mut registered = shared.scripts_registered.borrow_mut();
        // 不要了的、改了的撤掉（结果还没回来的，回来时撤）
        for entry in registered.iter_mut().filter(|r| !r.dropped && !wanted.contains(&r.script)) {
            entry.dropped = true;
            if let Some(identifier) = &entry.identifier {
                removals.push(identifier.clone());
            }
        }
        registered.retain(|r| !(r.dropped && r.identifier.is_some()));
        for script in wanted {
            if registered.iter().any(|r| !r.dropped && r.script == script) {
                continue;
            }
            let ticket = NEXT_TICKET.fetch_add(1, Ordering::Relaxed);
            additions.push((ticket, wrapped(&script)));
            registered.push(Registered { script, ticket, identifier: None, dropped: false });
        }
    }
    // 发命令放在借用外面：网页没打开时结果马上回来
    for identifier in removals {
        crate::devtools::command(shared, "Page.removeScriptToEvaluateOnNewDocument", json!({ "identifier": identifier }));
    }
    for (ticket, source) in additions {
        crate::devtools::call(shared, "Page.addScriptToEvaluateOnNewDocument", json!({ "source": source, "runImmediately": immediately }), move |shared, result| {
            let identifier = match result {
                Ok(value) => value.get("identifier").and_then(serde_json::Value::as_str).map(str::to_owned),
                Err(error) => {
                    tracing::debug!("{error}");
                    None
                }
            };
            registered(shared, ticket, identifier);
        });
    }
}

/// 注册命令的结果回来了（主线程上）：记下内核给的编号；已经不要了的撤掉
fn registered(shared: &Rc<Shared>, ticket: u64, identifier: Option<String>) {
    let mut registered = shared.scripts_registered.borrow_mut();
    let Some(index) = registered.iter().position(|r| r.ticket == ticket) else { return };
    let Some(identifier) = identifier else {
        tracing::warn!(name = registered[index].script.name(), "内核没收下用户脚本");
        registered.remove(index);
        drop(registered);
        load_when_ready(shared);
        return;
    };
    if registered[index].dropped {
        registered.remove(index);
        drop(registered);
        crate::devtools::command(shared, "Page.removeScriptToEvaluateOnNewDocument", json!({ "identifier": identifier }));
    } else {
        registered[index].identifier = Some(identifier);
        drop(registered);
    }
    load_when_ready(shared);
}
