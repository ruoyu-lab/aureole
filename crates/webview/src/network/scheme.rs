//! 自定义协议：`<协议>://<主机>/<路径>` 的请求交给应用答复（[`register_scheme`]），不走网络。`app` 总是登记着
//! （[`APP_SCHEME`]，应用自带的页面用），应用还能登记自己的名字。
//!
//! 都按标准、安全的协议登记：有主机、相对地址能解析、和 `https` 一样算安全的来源（同源、跨域请求、`fetch` 都能用）。
//! 自定义协议要在每个进程里、内核启动之前登记：浏览器进程按这里的表登记，启动子进程时把应用登记的名字加在
//! 命令行上（[`CHILD_SWITCH`]），子进程程序照着登记（它不知道应用起的名字）。所以内核启动以后只能换已经登记的
//! 协议的处理函数，不能再加新的名字。
//!
//! 处理函数在内核的网络线程上调用，要能跨线程；答复可以晚点给（[`SchemeResponder`]，在任何线程上），
//! 没答复就放掉时是 404。处理函数可以在网页视图挂载前后任何时候设，后设的换掉先设的。

use std::os::raw::c_int;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, PoisonError, RwLock};

use cef::rc::Rc as _;
use cef::{
    Browser, CefString, Frame, ImplCommandLine, ImplSchemeHandlerFactory, ImplSchemeRegistrar, Request, ResourceHandler, SchemeHandlerFactory, SchemeRegistrar,
    WrapSchemeHandlerFactory, wrap_scheme_handler_factory,
};

use super::message::{WebRequest, WebResponse};
use super::serve::Slot;
use crate::WebError;

/// 应用自带的页面用的协议名，总是登记着
pub const APP_SCHEME: &str = "app";

/// 启动子进程时带上的应用登记的协议名（逗号隔开）
pub(crate) const CHILD_SWITCH: &str = "aureole-schemes";

/// 内核自己用的协议，不能拿来登记
const RESERVED: [&str; 14] = ["http", "https", "ws", "wss", "file", "ftp", "data", "about", "blob", "javascript", "chrome", "chrome-extension", "devtools", "filesystem"];

type Handler = dyn Fn(WebRequest, SchemeResponder) + Send + Sync;

struct Scheme {
    name: String,
    handler: Option<Arc<Handler>>,
}

static SCHEMES: RwLock<Vec<Scheme>> = RwLock::new(Vec::new());

/// 答复自定义协议的一个请求（[`register_scheme`]）：现在答、晚点答（在别的线程上）都行，只算第一次。
/// 没答复就放掉时是 404
pub struct SchemeResponder {
    slot: Option<Slot>,
}

impl SchemeResponder {
    /// 答复
    pub fn send(mut self, response: WebResponse) {
        if let Some(slot) = self.slot.take() {
            slot.fill(response);
        }
    }
}

impl Drop for SchemeResponder {
    fn drop(&mut self) {
        if let Some(slot) = self.slot.take() {
            slot.fill(WebResponse::not_found());
        }
    }
}

/// 协议名能不能登记：小写字母开头，只有小写字母、数字、`+`、`-`、`.`，不是内核自己用的
fn valid(name: &str) -> bool {
    name.starts_with(|c: char| c.is_ascii_lowercase())
        && name.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '+' | '-' | '.'))
        && !RESERVED.contains(&name)
}

/// `name://` 的请求交给 `handler` 答复（在内核的网络线程上调用）。`app` 总是登记着，设的是它的处理函数；
/// 别的名字要在第一个网页视图挂载（内核启动）之前登记，之后只能换已经登记的协议的处理函数。
/// 名字不能用（[`APP_SCHEME`] 以外内核自己用的、写法不对的）或者内核已经启动时是 [`WebError::Refused`]
pub fn register_scheme(name: &str, handler: impl Fn(WebRequest, SchemeResponder) + Send + Sync + 'static) -> Result<(), WebError> {
    let name = name.to_ascii_lowercase();
    if !valid(&name) {
        return Err(WebError::Refused(format!("{name} 不能当协议名")));
    }
    let mut schemes = SCHEMES.write().unwrap_or_else(PoisonError::into_inner);
    let handler: Arc<Handler> = Arc::new(handler);
    if let Some(scheme) = schemes.iter_mut().find(|s| s.name == name) {
        scheme.handler = Some(handler);
        return Ok(());
    }
    if name != APP_SCHEME && crate::engine::is_started() {
        return Err(WebError::Refused(format!("内核已经启动，不能再登记新的协议 {name}")));
    }
    schemes.push(Scheme { name, handler: Some(handler) });
    Ok(())
}

/// `scheme://<任意主机>/<路径>` 是目录 `root` 下的文件：以 `/` 结尾、没有路径时是那个目录的 `index.html`；
/// 路径里的 `..` 出不了这个目录。文件边读边给、能按范围给（视频拖进度条）
pub fn serve_directory(scheme: &str, root: impl Into<PathBuf>) -> Result<(), WebError> {
    let root = root.into();
    register_scheme(scheme, move |request, responder| {
        let response = file_in(&root, &request.path()).and_then(WebResponse::file).unwrap_or_else(WebResponse::not_found);
        responder.send(response);
    })
}

/// 目录 `root` 下 `path`（以 `/` 开头）对应的文件；跳出目录的（`..`、绝对路径、盘符）是 `None`
fn file_in(root: &Path, path: &str) -> Option<PathBuf> {
    let mut file = root.to_path_buf();
    for component in Path::new(path.trim_start_matches('/')).components() {
        match component {
            Component::Normal(part) => file.push(part),
            Component::CurDir => {}
            _ => return None,
        }
    }
    if path.is_empty() || path.ends_with('/') {
        file.push("index.html");
    }
    Some(file)
}

/// `name` 是登记过的协议（`app` 总是）
pub(crate) fn is_registered(name: &str) -> bool {
    name == APP_SCHEME || SCHEMES.read().unwrap_or_else(PoisonError::into_inner).iter().any(|s| s.name == name)
}

/// 所有要登记的协议名：`app` 和应用登记的
fn names() -> Vec<String> {
    let schemes = SCHEMES.read().unwrap_or_else(PoisonError::into_inner);
    let mut names = vec![APP_SCHEME.to_owned()];
    names.extend(schemes.iter().map(|s| s.name.clone()).filter(|n| n != APP_SCHEME));
    names
}

/// 启动子进程时加在命令行上的：应用登记的协议名（没有时 `None`）
pub(crate) fn child_switch_value() -> Option<String> {
    let names: Vec<String> = names().into_iter().filter(|n| n != APP_SCHEME).collect();
    (!names.is_empty()).then(|| names.join(","))
}

/// 标准（有主机、相对地址能解析）、安全（和 https 一样算安全的来源）、能跨域请求、能 fetch
const OPTIONS: c_int = 1 | 8 | 16 | 64;

fn register_names(registrar: Option<&mut SchemeRegistrar>, names: &[String]) {
    let Some(registrar) = registrar else { return };
    for name in names {
        registrar.add_custom_scheme(Some(&CefString::from(name.as_str())), OPTIONS);
    }
}

/// 浏览器进程启动时登记（内核的应用对象的 `on_register_custom_schemes`）
pub(crate) fn register_in_browser(registrar: Option<&mut SchemeRegistrar>) {
    register_names(registrar, &names());
}

/// 子进程里登记：`app` 和命令行上带来的
pub(crate) fn register_in_child(registrar: Option<&mut SchemeRegistrar>) {
    let mut names = vec![APP_SCHEME.to_owned()];
    if let Some(command_line) = cef::command_line_get_global() {
        let value = CefString::from(&command_line.switch_value(Some(&CefString::from(CHILD_SWITCH)))).to_string();
        names.extend(value.split(',').map(str::trim).filter(|n| valid(n) && *n != APP_SCHEME).map(str::to_owned));
    }
    register_names(registrar, &names);
}

/// 浏览器进程里（内核启动以后）：登记过的协议的请求交给应用
pub(crate) fn install() {
    for name in names() {
        let mut factory = Factory::new(name.clone());
        if cef::register_scheme_handler_factory(Some(&CefString::from(name.as_str())), None, Some(&mut factory)) != 1 {
            tracing::warn!("登记不了 {name}:// 的处理");
        }
    }
}

/// 给另建的一套数据（请求上下文）也登记：全局登记的只管全局的那一套
pub(crate) fn install_for(context: &cef::RequestContext) {
    for name in names() {
        let mut factory = Factory::new(name.clone());
        if cef::ImplRequestContext::register_scheme_handler_factory(context, Some(&CefString::from(name.as_str())), None, Some(&mut factory)) != 1 {
            tracing::warn!("给另一套数据登记不了 {name}:// 的处理");
        }
    }
}

/// 协议 `name` 的一个请求交给应用：答复的地方留给它
fn serve(name: &str, request: WebRequest) -> Slot {
    let handler = SCHEMES.read().unwrap_or_else(PoisonError::into_inner).iter().find(|s| s.name == name).and_then(|s| s.handler.clone());
    let slot = Slot::pending();
    let responder = SchemeResponder { slot: Some(slot.clone()) };
    match handler {
        Some(handler) => {
            let url = request.url.clone();
            if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| handler(request, responder))).is_err() {
                tracing::error!(%url, "{name}:// 的处理函数 panic 了");
            }
        }
        None => drop(responder),
    }
    slot
}

wrap_scheme_handler_factory! {
    struct Factory {
        name: String,
    }

    impl SchemeHandlerFactory {
        fn create(&self, _browser: Option<&mut Browser>, _frame: Option<&mut Frame>, _scheme_name: Option<&CefString>, request: Option<&mut Request>) -> Option<ResourceHandler> {
            let request = WebRequest::of(request?);
            Some(serve(&self.name, request).handler())
        }
    }
}
