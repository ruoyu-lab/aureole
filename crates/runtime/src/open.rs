//! 打开网址和文件、单实例：见 [`crate::App::on_open`]、[`crate::App::single_instance`]。
//!
//! 所有来源走同一个队列：命令行参数（启动时）、macOS 的打开事件（启动时和运行中）、单实例里后启动的进程转来的
//! （后台线程）、以前的运行发的通知被点了（Windows 的激活器，系统的线程）。主窗口建好之前到的先排着，
//! 建好后在主线程按顺序交给处理器；之后到的唤醒事件循环，下一轮交出去。

use std::cell::{Cell, RefCell};
use std::ffi::OsString;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use aureole_core::MainThreadSender;
use platform::single_instance::{InstanceRole, Listening, Message};
use platform::{NotificationActivation, NotificationResponse};
use platform::open::Opened;

use crate::window;

/// 应用被要求打开的网址和文件，交给 [`crate::App::on_open`]
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct OpenRequest {
    /// 网址，比如自定义协议的 `myapp://note/42`（原样，没有解码）
    pub urls: Vec<String>,
    /// 文件和文件夹，绝对路径
    pub files: Vec<PathBuf>,
    /// 别的应用分享过来的文字（[`OpenSource::Share`]）；分享的是一个网址时它也在 [`OpenRequest::urls`] 里
    pub text: Option<String>,
    /// 从哪里来
    pub source: OpenSource,
}

impl OpenRequest {
    /// 从 `source` 来、还是空的请求，再用 [`urls`](Self::urls)、[`files`](Self::files)、[`text`](Self::text) 放进去（测试里模拟时用）
    pub fn new(source: OpenSource) -> Self {
        Self { urls: Vec::new(), files: Vec::new(), text: None, source }
    }

    /// 网址
    pub fn urls(mut self, urls: impl IntoIterator<Item = impl Into<String>>) -> Self {
        self.urls = urls.into_iter().map(Into::into).collect();
        self
    }

    /// 文件和文件夹
    pub fn files(mut self, files: impl IntoIterator<Item = impl Into<PathBuf>>) -> Self {
        self.files = files.into_iter().map(Into::into).collect();
        self
    }

    /// 分享过来的文字
    pub fn text(mut self, text: impl Into<String>) -> Self {
        self.text = Some(text.into());
        self
    }

    /// 没有网址、文件和文字
    pub fn is_empty(&self) -> bool {
        self.urls.is_empty() && self.files.is_empty() && self.text.is_none()
    }
}

/// 打开请求从哪里来
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub enum OpenSource {
    /// 启动这个进程时：命令行参数，或者系统为了打开它们而启动了应用（macOS 打包后的启动事件）
    #[default]
    Launch,
    /// 运行中由系统交来：在访达里打开文档、点了自定义协议的链接（macOS 打包后）。
    /// Windows、Linux 上这时系统会再启动一个进程，开了单实例时转过来，是 [`OpenSource::SecondInstance`]
    System,
    /// 开了单实例（[`crate::App::single_instance`]）时再次启动转来的，带着那次的命令行参数（不含程序名）。
    /// 交给处理器之前，框架已经把最近用过的窗口带到了最前面
    SecondInstance(Vec<String>),
    /// 用户点了这个应用以前（上一次运行时）发的通知（[`crate::Notification`]），那次的处理器已经不在了。
    /// 网址和文件是空的；交给处理器之前，框架已经把最近用过的窗口带到了最前面。
    ///
    /// Windows、iOS、Android 上有。Windows 上应用没在运行时系统为此启动它（命令行带着 `-ToastActivated` 和 `-Embedding`，
    /// 框架不当成网址或文件；自己解析参数的应用要放过这两个），这次点击在主窗口建好之后交来；
    /// 还在运行时（应用重启过）直接交来。要 Aureole 的安装程序（或者照 `cargo bundle --emit windows-reg` 自己登记）装过
    Notification {
        /// 发通知时 [`crate::Notification::data`] 给的
        data: String,
        /// 点了第几个动作按钮（从 0 数，和 [`crate::Notification::action`] 加的顺序一样）；点的是通知本身时是 `None`
        action: Option<usize>,
    },
    /// 别的应用分享过来的（系统的分享面板里选了这个应用）：文字在 [`OpenRequest::text`]，分享的文件已经拷进应用自己的
    /// 临时目录（[`OpenRequest::files`]），网址在 [`OpenRequest::urls`]。交给处理器之前，框架已经把最近用过的窗口带到了最前面。
    ///
    /// iOS、Android 上有，应用要在打包设置里声明收哪些（`share-target`）；桌面上别的应用经"打开方式"交来文件，是别的来源
    Share,
}

impl OpenSource {
    /// 交给处理器之前先把最近用过的窗口带到前面：再次启动、点了以前的通知，用户想看到这个应用
    fn brings_window_forward(&self) -> bool {
        matches!(self, OpenSource::SecondInstance(_) | OpenSource::Notification { .. } | OpenSource::Share)
    }
}

/// 别的应用分享过来的：文字是一个网址时也放进网址里
#[cfg_attr(not(any(target_os = "ios", target_os = "android")), allow(dead_code))]
pub(crate) fn shared_request(text: Option<String>, files: Vec<PathBuf>) -> OpenRequest {
    let text = text.filter(|text| !text.trim().is_empty());
    let urls: Vec<String> = text.iter().map(|text| text.trim()).filter(|text| platform::open::is_url(text) && !text.contains(char::is_whitespace)).map(str::to_owned).collect();
    let mut request = OpenRequest::new(OpenSource::Share).urls(urls).files(files);
    request.text = text;
    request
}

/// 以前的运行发的通知被点了：换成打开请求。不认识的回答（以后的平台加的）不要
pub(crate) fn notification_request(activation: NotificationActivation) -> Option<OpenRequest> {
    let action = match activation.response {
        NotificationResponse::Click => None,
        NotificationResponse::Action(action) => Some(action),
        _ => return None,
    };
    Some(OpenRequest::new(OpenSource::Notification { data: activation.data, action }))
}

/// 单实例的设置，见 [`crate::App::single_instance`]。`true` 是 [`SingleInstance::Auto`]，字符串是 [`SingleInstance::Id`]
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum SingleInstance {
    /// 不限制（默认）
    #[default]
    Off,
    /// 标识自动取：可执行文件名。打包成 .app 后可执行文件还是这个名字，所以打包的和 `cargo run` 的互相认得
    Auto,
    /// 指定标识：同一个用户、同一个标识的进程只运行一个
    Id(String),
}

impl From<bool> for SingleInstance {
    fn from(on: bool) -> Self {
        if on { SingleInstance::Auto } else { SingleInstance::Off }
    }
}

impl From<&str> for SingleInstance {
    fn from(id: &str) -> Self {
        SingleInstance::Id(id.to_owned())
    }
}

impl From<String> for SingleInstance {
    fn from(id: String) -> Self {
        SingleInstance::Id(id)
    }
}

/// 打开请求的处理器
pub(crate) type Handler = Rc<dyn Fn(&OpenRequest)>;

/// 还没交出去的打开请求。主窗口建好（`ready`）之前只排队
#[derive(Default)]
pub(crate) struct Queue {
    pending: Vec<OpenRequest>,
    ready: bool,
    /// 事件循环开始后：到了新请求，投递到主线程交出去
    sender: Option<MainThreadSender>,
}

impl Queue {
    pub(crate) const fn new() -> Self {
        Self { pending: Vec::new(), ready: false, sender: None }
    }

    /// 排进队列，返回投递用的句柄（排队时不投递：投递要拿收件箱的锁）。
    /// 空的请求只有再次启动转来的、点了以前的通知的才留着（要把窗口带到前面）
    pub(crate) fn push(&mut self, request: OpenRequest) -> Option<MainThreadSender> {
        if request.is_empty() && !request.source.brings_window_forward() {
            return None;
        }
        self.pending.push(request);
        self.sender.clone()
    }

    /// 主窗口建好之后才交出排着的请求，按到达的顺序
    pub(crate) fn take(&mut self) -> Vec<OpenRequest> {
        if self.ready { std::mem::take(&mut self.pending) } else { Vec::new() }
    }

    pub(crate) fn set_ready(&mut self) {
        self.ready = true;
    }

    pub(crate) fn is_ready(&self) -> bool {
        self.ready
    }

    pub(crate) fn set_sender(&mut self, sender: MainThreadSender) {
        self.sender = Some(sender);
    }
}

/// 全进程一个：后台线程（单实例的通道）也往里放
static QUEUE: Mutex<Queue> = Mutex::new(Queue::new());

fn queue<R>(f: impl FnOnce(&mut Queue) -> R) -> R {
    f(&mut QUEUE.lock().unwrap_or_else(PoisonError::into_inner))
}

thread_local! {
    static HANDLERS: RefCell<Vec<Handler>> = const { RefCell::new(Vec::new()) };
    /// 有处理器或开了单实例：要接收打开请求
    static ENABLED: Cell<bool> = const { Cell::new(false) };
}

/// 排进队列；事件循环已经在跑时投递到主线程交出去
pub(crate) fn push(request: OpenRequest) {
    if let Some(sender) = queue(|q| q.push(request)) {
        sender.send(dispatch);
    }
}

/// 事件循环创建之前调用：登记处理器；开了单实例时决定这个进程的角色——已经有实例在运行时，
/// 把这次要打开的东西转给它，然后退出进程（不返回）；把命令行参数里的网址和文件排进队列。
/// 返回第一个实例的监听，要一直留着（释放时停止监听、放开锁）
pub(crate) fn startup(single: &SingleInstance, handlers: Vec<Handler>) -> Option<Listening> {
    let wanted = !handlers.is_empty() || *single != SingleInstance::Off;
    HANDLERS.with(|h| *h.borrow_mut() = handlers);
    ENABLED.with(|e| e.set(wanted));
    if !wanted {
        return None;
    }
    let listening = if cfg!(any(target_os = "ios", target_os = "android")) {
        if *single != SingleInstance::Off {
            tracing::debug!("手机上由系统保证单实例，忽略 App::single_instance 设置");
        }
        None
    } else {
        instance_id(single).and_then(|id| single_instance(&id))
    };
    let launch = Opened::from_command_line();
    push(OpenRequest::new(OpenSource::Launch).urls(launch.urls).files(launch.files));
    listening
}

/// 事件循环创建之后在主线程调用：以后到的请求投递到主线程交出去；macOS 上开始接收系统的打开事件。
/// 没有处理器、没开单实例时也投递：点了以前的通知要把窗口带到前面
pub(crate) fn attach() {
    let sender = aureole_core::main_thread_sender();
    queue(|q| q.set_sender(sender));
    if !ENABLED.with(Cell::get) {
        return;
    }
    crate::system::backend().single_instance().listen_open_events(Box::new(|opened: Opened| {
        // 主窗口建好之前到的是启动时的事件（为了打开它们而启动了应用）
        let source = if queue(|q| q.is_ready()) { OpenSource::System } else { OpenSource::Launch };
        push(OpenRequest::new(source).urls(opened.urls).files(opened.files));
    }));
}

/// 主窗口建好了：交出启动时排着的请求，之后到的随到随交
pub(crate) fn set_ready() {
    queue(Queue::set_ready);
    dispatch();
}

/// 在主线程把就绪的请求交给处理器（在批量更新里）；再次启动转来的、点了以前的通知的先把最近用过的窗口带到最前面
pub(crate) fn dispatch() {
    let requests = queue(Queue::take);
    if requests.is_empty() {
        return;
    }
    let handlers = HANDLERS.with(|h| h.borrow().clone());
    for request in requests {
        if request.source.brings_window_forward()
            && let Some(window) = window::front_window()
        {
            window.focus();
        }
        reactive::batch(|| {
            for handler in &handlers {
                handler(&request);
            }
        });
    }
}

fn instance_id(single: &SingleInstance) -> Option<String> {
    match single {
        SingleInstance::Off => None,
        SingleInstance::Id(id) => Some(id.clone()),
        SingleInstance::Auto => {
            let exe = std::env::current_exe().ok()?;
            Some(exe.file_stem()?.to_string_lossy().into_owned())
        }
    }
}

/// 拿到锁就当第一个实例、开始接收；否则把这次的参数转给第一个实例，然后退出
fn single_instance(id: &str) -> Option<Listening> {
    // 开发工具重新编译后重启：新进程起来时旧的可能还没退出，等它放开锁，不要转发
    #[cfg(feature = "devtools")]
    let restarted = crate::restart::restarted();
    #[cfg(not(feature = "devtools"))]
    let restarted = false;
    let mut message = None;
    // macOS 打包后收过系统的启动事件，应用已经启动完了，不能再跑事件循环：转发不成只好退出
    let give_up = |message: &Option<Message>, why: &str| {
        if message.is_some() && crate::system::backend().single_instance().delivers_open_events() {
            tracing::error!("单实例：{why}；请再打开一次");
            std::process::exit(1);
        }
        tracing::warn!("单实例：{why}，照常启动");
    };
    for _ in 0..2 {
        match crate::system::backend().single_instance().acquire(id, restarted) {
            Ok(InstanceRole::Primary(primary)) => {
                if message.is_some() {
                    give_up(&message, "转发失败，正在运行的实例已经退出");
                }
                return Some(primary.listen(|message| push(request_from(message))));
            }
            Ok(InstanceRole::Secondary(secondary)) => {
                let message = message.get_or_insert_with(launch_message);
                match secondary.send(message) {
                    Ok(()) => {
                        tracing::info!("单实例：已经有实例在运行，把参数转给它，这个进程退出");
                        std::process::exit(0);
                    }
                    Err(e) => tracing::warn!("单实例：转给正在运行的实例失败（{e}），再试一次"),
                }
            }
            Err(e) => {
                give_up(&message, &e.to_string());
                return None;
            }
        }
    }
    give_up(&message, "转发失败");
    None
}

/// 后启动的实例要转发的：命令行参数，和里面的网址、文件；macOS 打包后再收下系统的启动事件
fn launch_message() -> Message {
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    let mut opened = Opened::from_command_line();
    let instance = crate::system::backend().single_instance();
    if instance.delivers_open_events() {
        opened.extend(instance.collect_launch_events(Duration::from_millis(500)));
    }
    Message { args, urls: opened.urls, files: opened.files }
}

fn request_from(message: Message) -> OpenRequest {
    let args = message.args.iter().map(|a| a.to_string_lossy().into_owned()).collect();
    OpenRequest::new(OpenSource::SecondInstance(args)).urls(message.urls).files(message.files)
}
