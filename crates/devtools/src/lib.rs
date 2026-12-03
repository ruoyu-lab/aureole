//! Aureole 的开发工具：应用里的代理和协议，热加载。
//!
//! - **代理**（[`agent`]）：在本机回环地址上监听，工具窗口按发现文件（[`discovery`]）找到应用、带着令牌连上，
//!   之后按 [`protocol`] 收发消息。读、改都投递回主线程做，只为工具要的数据干活。
//! - **热加载**：[`watch_file`] 把文件内容变成信号，文件保存后界面跟着变（配色、文案、调参数）；
//!   [`set_image_watching`] 让图片文件改了以后自动重新解码。
//!
//! 监视在后台线程上做，读好的文件经核心的主线程投递（`MainThreadSender`）交回主线程，和任务共用一个收件箱；
//! 图片的绑定按文件的修订号换缓存的键（核心的注入点 `internal::set_image_revision_source`）。
//!
//! 重新编译后接着跑（`App::restarts_on_rebuild`、`persist`）要换掉整个进程、记住主窗口，在运行时里，
//! 运行时用这里的 [`watch_metadata`] 监视可执行文件；门面 `aureole::devtools` 把两边合在一起。

// 库里只用 `tracing` 报告情况，不直接往终端写（测试、示例、演示、工具 crate 不受这条限制）
#![cfg_attr(not(test), deny(clippy::print_stdout, clippy::print_stderr))]

pub mod agent;
mod console;
mod symbols;
pub mod discovery;
pub mod perf;
pub mod protocol;
pub mod render;
mod watch;

pub use watch::{watch_file, watch_file_with, set_image_watching};

/// 登记一种信号的值怎么显示（调试格式）：之后开发工具能显示这种类型的值。
/// 文字、数、布尔和它们的 `Option`、`Vec`，框架的颜色、长度、填充这些不用登记
///
/// ```
/// #[derive(Debug)]
/// struct Todo { title: String, done: bool }
/// aureole::devtools::show_value::<Vec<Todo>>();
/// ```
pub fn show_value<T: std::fmt::Debug + 'static>() {
    reactive::inspect::show_value::<T>();
}

/// 登记一种信号的值怎么显示、怎么从文字读（[`std::str::FromStr`]）：之后开发工具能直接改这种类型的信号
///
/// ```
/// #[derive(Debug, Clone, Copy)]
/// struct Celsius(f32);
/// impl std::str::FromStr for Celsius {
///     type Err = std::num::ParseFloatError;
///     fn from_str(text: &str) -> Result<Self, Self::Err> {
///         text.trim_end_matches("°C").parse().map(Celsius)
///     }
/// }
/// aureole::devtools::edit_value::<Celsius>();
/// ```
pub fn edit_value<T: std::fmt::Debug + std::str::FromStr + 'static>()
where
    T::Err: std::fmt::Display,
{
    reactive::inspect::edit_value::<T>();
}
#[doc(hidden)]
pub use watch::{FileWatch, watch_metadata};
