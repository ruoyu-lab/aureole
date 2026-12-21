//! 控制台的打印方式：开发工具的控制台里看得到，不开开发工具也能用。
//!
//! - [`log!`]：照 `format!` 的写法打印一行，记下是哪一行、哪个函数打的，每个位置参数的表达式和类型名
//! - [`trace!`]：这一刻的调用栈（谁调到这里的）
//! - [`watch`]：盯着一个信号，控制台里钉在上面原地变，记着变了几次
//! - [`stopwatch`]：返回的守卫丢掉时记下用了多久，时间线上画一段
//! - [`link`]：在 [`log!`] 里把信号写成能点的链接
//!
//! 级别和字段照常用 `tracing`；`println!`、`dbg!`、`tracing` 的打印、panic 开发工具也都接得到，不用换写法。
//! 没装开发工具的插件时：[`log!`] 打到标准输出，[`trace!`] 打到标准错误，[`watch`]、[`stopwatch`] 什么都不做。
//!
//! ```
//! # use aureole::prelude::*;
//! use aureole::console;
//! let tasks = signal(vec!["买牛奶"]);
//! console::log!("读了 {} 条，{}", tasks.with(Vec::len), console::link(tasks));
//! console::watch("tasks", tasks);
//! let _stopwatch = console::stopwatch("加载列表");
//! ```

use std::cell::RefCell;
use std::fmt;
use std::panic::Location;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use crate::Instant;

use reactive::{Effect, Signal};

/// 链接在文字里的写法：`\u{E000}` 种类和编号 `\u{E001}` 显示的字 `\u{E002}`（私用区的字，正常的文字里不会有）
const LINK_START: char = '\u{E000}';
const LINK_LABEL: char = '\u{E001}';
const LINK_END: char = '\u{E002}';

/// 打印交给谁：开发工具的插件装上时是它，没装时是 `None`（打到终端）
static SINK: OnceLock<&'static dyn Sink> = OnceLock::new();

thread_local! {
    /// [`log!`] 格式化时记下的位置参数：表达式和类型名
    static TYPES: RefCell<Vec<(&'static str, &'static str)>> = const { RefCell::new(Vec::new()) };
}

/// 接打印的一方（开发工具的代理）。不属于公开 API
#[doc(hidden)]
pub trait Sink: Send + Sync {
    /// [`log!`] 打的一行：文字（链接按 [`LINK_START`] 的写法嵌在里面）、位置参数的表达式和类型名
    fn log(&self, site: Site, text: String, types: Vec<(&'static str, &'static str)>);
    /// [`trace!`]：文字（可以是空的）。调用栈由接的一方自己记（只抓地址、在后台解析，不让打印的线程等）
    fn trace(&self, site: Site, text: String);
    /// [`stopwatch`] 丢掉了：开始的宿主时刻（统一时钟的秒数）和用了多久
    fn stopwatch(&self, site: Site, name: &str, start: f64, duration: Duration);
    /// [`watch`] 盯着的值：第一次和每次变了都交一次
    fn watch(&self, id: u64, name: &str, value: String, signal: Option<u64>, at: &'static Location<'static>);
}

/// 开发工具的代理把自己装上（只装一次）。不属于公开 API
#[doc(hidden)]
pub fn set_sink(sink: &'static dyn Sink) {
    let _ = SINK.set(sink);
}

fn sink() -> Option<&'static dyn Sink> {
    SINK.get().copied()
}

/// 打印在哪一行、哪个函数里。不属于公开 API（[`log!`] 展开成它）
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Site {
    /// 文件（和 `file!()` 一样）
    pub file: &'static str,
    /// 行
    pub line: u32,
    /// 列
    pub column: u32,
    /// 所在的函数（`playground::list::task_row`）；不知道时是空的
    pub function: &'static str,
}

impl Site {
    fn at(at: &'static Location<'static>) -> Self {
        Self { file: at.file(), line: at.line(), column: at.column(), function: "" }
    }
}

/// 函数的类型名换成所在函数的路径：去掉末尾的 `::__here` 和闭包的 `::{{closure}}`。不属于公开 API
#[doc(hidden)]
pub fn __function(type_name: &'static str) -> &'static str {
    let mut name = type_name.strip_suffix("::__here").unwrap_or(type_name);
    while let Some(outer) = name.strip_suffix("::{{closure}}") {
        name = outer;
    }
    name
}

/// 打印的这一行在哪：文件、行、列、所在的函数。不属于公开 API
#[doc(hidden)]
#[macro_export]
macro_rules! __console_site {
    () => {
        $crate::console::Site {
            file: ::std::file!(),
            line: ::std::line!(),
            column: ::std::column!(),
            function: {
                fn __here() {}
                $crate::console::__function(::std::any::type_name_of_val(&__here))
            },
        }
    };
}

/// 照 `format!` 的写法打印一行。开发工具的控制台里记下是哪一行、哪个函数打的，每个位置参数的表达式和类型名；
/// 打印的值（`{:?}`、`{:#?}`）能展开一项一项看。没装开发工具的插件时打到标准输出。
///
/// 位置参数（`log!("{:?}", settings)`）记得类型；写在大括号里的变量（`log!("{settings:?}")`）照样打印，不记类型。
///
/// ```
/// # use aureole::prelude::*;
/// # #[derive(Debug)] struct Settings { font_size: f32 }
/// # let settings = Settings { font_size: 14.0 };
/// aureole::console::log!("读到设置 {:?}", settings);
/// ```
#[macro_export]
#[doc(hidden)]
macro_rules! __console_log {
    ($format:literal $(, $arg:expr)* $(,)?) => {
        $crate::console::__log(
            $crate::__console_site!(),
            ::std::format_args!($format $(, $crate::console::__Typed::new(&$arg, ::std::stringify!($arg)))*),
        )
    };
}

/// 记下这一刻的调用栈：谁调到这里的（应用自己的代码在开发工具里加粗，点了打开）。可以带一句话，写法同 [`log!`]。
/// 没装开发工具的插件时把这句话和调用栈打到标准错误。
///
/// ```
/// fn rebuild() {
///     aureole::console::trace!("重建了一行");
/// }
/// # rebuild();
/// ```
#[macro_export]
#[doc(hidden)]
macro_rules! __console_trace {
    () => {
        $crate::console::__trace($crate::__console_site!(), ::std::string::String::new())
    };
    ($format:literal $(, $arg:expr)* $(,)?) => {
        $crate::console::__trace($crate::__console_site!(), ::std::format!($format $(, $arg)*))
    };
}

pub use crate::__console_log as log;
pub use crate::__console_trace as trace;

/// [`log!`] 展开成它。不属于公开 API
#[doc(hidden)]
pub fn __log(site: Site, args: fmt::Arguments<'_>) {
    TYPES.with(|t| t.borrow_mut().clear());
    let text = fmt::format(args);
    let types = TYPES.with(|t| std::mem::take(&mut *t.borrow_mut()));
    match sink() {
        Some(sink) => sink.log(site, text, types),
        None => print_line(&text),
    }
}

#[allow(clippy::print_stdout, reason = "没装开发工具时 console::log! 就是打到标准输出")]
fn print_line(text: &str) {
    println!("{}", plain(text));
}

/// [`trace!`] 展开成它。不属于公开 API
#[doc(hidden)]
#[allow(clippy::print_stderr, reason = "没装开发工具时 console::trace! 把调用栈打到标准错误")]
pub fn __trace(site: Site, text: String) {
    match sink() {
        Some(sink) => sink.trace(site, text),
        None => {
            let backtrace = std::backtrace::Backtrace::force_capture();
            let said = if text.is_empty() { "到这里了".to_owned() } else { plain(&text) };
            eprintln!("{said}（{}:{}，{}）\n{backtrace}", site.file, site.line, site.function);
        }
    }
}

/// [`log!`] 的位置参数包一层：格式化时记下表达式和类型名，照原样交给里面的值格式化。不属于公开 API
#[doc(hidden)]
pub struct __Typed<'a, T: ?Sized> {
    value: &'a T,
    expr: &'static str,
}

impl<'a, T: ?Sized> __Typed<'a, T> {
    /// 包上
    pub fn new(value: &'a T, expr: &'static str) -> Self {
        Self { value, expr }
    }

    fn note(&self) {
        let ty = std::any::type_name::<T>();
        // 链接不是要看的值
        if ty.ends_with("console::Link") {
            return;
        }
        TYPES.with(|t| {
            let mut t = t.borrow_mut();
            if !t.iter().any(|(e, _)| *e == self.expr) {
                t.push((self.expr, ty));
            }
        });
    }
}

macro_rules! forward_formats {
    ($($format:ident)*) => { $(
        impl<T: ?Sized + fmt::$format> fmt::$format for __Typed<'_, T> {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                self.note();
                fmt::$format::fmt(self.value, f)
            }
        }
    )* };
}

forward_formats!(Display Debug LowerHex UpperHex Octal Binary LowerExp UpperExp Pointer);

/// 嵌在 [`log!`] 里的链接：开发工具里点了去信号页看它现在的值；终端里写成打印那一刻的值
#[derive(Clone, Debug)]
pub struct Link {
    id: u64,
    label: String,
}

impl fmt::Display for Link {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.id != 0 && sink().is_some() {
            write!(f, "{LINK_START}s{}{LINK_LABEL}{}{LINK_END}", self.id, self.label)
        } else {
            f.write_str(&self.label)
        }
    }
}

/// 一个信号写成链接，在 [`log!`] 里用：开发工具里点了去信号页看它（现在的值、谁在读、在哪写），
/// 终端里写成打印那一刻的值（调试格式）
///
/// ```
/// # use aureole::prelude::*;
/// let count = signal(3);
/// aureole::console::log!("点了，{}", aureole::console::link(count));
/// ```
pub fn link<T: fmt::Debug + 'static>(signal: Signal<T>) -> Link {
    let label = signal.with_untracked(|v| format!("{v:?}"));
    Link { id: signal_id(&signal), label }
}

#[cfg(feature = "inspect")]
fn signal_id<T: 'static>(signal: &Signal<T>) -> u64 {
    signal.inspect_id()
}

#[cfg(not(feature = "inspect"))]
fn signal_id<T: 'static>(_: &Signal<T>) -> u64 {
    0
}

/// 去掉链接的记号，只留显示的字（打到终端用）
pub(crate) fn plain(text: &str) -> String {
    if !text.contains(LINK_START) {
        return text.to_owned();
    }
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find(LINK_START) {
        out.push_str(&rest[..start]);
        let after = &rest[start + LINK_START.len_utf8()..];
        let (Some(label), Some(end)) = (after.find(LINK_LABEL), after.find(LINK_END)) else {
            out.push_str(&rest[start..]);
            return out;
        };
        let label_start = label + LINK_LABEL.len_utf8();
        if end < label_start {
            out.push_str(&rest[start..]);
            return out;
        }
        out.push_str(&after[label_start..end]);
        rest = &after[end + LINK_END.len_utf8()..];
    }
    out.push_str(rest);
    out
}

/// 盯着一个信号：开发工具的控制台里钉在上面一行，值变了原地换，记着变了几次、每次的时刻和值（不往下面一行行打）。
/// 信号所在的作用域释放时不再盯着。没装开发工具的插件时什么都不做
///
/// ```
/// # use aureole::prelude::*;
/// let ticks = signal(0);
/// aureole::console::watch("ticks", ticks);
/// ```
#[track_caller]
pub fn watch<T: fmt::Debug + 'static>(name: impl Into<String>, signal: Signal<T>) {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let Some(sink) = sink() else { return };
    let at = Location::caller();
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    let name = name.into();
    let signal_id = Some(signal_id(&signal)).filter(|id| *id != 0);
    Effect::new(move || {
        let value = signal.with(|v| format!("{v:?}"));
        sink.watch(id, &name, value, signal_id, at);
    });
}

/// 计时：返回的守卫丢掉时记下从这时到那时用了多久，开发工具的控制台里一行、时间线上画一段。
/// 没装开发工具的插件时什么都不做
///
/// ```
/// let _stopwatch = aureole::console::stopwatch("加载列表");
/// // ……加载……
/// ```
#[track_caller]
pub fn stopwatch(name: impl Into<String>) -> Stopwatch {
    Stopwatch { name: name.into(), start: crate::clock::host_now(), started: Instant::now(), at: Location::caller() }
}

/// [`stopwatch`] 的守卫：丢掉时记下用了多久
#[must_use = "丢掉的时候才记下用了多久：写成 `let _stopwatch = console::stopwatch(..)`"]
#[derive(Debug)]
pub struct Stopwatch {
    name: String,
    start: f64,
    started: Instant,
    at: &'static Location<'static>,
}

impl Drop for Stopwatch {
    fn drop(&mut self) {
        if let Some(sink) = sink() {
            sink.stopwatch(Site::at(self.at), &self.name, self.start, self.started.elapsed());
        }
    }
}
