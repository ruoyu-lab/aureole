//! 重新编译后接着跑：监视自己的可执行文件，`cargo build` 换掉它之后，把已登记窗口的几何、具名焦点、选区、滚动偏移和
//! 用 [`persist`] 登记过的信号写进一个临时文件，再把进程换成新编译的程序（同样的参数）；
//! 新程序启动时读回这些状态，窗口出现在原来的位置，界面停在原来的状态。
//!
//! 代码热补丁需要专门的编译工具链，这是不依赖外部工具的替代：
//! 改完代码在另一个终端（或编辑器保存时）`cargo build`，程序自己换成新版本。

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::PathBuf;
use std::str::FromStr;
use std::sync::OnceLock;
use std::time::Duration;

use reactive::{Scope, Signal, on_cleanup, untracked};

use crate::app::App;
use crate::plugin::Plugin;
#[cfg(not(any(target_os = "android", target_os = "ios")))]
use crate::window::{Window, WindowHandle};

/// 可执行文件不再变化这么久之后才重启（链接器、签名可能分几次写）
const SETTLE: Duration = Duration::from_millis(250);
/// 带着状态文件路径的环境变量
const RESTORE_VAR: &str = "AUREOLE_RESTORE";

/// 上一个进程留下的状态：`名字 → 值`
fn restored_state() -> &'static HashMap<String, String> {
    static STATE: OnceLock<HashMap<String, String>> = OnceLock::new();
    STATE.get_or_init(|| {
        let Some(path) = std::env::var_os(RESTORE_VAR) else { return HashMap::new() };
        let text = std::fs::read_to_string(&path).unwrap_or_default();
        let _ = std::fs::remove_file(&path);
        decode(&text)
    })
}

/// 这个进程是不是重新编译后接着上一个进程跑起来的（带着上一个进程留下的状态）
pub fn is_restored() -> bool {
    !restored_state().is_empty()
}

/// 每行 `名字\t值`，值里的反斜杠、换行、制表符转义
fn encode(state: &[(String, String)]) -> String {
    let escape = |s: &str| s.replace('\\', "\\\\").replace('\r', "\\r").replace('\n', "\\n").replace('\t', "\\t");
    state.iter().map(|(k, v)| format!("{}\t{}\n", escape(k), escape(v))).collect()
}

fn decode(text: &str) -> HashMap<String, String> {
    let unescape = |s: &str| {
        let mut out = String::with_capacity(s.len());
        let mut chars = s.chars();
        while let Some(c) = chars.next() {
            if c != '\\' {
                out.push(c);
                continue;
            }
            match chars.next() {
                Some('r') => out.push('\r'),
                Some('n') => out.push('\n'),
                Some('t') => out.push('\t'),
                Some(other) => out.push(other),
                None => {}
            }
        }
        out
    };
    text.lines().filter_map(|line| line.split_once('\t')).map(|(k, v)| (unescape(k), unescape(v))).collect()
}

/// 登记过的状态：名字和取出当前值的函数
type Saver = (String, Box<dyn Fn() -> String>);

thread_local! {
    /// 监视自己的可执行文件（[`watch_executable`]）：守卫留到线程退出
    static EXECUTABLE: RefCell<Option<aureole_core::CancelGuard<devtools::FileWatch>>> = const { RefCell::new(None) };
    static SAVERS: RefCell<Vec<(u64, Saver)>> = const { RefCell::new(Vec::new()) };
    static NEXT: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    static WINDOWS: RefCell<Vec<(String, WindowHandle, aureole_core::host::WeakWindowTree)>> = const { RefCell::new(Vec::new()) };
}

/// 重新编译、程序换成新版本时保留这个信号的值：新程序里同名的 `persist` 把值读回来。
/// 值用 `ToString` / `FromStr` 存取（读回失败时保持原值）。归调用时的作用域所有，作用域释放后不再保留
///
/// ```no_run
/// # use aureole::prelude::*;
/// let tab = signal(0usize);
/// aureole::devtools::persist("tab", tab);       // 改完代码重新编译后，还停在原来的标签页
/// ```
///
/// 只在装了 [`HotReloadPlugin`]（或者打开了 [`crate::App::restarts_on_rebuild`]）时有用；平时只是登记一下
pub fn persist<T>(key: &str, signal: Signal<T>)
where
    T: Clone + ToString + FromStr + 'static,
{
    let key = format!("signal:{key}");
    if let Some(value) = restored_state().get(&key).and_then(|v| v.parse::<T>().ok()) {
        signal.set(value);
    }
    let id = NEXT.with(|n| {
        n.set(n.get() + 1);
        n.get()
    });
    let saver: Saver = (key, Box::new(move || untracked(|| signal.with(T::to_string))));
    SAVERS.with(|s| s.borrow_mut().push((id, saver)));
    if Scope::current().is_some() {
        on_cleanup(move || {
            let _ = SAVERS.try_with(|s| s.borrow_mut().retain(|(i, _)| *i != id));
        });
    }
}

/// 开发时的热加载插件：图片文件改了自动重新解码（开发工具的 `set_image_watching`），重新编译后原地换成新程序
/// （已登记的窗口回到原来的位置和大小，[`persist`] 登记的信号保留原来的值）。两样默认都开，开发时装上：
///
/// ```no_run
/// # use aureole::prelude::*;
/// # fn app() -> impl View { rect() }
/// use aureole::devtools::HotReloadPlugin;
/// App::new(app).plugin(HotReloadPlugin::new()).run();
/// ```
///
/// 主窗口自动登记。应用重新创建的辅助窗口用 `Window::restore_id` 指定唯一名称。
#[derive(Clone, Copy, Debug)]
pub struct HotReloadPlugin {
    images: bool,
    restarts_on_rebuild: bool,
}

impl Default for HotReloadPlugin {
    fn default() -> Self {
        Self::new()
    }
}

impl HotReloadPlugin {
    /// 两样都开
    pub fn new() -> Self {
        Self { images: true, restarts_on_rebuild: true }
    }

    /// 图片文件改了自动重新解码（默认开）
    pub fn reloads_images(mut self, enabled: bool) -> Self {
        self.images = enabled;
        self
    }

    /// 重新编译后原地换成新程序（默认开）
    pub fn restarts_on_rebuild(mut self, enabled: bool) -> Self {
        self.restarts_on_rebuild = enabled;
        self
    }
}

impl Plugin for HotReloadPlugin {
    fn build(&self, app: App) -> App {
        if self.images {
            devtools::set_image_watching(true);
        }
        if !self.restarts_on_rebuild {
            return app;
        }
        watch_executable();
        #[cfg(not(any(target_os = "android", target_os = "ios")))]
        let app = app.window(|mut window| {
            window.restore_id.get_or_insert_with(|| "main".to_owned());
            window
        });
        app
    }
}

/// 这个进程是重新编译后由 [`restart`] 换上来的
pub(crate) fn restarted() -> bool {
    std::env::var_os(RESTORE_VAR).is_some()
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
pub(crate) fn restore_geometry(mut window: Window) -> Window {
    let Some(id) = window.restore_id.as_deref() else { return window };
    let state = restored_state();
    let pair = |field| -> Option<[f32; 2]> {
        let (a, b) = state.get(&format!("{field}:{id}"))?.split_once(',')?;
        let value = [a.parse::<f32>().ok()?, b.parse::<f32>().ok()?];
        value.iter().all(|n| n.is_finite()).then_some(value)
    };
    if let Some(size) = pair("size").filter(|s| s.iter().all(|&n| n > 0.)) {
        window.size = size;
    }
    if let Some(position) = pair("position") {
        window.position = Some(position);
    }
    window
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
pub(crate) fn attach_window(id: String, handle: WindowHandle, tree: &aureole_core::host::WindowTree) {
    WINDOWS.with(|windows| {
        let mut windows = windows.borrow_mut();
        windows.retain(|(_, w, _)| w.is_open());
        windows.push((id.clone(), handle, tree.downgrade()));
    });
    if let Some(snapshot) = restored_state().get(&format!("view:{id}")) {
        tree.restore_development_state(snapshot);
    }
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
fn capture_windows(state: &mut Vec<(String, String)>) {
    WINDOWS.with(|windows| {
        let windows = windows.borrow();
        let mut counts = HashMap::new();
        for (id, _, _) in windows.iter().filter(|(_, w, _)| w.is_open()) {
            *counts.entry(id).or_insert(0) += 1;
        }
        for (id, window, tree) in windows.iter().filter(|(_, w, _)| w.is_open()) {
            if counts.get(id) != Some(&1) { continue; }
            let ([x, y], [w, h]) = (window.position(), window.size());
            state.push((format!("position:{id}"), format!("{x},{y}")));
            state.push((format!("size:{id}"), format!("{w},{h}")));
            if let Some(snapshot) = tree.upgrade().and_then(|t| t.development_state()) {
                state.push((format!("view:{id}"), snapshot));
            }
        }
    });
}

/// 开始监视自己的可执行文件：被换掉、并且稳定下来之后重启
pub(crate) fn watch_executable() {
    let Ok(exe) = std::env::current_exe() else { return };
    let check = exe.clone();
    let watch = devtools::watch_metadata(&exe, move || settle(check.clone(), stamp(&check)));
    EXECUTABLE.with(|e| *e.borrow_mut() = Some(watch));
    tracing::info!(exe = %exe.display(), "改完代码重新编译（cargo build）后自动换成新程序");
}

fn stamp(path: &PathBuf) -> Option<(u64, std::time::SystemTime)> {
    let m = std::fs::metadata(path).ok()?;
    Some((m.len(), m.modified().ok()?))
}

/// 等可执行文件一段时间不再变化（并且不是空的）再重启
fn settle(exe: PathBuf, seen: Option<(u64, std::time::SystemTime)>) {
    aureole_core::after(SETTLE, move || {
        let now = stamp(&exe);
        match now {
            Some((len, _)) if now == seen && len > 0 => restart(),
            _ => settle(exe, now),
        }
    });
}

/// 保存已登记窗口的开发现场（装了 [`HotReloadPlugin`] 时）、登记过的信号，把进程换成磁盘上的可执行文件（同样的参数）。
/// 一般由 [`HotReloadPlugin`]（[`crate::App::restarts_on_rebuild`]）在重新编译后调用，也可以手动调用
pub fn restart() {
    let mut state: Vec<(String, String)> = Vec::new();
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    untracked(|| capture_windows(&mut state));
    SAVERS.with(|s| state.extend(s.borrow().iter().map(|(_, (key, save))| (key.clone(), save()))));
    // cargo aureole dev 正在等待这个进程退出。Windows 没有 exec，
    // 把下一次启动交还给开发命令，避免第一次重启后源码监视随父进程结束。
    #[cfg(windows)]
    if let Some(path) = std::env::var_os("AUREOLE_DEV_HANDOFF") {
        use std::io::Write;
        match std::fs::File::create_new(&path) {
            Ok(mut file) => {
                if let Err(error) = file.write_all(encode(&state).as_bytes()) {
                    drop(file);
                    let _ = std::fs::remove_file(path);
                    tracing::error!("保存开发会话失败，{error}");
                    return;
                }
                crate::quit();
            }
            Err(error) => tracing::error!("无法交接开发会话，{error}"),
        }
        return;
    }
    let Ok(exe) = std::env::current_exe() else { return };
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos();
    let path = std::env::temp_dir().join(format!("aureole-restart-{}-{stamp}.txt", std::process::id()));
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let write = options.open(&path).and_then(|mut file| {
        use std::io::Write;
        let result = file.write_all(encode(&state).as_bytes());
        if result.is_err() {
            drop(file);
            let _ = std::fs::remove_file(&path);
        }
        result
    });
    if let Err(e) = write {
        tracing::error!("保存状态失败，不重启：{e}");
        return;
    }
    tracing::info!("可执行文件换了，重启（保留 {} 项状态）", state.len());
    let mut command = std::process::Command::new(exe);
    command.args(std::env::args_os().skip(1)).env(RESTORE_VAR, &path);
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // 换掉当前进程：进程号、终端输出不变
        let error = command.exec();
        let _ = std::fs::remove_file(&path);
        tracing::error!("重启失败：{error}");
    }
    #[cfg(not(unix))]
    match command.spawn() {
        Ok(_) => crate::quit(),
        Err(e) => tracing::error!("重启失败：{e}"),
    }
}
