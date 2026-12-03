//! 调用栈在后台解析。
//!
//! 记调用栈分两步：抓下每一层的地址（约 0.1 ms），再把地址换成函数名、文件和行。第二步要读可执行文件的调试信息，
//! 第一次约 23 ms，解析出来的表约 19 MB（M4 Pro，`playground` 的发布构建）。标准库的 `Backtrace` 在打印的那个线程上解析，
//! 表一直留在进程里。
//!
//! 这里打印的线程只抓地址，解析交给一个后台线程（第一次要用时才建），打印的线程不用等。后台线程闲了 [`KEEP`] 就把表扔掉，
//! 下次要用再读，读的时间也花在后台。panic 时在 panic 的线程上马上解析（应用可能马上退出，等不了后台），用的是同一张表。
//!
//! 扔掉的表是一大堆小块分配：分配器收回以后留着给之后的分配用，进程不会因为它再长大，但不还给系统（macOS 上实测
//! `malloc_zone_pressure_relief` 一页都还不回去，系统看到的占用不变）。要还给系统得把解析挪到开发工具的进程里，
//! 只有开着开发工具的开发构建才有这张表，不值得。Windows 上解析用系统的 dbghelp，它自己管表，扔不掉（和标准库一样）。

use std::path::Path;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use backtrace::Backtrace;

use crate::protocol::StackFrame;

/// 闲了这么久就把解析出来的表扔掉
const KEEP: Duration = Duration::from_secs(10);

/// 一层调用：函数名，文件、行、列（读不到时没有）
pub(crate) struct Resolved {
    pub function: String,
    pub location: Option<(String, u32, u32)>,
}

enum Job {
    /// 解析一个调用栈，解析完交给回调
    Resolve(Backtrace, Box<dyn FnOnce(Vec<Resolved>) + Send>),
    /// 别的线程刚用过表：从现在起重新计时
    Used,
}

static JOBS: OnceLock<Option<Mutex<mpsc::Sender<Job>>>> = OnceLock::new();

/// 抓下这一刻的调用栈，只记地址
pub(crate) fn capture() -> Backtrace {
    Backtrace::new_unresolved()
}

/// 交给后台线程解析，解析完在后台线程上调 `done`。后台线程建不起来时就地解析
pub(crate) fn resolve_later(backtrace: Backtrace, done: impl FnOnce(Vec<Resolved>) + Send + 'static) {
    match send(Job::Resolve(backtrace, Box::new(done))) {
        Ok(()) => {}
        Err(Job::Resolve(backtrace, done)) => done(resolve(backtrace)),
        Err(Job::Used) => {}
    }
}

/// 就地解析（panic 时）：用后台线程的同一张表，后台线程从现在起重新计时
pub(crate) fn resolve_now(backtrace: Backtrace) -> Vec<Resolved> {
    let frames = resolve(backtrace);
    let _ = send(Job::Used);
    frames
}

fn send(job: Job) -> Result<(), Job> {
    let jobs = JOBS.get_or_init(|| {
        let (sender, receiver) = mpsc::channel();
        std::thread::Builder::new().name("aureole-devtools-symbols".into()).spawn(move || run(&receiver)).ok().map(|_| Mutex::new(sender))
    });
    let Some(sender) = jobs else { return Err(job) };
    let sender = sender.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    sender.send(job).map_err(|error| error.0)
}

/// 后台线程：有活就解析；表留着、闲了 [`KEEP`] 就扔掉，没有表时一直等
fn run(jobs: &mpsc::Receiver<Job>) {
    let mut warm = false;
    loop {
        let job = if warm {
            match jobs.recv_timeout(KEEP) {
                Ok(job) => job,
                Err(RecvTimeoutError::Timeout) => {
                    backtrace::clear_symbol_cache();
                    warm = false;
                    continue;
                }
                Err(RecvTimeoutError::Disconnected) => return,
            }
        } else {
            match jobs.recv() {
                Ok(job) => job,
                Err(_) => return,
            }
        };
        if let Job::Resolve(backtrace, done) = job {
            done(resolve(backtrace));
        }
        warm = true;
    }
}

/// 地址换成函数名和位置。内联进来的函数各算一层；文件在当前目录下时写成相对的（和源码里的 `file!()` 一样）
fn resolve(mut backtrace: Backtrace) -> Vec<Resolved> {
    backtrace.resolve();
    let here = std::env::current_dir().ok();
    let mut frames = Vec::new();
    for frame in backtrace.frames() {
        for symbol in frame.symbols() {
            let function = symbol.name().map_or_else(|| "<不知道是哪个函数>".to_owned(), |name| format!("{name:#}"));
            let location = symbol.filename().zip(symbol.lineno()).map(|(file, line)| (relative(file, here.as_deref()), line, symbol.colno().unwrap_or(0)));
            frames.push(Resolved { function, location });
        }
    }
    frames
}

fn relative(file: &Path, here: Option<&Path>) -> String {
    here.and_then(|here| file.strip_prefix(here).ok()).unwrap_or(file).to_string_lossy().into_owned()
}

/// 解析出来的一层换成协议里的一层（还没标是不是应用自己的代码）
pub(crate) fn frame(resolved: Resolved, location: impl Fn(&str, u32, u32) -> crate::protocol::SourceLocation) -> StackFrame {
    StackFrame { function: resolved.function, location: resolved.location.map(|(file, line, column)| location(&file, line, column)), app: false }
}
