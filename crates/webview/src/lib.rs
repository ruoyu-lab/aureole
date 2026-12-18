//! 网页视图（试验性）：内嵌 CEF 内核，网页离屏画进一张 GPU 纹理，框架把它当成普通元素合成。
//! 所以圆角裁剪、透明度、变换、动画对它都有效，框架的菜单、弹窗能盖在网页上面。
//!
//! ```no_run
//! use aureole_webview::{WebController, web_view};
//!
//! let page = WebController::new("https://example.com");
//! let view = web_view(&page).size(800, 600);
//! page.load("https://example.org");
//! ```
//!
//! 不用的时候不加载：第一个网页视图挂载时才加载内核、启动 CEF（几百毫秒），没用到网页视图的运行
//! 不占内存、不多开进程。CEF 在一个进程里只能启动一次，启动以后 GPU、网络进程留到应用退出。
//!
//! CEF 的界面线程：macOS、Linux 上就是框架的主线程（外部消息泵）；Windows 上是 CEF 自己开的线程，
//! 回调在那个线程上，要写信号的投递回主线程（主线程不替 CEF 跑消息泵，帧不被挤掉）。画好的帧交给框架的渲染线程
//! 复制（Windows 上在自己的复制队列上），和框架的一帧一起提交。
//!
//! Linux 上内核跟着会话接 Wayland 或 X11（`AUREOLE_WEBVIEW_OZONE` 可以指定），运行文件按 `libcef.so` 实际在哪找
//! （开发时在目标目录里，装好的包里在 `/usr/lib/<程序名>`）。
//!
//! Windows 上 CEF 的程序要带清单（声明支持 Windows 10/11、按显示器感知 DPI）：子进程程序在编译时嵌进去
//! （`build.rs`，`src/bin/aureole-webview.manifest`）；用到网页视图的应用自己的程序最好也嵌这一份（`cargo bundle` 打包时嵌）。
//!
//! 页面要应用出面的事（对话框、选文件、下载、权限申请、要去哪个地址、开新窗口、右键菜单、认证、证书错误）都是控制器上的钩子，
//! 不接时有默认的行为；页面的状态（标题、地址、图标、进度、出错、崩溃、历史记录……）是信号；页面用哪一套数据
//! （Cookie、缓存、语言、代理、请求拦截和响应、用户脚本）由配置（[`WebProfile`]）定。
//!
//! 页面和应用之间（[`Bridge`]）：页面 `aureole.postMessage`、`await aureole.invoke('名字', 参数)` 调应用登记的函数，
//! 应用发消息、事件给页面，值都是 JSON（`serde`），哪些框架、来源算数由应用定（[`BridgePolicy`]）；
//! 应用在任何框架里执行脚本、等它的结果（[`WebController::evaluate`]）。应用自己答复请求：自定义协议
//! （[`register_scheme`]，`app://` 总是有）、拦截器直接答复、加载现成的页面内容（[`WebController::load_html`]）。
//! 截图、存 PDF、DevTools 协议（[`Devtools`]）、透明的底色。都是原语：查找框、下载列表、全屏的样子由应用自己画。
//!
//! 等结果的操作都返回 [`Reply`]（`.await` 得到 `Result<T, WebError>`）。
//!
//! 打包：应用直接依赖这个 crate 时，`cargo bundle` 编子进程程序、带上 CEF：Windows 上运行文件（内核、资源、语言包）
//! 装在应用旁边；macOS 上内核框架和 5 个辅助程序的包装进 `.app` 的 `Contents/Frameworks`；Linux 上（.deb、AppImage）
//! 装在库的目录里，程序带 rpath。
//!
//! 沙箱：macOS 上默认开着（辅助程序启动时、加载内核之前进沙箱，应用不用改结构；`AUREOLE_WEBVIEW_NO_SANDBOX=1` 关掉）。
//! Windows 上默认子进程不在沙箱里，开沙箱时应用编成动态库（`[lib] crate-type = ["cdylib", "rlib"]`，库名和程序名不一样），
//! 主逻辑放进库里的一个函数，库里写 `aureole_webview::bootstrap_entry!(那个函数);`，`main.rs` 调同一个函数（开发时照常跑，不开沙箱）；
//! 由 CEF 带的 `bootstrap.exe` 改名成应用名来加载，主进程和子进程都是这一个程序（[`bootstrap_entry!`]、[`is_sandboxed`]）。
//! `cargo bundle` 在 `[package.metadata.bundle.webview] sandbox = true` 时这样拼。Linux 上有能用的就开：setuid 的
//! `chrome-sandbox`（.deb 装好时设上）或者用户命名空间；都用不了时不开，记一条警告。
//!
//! 模块的分工：
//!
//! | 模块 | 做什么 |
//! |---|---|
//! | `engine` | 按需启动 CEF、界面线程（消息泵或者 CEF 自己的线程）、子进程、Windows 上开沙箱的入口、macOS 的应用类、对齐显卡、退出时关掉 |
//! | `state` | 一个网页的共享状态：主线程上的一半（信号），和回调拿着、能跨线程的一半（大小、离屏绘制） |
//! | `client` | 一个网页的各种回调：加载状态、标题、地址、弹出窗口、导航过滤 |
//! | `ipc` | 浏览器进程和渲染进程之间的消息 |
//! | `renderer` | 渲染进程里：`window.aureole`、执行脚本、交消息；子进程程序的应用对象 |
//! | `bridge` | 页面和应用互相说话（浏览器进程这边）：消息、页面调应用的函数、事件 |
//! | `script` | 在框架里执行脚本、等结果 |
//! | `frames` | 页面里的框架、来源 |
//! | `devtools` | DevTools 协议：命令、事件；开发者工具的窗口 |
//! | `capture` | 截图 |
//! | `appearance` | 底色（透明） |
//! | `network` | 自定义协议、请求和响应的拦截、加载现成的内容 |
//! | `error` | 等结果的操作失败的原因 |
//! | `render` | 离屏绘制：CEF 画好的纹理复制进框架登记的外部纹理，弹出层（下拉框）盖在上面，通知元素重画；出帧的节奏 |
//! | `input` | 指针、滚轮、按键、输入法、光标、焦点转给 CEF；页面里的拖放、从外面拖进来 |
//! | `kind` | 元素种类：量大小、画外部纹理、大小变了告诉 CEF、挂上时网页回到前台、卸载时转到后台 |
//! | `lifecycle` | 网页的生命周期：前台、后台、冻结、丢弃、关掉 |
//! | `profile` | 配置（一套数据）：数据目录、隐身、语言、代理、User-Agent、用户脚本、清除数据 |
//! | `cookies` | 一套配置的 Cookie：读、写、删 |
//! | `reply` | 等结果的 future |
//! | `scripts` | 用户脚本：经 DevTools 协议注册，跟着页面走 |
//! | `dialogs` | 页面要应用出面的事：脚本的对话框、选文件、下载、权限申请（钩子和默认行为） |
//! | `accessibility` | 读屏：内核的无障碍树转成框架的虚拟子节点，辅助技术的点击转成页面里的点击 |
//! | `tools` | 网页全屏、缩放、页内查找、打印、存成 PDF |
//! | `popup` | 页面要开的新窗口：内核建好交给应用（`window.opener` 照样能用） |
//! | `menu` | 右键菜单（点到了什么交给应用）、编辑命令 |
//! | `status` | 网站图标、悬停的链接、加载进度和出错、提示文字、崩溃、历史记录、静音、控制台消息 |

mod bridge_js;
mod origin;
#[cfg(any(target_os = "ios", target_os = "android"))]
mod mobile;
#[cfg(any(target_os = "ios", target_os = "android"))]
pub use mobile::*;
#[cfg(not(any(target_os = "ios", target_os = "android")))]
mod accessibility;
#[cfg(not(any(target_os = "ios", target_os = "android")))]
mod appearance;
#[cfg(not(any(target_os = "ios", target_os = "android")))]
mod bridge;
#[cfg(not(any(target_os = "ios", target_os = "android")))]
mod capture;
#[cfg(not(any(target_os = "ios", target_os = "android")))]
mod client;
#[cfg(not(any(target_os = "ios", target_os = "android")))]
mod cookies;
#[cfg(not(any(target_os = "ios", target_os = "android")))]
mod devtools;
#[cfg(not(any(target_os = "ios", target_os = "android")))]
mod dialogs;
#[cfg(not(any(target_os = "ios", target_os = "android")))]
mod engine;
mod error;
#[cfg(not(any(target_os = "ios", target_os = "android")))]
mod frames;
#[cfg(not(any(target_os = "ios", target_os = "android")))]
mod input;
#[cfg(not(any(target_os = "ios", target_os = "android")))]
mod ipc;
#[cfg(not(any(target_os = "ios", target_os = "android")))]
mod kind;
#[cfg(not(any(target_os = "ios", target_os = "android")))]
mod lifecycle;
#[cfg(not(any(target_os = "ios", target_os = "android")))]
mod menu;
#[cfg(not(any(target_os = "ios", target_os = "android")))]
mod network;
#[cfg(not(any(target_os = "ios", target_os = "android")))]
mod popup;
#[cfg(not(any(target_os = "ios", target_os = "android")))]
mod profile;
#[cfg(not(any(target_os = "ios", target_os = "android")))]
mod render;
#[cfg(not(any(target_os = "ios", target_os = "android")))]
mod renderer;
mod reply;
#[cfg(not(any(target_os = "ios", target_os = "android")))]
mod script;
#[cfg(not(any(target_os = "ios", target_os = "android")))]
mod scripts;
#[cfg(not(any(target_os = "ios", target_os = "android")))]
mod state;
#[cfg(not(any(target_os = "ios", target_os = "android")))]
mod status;
#[cfg(not(any(target_os = "ios", target_os = "android")))]
mod tools;

#[cfg(not(any(target_os = "ios", target_os = "android")))]
pub use bridge::{Bridge, BridgePolicy, WebMessage};
#[cfg(not(any(target_os = "ios", target_os = "android")))]
pub use capture::{Capture, CaptureFormat, CaptureOptions};
#[cfg(not(any(target_os = "ios", target_os = "android")))]
pub use devtools::{Devtools, DevtoolsListener};
pub use error::{ScriptError, WebError};
#[cfg(not(any(target_os = "ios", target_os = "android")))]
pub use frames::{FrameId, WebFrame};
pub use origin::origin_of;
#[cfg(not(any(target_os = "ios", target_os = "android")))]
pub use network::{
    APP_SCHEME, Body, InterceptedRequest, InterceptedResponse, ResourceKind, SchemeResponder, WebRequest, WebResponse, mime_type_of, register_scheme,
    serve_directory,
};
#[cfg(not(any(target_os = "ios", target_os = "android")))]
pub use dialogs::{
    AuthRequest, CertificateError, Dialog, DialogKind, Download, DownloadRequest, DownloadState, FileChooser, FileChooserMode, Permission, PermissionRequest,
};
#[cfg(not(any(target_os = "ios", target_os = "android")))]
pub use menu::{ContextMenu, EditFlags, MediaKind};
#[cfg(not(any(target_os = "ios", target_os = "android")))]
pub use popup::{NewWindow, NewWindowKind};
#[cfg(target_os = "windows")]
#[cfg(not(any(target_os = "ios", target_os = "android")))]
pub use engine::run_bootstrapped;
#[cfg(not(any(target_os = "ios", target_os = "android")))]
pub use engine::{EngineError, is_sandboxed, run_helper};
#[cfg(not(any(target_os = "ios", target_os = "android")))]
pub use cookies::Cookie;
#[cfg(not(any(target_os = "ios", target_os = "android")))]
pub use lifecycle::Lifecycle;
#[cfg(not(any(target_os = "ios", target_os = "android")))]
pub use profile::{Proxy, ScriptTime, UserScript, WebProfile};
pub use reply::Reply;
#[cfg(not(any(target_os = "ios", target_os = "android")))]
pub use state::{Navigation, WebController};
#[cfg(not(any(target_os = "ios", target_os = "android")))]
pub use status::{ConsoleLevel, ConsoleMessage, Crash, CrashReason, History, HistoryEntry, LoadError};
#[cfg(not(any(target_os = "ios", target_os = "android")))]
pub use tools::{FindResult, HeaderFooter, PdfMargins, PdfOptions};

#[cfg(not(any(target_os = "ios", target_os = "android")))]
use aureole::Element;

/// Windows 上开沙箱时应用的入口：在应用编成的动态库（`[lib] crate-type = ["cdylib"]`）里写一行
/// `aureole_webview::bootstrap_entry!(app_main);`，导出改了名的 `bootstrap.exe` 要找的 `RunWinMain`（窗口程序）、
/// `RunConsoleMain`（控制台程序），里面经 `run_bootstrapped`（只在 Windows 上有）调 `app_main`（应用本来的入口：`App::new(..).run()` 的那个函数）。
/// 别的系统上什么都不生成。打包工具按 `[package.metadata.bundle.webview] sandbox = true` 拼出程序（见打包的说明）
#[macro_export]
macro_rules! bootstrap_entry {
    ($main:path) => {
        /// 改了名的 `bootstrap.exe` 加载动态库以后调的入口（窗口程序）
        ///
        /// # Safety
        ///
        /// 只由 `bootstrap.exe` 调，参数是它给的
        #[cfg(target_os = "windows")]
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn RunWinMain(
            _instance: *mut ::std::ffi::c_void,
            _command_line: *const u16,
            _show: i32,
            sandbox_info: *mut ::std::ffi::c_void,
            _version_info: *mut ::std::ffi::c_void,
        ) -> i32 {
            $crate::run_bootstrapped(sandbox_info, $main)
        }

        /// 改了名的 `bootstrapc.exe` 加载动态库以后调的入口（控制台程序）
        ///
        /// # Safety
        ///
        /// 只由 `bootstrapc.exe` 调，参数是它给的
        #[cfg(target_os = "windows")]
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn RunConsoleMain(
            _argc: i32,
            _argv: *mut *mut ::std::ffi::c_char,
            sandbox_info: *mut ::std::ffi::c_void,
            _version_info: *mut ::std::ffi::c_void,
        ) -> i32 {
            $crate::run_bootstrapped(sandbox_info, $main)
        }
    };
}

/// 显示 `controller` 管着的网页的元素。同一个控制器同时只挂在一个元素上；元素卸载时网页转到后台（不关），
/// 再挂上时接着显示（多标签：每个标签一个控制器，只挂当前的那个）。控制器和元素都放掉时网页关掉
#[cfg(not(any(target_os = "ios", target_os = "android")))]
pub fn web_view(controller: &WebController) -> Element {
    kind::element(controller)
}
