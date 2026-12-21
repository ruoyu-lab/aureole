//! 控制台：应用打印的代理都留一份，工具连着时一批批发过去。
//!
//! - **标准输出、标准错误**：换成管道，后台线程读出来照原样写回原来的终端，再按行记下。两个写到同一个地方时
//!   （同一个终端，或者都没地方去）合用一根管道，先后一点不差；分开重定向了才各用一根。一个值占好几行的
//!   （`{:#?}`）按括号配对合成一条；`dbg!` 的 `[文件:行:列] 表达式 = 值` 认出位置和表达式；没写完一行的过一会儿也记下
//! - **tracing**：应用还没装订阅者时装一个，带级别、模块、位置、字段；框架的警告、错误照旧打到终端
//! - **panic**：钩子记消息、位置、调用栈，再交给原来的钩子（它写到终端的那几行不再记一遍）。调用栈当场解析
//! - **`aureole::console`**：`log!`、`trace!`、`watch`、`stopwatch` 交到这里（核心的 [`console::Sink`]）。`trace!` 只抓调用栈的地址，
//!   在后台线程解析：解析好以前它和它后面打的先不发，发出去的先后不变
//!
//! 留着的在一个全局的缓冲里（打印可能在任何线程上），最多 [`MAX`] 条，再多丢掉最老的。工具要了控制台时，
//! 新打的叫醒主线程（一次只叫一回），代理过一会儿发一批。

use std::collections::VecDeque;
use std::fmt::{self, Write as _};
use std::io::{self, Write};
use std::panic::Location;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::thread::{self, ThreadId};
use std::time::{Duration, Instant};

use aureole_core::console::{self, Site};
use aureole_core::internal::{host_now, is_framework_source};
use tracing::field::{Field, Visit};
use tracing::span::{Attributes, Id, Record};
use tracing::subscriber::Interest;
use tracing::{Event, Level, Metadata, Subscriber};

use crate::protocol::{CauseLinkInfo, ConsoleEntry, ConsoleLevel, ConsoleSource, SourceLocation, StackFrame, WatchInfo};

/// 应用里最多留这么多条
pub const MAX: usize = 5000;
/// 最多同时保留这么多条 `console::watch` 监视项（超出时先清理已释放信号，再淘汰最久未更新的条目）
pub const MAX_WATCHES: usize = 256;
/// 一行没写完（没有换行）、一个值的括号还没配上，等这么久就当它写完了
const IDLE: Duration = Duration::from_millis(150);
/// 一个值最多合这么多行
const MAX_BLOCK_LINES: usize = 4000;
/// 调用栈最多这么多层
const MAX_FRAMES: usize = 64;
/// 调用栈解析了这么久还没好（不应该发生）就不等了，先不带调用栈发出去
const MAX_RESOLVE_WAIT: Duration = Duration::from_secs(5);

struct Buffer {
    entries: VecDeque<ConsoleEntry>,
    next: u64,
    dropped: u64,
    watches: Vec<(WatchInfo, u64)>,
    /// 盯着的值的修订号：变了的带上新的号，代理按它挑出没发过的
    watch_revision: u64,
    /// 调用栈还在后台解析的几条（编号、什么时候开始的）：它和它后面的先不发
    resolving: Vec<(u64, Instant)>,
}

impl Buffer {
    /// 清理对应信号已被释放的监视项
    fn prune_dead_watches(&mut self, is_signal_alive: impl Fn(u64) -> bool) {
        self.watches.retain(|(w, _)| w.signal.is_none_or(&is_signal_alive));
    }

    /// 记录或更新一条监视项；值未变时返回 `false`；达到 [`MAX_WATCHES`] 时先清理已释放信号，再淘汰最久未更新项
    fn record_watch(
        &mut self,
        id: u64,
        name: &str,
        value: String,
        signal: Option<u64>,
        location: SourceLocation,
        time: f64,
        is_signal_alive: impl Fn(u64) -> bool,
    ) -> bool {
        if let Some((w, rev)) = self.watches.iter_mut().find(|(w, _)| w.id == id) {
            if w.value == value {
                return false;
            }
            self.watch_revision += 1;
            w.value = value;
            w.changes += 1;
            w.time = time;
            *rev = self.watch_revision;
            return true;
        }
        if self.watches.len() >= MAX_WATCHES {
            self.prune_dead_watches(is_signal_alive);
            while self.watches.len() >= MAX_WATCHES {
                let Some((oldest, _)) = self.watches.iter().enumerate().min_by_key(|(_, (_, rev))| *rev) else { break };
                self.watches.remove(oldest);
            }
        }
        self.watch_revision += 1;
        let revision = self.watch_revision;
        self.watches.push((WatchInfo { id, name: name.to_owned(), value, changes: 0, time, location, signal }, revision));
        true
    }
}

static BUFFER: Mutex<Buffer> =
    Mutex::new(Buffer { entries: VecDeque::new(), next: 1, dropped: 0, watches: Vec::new(), watch_revision: 0, resolving: Vec::new() });
/// 工具要了控制台：新打的要叫醒主线程
static WANTED: AtomicBool = AtomicBool::new(false);
/// 已经叫过主线程、它还没来取
static WAKING: AtomicBool = AtomicBool::new(false);
/// 叫醒主线程（代理装上时给）
static WAKE: OnceLock<Box<dyn Fn() + Send + Sync>> = OnceLock::new();
static MAIN_THREAD: OnceLock<ThreadId> = OnceLock::new();
/// 原来的终端（换成管道以前的标准输出、标准错误）
static TERMINAL: OnceLock<Terminal> = OnceLock::new();

fn lock() -> std::sync::MutexGuard<'static, Buffer> {
    BUFFER.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// 记下一条（编号在这里给）
pub(crate) fn push(entry: ConsoleEntry) {
    record(entry, false);
}

/// 记下一条，`resolving`：调用栈还在后台解析，解析完由 [`fill_stack`] 补上。返回编号
fn record(mut entry: ConsoleEntry, resolving: bool) -> u64 {
    let seq = {
        let mut buffer = lock();
        let seq = buffer.next;
        entry.seq = seq;
        buffer.next += 1;
        buffer.entries.push_back(entry);
        if buffer.entries.len() > MAX {
            buffer.entries.pop_front();
            buffer.dropped += 1;
        }
        if resolving {
            buffer.resolving.push((seq, Instant::now()));
        }
        seq
    };
    wake();
    seq
}

/// 第 `seq` 条的调用栈解析好了（在后台线程上）
fn fill_stack(seq: u64, stack: Vec<StackFrame>) {
    {
        let mut buffer = lock();
        buffer.resolving.retain(|(s, _)| *s != seq);
        let found = buffer.entries.binary_search_by_key(&seq, |e| e.seq);
        if let Ok(index) = found {
            buffer.entries[index].stack = stack;
        }
    }
    wake();
}

fn wake() {
    if WANTED.load(Ordering::Relaxed) && !WAKING.swap(true, Ordering::AcqRel)
        && let Some(wake) = WAKE.get()
    {
        wake();
    }
}

/// 在主线程清理已随作用域销毁的监视项，防止 `watches` 列表长期累积
pub(crate) fn prune_dead_watches() {
    if !on_main_thread() {
        return;
    }
    lock().prune_dead_watches(|id| reactive::inspect::node(id).is_some());
}

/// 工具要不要控制台（代理在订阅变了、断开时调用）
pub(crate) fn set_wanted(wanted: bool) {
    WANTED.store(wanted, Ordering::Relaxed);
    WAKING.store(false, Ordering::Relaxed);
}

/// 取第 `after` 条以后的、修订号 `after_watch` 以后变了的盯着的值。返回最后一条的编号、盯着的值的修订号
pub(crate) fn take(after: u64, after_watch: u64) -> (Vec<ConsoleEntry>, Vec<WatchInfo>, u64, u64, u64) {
    WAKING.store(false, Ordering::Release);
    let buffer = lock();
    // 调用栈还在解析的那条和它后面的先不发：解析好了再一起发，先后不变
    let hold = buffer.resolving.iter().filter(|(_, since)| since.elapsed() < MAX_RESOLVE_WAIT).map(|(seq, _)| *seq).min().unwrap_or(u64::MAX);
    let entries: Vec<ConsoleEntry> = buffer.entries.iter().filter(|e| e.seq > after && e.seq < hold).cloned().collect();
    let watches = buffer.watches.iter().filter(|(_, rev)| *rev > after_watch).map(|(w, _)| w.clone()).collect();
    let last = entries.last().map_or(after, |e| e.seq);
    (entries, watches, last, buffer.watch_revision, buffer.dropped)
}

fn on_main_thread() -> bool {
    MAIN_THREAD.get().is_some_and(|main| *main == thread::current().id())
}

fn thread_name() -> Option<String> {
    if on_main_thread() {
        return None;
    }
    let current = thread::current();
    Some(current.name().map_or_else(|| format!("{:?}", current.id()), str::to_owned))
}

fn entry(level: ConsoleLevel, source: ConsoleSource, text: String) -> ConsoleEntry {
    ConsoleEntry {
        seq: 0,
        time: host_now(),
        level,
        source,
        text,
        expression: None,
        target: None,
        location: None,
        function: None,
        fields: Vec::new(),
        types: Vec::new(),
        stack: Vec::new(),
        stopwatch: None,
        cause: Vec::new(),
        thread: thread_name(),
    }
}

fn source_location(file: &str, line: u32, column: u32) -> SourceLocation {
    SourceLocation { file: file.to_owned(), line, column, framework: is_framework_source(file) }
}

/// 在主线程上、派生值或副作用重新计算时：引起它的信号一路下来
fn running_cause() -> Vec<CauseLinkInfo> {
    if !on_main_thread() {
        return Vec::new();
    }
    reactive::inspect::running_cause()
        .map(|cause| {
            cause
                .links
                .into_iter()
                .map(|l| CauseLinkInfo { id: l.node, memo: l.kind == reactive::inspect::NodeKind::Memo, location: source_location(l.location.file(), l.location.line(), l.location.column()) })
                .collect()
        })
        .unwrap_or_default()
}

/// 装上：换掉标准输出、标准错误，装 tracing 的订阅者、panic 的钩子，接上 `aureole::console`。在主线程上调用一次
pub(crate) fn install(wake: impl Fn() + Send + Sync + 'static) {
    if MAIN_THREAD.set(thread::current().id()).is_err() {
        return;
    }
    let _ = WAKE.set(Box::new(wake));
    let terminal = if capture::same_destination() {
        let both = capture::start(capture::Stream::Both);
        Terminal { stdout: both.clone(), stderr: both }
    } else {
        Terminal { stdout: capture::start(capture::Stream::Stdout), stderr: capture::start(capture::Stream::Stderr) }
    };
    let _ = TERMINAL.set(terminal);
    if !tracing::dispatcher::has_been_set() {
        let _ = tracing::subscriber::set_global_default(ConsoleSubscriber::new());
    }
    install_panic_hook();
    console::set_sink(&ConsoleSink);
}

// ---- 原来的终端 ----

/// 换成管道以前的标准输出、标准错误：读到的照原样写回去，框架的警告、`console::log!` 也直接写到这里（不再进管道）
struct Terminal {
    stdout: Option<std::sync::Arc<capture::Captured>>,
    stderr: Option<std::sync::Arc<capture::Captured>>,
}

fn write_terminal(stderr: bool, text: &str) {
    let Some(terminal) = TERMINAL.get() else { return };
    let target = if stderr { &terminal.stderr } else { &terminal.stdout };
    match target {
        Some(captured) => captured.write_original(text.as_bytes()),
        // 没换成管道（换不了）：写到它本来的地方
        None if stderr => {
            let _ = io::stderr().write_all(text.as_bytes());
        }
        None => {
            let _ = io::stdout().write_all(text.as_bytes());
        }
    }
}

// ---- 读管道：按行、按值合成一条 ----

/// 一路输出的读法：攒着没写完的行和括号还没配上的值
pub(crate) struct Assembler {
    source: ConsoleSource,
    partial: Vec<u8>,
    block: String,
    lines: usize,
}

impl Assembler {
    pub(crate) fn new(source: ConsoleSource) -> Self {
        Self { source, partial: Vec::new(), block: String::new(), lines: 0 }
    }

    /// 读到一段：完整的行交给 [`Self::line`]，记下的条交给 `emit`
    pub(crate) fn feed(&mut self, bytes: &[u8], emit: &mut impl FnMut(ConsoleEntry)) {
        self.partial.extend_from_slice(bytes);
        while let Some(end) = self.partial.iter().position(|b| *b == b'\n') {
            let line: Vec<u8> = self.partial.drain(..=end).collect();
            let text = String::from_utf8_lossy(&line[..line.len() - 1]);
            let text = text.strip_suffix('\r').unwrap_or(&text).to_owned();
            self.line(text, emit);
        }
    }

    /// 等了一会儿没有新的：没写完的行、括号没配上的值都当写完了
    pub(crate) fn idle(&mut self, emit: &mut impl FnMut(ConsoleEntry)) {
        if !self.partial.is_empty() {
            let text = String::from_utf8_lossy(&std::mem::take(&mut self.partial)).into_owned();
            self.append(text);
        }
        self.finish(emit);
    }

    /// 有没写完的
    pub(crate) fn pending(&self) -> bool {
        !self.partial.is_empty() || !self.block.is_empty()
    }

    fn line(&mut self, text: String, emit: &mut impl FnMut(ConsoleEntry)) {
        // 一个值占好几行（`{:#?}`）时第一行以括号结尾：只有这时才接着收，括号配上为止
        let starts_block = self.block.is_empty();
        let opens = text.trim_end().ends_with(['{', '[', '(']);
        self.append(text);
        if (starts_block && !opens) || depth(&self.block) <= 0 || self.lines >= MAX_BLOCK_LINES {
            self.finish(emit);
        }
    }

    fn append(&mut self, text: String) {
        if !self.block.is_empty() {
            self.block.push('\n');
        }
        self.block.push_str(&text);
        self.lines += 1;
    }

    fn finish(&mut self, emit: &mut impl FnMut(ConsoleEntry)) {
        if self.block.is_empty() {
            return;
        }
        let text = std::mem::take(&mut self.block);
        self.lines = 0;
        let mut e = entry(ConsoleLevel::Info, self.source, text);
        e.thread = None;
        if let Some((location, expression, value)) = debug_macro(&e.text) {
            e.location = Some(location);
            e.expression = expression;
            e.text = value;
        }
        emit(e);
    }
}

/// 没配上的括号还有几层（引号里的、终端颜色的转义码里的不算）
fn depth(text: &str) -> i32 {
    let mut depth = 0;
    let mut quote: Option<char> = None;
    let mut escaped = false;
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            // ESC [ 参数 结尾的字母
            if chars.next() == Some('[') {
                for c in chars.by_ref() {
                    if ('@'..='~').contains(&c) {
                        break;
                    }
                }
            }
            continue;
        }
        if let Some(q) = quote {
            if escaped {
                escaped = false;
            } else if c == '\\' {
                escaped = true;
            } else if c == q {
                quote = None;
            }
            continue;
        }
        match c {
            '"' => quote = Some('"'),
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => depth -= 1,
            _ => {}
        }
    }
    depth
}

/// `dbg!` 打的：`[src/main.rs:61:9] &task = Task { .. }` 读出位置、表达式和值；只有位置的（`dbg!()`）值是空的
fn debug_macro(text: &str) -> Option<(SourceLocation, Option<String>, String)> {
    let rest = text.strip_prefix('[')?;
    let close = rest.find(']')?;
    let place = &rest[..close];
    let mut parts = place.rsplitn(3, ':');
    let column: u32 = parts.next()?.parse().ok()?;
    let line: u32 = parts.next()?.parse().ok()?;
    let file = parts.next()?;
    if file.is_empty() || file.contains(char::is_whitespace) {
        return None;
    }
    let after = &rest[close + 1..];
    let location = source_location(file, line, column);
    if after.trim().is_empty() {
        return Some((location, None, String::new()));
    }
    let (expression, value) = after.strip_prefix(' ')?.split_once(" = ")?;
    Some((location, Some(expression.to_owned()), value.to_owned()))
}

mod capture {
    //! 把标准输出、标准错误换成管道。后台线程阻塞等着读；打印自己的一条之前（`console::log!`、tracing、panic），
    //! 先把管道里已经写了的读完（[`super::sync`]），先后才对得上
    use std::sync::{Arc, Mutex};

    use super::{Assembler, push};
    use crate::protocol::ConsoleSource;

    #[derive(Clone, Copy)]
    pub(crate) enum Stream {
        Stdout,
        Stderr,
        /// 两个合用一根管道
        Both,
    }

    impl Stream {
        fn source(self) -> ConsoleSource {
            match self {
                Stream::Stdout => ConsoleSource::Stdout,
                Stream::Stderr => ConsoleSource::Stderr,
                Stream::Both => ConsoleSource::Terminal,
            }
        }

        fn thread_name(self) -> &'static str {
            match self {
                Stream::Stdout => "aureole-devtools-stdout",
                Stream::Stderr => "aureole-devtools-stderr",
                Stream::Both => "aureole-devtools-output",
            }
        }
    }

    /// 标准输出、标准错误写到同一个地方：合用一根管道（先后才准）
    pub(crate) fn same_destination() -> bool {
        platform::same_destination()
    }

    /// 换成管道的一路
    pub(crate) struct Captured {
        pipe: platform::Pipe,
        assembler: Mutex<Assembler>,
    }

    impl Captured {
        fn emit(&self, entry: crate::protocol::ConsoleEntry) {
            push(entry);
        }

        /// 写到原来的终端
        pub(crate) fn write_original(&self, bytes: &[u8]) {
            self.pipe.write_original(bytes);
        }

        /// `f` 执行时这一路写回原来的终端（panic 的钩子交给原来的钩子时用）
        pub(crate) fn to_terminal(&self, f: impl FnOnce()) {
            self.pipe.to_terminal(f);
        }

        /// 供同步路径调用：把管道里已写入的字节排空并送入控制台，确保顺序一致
        pub(crate) fn sync_drain(&self) {
            self.pipe.sync_drain(self);
        }

        /// 收到新字节：写回原终端并喂给行组装器
        #[cfg_attr(not(windows), allow(dead_code))]
        pub(crate) fn accept_bytes(&self, bytes: &[u8]) {
            let _guard = super::Draining::enter();
            self.pipe.write_original(bytes);
            let mut assembler = self.assembler.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            assembler.feed(bytes, &mut |e| self.emit(e));
        }

        /// 将尚未闭合的行或括号块作为完整一条发出
        #[cfg_attr(not(windows), allow(dead_code))]
        pub(crate) fn finish_pending(&self) {
            let _guard = super::Draining::enter();
            let mut assembler = self.assembler.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            assembler.idle(&mut |e| self.emit(e));
        }

        /// 读完管道里已经有的（不等），写回终端，按行记下；`finish` 时没写完的、括号没配上的也记下
        pub(crate) fn drain_local(&self, buf: &mut [u8], finish: bool) -> bool {
            let _guard = super::Draining::enter();
            let mut assembler = self.assembler.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let open = loop {
                match self.pipe.read_ready(buf) {
                    Some(0) => break true,
                    Some(n) => {
                        self.pipe.write_original(&buf[..n]);
                        assembler.feed(&buf[..n], &mut |e| self.emit(e));
                    }
                    None => break false,
                }
            };
            if finish {
                assembler.idle(&mut |e| self.emit(e));
            }
            open
        }

        pub(crate) fn pending(&self) -> bool {
            self.assembler.lock().map(|a| a.pending()).unwrap_or(false)
        }

        /// 恢复标准输出并关闭写端，唤醒阻塞的读取线程安全退出
        pub(crate) fn close(&self) {
            self.pipe.close_write();
        }
    }

    /// 换掉这一路，起一个后台线程等着读
    pub(crate) fn start(stream: Stream) -> Option<Arc<Captured>> {
        if let Stream::Stdout = stream {
            let _ = std::io::Write::flush(&mut std::io::stdout());
        }
        let pipe = platform::Pipe::open(stream)?;
        pipe.mark_reader_starting();
        let captured = Arc::new(Captured {
            pipe,
            assembler: Mutex::new(Assembler::new(stream.source())),
        });
        let reader = captured.clone();
        let spawned = std::thread::Builder::new().name(stream.thread_name().into()).spawn(move || {
            reader.pipe.run_reader(&reader);
        });
        if spawned.is_err() {
            captured.pipe.mark_reader_stopped();
            captured.close();
            return None;
        }
        Some(captured)
    }

    #[cfg(unix)]
    mod platform {
        use std::os::fd::RawFd;
        use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
        use std::time::Duration;

        use super::{Captured, Stream};
        use crate::console::IDLE;

        /// 等的结果
        enum Wait {
            Ready,
            Timeout,
            Closed,
        }

        /// 两个描述符指着同一个文件
        pub(crate) fn same_destination() -> bool {
            let stat = |fd: RawFd| {
                let mut st = std::mem::MaybeUninit::<libc::stat>::uninit();
                // SAFETY: fstat 往本地的 stat 里写，成功了才读
                (unsafe { libc::fstat(fd, st.as_mut_ptr()) } == 0).then(|| {
                    // SAFETY: fstat 成功，写好了
                    let st = unsafe { st.assume_init() };
                    (st.st_dev, st.st_ino)
                })
            };
            matches!((stat(libc::STDOUT_FILENO), stat(libc::STDERR_FILENO)), (Some(a), Some(b)) if a == b)
        }

        /// 管道（读的一头不阻塞）、被换掉的描述符和它们原来指的（dup 出来的）
        pub(crate) struct Pipe {
            targets: Vec<(RawFd, RawFd)>,
            restored: AtomicBool,
            read: AtomicI32,
            write: AtomicI32,
        }

        impl Pipe {
            pub(crate) fn open(stream: Stream) -> Option<Self> {
                let targets: &[RawFd] = match stream {
                    Stream::Stdout => &[libc::STDOUT_FILENO],
                    Stream::Stderr => &[libc::STDERR_FILENO],
                    Stream::Both => &[libc::STDOUT_FILENO, libc::STDERR_FILENO],
                };
                // SAFETY: 只用 libc 的文件描述符调用，参数都是这里刚拿到、检查过的描述符和本地的数组
                unsafe {
                    let mut pairs = Vec::new();
                    for &target in targets {
                        let original = libc::fcntl(target, libc::F_DUPFD_CLOEXEC, 0);
                        if original < 0 {
                            for (_, o) in pairs {
                                libc::close(o);
                            }
                            return None;
                        }
                        pairs.push((target, original));
                    }
                    let mut fds = [0; 2];
                    if libc::pipe(fds.as_mut_ptr()) != 0 {
                        for (_, o) in pairs {
                            libc::close(o);
                        }
                        return None;
                    }
                    let (read, write) = (fds[0], fds[1]);
                    libc::fcntl(read, libc::F_SETFD, libc::FD_CLOEXEC);
                    libc::fcntl(write, libc::F_SETFD, libc::FD_CLOEXEC);
                    let flags = libc::fcntl(read, libc::F_GETFL);
                    if flags < 0 || libc::fcntl(read, libc::F_SETFL, flags | libc::O_NONBLOCK) < 0 {
                        for (_, o) in pairs {
                            libc::close(o);
                        }
                        libc::close(read);
                        libc::close(write);
                        return None;
                    }
                    for &(target, _) in &pairs {
                        if libc::dup2(write, target) < 0 {
                            for &(t, o) in &pairs {
                                libc::dup2(o, t);
                                libc::close(o);
                            }
                            libc::close(read);
                            libc::close(write);
                            return None;
                        }
                    }
                    Some(Self { targets: pairs, restored: AtomicBool::new(false), read: AtomicI32::new(read), write: AtomicI32::new(write) })
                }
            }

            pub(crate) fn mark_reader_starting(&self) {}

            pub(crate) fn mark_reader_stopped(&self) {}

            fn restore_targets(&self) {
                for &(target, original) in &self.targets {
                    // SAFETY: 两个都是开着的文件描述符
                    unsafe { libc::dup2(original, target) };
                }
            }

            /// 换回原来的标准输出/错误（幂等）
            pub(crate) fn restore(&self) {
                if !self.restored.swap(true, Ordering::AcqRel) {
                    self.restore_targets();
                }
            }

            /// 恢复标准描述符并关闭管道写端，使后台读线程收到 EOF 后退出
            pub(crate) fn close_write(&self) {
                self.restore();
                let write = self.write.swap(-1, Ordering::AcqRel);
                if write >= 0 {
                    // SAFETY: `write` 是由本结构独占持有的有效管道写端描述符，且只关闭一次
                    unsafe { libc::close(write) };
                }
            }

            /// 写到原来的终端（合用时两个本来就是同一个地方）
            pub(crate) fn write_original(&self, mut bytes: &[u8]) {
                let Some(&(_, original)) = self.targets.first() else { return };
                while !bytes.is_empty() {
                    // SAFETY: `original` 是 dup 出来、在 Drop 前一直开着的文件描述符；指针和长度来自同一个切片
                    let n = unsafe { libc::write(original, bytes.as_ptr().cast(), bytes.len()) };
                    if n <= 0 {
                        return;
                    }
                    bytes = &bytes[n as usize..];
                }
            }

            pub(crate) fn to_terminal(&self, f: impl FnOnce()) {
                self.restore_targets();
                f();
                let write = self.write.load(Ordering::Acquire);
                if write >= 0 && !self.restored.load(Ordering::Acquire) {
                    for &(target, _) in &self.targets {
                        // SAFETY: 都是开着的文件描述符，换回管道
                        unsafe { libc::dup2(write, target) };
                    }
                }
            }

            pub(crate) fn sync_drain(&self, captured: &Captured) {
                let mut buf = [0_u8; 16 * 1024];
                captured.drain_local(&mut buf, true);
            }

            pub(crate) fn run_reader(&self, captured: &Captured) {
                let mut buf = [0_u8; 16 * 1024];
                loop {
                    let wait = captured.pending().then_some(IDLE);
                    match self.wait(wait) {
                        Wait::Ready => {
                            if !captured.drain_local(&mut buf, false) {
                                captured.finish_pending();
                                return;
                            }
                        }
                        Wait::Timeout => {
                            captured.drain_local(&mut buf, true);
                        }
                        Wait::Closed => {
                            captured.finish_pending();
                            return;
                        }
                    }
                }
            }

            /// 等到能读（`wait` 是最多等多久）
            fn wait(&self, wait: Option<Duration>) -> Wait {
                loop {
                    let read = self.read.load(Ordering::Acquire);
                    if read < 0 {
                        return Wait::Closed;
                    }
                    let mut poll = libc::pollfd { fd: read, events: libc::POLLIN, revents: 0 };
                    let timeout = wait.map_or(-1, |w| w.as_millis() as libc::c_int);
                    // SAFETY: `poll` 指向本地的一个 pollfd，个数是 1
                    let ready = unsafe { libc::poll(&mut poll, 1, timeout) };
                    match ready {
                        0 => return Wait::Timeout,
                        n if n > 0 => {
                            if poll.revents & libc::POLLNVAL != 0 {
                                return Wait::Closed;
                            }
                            return Wait::Ready;
                        }
                        _ if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted => {}
                        _ => return Wait::Closed,
                    }
                }
            }

            /// 读已经有的，不等：读到几个字节；没有了是 `Some(0)`，读完了（写的一头都关了）、出错是 `None`
            pub(crate) fn read_ready(&self, buf: &mut [u8]) -> Option<usize> {
                loop {
                    let read = self.read.load(Ordering::Acquire);
                    if read < 0 {
                        return None;
                    }
                    // SAFETY: 读进 `buf`，长度就是它的长度
                    let n = unsafe { libc::read(read, buf.as_mut_ptr().cast(), buf.len()) };
                    if n > 0 {
                        return Some(n as usize);
                    }
                    if n == 0 {
                        return None;
                    }
                    match std::io::Error::last_os_error().kind() {
                        std::io::ErrorKind::Interrupted => {}
                        std::io::ErrorKind::WouldBlock => return Some(0),
                        _ => return None,
                    }
                }
            }

        }

        impl Drop for Pipe {
            fn drop(&mut self) {
                self.close_write();
                let read = self.read.swap(-1, Ordering::AcqRel);
                if read >= 0 {
                    // SAFETY: `Pipe` 正在释放（Arc 计数归零，读线程已退出），读端描述符只关闭一次
                    unsafe { libc::close(read) };
                }
                for &(_, original) in &self.targets {
                    // SAFETY: `original` 为 `F_DUPFD_CLOEXEC` 复制出的独立描述符，恢复目标后安全释放
                    unsafe { libc::close(original) };
                }
            }
        }
    }

    #[cfg(windows)]
    mod platform {
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
        use std::sync::{Condvar, Mutex};
        use std::time::{Duration, Instant};

        use windows_sys::Win32::Foundation::{CloseHandle, ERROR_OPERATION_ABORTED, GetLastError, HANDLE, INVALID_HANDLE_VALUE};
        use windows_sys::Win32::Storage::FileSystem::{ReadFile, WriteFile};
        use windows_sys::Win32::System::Console::{GetStdHandle, STD_ERROR_HANDLE, STD_HANDLE, STD_OUTPUT_HANDLE, SetStdHandle};
        use windows_sys::Win32::System::IO::CancelIoEx;
        use windows_sys::Win32::System::Pipes::{CreatePipe, PeekNamedPipe};

        use super::{Captured, Stream};
        use crate::console::IDLE;

        struct WinSync {
            requested: u64,
            completed: u64,
            in_read: bool,
            reader_alive: bool,
            closed: bool,
        }

        enum ReadStep {
            Bytes(usize),
            Interrupted,
            Closed,
        }

        /// 管道、原来的终端（不带控制台的应用里没有）、被换掉的是哪一路。句柄存成数，好在线程之间传
        pub(crate) struct Pipe {
            which: Option<STD_HANDLE>,
            original: Option<usize>,
            restored: AtomicBool,
            read: AtomicUsize,
            write: AtomicUsize,
            sync: Mutex<WinSync>,
            ready: Condvar,
        }

        fn handle(raw: usize) -> HANDLE {
            raw as HANDLE
        }

        /// Windows 上分开换（两个句柄比不出是不是同一个控制台）
        pub(crate) fn same_destination() -> bool {
            false
        }

        impl Pipe {
            pub(crate) fn open(stream: Stream) -> Option<Self> {
                let which = match stream {
                    Stream::Stdout => STD_OUTPUT_HANDLE,
                    Stream::Stderr => STD_ERROR_HANDLE,
                    Stream::Both => return None,
                };
                // SAFETY: 只用 Win32 的句柄调用：标准句柄、刚建的管道，指针都指向本地的变量
                unsafe {
                    let original = GetStdHandle(which);
                    let original = (!original.is_null() && original != INVALID_HANDLE_VALUE).then_some(original as usize);
                    let mut read: HANDLE = std::ptr::null_mut();
                    let mut write: HANDLE = std::ptr::null_mut();
                    if CreatePipe(&mut read, &mut write, std::ptr::null(), 0) == 0 {
                        return None;
                    }
                    if SetStdHandle(which, write) == 0 {
                        CloseHandle(read);
                        CloseHandle(write);
                        return None;
                    }
                    Some(Self {
                        which: Some(which),
                        original,
                        restored: AtomicBool::new(false),
                        read: AtomicUsize::new(read as usize),
                        write: AtomicUsize::new(write as usize),
                        sync: Mutex::new(WinSync { requested: 0, completed: 0, in_read: false, reader_alive: false, closed: false }),
                        ready: Condvar::new(),
                    })
                }
            }

            pub(crate) fn mark_reader_starting(&self) {
                let mut state = self.sync.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                state.reader_alive = true;
            }

            pub(crate) fn mark_reader_stopped(&self) {
                let mut state = self.sync.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                state.reader_alive = false;
                self.ready.notify_all();
            }

            pub(crate) fn restore(&self) {
                if !self.restored.swap(true, Ordering::AcqRel)
                    && let (Some(which), Some(original)) = (self.which, self.original)
                {
                    // SAFETY: 换回这个进程自己的标准句柄
                    unsafe { SetStdHandle(which, handle(original)) };
                }
            }

            /// 恢复标准句柄、关闭写端并取消挂起的阻塞读，使后台读取线程立即唤醒退出
            pub(crate) fn close_write(&self) {
                self.restore();
                {
                    let mut state = self.sync.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                    state.closed = true;
                    self.ready.notify_all();
                }
                let write = self.write.swap(0, Ordering::AcqRel);
                if write != 0 {
                    // SAFETY: `write` 是由 CreatePipe 创建的独立写端句柄，仅关闭一次
                    unsafe { CloseHandle(handle(write)) };
                }
                let read = self.read.load(Ordering::Acquire);
                if read != 0 {
                    // SAFETY: `read` 在 `Drop` 前一直有效，CancelIoEx 仅唤醒阻塞中的 ReadFile
                    unsafe { CancelIoEx(handle(read), std::ptr::null()) };
                }
            }

            pub(crate) fn write_original(&self, mut bytes: &[u8]) {
                let Some(original) = self.original else { return };
                while !bytes.is_empty() {
                    let mut written = 0_u32;
                    // SAFETY: 句柄是开着的；指针和长度来自同一个切片，写了多少写进本地的数
                    let ok = unsafe { WriteFile(handle(original), bytes.as_ptr(), bytes.len().min(u32::MAX as usize) as u32, &mut written, std::ptr::null_mut()) };
                    if ok == 0 || written == 0 {
                        return;
                    }
                    bytes = &bytes[written as usize..];
                }
            }

            pub(crate) fn to_terminal(&self, f: impl FnOnce()) {
                let (Some(which), Some(original)) = (self.which, self.original) else {
                    f();
                    return;
                };
                // SAFETY: 换的是这个进程自己的标准句柄，两个句柄都开着
                unsafe { SetStdHandle(which, handle(original)) };
                f();
                let write = self.write.load(Ordering::Acquire);
                if write != 0 && !self.restored.load(Ordering::Acquire) {
                    // SAFETY: 同上，换回管道
                    unsafe { SetStdHandle(which, handle(write)) };
                }
            }

            /// 通知阻塞读线程排空当前管道数据并等待其完成（避免跨线程并发调用 PeekNamedPipe 触发同步管道阻塞死锁）
            pub(crate) fn sync_drain(&self, _captured: &Captured) {
                let mut state = self.sync.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                if state.closed || !state.reader_alive {
                    return;
                }
                state.requested += 1;
                let target = state.requested;
                self.ready.notify_all();
                while state.completed < target && state.reader_alive && !state.closed {
                    let read = self.read.load(Ordering::Acquire);
                    if state.in_read && read != 0 {
                        // SAFETY: 调用者持有 Arc<Captured>，`read` 保持有效，CancelIoEx 唤醒阻塞 ReadFile
                        unsafe { CancelIoEx(handle(read), std::ptr::null()) };
                    }
                    let (next, _) = self.ready.wait_timeout(state, Duration::from_millis(2)).unwrap_or_else(std::sync::PoisonError::into_inner);
                    state = next;
                }
            }

            /// 后台读取循环：空闲时阻塞 ReadFile（零定时唤醒），仅在存在未闭合行/块的短窗口内等待 IDLE 超时
            pub(crate) fn run_reader(&self, captured: &Captured) {
                struct ExitGuard<'a>(&'a Pipe);
                impl Drop for ExitGuard<'_> {
                    fn drop(&mut self) {
                        self.0.mark_reader_stopped();
                    }
                }
                let _exit = ExitGuard(self);
                let _draining = super::super::Draining::enter();
                let mut buf = [0_u8; 16 * 1024];
                loop {
                    let sync_target = {
                        let state = self.sync.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                        if state.closed {
                            captured.finish_pending();
                            return;
                        }
                        (state.requested > state.completed).then_some(state.requested)
                    };
                    if let Some(target) = sync_target {
                        let open = captured.drain_local(&mut buf, true);
                        let mut state = self.sync.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                        state.completed = state.completed.max(target);
                        self.ready.notify_all();
                        if !open {
                            return;
                        }
                        continue;
                    }
                    if captured.pending() {
                        let deadline = Instant::now() + IDLE;
                        loop {
                            match self.available() {
                                None => {
                                    captured.finish_pending();
                                    return;
                                }
                                Some(n) if n > 0 => {
                                    if !captured.drain_local(&mut buf, false) {
                                        captured.finish_pending();
                                        return;
                                    }
                                    break;
                                }
                                Some(_) => {}
                            }
                            let now = Instant::now();
                            if now >= deadline {
                                captured.finish_pending();
                                break;
                            }
                            let state = self.sync.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                            if state.closed {
                                captured.finish_pending();
                                return;
                            }
                            if state.requested > state.completed {
                                break;
                            }
                            let slice = (deadline - now).min(Duration::from_millis(15));
                            let _ = self.ready.wait_timeout(state, slice);
                        }
                        continue;
                    }
                    {
                        let mut state = self.sync.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                        if state.closed {
                            return;
                        }
                        if state.requested > state.completed {
                            continue;
                        }
                        state.in_read = true;
                    }
                    let step = self.read_blocking(&mut buf);
                    {
                        let mut state = self.sync.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                        state.in_read = false;
                    }
                    match step {
                        ReadStep::Bytes(n) => captured.accept_bytes(&buf[..n]),
                        ReadStep::Interrupted => {}
                        ReadStep::Closed => {
                            captured.finish_pending();
                            return;
                        }
                    }
                }
            }

            /// 管道里有几个字节能读；管道坏了是 `None`（仅在后台读线程调用）
            fn available(&self) -> Option<u32> {
                let read = self.read.load(Ordering::Acquire);
                if read == 0 {
                    return None;
                }
                let mut available = 0_u32;
                // SAFETY: 只看有多少字可读，不读进缓冲（指针是空的），且仅在读线程空闲时调用
                let ok = unsafe { PeekNamedPipe(handle(read), std::ptr::null_mut(), 0, std::ptr::null_mut(), &mut available, std::ptr::null_mut()) };
                (ok != 0).then_some(available)
            }

            /// 阻塞读管道直到有字节到达、被 CancelIoEx 唤醒或写端关闭
            fn read_blocking(&self, buf: &mut [u8]) -> ReadStep {
                let read = self.read.load(Ordering::Acquire);
                if read == 0 {
                    return ReadStep::Closed;
                }
                let mut got = 0_u32;
                // SAFETY: 读进 `buf`，最多其长度；`read` 在读线程退出前保持有效
                let ok = unsafe { ReadFile(handle(read), buf.as_mut_ptr(), buf.len().min(u32::MAX as usize) as u32, &mut got, std::ptr::null_mut()) };
                if ok != 0 && got > 0 {
                    return ReadStep::Bytes(got as usize);
                }
                // SAFETY: GetLastError 无前提条件
                if ok == 0 && unsafe { GetLastError() } == ERROR_OPERATION_ABORTED {
                    return ReadStep::Interrupted;
                }
                ReadStep::Closed
            }

            /// 读已经有的，不等（仅在后台读线程调用）
            pub(crate) fn read_ready(&self, buf: &mut [u8]) -> Option<usize> {
                let read = self.read.load(Ordering::Acquire);
                if read == 0 {
                    return None;
                }
                let available = self.available()?;
                if available == 0 {
                    return Some(0);
                }
                let want = (available as usize).min(buf.len());
                let mut got = 0_u32;
                // SAFETY: 读进 `buf`，最多已有字节与 `buf` 长度的较小值
                let ok = unsafe { ReadFile(handle(read), buf.as_mut_ptr(), want as u32, &mut got, std::ptr::null_mut()) };
                (ok != 0 && got > 0).then_some(got as usize)
            }

        }

        impl Drop for Pipe {
            fn drop(&mut self) {
                self.close_write();
                let read = self.read.swap(0, Ordering::AcqRel);
                if read != 0 {
                    // SAFETY: `Pipe` 正在释放（读线程已退出），读端句柄只关闭一次
                    unsafe { CloseHandle(handle(read)) };
                }
            }
        }
    }

    #[cfg(not(any(unix, windows)))]
    mod platform {
        use super::{Captured, Stream};

        /// 这个平台上不换
        pub(crate) struct Pipe;

        pub(crate) fn same_destination() -> bool {
            false
        }

        impl Pipe {
            pub(crate) fn open(_: Stream) -> Option<Self> {
                None
            }
            pub(crate) fn mark_reader_starting(&self) {}
            pub(crate) fn mark_reader_stopped(&self) {}
            pub(crate) fn close_write(&self) {}
            pub(crate) fn write_original(&self, _: &[u8]) {}
            pub(crate) fn to_terminal(&self, f: impl FnOnce()) {
                f();
            }
            pub(crate) fn sync_drain(&self, _: &Captured) {}
            pub(crate) fn run_reader(&self, _: &Captured) {}
            pub(crate) fn read_ready(&self, _: &mut [u8]) -> Option<usize> {
                None
            }
        }
    }
}

thread_local! {
    /// 这个线程正在读管道（读的时候万一又打了 tracing，不再去读，免得等自己手里的锁）
    static DRAINING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// 正在读管道：丢掉时清掉
struct Draining(bool);

impl Draining {
    fn enter() -> Self {
        Self(DRAINING.with(|d| d.replace(true)))
    }
}

impl Drop for Draining {
    fn drop(&mut self) {
        DRAINING.with(|d| d.set(self.0));
    }
}

/// 打印自己的一条之前：管道里已经写了的先读完、记下（标准输出、标准错误都是），先后才对得上
fn sync() {
    if DRAINING.with(std::cell::Cell::get) {
        return;
    }
    let _ = io::stdout().flush();
    if let Some(terminal) = TERMINAL.get() {
        for captured in [&terminal.stdout, &terminal.stderr].into_iter().flatten() {
            captured.sync_drain();
        }
    }
}

// ---- tracing ----

/// 应用没装订阅者时装的：收应用自己的调试以上、别的提示以上，记下来；框架的警告、错误在调试构建里照旧打到终端
struct ConsoleSubscriber {
    /// 应用自己的模块路径开头（可执行文件的名字，`-` 换成 `_`）
    app: String,
    next_span: AtomicU64,
}

impl ConsoleSubscriber {
    fn new() -> Self {
        let app = std::env::current_exe().ok().and_then(|p| Some(p.file_stem()?.to_string_lossy().replace('-', "_"))).unwrap_or_default();
        Self { app, next_span: AtomicU64::new(1) }
    }

    fn wants(&self, metadata: &Metadata<'_>) -> bool {
        let level = *metadata.level();
        level <= Level::INFO || (level == Level::DEBUG && !self.app.is_empty() && metadata.target().split("::").next() == Some(self.app.as_str()))
    }
}

impl Subscriber for ConsoleSubscriber {
    fn register_callsite(&self, metadata: &'static Metadata<'static>) -> Interest {
        if self.wants(metadata) { Interest::always() } else { Interest::never() }
    }

    fn enabled(&self, metadata: &Metadata<'_>) -> bool {
        self.wants(metadata)
    }

    fn max_level_hint(&self) -> Option<tracing::level_filters::LevelFilter> {
        Some(tracing::level_filters::LevelFilter::DEBUG)
    }

    fn new_span(&self, _: &Attributes<'_>) -> Id {
        Id::from_u64(self.next_span.fetch_add(1, Ordering::Relaxed))
    }

    fn record(&self, _: &Id, _: &Record<'_>) {}

    fn record_follows_from(&self, _: &Id, _: &Id) {}

    fn event(&self, event: &Event<'_>) {
        sync();
        let metadata = event.metadata();
        let mut fields = Fields::default();
        event.record(&mut fields);
        let level = match *metadata.level() {
            Level::ERROR => ConsoleLevel::Error,
            Level::WARN => ConsoleLevel::Warn,
            Level::INFO => ConsoleLevel::Info,
            Level::DEBUG => ConsoleLevel::Debug,
            _ => ConsoleLevel::Trace,
        };
        // 框架的警告、错误照旧打到终端
        if cfg!(debug_assertions) && *metadata.level() <= Level::WARN && metadata.target().starts_with("aureole") {
            let tail: String = fields.fields.iter().map(|(k, v)| format!(" {k}={v}")).collect();
            write_terminal(true, &format!("{:>5} {}: {}{tail}\n", metadata.level(), metadata.target(), fields.message));
        }
        let mut e = entry(level, ConsoleSource::Tracing, fields.message);
        e.target = Some(metadata.target().to_owned());
        e.location = metadata.file().map(|file| source_location(file, metadata.line().unwrap_or(0), 0));
        e.fields = fields.fields;
        e.cause = running_cause();
        push(e);
    }

    fn enter(&self, _: &Id) {}

    fn exit(&self, _: &Id) {}
}

/// 一条 tracing 事件的消息和其余字段
#[derive(Default)]
struct Fields {
    message: String,
    fields: Vec<(String, String)>,
}

impl Visit for Fields {
    fn record_str(&mut self, field: &Field, value: &str) {
        if field.name() == "message" {
            self.message.push_str(value);
        } else {
            self.fields.push((field.name().to_owned(), format!("{value:?}")));
        }
    }

    fn record_debug(&mut self, field: &Field, value: &dyn fmt::Debug) {
        if field.name() == "message" {
            let _ = write!(self.message, "{value:?}");
        } else {
            self.fields.push((field.name().to_owned(), format!("{value:?}")));
        }
    }
}

// ---- panic ----

fn install_panic_hook() {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        sync();
        let payload = info.payload();
        let message = payload.downcast_ref::<&str>().map(|s| (*s).to_owned()).or_else(|| payload.downcast_ref::<String>().cloned()).unwrap_or_else(|| "（panic 带的不是文字）".to_owned());
        let mut e = entry(ConsoleLevel::Error, ConsoleSource::Panic, message);
        e.location = info.location().map(|l| source_location(l.file(), l.line(), l.column()));
        // 当场解析：应用可能马上退出，等不了后台
        e.stack = finish(crate::symbols::resolve_now(crate::symbols::capture()));
        e.cause = running_cause();
        push(e);
        // 原来的钩子往标准错误写：这时候写回终端，不再记一遍
        match TERMINAL.get().and_then(|t| t.stderr.as_ref()) {
            Some(stderr) => stderr.to_terminal(|| previous(info)),
            None => previous(info),
        }
        // 主线程 panic 了应用多半要退出：赶紧发出去
        if on_main_thread() {
            crate::agent::flush_console_now();
        }
    }));
}

/// 解析好的调用栈：去掉记调用栈自己的那几层，最多 [`MAX_FRAMES`] 层，标出应用自己的代码
fn finish(resolved: Vec<crate::symbols::Resolved>) -> Vec<StackFrame> {
    let mut frames: Vec<StackFrame> = resolved.into_iter().map(|r| crate::symbols::frame(r, source_location)).collect();
    let skip = frames.iter().take_while(|f| capturing(&f.function)).count();
    frames.drain(..skip);
    frames.truncate(MAX_FRAMES);
    for frame in &mut frames {
        frame.app = is_app(&frame.function, frame.location.as_ref());
    }
    frames
}

/// 记调用栈自己的几层。按模块的前缀认，这些模块里的测试函数不算：测试里直接抓调用栈，测试函数自己就是"调用的地方"
/// （不然 Windows 上测试函数被当成记调用栈的几层去掉，留下的第一层是标准库的 `FnOnce::call_once<…测试函数名…>`）
fn capturing(function: &str) -> bool {
    const PREFIXES: [&str; 11] = [
        "backtrace::",
        "std::backtrace",
        "aureole_devtools::console",
        "<aureole_devtools::console",
        "aureole_devtools::symbols",
        "aureole_core::console",
        "std::panicking",
        "core::panicking",
        "<alloc::boxed::Box",
        "rust_begin_unwind",
        "__rustc",
    ];
    !function.contains("::tests::") && PREFIXES.iter().any(|p| function.starts_with(p))
}

/// 是否属于外部依赖（cargo 缓存）或标准库/编译器源码路径，同时兼容 `/` 与 `\` 分隔符
fn is_external_source(file: &str) -> bool {
    if file.starts_with("/rustc") || file.starts_with("\\rustc") {
        return true;
    }
    let mut parts = file.split(['/', '\\']);
    let mut saw_prefix = false;
    while let Some(part) = parts.next() {
        if saw_prefix && (part == ".cargo" || part == "rustc") && parts.clone().next().is_some() {
            return true;
        }
        saw_prefix = true;
    }
    false
}

/// 应用自己的代码：不是框架、标准库、别的库的
fn is_app(function: &str, location: Option<&SourceLocation>) -> bool {
    const NOT_APP: [&str; 16] =
        ["std::", "core::", "alloc::", "aureole", "reactive::", "animation::", "scene::", "tracing", "winit::", "<", "__", "_main", "main", "start", "objc", "devtools::"];
    if NOT_APP.iter().any(|p| function.starts_with(p)) && !function.contains("::main") {
        return false;
    }
    // 别的库（cargo 的缓存里）、标准库的源码
    !location.is_some_and(|l| l.framework || is_external_source(&l.file))
}

// ---- aureole::console ----

struct ConsoleSink;

impl console::Sink for ConsoleSink {
    fn log(&self, site: Site, text: String, types: Vec<(&'static str, &'static str)>) {
        sync();
        write_terminal(false, &format!("{}\n", plain(&text)));
        let mut e = entry(ConsoleLevel::Info, ConsoleSource::Console, text);
        e.location = Some(source_location(site.file, site.line, site.column));
        e.function = Some(site.function.to_owned()).filter(|f| !f.is_empty());
        e.types = types.into_iter().map(|(expr, ty)| (expr.to_owned(), ty.to_owned())).collect();
        e.cause = running_cause();
        push(e);
    }

    fn trace(&self, site: Site, text: String) {
        // 只抓地址（约 0.1 ms），解析放到后台线程
        let backtrace = crate::symbols::capture();
        sync();
        let said = if text.is_empty() { "到这里了".to_owned() } else { plain(&text) };
        write_terminal(true, &format!("{said}（{}:{}，{}）\n", site.file, site.line, site.function));
        let mut e = entry(ConsoleLevel::Info, ConsoleSource::Console, text);
        e.location = Some(source_location(site.file, site.line, site.column));
        e.function = Some(site.function.to_owned()).filter(|f| !f.is_empty());
        e.cause = running_cause();
        let seq = record(e, true);
        crate::symbols::resolve_later(backtrace, move |resolved| fill_stack(seq, finish(resolved)));
    }

    fn stopwatch(&self, site: Site, name: &str, start: f64, duration: Duration) {
        let ms = duration.as_secs_f64() * 1000.0;
        let mut e = entry(ConsoleLevel::Info, ConsoleSource::Console, String::new());
        e.time = start + duration.as_secs_f64();
        e.location = Some(source_location(site.file, site.line, site.column));
        e.stopwatch = Some((name.to_owned(), ms));
        e.cause = running_cause();
        push(e);
    }

    fn watch(&self, id: u64, name: &str, value: String, signal: Option<u64>, at: &'static Location<'static>) {
        let changed = {
            let mut buffer = lock();
            let location = source_location(at.file(), at.line(), at.column());
            let main = on_main_thread();
            buffer.record_watch(id, name, value, signal, location, host_now(), |sig| !main || reactive::inspect::node(sig).is_some())
        };
        if changed {
            wake();
        }
    }
}

/// 去掉链接的记号，只留显示的字（写到终端用）
fn plain(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut in_link = false;
    let mut showing = true;
    for c in text.chars() {
        match c {
            '\u{E000}' => {
                in_link = true;
                showing = false;
            }
            '\u{E001}' if in_link => showing = true,
            '\u{E002}' if in_link => {
                in_link = false;
                showing = true;
            }
            c if showing => out.push(c),
            _ => {}
        }
    }
    out
}
