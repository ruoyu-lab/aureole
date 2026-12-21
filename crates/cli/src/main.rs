//! cargo aureole 项目开发命令。

use std::env;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, ExitStatus};
use std::sync::mpsc;
use std::time::Duration;

use notify::{Event, RecursiveMode, Watcher};

const HELP: &str = "Aureole 开发工具
  cargo aureole new <目录> [--framework <aureole 包目录> | --registry]
  cargo aureole dev [项目目录]
  cargo aureole check [项目目录]
  cargo aureole preview [项目目录] [--output <图片.png>] [--size 460x380]... [--theme light|dark|both] [--watch]

默认在当前目录开发。dev 监听 Rust 源码，应用负责视图和样式热更新。
check 依次编译静态和开发配置。preview 使用 CPU 离屏渲染，无需打开窗口。";

type Result<T> = std::result::Result<T, String>;

fn main() -> ExitCode {
    let mut args = env::args_os().skip(1).peekable();
    if args.peek().is_some_and(|s| s == "aureole") {
        args.next();
    }
    match run(args.collect()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("Aureole · {error}");
            ExitCode::FAILURE
        }
    }
}

fn run(args: Vec<OsString>) -> Result<()> {
    let mut args = args.into_iter();
    let Some(command) = args.next() else {
        println!("{HELP}");
        return Ok(());
    };
    let command = command.to_str().ok_or("命令名不是 UTF-8")?;
    match command {
        "--help" | "-h" => {
            println!("{HELP}");
            return Ok(());
        }
        "--version" | "-V" => {
            println!("cargo-aureole {}", env!("CARGO_PKG_VERSION"));
            return Ok(());
        }
        "new" | "dev" | "check" | "preview" => {}
        _ => return Err(format!("未知命令 {command}\n{HELP}")),
    }
    let mut dir = None;
    let mut framework = None;
    let mut output = PathBuf::from("preview.png");
    let mut sizes = Vec::new();
    let mut theme = None;
    let mut watch = false;
    while let Some(arg) = args.next() {
        let mut value =
            || args.next().filter(|v| !v.to_string_lossy().starts_with("--")).ok_or_else(|| format!("{} 缺少参数", arg.display()));
        match arg.to_str() {
            Some("--framework") if command == "new" && framework.is_none() => framework = Some(Some(PathBuf::from(value()?))),
            Some("--registry") if command == "new" && framework.is_none() => framework = Some(None),
            Some("--output") if command == "preview" => output = PathBuf::from(value()?),
            Some("--size") if command == "preview" => sizes.push(value()?),
            Some("--theme") if command == "preview" && theme.is_none() => {
                let choice = value()?;
                if !matches!(choice.to_str(), Some("light" | "dark" | "both")) { return Err("主题可选 light、dark 或 both".into()); }
                theme = Some(choice);
            }
            Some("--watch") if command == "preview" => watch = true,
            Some("-h" | "--help") => {
                println!("{HELP}");
                return Ok(());
            }
            Some(s) if s.starts_with('-') => return Err(format!("无效选项 {s}\n{HELP}")),
            _ if dir.is_none() => dir = Some(PathBuf::from(arg)),
            _ => return Err(format!("多余的参数 {}\n{HELP}", arg.display())),
        }
    }
    if command == "new" {
        let dir = dir.ok_or("请指定新项目目录")?;
        let local = Path::new(env!("CARGO_MANIFEST_DIR")).with_file_name("aureole");
        let package = framework.unwrap_or_else(|| local.join("Cargo.toml").is_file().then_some(local));
        return create(&dir, package.as_deref());
    }
    let root = fs::canonicalize(dir.unwrap_or_else(|| ".".into())).map_err(|e| e.to_string())?;
    if !root.join("Cargo.toml").is_file() {
        return Err(format!("{} 下没有 Cargo.toml", root.display()));
    }
    match command {
        "dev" => develop(&root),
        "check" => {
            execute(cargo(&root).args(["check", "--all-targets"]))?;
            execute(cargo(&root).args(["check", "--all-targets", "--features", "dev"]))
        }
        "preview" => {
            let output = std::path::absolute(output).map_err(|e| e.to_string())?;
            if output.extension().is_none_or(|e| !e.eq_ignore_ascii_case("png")) {
                return Err("预览文件请使用 .png 扩展名".into());
            }
            let mut job = cargo(&root);
            job.args(["run", "--quiet", "--features", "aureole/agent", "--", "--aureole-agent", "snap"]).arg(output).arg("--cpu");
            for size in sizes { job.arg("--size").arg(size); }
            if let Some(theme) = theme { job.arg("--theme").arg(theme); }
            if !watch { return execute(&mut job); }
            let (_watcher, changes) = subscribe(&root)?;
            loop {
                let timer = std::time::Instant::now();
                match execute(&mut job) {
                    Ok(()) => println!("预览已更新，耗时 {:?}", timer.elapsed()),
                    Err(err) => eprintln!("预览失败，等待修正。{err}"),
                }
                loop {
                    let event = changes.recv().map_err(|e| e.to_string())?;
                    if relevant(&event, true) { break; }
                }
                while changes.recv_timeout(Duration::from_millis(40)).is_ok() {}
            }
        }
        _ => unreachable!(),
    }
}

fn create(dir: &Path, package: Option<&Path>) -> Result<()> {
    let name = dir.file_name().and_then(|n| n.to_str()).ok_or("无效项目目录")?;
    if !name.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
        || !name.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))
        || matches!(name, "_" | "build" | "deps" | "examples" | "incremental" | "aureole")
    {
        return Err("项目名请以英文字母或下划线开头，只使用字母、数字、连字符和下划线，并避开保留名称".into());
    }
    let source = if let Some(package) = package {
        let path = fs::canonicalize(package).map_err(|e| format!("无法定位框架 {}，{e}", package.display()))?;
        let manifest = fs::read_to_string(path.join("Cargo.toml")).map_err(|e| e.to_string())?;
        if !manifest.lines().any(|line| line.trim() == "name = \"aureole\"") {
            return Err("--framework 需要指向 aureole 包目录，例如 crates/aureole".into());
        }
        let path = path.to_str().filter(|s| !s.chars().any(char::is_control)).ok_or("框架路径包含无效字符")?;
        format!("path = {path:?}")
    } else {
        format!("version = \"={}\"", env!("CARGO_PKG_VERSION"))
    };
    let manifest = format!(
        r#"[package]
name = "{name}"
version = "0.1.0"
edition = "2024"
rust-version = "1.92"

[workspace]

[features]
dev = ["aureole/devtools"]

[dependencies]
aureole = {{ {source}, features = ["markup"] }}

[profile.dev]
incremental = true
debug = "line-tables-only"

[profile.dev.package."*"]
opt-level = 3

[profile.release]
codegen-units = 1
lto = "thin"
"#
    );
    fs::create_dir(dir).map_err(|e| format!("无法新建 {}，{e}", dir.display()))?;
    fs::create_dir(dir.join("src")).map_err(|e| e.to_string())?;
    for (file, contents) in [
        ("Cargo.toml", manifest.as_str()),
        ("src/main.rs", include_str!("template/main.rs.in")),
        ("src/main.aur", include_str!("template/main.aur")),
        ("src/main.aurs", include_str!("template/main.aurs")),
        (".gitignore", "/target\n/preview.png\n"),
    ] {
        fs::write(dir.join(file), contents).map_err(|e| format!("写入 {file} 失败，{e}"))?;
    }
    println!("已创建 {}\n应用依赖 {source}\n运行 cargo aureole dev \"{}\" 启动开发", dir.display(), dir.display());
    Ok(())
}

fn cargo(root: &Path) -> Command {
    let mut command = Command::new(env::var_os("CARGO").unwrap_or_else(|| "cargo".into()));
    command.current_dir(root);
    command
}

fn execute(command: &mut Command) -> Result<()> {
    let status = command.status().map_err(|e| format!("启动 Cargo 失败，{e}"))?;
    success(status)
}

fn success(status: ExitStatus) -> Result<()> {
    if status.success() { Ok(()) } else { Err(format!("Cargo 退出，{status}")) }
}

fn relevant(event: &Event, failed: bool) -> bool {
    !event.kind.is_access()
        && event.paths.iter().any(|p| {
            p.file_name().is_some_and(|n| n == "Cargo.toml")
                || matches!(p.extension().and_then(|s| s.to_str()), Some("rs"))
                || failed && matches!(p.extension().and_then(|s| s.to_str()), Some("aur" | "aurs"))
        })
}

fn subscribe(root: &Path) -> Result<(notify::RecommendedWatcher, mpsc::Receiver<Event>)> {
    let (tx, rx) = mpsc::channel();
    let mut watcher = notify::recommended_watcher(move |event: notify::Result<Event>| match event {
        Ok(event) => {
            let _ = tx.send(event);
        }
        Err(e) => eprintln!("文件监听错误，{e}"),
    })
    .map_err(|e| e.to_string())?;
    for (path, mode) in [(root.join("src"), RecursiveMode::Recursive), (root.to_owned(), RecursiveMode::NonRecursive)] {
        watcher.watch(&path, mode).map_err(|e| format!("无法监听 {}，{e}", path.display()))?;
    }
    Ok((watcher, rx))
}

fn develop(root: &Path) -> Result<()> {
    let (_watcher, rx) = subscribe(root)?;
    let build = || {
        let timer = std::time::Instant::now();
        let result = execute(cargo(root).args(["build", "--features", "dev"]));
        eprintln!("Rust 构建耗时 {:?}", timer.elapsed());
        result
    };
    // Windows 重启会换进程号，由此处接手下一次启动，保持同一组源码订阅。
    #[cfg(windows)]
    let handoff = {
        let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos();
        env::temp_dir().join(format!("aureole-dev-{}-{stamp}.txt", std::process::id()))
    };
    let launch = || {
        let mut cmd = cargo(root);
        cmd.args(["run", "--quiet", "--features", "dev"]);
        #[cfg(windows)]
        {
            cmd.env("AUREOLE_DEV_HANDOFF", &handoff);
            if handoff.is_file() {
                cmd.env("AUREOLE_RESTORE", &handoff);
            }
        }
        cmd.spawn().map_err(|e| e.to_string())
    };
    let mut app = None;
    let mut failed = false;
    let mut pending = true;
    loop {
        if pending {
            failed = build().is_err();
            if failed {
                eprintln!("编译未通过，保存修正后将自动重试。");
            } else if app.is_none() {
                app = Some(launch()?);
            }
        }
        if let Some(child) = &mut app
            && let Some(status) = child.try_wait().map_err(|e| e.to_string())?
        {
            #[cfg(windows)]
            if status.success() && handoff.is_file() {
                app = Some(launch()?);
                pending = false;
                continue;
            }
            return success(status);
        }
        pending = false;
        if let Ok(first) = rx.recv_timeout(Duration::from_millis(200)) {
            pending = relevant(&first, failed);
            while let Ok(event) = rx.recv_timeout(Duration::from_millis(35)) {
                pending |= relevant(&event, failed);
            }
        }
    }
}
