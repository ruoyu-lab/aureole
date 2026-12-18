//! 系统集成：文件对话框、用默认应用打开网址和文件、系统外观和强调色、减少动态效果、系统通知。
//!
//! - macOS：AppKit（NSOpenPanel、NSSavePanel、NSWorkspace）和 UserNotifications。
//! - Windows：COM 的 IFileOpenDialog / IFileSaveDialog（在自己的线程里）、WinRT 的通知（toast）、
//!   ShellExecuteW / SHOpenFolderAndSelectItems、注册表里的外观和强调色。
//! - Linux：D-Bus 上的 XDG 门户（文件对话框、外观设置）、`org.freedesktop.Notifications`、
//!   `org.freedesktop.FileManager1`；门户不可用时文件对话框退回到 zenity / kdialog，打开文件用 `xdg-open`。
//!
//! 不调用系统的纯逻辑（过滤器、网址编码、通知的 XML、读回来的值怎么解释）在 `portable` 里，各平台都能测试。

use std::path::PathBuf;

#[doc(hidden)]
pub mod portable;
#[cfg(any(target_os = "macos", target_os = "ios"))]
pub(crate) mod apple_notifications;
#[cfg(target_os = "linux")]
pub(crate) mod linux;
#[cfg(target_os = "linux")]
pub(crate) mod x11;
#[cfg(target_os = "windows")]
pub(crate) mod windows;

/// 这个平台的实现，由 [`crate::NativeBackend`] 调用
#[cfg(target_os = "macos")]
pub(crate) use macos as imp;
#[cfg(target_os = "ios")]
pub(crate) use crate::ios::system_imp as imp;
#[cfg(target_os = "android")]
pub(crate) use crate::android::system_imp as imp;
#[cfg(target_os = "linux")]
pub(crate) use linux as imp;
#[cfg(target_os = "windows")]
pub(crate) use windows as imp;
#[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux", target_os = "ios", target_os = "android")))]
pub(crate) use fallback as imp;

/// 声明进程的应用标识（Windows 的 AppUserModelID），用打包时的包标识符（安装程序建的开始菜单快捷方式上写的就是它）。
/// 要在建第一个窗口之前调用：任务栏按它分组，系统通知按它显示，不管应用是怎么启动的（快捷方式、双击文档、协议链接、命令行）。
/// 通知还要这个标识在系统里登记过（开始菜单里有带它的快捷方式，或者注册表里有 `Software\Classes\AppUserModelId\<标识>`），
/// 没登记过时（`cargo run`）照旧不发、把内容记在日志里。标识不能有空格、最长 128 个字符；写得不对、系统不收时返回 `false`。
/// 别的平台按包的信息认应用，什么都不做，返回 `false`
pub fn set_app_user_model_id(id: &str) -> bool {
    #[cfg(target_os = "windows")]
    return windows::set_app_user_model_id(id);
    #[cfg(not(target_os = "windows"))]
    {
        let _ = id;
        false
    }
}

/// 打包时写进可执行文件的包标识符（Windows：`cargo bundle` 把 `identifier` 写成一个资源，见 `aureole-bundle`）。
/// 运行时在建第一个窗口之前用它声明应用标识（[`set_app_user_model_id`]）。没打包（`cargo run`）、别的平台是 `None`
pub fn embedded_app_id() -> Option<String> {
    #[cfg(target_os = "windows")]
    return windows::embedded_app_id();
    #[cfg(not(target_os = "windows"))]
    None
}

/// 本地的日期和时间：年、月、日、时、分、秒。系统问不到时是 `None`
pub fn local_time() -> Option<[i32; 6]> {
    #[cfg(unix)]
    {
        // SAFETY: 传空指针时只返回结果，不写内存
        let now = unsafe { libc::time(std::ptr::null_mut()) };
        // SAFETY: tm 是纯数据（整数和指针），全零是有效的值，下面由 localtime_r 填好
        let mut parts: libc::tm = unsafe { std::mem::zeroed() };
        // SAFETY: 两个指针都指向这里的局部变量；带 _r 的版本写进自己的缓冲区，别的线程同时调用也没事
        let filled = unsafe { libc::localtime_r(&now, &mut parts) };
        if filled.is_null() {
            return None;
        }
        Some([parts.tm_year + 1900, parts.tm_mon + 1, parts.tm_mday, parts.tm_hour, parts.tm_min, parts.tm_sec])
    }
    #[cfg(windows)]
    {
        // SAFETY: SYSTEMTIME 全是整数，全零是有效的值，下面由 GetLocalTime 填好
        let mut parts: windows_sys::Win32::Foundation::SYSTEMTIME = unsafe { std::mem::zeroed() };
        // SAFETY: 指针指向这里的局部变量
        unsafe { windows_sys::Win32::System::SystemInformation::GetLocalTime(&mut parts) };
        Some([parts.wYear as i32, parts.wMonth as i32, parts.wDay as i32, parts.wHour as i32, parts.wMinute as i32, parts.wSecond as i32])
    }
    #[cfg(not(any(unix, windows)))]
    {
        None
    }
}

/// 文件对话框的种类
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DialogKind {
    /// 选一个（或多个）已有的文件
    OpenFile,
    /// 选一个文件夹
    OpenDirectory,
    /// 选保存的位置和文件名
    Save,
}

/// 一组文件类型：给人看的名字和扩展名（不带点）
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileFilter {
    /// 给人看的名字，例如 `"图片"`
    pub name: String,
    /// 扩展名，不带点，例如 `["png", "jpg"]`
    pub extensions: Vec<String>,
}

/// 文件对话框的设置
#[derive(Clone, Debug)]
pub struct DialogOptions {
    /// 对话框的种类
    pub kind: DialogKind,
    /// 打开时能否多选
    pub multiple: bool,
    /// 标题；不给时 Windows、Linux 按种类和界面语言用默认的（例如"打开文件"、"保存"），macOS 用面板自带的
    pub title: Option<String>,
    /// 一开始显示的文件夹
    pub directory: Option<PathBuf>,
    /// 保存时默认的文件名
    pub file_name: Option<String>,
    /// 允许的文件类型，空表示不限。macOS 的面板不分组，所有组的扩展名合在一起；
    /// Windows、Linux 的对话框按组显示，多于一组时最前面加一组"所有支持的文件"
    pub filters: Vec<FileFilter>,
}

impl DialogOptions {
    /// 这一种对话框的默认设置：单选、默认标题、不指定文件夹和文件名、不限文件类型
    pub fn new(kind: DialogKind) -> Self {
        Self { kind, multiple: false, title: None, directory: None, file_name: None, filters: Vec::new() }
    }
}

/// 对话框完成时的回调：用户选好的路径，取消时是空列表。Windows、Linux 上在对话框自己的线程里调用
pub type DialogDone = Box<dyn FnOnce(Vec<PathBuf>) + Send>;

/// 系统设置变了时调用（在后台线程里）
pub type SettingsChanged = Box<dyn Fn() + Send + Sync>;

/// 用户界面是不是中文：系统自带文字（对话框默认标题、"所有支持的文件"）按它写
#[cfg(any(target_os = "windows", target_os = "linux"))]
fn chinese() -> bool {
    crate::PlatformBackend::environment(crate::native()).preferred_language().is_some_and(|l| l.starts_with("zh"))
}

#[cfg(target_os = "macos")]
pub(crate) mod macos {
    use std::cell::RefCell;
    use std::path::Path;
    use std::ptr::NonNull;
    use std::sync::{Arc, Mutex};

    use block2::RcBlock;
    use objc2::rc::Retained;
    use objc2::runtime::ProtocolObject;
    use objc2::MainThreadMarker;
    use objc2_app_kit::{
        NSColor, NSColorSpace, NSModalResponse, NSModalResponseOK, NSOpenPanel, NSSavePanel, NSSystemColorsDidChangeNotification, NSView, NSWindow,
        NSWorkspace, NSWorkspaceAccessibilityDisplayOptionsDidChangeNotification,
    };
    use objc2_foundation::{
        NSArray, NSDistributedNotificationCenter, NSNotification, NSNotificationCenter, NSObjectProtocol, NSString, NSURL, NSUserDefaults, ns_string,
    };
    use objc2_uniform_type_identifiers::UTType;
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};

    use super::{DialogDone, DialogKind, DialogOptions, SettingsChanged, apple_notifications};
    use crate::{NotificationRequest, OnNotificationResponse, PlatformError};

    thread_local! {
        /// 开着的文件对话框，[`cancel_file_dialogs`] 关掉
        static OPEN: RefCell<Vec<Retained<NSSavePanel>>> = const { RefCell::new(Vec::new()) };
    }

    /// 弹出文件对话框，马上返回；用户选好或取消后在主线程调用 `done`（取消时是空列表）。
    /// 有 `parent` 时作为它的表单（sheet）弹出，否则是独立的面板。不在主线程时直接以空列表调用 `done`
    pub fn file_dialog(options: DialogOptions, parent: Option<&dyn HasWindowHandle>, done: DialogDone) {
        let Some(mtm) = MainThreadMarker::new() else {
            tracing::warn!("文件对话框只能在主线程打开");
            return done(Vec::new());
        };
        let open = (options.kind != DialogKind::Save).then(|| {
            let panel = NSOpenPanel::openPanel(mtm);
            panel.setCanChooseFiles(options.kind == DialogKind::OpenFile);
            panel.setCanChooseDirectories(options.kind == DialogKind::OpenDirectory);
            panel.setAllowsMultipleSelection(options.multiple);
            panel
        });
        let panel: Retained<NSSavePanel> = match &open {
            Some(open) => Retained::into_super(open.clone()),
            None => NSSavePanel::savePanel(mtm),
        };
        if let Some(title) = &options.title {
            let title = NSString::from_str(title);
            panel.setTitle(Some(&title));
            // 新版 macOS 的面板不显示标题栏，提示文字显示在面板顶部
            panel.setMessage(Some(&title));
        }
        if let Some(directory) = options.directory.as_deref().and_then(|dir| NSURL::from_directory_path(std::path::absolute(dir).ok()?)) {
            panel.setDirectoryURL(Some(&directory));
        }
        if let Some(name) = &options.file_name {
            panel.setNameFieldStringValue(&NSString::from_str(name));
        }
        if options.kind != DialogKind::OpenDirectory {
            let types: Vec<Retained<UTType>> = options
                .filters
                .iter()
                .flat_map(|f| &f.extensions)
                .filter_map(|ext| UTType::typeWithFilenameExtension(&NSString::from_str(ext.trim_start_matches('.'))))
                .collect();
            if !types.is_empty() {
                panel.setAllowedContentTypes(&NSArray::from_retained_slice(&types));
            }
        }
        panel.setCanCreateDirectories(true);

        let done = RefCell::new(Some(done));
        let this = panel.clone();
        // 面板持有这个块直到完成，块里持有面板：完成后一起释放
        let handler = RcBlock::new(move |response: NSModalResponse| {
            let Some(done) = done.borrow_mut().take() else { return };
            OPEN.with(|o| o.borrow_mut().retain(|p| !std::ptr::eq(&**p, &*this)));
            let paths = if response != NSModalResponseOK {
                Vec::new()
            } else if let Some(open) = &open {
                open.URLs().to_vec().iter().filter_map(|url| url.to_file_path()).collect()
            } else {
                this.URL().and_then(|url| url.to_file_path()).into_iter().collect()
            };
            done(paths);
        });
        OPEN.with(|o| o.borrow_mut().push(panel.clone()));
        match parent.and_then(ns_window) {
            Some(window) => panel.beginSheetModalForWindow_completionHandler(&window, &handler),
            None => panel.beginWithCompletionHandler(&handler),
        }
    }

    pub(crate) fn ns_window(window: &dyn HasWindowHandle) -> Option<Retained<NSWindow>> {
        let RawWindowHandle::AppKit(handle) = window.window_handle().ok()?.as_raw() else {
            return None;
        };
        // SAFETY: raw-window-handle 保证窗口存活期间 ns_view 指向有效的 NSView
        let view: &NSView = unsafe { handle.ns_view.cast().as_ref() };
        view.window()
    }

    /// 像用户点"取消"一样关掉所有开着的文件对话框，返回关掉了几个。测试用
    #[doc(hidden)]
    pub fn cancel_file_dialogs() -> usize {
        // 先拷出来：取消时完成回调会同步执行，回调里要改这个列表
        let panels = OPEN.with(|o| o.borrow().clone());
        for panel in &panels {
            // SAFETY: cancel: 的 sender 可以是空
            unsafe { panel.cancel(None) };
        }
        panels.len()
    }

    /// 用系统默认的应用打开网址
    pub fn open_url(url: &str) -> bool {
        let Some(url) = NSURL::URLWithString(&NSString::from_str(url)) else { return false };
        NSWorkspace::sharedWorkspace().openURL(&url)
    }

    /// 用默认应用打开文件或文件夹；不存在时返回 `false`
    pub fn open_path(path: &Path) -> bool {
        file_url(path).is_some_and(|url| NSWorkspace::sharedWorkspace().openURL(&url))
    }

    /// 在访达里显示并选中；不存在时返回 `false`
    pub fn reveal_path(path: &Path) -> bool {
        let Some(url) = file_url(path) else { return false };
        NSWorkspace::sharedWorkspace().activateFileViewerSelectingURLs(&NSArray::from_retained_slice(&[url]));
        true
    }

    fn file_url(path: &Path) -> Option<Retained<NSURL>> {
        let path = std::path::absolute(path).ok().filter(|p| p.exists())?;
        if path.is_dir() { NSURL::from_directory_path(path) } else { NSURL::from_file_path(path) }
    }

    /// 系统现在是不是深色外观。读用户默认设置，任何线程都能调用；窗口创建后以窗口报告的为准
    pub fn is_dark_mode() -> Option<bool> {
        let style = NSUserDefaults::standardUserDefaults().stringForKey(ns_string!("AppleInterfaceStyle"));
        Some(style.is_some_and(|style| style.to_string().eq_ignore_ascii_case("dark")))
    }

    /// 辅助功能里打开了"减少动态效果"
    pub fn is_motion_reduced() -> bool {
        NSWorkspace::sharedWorkspace().accessibilityDisplayShouldReduceMotion()
    }

    /// 有包标识符（打包成了 .app）才能发通知
    pub fn notification_available() -> bool {
        apple_notifications::notification_available()
    }

    /// 系统的提示音（`NSBeep`：系统设置 → 声音里选的那个）。要在主线程上
    pub fn beep() -> Result<(), PlatformError> {
        if MainThreadMarker::new().is_none() {
            return Err(PlatformError::System("提示音要在主线程上放".into()));
        }
        objc2_app_kit::NSBeep();
        Ok(())
    }

    /// 发系统通知（第一次会请求权限），与 iOS 共用 `UserNotifications` 实现
    pub fn notify(title: &str, body: &str) -> Result<(), PlatformError> {
        apple_notifications::notify(title, body)
    }

    fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
        mutex.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// 发带按钮的通知，与 iOS 共用 `UserNotifications` 实现
    pub fn show_notification(request: NotificationRequest, on_response: OnNotificationResponse) -> Result<(), PlatformError> {
        apple_notifications::show_notification(request, on_response)
    }

    /// 系统的强调色（系统设置 → 外观 → 强调色），换算到 sRGB
    pub fn accent_color() -> Option<[u8; 3]> {
        let color = NSColor::controlAccentColor().colorUsingColorSpace(&NSColorSpace::sRGBColorSpace())?;
        let channel = |c: f64| (c.clamp(0.0, 1.0) * 255.0).round() as u8;
        Some([channel(color.redComponent()), channel(color.greenComponent()), channel(color.blueComponent())])
    }

    /// 托盘图标是模板图标，系统按菜单栏着色：不用知道菜单栏的深浅
    pub fn is_panel_dark() -> Option<bool> {
        None
    }

    /// 应用名只在 Linux 上用到（macOS 读 Info.plist，Windows 按应用标识显示）
    pub fn set_app_name(_name: &str) {}

    /// 跨线程持有的通知观察者令牌：`NSNotificationCenter` / `NSDistributedNotificationCenter` 在 macOS 10.6 起线程安全，
    /// 令牌本身仅用于向对应通知中心注销观察者
    struct ObserverToken(Retained<ProtocolObject<dyn NSObjectProtocol>>);

    // SAFETY: 观察者令牌只传给线程安全的 NSNotificationCenter::removeObserver，不在 Rust 侧解引用内部状态
    unsafe impl Send for ObserverToken {}

    /// 进程级设置监听的 RAII 守卫：释放时从各个通知中心摘掉观察者，避免悬空或泄漏
    struct SettingsObserverGuard {
        default: Vec<ObserverToken>,
        distributed: Vec<ObserverToken>,
        workspace: Vec<ObserverToken>,
    }

    impl Drop for SettingsObserverGuard {
        fn drop(&mut self) {
            let default = NSNotificationCenter::defaultCenter();
            for token in &self.default {
                // SAFETY: 令牌由 defaultCenter 的 addObserverForName_object_queue_usingBlock 返回
                unsafe { default.removeObserver(token.0.as_ref()) };
            }
            let distributed = NSDistributedNotificationCenter::defaultCenter();
            for token in &self.distributed {
                // SAFETY: 令牌由 NSDistributedNotificationCenter 的 addObserverForName_object_queue_usingBlock 返回
                unsafe { distributed.removeObserver(token.0.as_ref()) };
            }
            let workspace = NSWorkspace::sharedWorkspace().notificationCenter();
            for token in &self.workspace {
                // SAFETY: 令牌由 NSWorkspace::notificationCenter 的 addObserverForName_object_queue_usingBlock 返回
                unsafe { workspace.removeObserver(token.0.as_ref()) };
            }
        }
    }

    /// 订阅系统强调色、外观主题与减少动态效果的系统通知；返回守卫在释放时自动注销观察者
    fn subscribe_settings_notifications(notify: Arc<dyn Fn() + Send + Sync>) -> SettingsObserverGuard {
        let make_block = || {
            let notify = Arc::clone(&notify);
            RcBlock::new(move |_: NonNull<NSNotification>| {
                if std::panic::catch_unwind(std::panic::AssertUnwindSafe(&*notify)).is_err() {
                    tracing::error!("系统设置变化回调里发生了 panic，已拦截");
                }
            })
        };

        let default = NSNotificationCenter::defaultCenter();
        let default_block = make_block();
        // SAFETY: `NSSystemColorsDidChangeNotification` 是 AppKit 导出的全局常量，进程生命周期内有效；
        // 观察者令牌交由 SettingsObserverGuard 持有并在 Drop 时注销
        let default_tokens = vec![ObserverToken(unsafe {
            default.addObserverForName_object_queue_usingBlock(Some(NSSystemColorsDidChangeNotification), None, None, &default_block)
        })];

        let distributed = NSDistributedNotificationCenter::defaultCenter();
        let distributed_names = [ns_string!("AppleColorPreferencesChangedNotification"), ns_string!("AppleInterfaceThemeChangedNotification")];
        let distributed_tokens = distributed_names
            .into_iter()
            .map(|name| {
                let block = make_block();
                // SAFETY: 静态 NSString 常量在进程生命周期内有效；令牌由 SettingsObserverGuard 持有并在 Drop 时注销
                ObserverToken(unsafe { distributed.addObserverForName_object_queue_usingBlock(Some(name), None, None, &block) })
            })
            .collect();

        let workspace = NSWorkspace::sharedWorkspace().notificationCenter();
        let workspace_block = make_block();
        // SAFETY: `NSWorkspaceAccessibilityDisplayOptionsDidChangeNotification` 是 AppKit 导出的全局常量；
        // 令牌由 SettingsObserverGuard 持有并在 Drop 时注销
        let workspace_tokens = vec![ObserverToken(unsafe {
            workspace.addObserverForName_object_queue_usingBlock(Some(NSWorkspaceAccessibilityDisplayOptionsDidChangeNotification), None, None, &workspace_block)
        })];

        SettingsObserverGuard { default: default_tokens, distributed: distributed_tokens, workspace: workspace_tokens }
    }

    /// 登记的系统设置变化回调
    static SETTINGS_WATCHERS: Mutex<Vec<Arc<dyn Fn() + Send + Sync>>> = Mutex::new(Vec::new());
    /// 进程里只装一份系统通知观察者，由所有回调共享
    static SETTINGS_OBSERVER: Mutex<Option<SettingsObserverGuard>> = Mutex::new(None);

    /// 监听系统强调色（`AppleColorPreferencesChangedNotification` / `NSSystemColorsDidChangeNotification`）、
    /// 深浅色外观（`AppleInterfaceThemeChangedNotification`）与减少动态效果通知
    pub fn watch_settings(on_change: SettingsChanged) {
        lock(&SETTINGS_WATCHERS).push(Arc::from(on_change));
        let mut guard = lock(&SETTINGS_OBSERVER);
        if guard.is_none() {
            *guard = Some(subscribe_settings_notifications(Arc::new(|| {
                let watchers = lock(&SETTINGS_WATCHERS).clone();
                for watcher in watchers {
                    watcher();
                }
            })));
        }
    }

}

/// 其他系统：什么都没有
#[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux", target_os = "ios", target_os = "android")))]
pub(crate) mod fallback {
    use std::path::Path;

    use raw_window_handle::HasWindowHandle;

    use super::{DialogDone, DialogOptions, SettingsChanged};

    pub fn file_dialog(_options: DialogOptions, _parent: Option<&dyn HasWindowHandle>, done: DialogDone) {
        tracing::warn!("这个平台没有文件对话框");
        done(Vec::new());
    }

    pub fn cancel_file_dialogs() -> usize {
        0
    }

    pub fn open_url(_url: &str) -> bool {
        false
    }

    pub fn open_path(_path: &Path) -> bool {
        false
    }

    pub fn reveal_path(_path: &Path) -> bool {
        false
    }

    pub fn is_dark_mode() -> Option<bool> {
        None
    }

    pub fn is_motion_reduced() -> bool {
        false
    }

    pub fn accent_color() -> Option<[u8; 3]> {
        None
    }

    pub fn is_panel_dark() -> Option<bool> {
        None
    }

    pub fn notification_available() -> bool {
        false
    }

    pub fn notify(_title: &str, _body: &str) -> Result<(), crate::PlatformError> {
        Err(crate::PlatformError::Unsupported("这个平台没有系统通知".into()))
    }

    pub fn beep() -> Result<(), crate::PlatformError> {
        Err(crate::PlatformError::Unsupported("这个平台没有系统提示音".into()))
    }

    pub fn show_notification(_request: crate::NotificationRequest, _on_response: crate::OnNotificationResponse) -> Result<(), crate::PlatformError> {
        Err(crate::PlatformError::Unsupported("这个平台没有系统通知".into()))
    }

    pub fn set_app_name(_name: &str) {}

    pub fn watch_settings(_on_change: SettingsChanged) {}
}
