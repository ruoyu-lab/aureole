//! 安装程序的入口：读自己带的安装包，看命令行，开窗口或者不开窗口地运行。

use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use aureole::prelude::*;

use crate::engine::{InstallOptions, Step, UNINSTALLER_NAME};
use crate::package::Package;
use crate::session::{Mode, Session, State, StepFactory, run_engine};
use crate::system::default_directory;
use crate::{CancelToken, Error};

/// 命令行
#[derive(Debug, Default, PartialEq, Eq)]
struct Command {
    /// `--silent`、`/S`：不开窗口
    silent: bool,
    /// `--dir 目录`、`/D=目录`：装到哪里（卸载时是装在哪里）
    directory: Option<PathBuf>,
    /// `--no-desktop-shortcut`
    no_desktop_shortcut: bool,
    /// `--no-menu-shortcut`
    no_menu_shortcut: bool,
    /// 内部用：卸载程序把自己拷到临时目录之后再启动时带的
    relocated: bool,
}

fn parse_command(args: impl IntoIterator<Item = String>) -> Result<Command, String> {
    let mut command = Command::default();
    let mut args = args.into_iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--silent" | "/S" => command.silent = true,
            "--dir" => command.directory = Some(args.next().ok_or("--dir 后面要写目录")?.into()),
            "--no-desktop-shortcut" => command.no_desktop_shortcut = true,
            "--no-menu-shortcut" => command.no_menu_shortcut = true,
            "--relocated" => command.relocated = true,
            other => match other.strip_prefix("--dir=").or_else(|| other.strip_prefix("/D=")) {
                Some(directory) => command.directory = Some(directory.into()),
                None => return Err(format!("不认识的参数 {other}（--silent、--dir 目录、--no-desktop-shortcut、--no-menu-shortcut）")),
            },
        }
    }
    Ok(command)
}

/// 安装程序的入口
///
/// ```no_run
/// use aureole_installer::{Setup, Wizard};
///
/// fn main() -> std::process::ExitCode {
///     Setup::new().run(|session| Wizard::new().build(session))
/// }
/// ```
///
/// 命令行：`--silent`（或 `/S`）不开窗口，`--dir 目录` 指定目录，`--no-desktop-shortcut`、`--no-menu-shortcut`。退出码 0 是成功
#[must_use]
pub struct Setup {
    package: Option<Package>,
    directory: Option<PathBuf>,
    args: Option<Vec<String>>,
    factories: Vec<StepFactory>,
    configure: Option<Box<dyn FnOnce(Window) -> Window>>,
}

impl Default for Setup {
    fn default() -> Self {
        Self::new()
    }
}

impl Setup {
    /// 用这个程序自己带的安装包（`cargo bundle --format installer` 接在后面的）
    pub fn new() -> Self {
        Self { package: None, directory: None, args: None, factories: Vec::new(), configure: None }
    }

    /// 用指定的安装包：写界面时不打包就能运行
    pub fn package(mut self, package: Package) -> Self {
        self.package = Some(package);
        self
    }

    /// 用这些参数代替进程的命令行：程序自己还有别的参数时（不认识的参数会报错）
    pub fn args(mut self, args: impl IntoIterator<Item = String>) -> Self {
        self.args = Some(args.into_iter().collect());
        self
    }

    /// 默认装到哪里。命令行的 `--dir` 优先
    pub fn directory(mut self, directory: impl Into<PathBuf>) -> Self {
        self.directory = Some(directory.into());
        self
    }

    /// 加一个自定义的步骤：解压和系统集成之后运行，失败时跟着回滚，卸载时也会调用。
    /// 传的是怎么新建它：重试时要一个新的
    pub fn step<S: Step + 'static>(mut self, make: impl Fn() -> S + Send + Sync + 'static) -> Self {
        self.factories.push(Arc::new(move || Box::new(make())));
        self
    }

    /// 改窗口：大小、标题、材质
    pub fn window(mut self, configure: impl FnOnce(Window) -> Window + 'static) -> Self {
        self.configure = Some(Box::new(configure));
        self
    }

    /// 运行，`ui` 建界面（默认的 [`Wizard`](crate::Wizard) 或者自己的）。`--silent` 时不开窗口，不调用它
    pub fn run(self, ui: impl FnOnce(Session) -> Element + 'static) -> ExitCode {
        match self.prepare() {
            Ok(Prepared::Handled(code)) => code,
            Ok(Prepared::Window { session, relocated }) => {
                let session = *session;
                let title = format!("{} {}", session.manifest().name, session.manifest().version);
                let configure = self.configure;
                // 退出前记下卸载到了哪一步：只有卸完了才删原来的卸载程序
                let cleanup = std::rc::Rc::new(std::cell::Cell::new(Cleanup::CopyOnly));
                let record = cleanup.clone();
                App::new(move || ui(session))
                    .on_exit(move || record.set(Cleanup::after(&session.state().get_untracked())))
                    .window(move |window| {
                        // 关窗口时还在装：先取消，撤销完了再关。不然进程没了，装到一半的留在那里
                        let window = window.title(title).size(620, 440).resizable(false).on_close_request(move |request: &aureole::CloseRequest| {
                            if session.state().get_untracked() == State::Running {
                                session.cancel();
                                request.prevent_builtin(aureole::Builtin::CLOSE);
                            }
                        });
                        match configure {
                            Some(configure) => configure(window),
                            None => window,
                        }
                    })
                    .run();
                if let Some(directory) = relocated {
                    delete_self_later(&directory, cleanup.get());
                }
                ExitCode::SUCCESS
            }
            Err(message) => {
                report(&message);
                ExitCode::from(2)
            }
        }
    }

    fn prepare(&self) -> Result<Prepared, String> {
        let command = match &self.args {
            Some(args) => parse_command(args.iter().cloned())?,
            None => parse_command(std::env::args().skip(1))?,
        };
        let package = match &self.package {
            Some(package) => package.clone(),
            None => Package::current().map_err(|e| e.to_string())?,
        };
        let mode = if package.manifest().uninstaller { Mode::Uninstall } else { Mode::Install };
        let directory = match (&command.directory, mode) {
            (Some(directory), _) => Some(directory.clone()),
            (None, Mode::Uninstall) => Some(std::env::current_exe().ok().and_then(|exe| exe.parent().map(PathBuf::from)).ok_or("找不到程序自己在哪")?),
            (None, Mode::Install) => self.directory.clone(),
        };
        // 卸载程序要删掉自己所在的目录：Windows 上运行中的程序删不掉，拷到临时目录再运行
        if mode == Mode::Uninstall
            && !command.relocated
            && cfg!(windows)
            && let Some(directory) = &directory
        {
            return relocate(directory, &command).map(Prepared::Handled).map_err(|e| e.to_string());
        }
        if command.silent {
            let directory = directory.unwrap_or_else(|| default_directory(package.manifest()));
            let succeeded = run_silent(package, mode, directory.clone(), &command, &self.factories);
            if command.relocated {
                // 卸载失败（已经撤销）时原来的卸载程序要留着，下次还能卸
                delete_self_later(&directory, if succeeded { Cleanup::Installation } else { Cleanup::CopyOnly });
            }
            return Ok(Prepared::Handled(if succeeded { ExitCode::SUCCESS } else { ExitCode::FAILURE }));
        }
        let session = Session::new(package, mode, directory, self.factories.clone());
        session.menu_shortcut().set(!command.no_menu_shortcut);
        session.desktop_shortcut().set(!command.no_desktop_shortcut);
        let relocated = command.relocated.then(|| session.directory().get_untracked());
        Ok(Prepared::Window { session: Box::new(session), relocated })
    }
}

enum Prepared {
    Handled(ExitCode),
    Window {
        session: Box<Session>,
        /// 这是卸载程序拷到临时目录的那份：结束时收拾这个目录
        relocated: Option<PathBuf>,
    },
}

/// 不开窗口地装或卸，成功时返回真（失败的原因打到标准错误）
fn run_silent(package: Package, mode: Mode, directory: PathBuf, command: &Command, factories: &[StepFactory]) -> bool {
    let options = InstallOptions { directory, menu_shortcut: !command.no_menu_shortcut, desktop_shortcut: !command.no_desktop_shortcut, register: true };
    let steps = factories.iter().map(|make| make()).collect();
    match run_engine(mode, package, options, steps, &CancelToken::default(), |_| {}) {
        Ok(()) => true,
        Err(error) => {
            report(&error.to_string());
            false
        }
    }
}

/// 临时目录里的卸载程序结束时收拾到哪一步
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Cleanup {
    /// 只删临时的这份：没卸（关了窗口、取消）、卸载失败（已经撤销）时，原来的 `uninstall.exe` 留着，
    /// 应用还在，"应用和功能"里的卸载还要用它
    CopyOnly,
    /// 卸完了：再删原来的 `uninstall.exe`，安装目录空了就删目录
    Installation,
}

impl Cleanup {
    /// 卸载停在 `state` 时收拾到哪一步：只有完成了才动安装目录
    fn after(state: &State) -> Self {
        if *state == State::Done { Self::Installation } else { Self::CopyOnly }
    }
}

/// 把卸载程序拷到临时目录，从那里再启动，这个进程结束
fn relocate(directory: &std::path::Path, command: &Command) -> Result<ExitCode, Error> {
    let exe = std::env::current_exe().map_err(|e| Error::NotAPackage(format!("找不到程序自己：{e}")))?;
    let copy = std::env::temp_dir().join(format!("aureole-{}-{UNINSTALLER_NAME}", std::process::id()));
    std::fs::copy(&exe, &copy).map_err(|e| Error::io(&copy, e))?;
    let mut child = std::process::Command::new(&copy);
    child.arg("--relocated").arg("--dir").arg(directory);
    if command.silent {
        child.arg("--silent");
    }
    let mut child = child.spawn().map_err(|e| Error::io(&copy, e))?;
    if command.silent {
        // 调用方（脚本）靠退出码判断：等它结束
        let status = child.wait().map_err(|e| Error::io(&copy, e))?;
        return Ok(if status.success() { ExitCode::SUCCESS } else { ExitCode::FAILURE });
    }
    Ok(ExitCode::SUCCESS)
}

/// 临时目录里的卸载程序结束之后收拾：删掉自己；卸完了的话（[`Cleanup::Installation`]）再删原来的 `uninstall.exe`
/// （`--silent` 时它一直开着，等这边的退出码，卸载时删不掉）和空了的安装目录。
/// Windows 上运行中的程序删不掉，让命令行等它们都退出了再删
fn delete_self_later(directory: &std::path::Path, cleanup: Cleanup) {
    #[cfg(windows)]
    if let Ok(exe) = std::env::current_exe()
        && let Some(plan) = cleanup_plan(&exe, directory, cleanup)
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let cmd_exe = std::env::var_os("SystemRoot")
            .map(|root| PathBuf::from(root).join("System32\\cmd.exe"))
            .unwrap_or_else(|| PathBuf::from("cmd"));
        // `/d` 禁用注册表 AutoRun，`/v:on` 开启延迟展开；所有路径经环境变量隔离传入，绝不拼进命令串
        // 引号要原样交给 cmd：标准库的转义（\"）它不认
        // 输出不接到调用的人那里：否则它要等这个命令结束才读完（多等两秒），还会看到 rmdir 的报错
        let mut command = std::process::Command::new(cmd_exe);
        command
            .args(["/d", "/v:on", "/c"])
            .raw_arg(plan.script)
            .creation_flags(CREATE_NO_WINDOW)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        for (key, value) in plan.envs {
            command.env(key, value);
        }
        let _ = command.spawn();
    }
    #[cfg(not(windows))]
    let _ = (directory, cleanup);
}

#[cfg_attr(not(windows), allow(dead_code, reason = "只有 Windows 的卸载程序要这样收拾"))]
const CLEANUP_ENV_EXE: &str = "AUREOLE_CLEANUP_EXE";
#[cfg_attr(not(windows), allow(dead_code, reason = "只有 Windows 的卸载程序要这样收拾"))]
const CLEANUP_ENV_UNINSTALLER: &str = "AUREOLE_CLEANUP_UNINSTALLER";
#[cfg_attr(not(windows), allow(dead_code, reason = "只有 Windows 的卸载程序要这样收拾"))]
const CLEANUP_ENV_DIR: &str = "AUREOLE_CLEANUP_DIR";

/// 收拾命令的隔离计划：命令模板完全固定，路径通过环境变量传给 `cmd /d /v:on /c`（延迟展开不重解析 `&`/`|`/`%`）
#[cfg_attr(not(windows), allow(dead_code, reason = "只有 Windows 的卸载程序要这样收拾"))]
#[derive(Debug, PartialEq, Eq)]
struct CleanupPlan {
    script: &'static str,
    envs: Vec<(&'static str, PathBuf)>,
}

/// 路径里不得含双引号、通配符、重定向/管道符或控制字符（Windows 文件路径本身禁止，且会干扰 `del`/`rmdir`）
#[cfg_attr(not(windows), allow(dead_code, reason = "只有 Windows 的卸载程序要这样收拾"))]
fn is_safe_cleanup_path(path: &std::path::Path) -> bool {
    let Some(text) = path.to_str() else { return false };
    !text.is_empty() && !text.chars().any(|c| c.is_control() || matches!(c, '"' | '*' | '?' | '<' | '>' | '|'))
}

/// 收拾用的隔离命令计划：等两秒，删临时的这份；卸完了的话再删原来的卸载程序，目录空了就删目录
/// （`rmdir` 不带 `/s`，有别的文件时不动）。若安装目录含非法字符，降级为只删临时副本
#[cfg_attr(not(windows), allow(dead_code, reason = "只有 Windows 的卸载程序要这样收拾"))]
fn cleanup_plan(exe: &std::path::Path, directory: &std::path::Path, cleanup: Cleanup) -> Option<CleanupPlan> {
    if !is_safe_cleanup_path(exe) {
        return None;
    }
    let copy_only = CleanupPlan {
        script: "ping -n 3 127.0.0.1 >nul & del /q \"!AUREOLE_CLEANUP_EXE!\"",
        envs: vec![(CLEANUP_ENV_EXE, exe.to_path_buf())],
    };
    match cleanup {
        Cleanup::CopyOnly => Some(copy_only),
        Cleanup::Installation => {
            if !is_safe_cleanup_path(directory) {
                return Some(copy_only);
            }
            let uninstaller = directory.join(UNINSTALLER_NAME);
            if !is_safe_cleanup_path(&uninstaller) {
                return Some(copy_only);
            }
            Some(CleanupPlan {
                script: "ping -n 3 127.0.0.1 >nul & del /q \"!AUREOLE_CLEANUP_EXE!\" & del /q \"!AUREOLE_CLEANUP_UNINSTALLER!\" & rmdir \"!AUREOLE_CLEANUP_DIR!\"",
                envs: vec![
                    (CLEANUP_ENV_EXE, exe.to_path_buf()),
                    (CLEANUP_ENV_UNINSTALLER, uninstaller),
                    (CLEANUP_ENV_DIR, directory.to_path_buf()),
                ],
            })
        }
    }
}

/// 打印原因（`--silent` 时调用方看标准错误；开窗口之前出的错，比如不是安装包）
fn report(message: &str) {
    #[allow(clippy::print_stderr, reason = "安装程序没有日志的接收方，这是唯一留下原因的地方")]
    {
        eprintln!("{message}");
    }
}
