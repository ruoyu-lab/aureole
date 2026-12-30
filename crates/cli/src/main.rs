//! cargo aureole 项目开发命令。

mod build;
mod doctor;
mod visual;
mod locales;
mod watch;

use std::env;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, ExitStatus};

use watch::subscribe;

const HELP: &str = "Aureole 开发工具
  cargo aureole new --list\n  cargo aureole new <目录> [--name <包名>] [--template counter|minimal|settings] [--framework <aureole 包目录> | --registry]
  cargo aureole doctor [--target desktop|wasm|ios|ios-sim|android] [--json] [--report <路径>]
  cargo aureole test-ui [目录] [--offline] [--locked] [--update] [--bin 名称] [--recording 诊断.json]
  cargo aureole locales <文案句柄名> <源码目录> [语言.ftl ...]
  cargo aureole dev [项目目录] [--bin <目标>] [--offline] [--locked]
  cargo aureole check [项目目录] [--bin <目标>] [--offline] [--locked]
  cargo aureole preview [项目目录] [--bin <目标>] [--offline] [--locked] [--output <图片.png>] [--size 460x380]... [--theme light|dark|both] [--watch]

默认在当前目录开发。dev 监听 Rust 源码，应用负责视图和样式热更新。
doctor 的可选工具缺失只产生警告。--report 创建脱敏 JSON 报告，不覆盖已有文件。
check 依次检查静态和开发配置。默认覆盖全部目标，--bin 只检查指定程序。preview 使用 CPU 离屏渲染，无需打开窗口。";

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
        "doctor" => return doctor::run(args),
        "test-ui" => return visual::run(args),
        "locales" => return locales::run(args),
        "new" | "dev" | "check" | "preview" => {}
        _ => return Err(format!("未知命令 {command}\n{HELP}")),
    }
    if command == "new" && matches!(args.as_slice(), [flag] if flag == "--list") {
        for entry in Template::ALL {
            println!("{}\t{}", entry.name(), entry.description());
        }
        return Ok(());
    }
    let mut flags = build::Flags::default();
    let mut dir = None;
    let mut bin = None;
    let mut framework = None;
    let mut template = None;
    let mut name = None;
    let mut output = None;
    let mut sizes = Vec::new();
    let mut theme = None;
    let mut watch = false;
    while let Some(arg) = args.next() {
        let mut value =
            || args.next().filter(|v| !v.to_string_lossy().starts_with("--")).ok_or_else(|| format!("{} 缺少参数", arg.display()));
        match arg.to_str() {
            Some(s) if command != "new" && flags.take(s) => {}
            Some("--bin") if matches!(command, "dev" | "preview" | "check") && bin.is_none() => {
                let name = value()?.into_string().map_err(|_| "目标名称不是 UTF-8")?;
                if name.trim().is_empty() || name.starts_with('-') {
                    return Err("--bin 需要一个可执行目标名，如 --bin hello".into());
                }
                bin = Some(name);
            }
            Some("--name") if command == "new" && name.is_none() => {
                name = Some(value()?.into_string().map_err(|_| "包名不是 UTF-8")?);
            }
            Some("--template") if command == "new" && template.is_none() => {
                let input = value()?;
                template = Some(Template::ALL.into_iter().find(|entry| input == entry.name())
                    .ok_or_else(|| format!("未知模板 {}，用 cargo aureole new --list 查看可用模板", input.display()))?);
            }
            Some("--framework") if command == "new" && framework.is_none() => framework = Some(Some(PathBuf::from(value()?))),
            Some("--registry") if command == "new" && framework.is_none() => framework = Some(None),
            Some("--registry" | "--framework") if command == "new" => {
                return Err("--framework 与 --registry 只选一项，且不可重复".into());
            }
            Some("--output") if command == "preview" && output.is_none() => output = Some(PathBuf::from(value()?)),
            Some("--size") if command == "preview" => {
                let size = value()?;
                let pair = size.to_str().and_then(|s| s.split_once('x'));
                if !pair.is_some_and(|(w, h)| [w, h].iter().all(|v| v.parse::<f32>().is_ok_and(|n| (1.0..=16384.0).contains(&n)))) {
                    return Err(format!("无效的预览尺寸 {}，宽高应在 1 到 16384 之间，如 --size 460x380", size.display()));
                }
                if sizes.len() == 8 { return Err("并排预览最多指定八组尺寸".into()); }
                sizes.push(size);
            }
            Some("--theme") if command == "preview" && theme.is_none() => {
                let choice = value()?;
                if !matches!(choice.to_str(), Some("light" | "dark" | "both")) { return Err("主题可选 light、dark 或 both".into()); }
                theme = Some(choice);
            }
            Some("--watch") if command == "preview" && !watch => watch = true,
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
        return create(&dir, name.as_deref(), package.as_deref(), template.unwrap_or(Template::Counter));
    }
    let dir = dir.unwrap_or_else(|| ".".into());
    let root = fs::canonicalize(&dir).map_err(|e| format!("无法打开项目目录 {}，{e}", dir.display()))?;
    if !root.join("Cargo.toml").is_file() {
        return Err(format!("{} 下没有 Cargo.toml，请指定包含清单的项目目录，或先用 cargo aureole new hello 创建项目", root.display()));
    }
    match command {
        "dev" => develop(&root, bin.as_deref(), flags),
        "check" => build::check(&root, bin.as_deref(), flags),
        "preview" => {
            let output = std::path::absolute(output.unwrap_or_else(|| PathBuf::from("preview.png"))).map_err(|e| e.to_string())?;
            if output.extension().is_none_or(|e| !e.eq_ignore_ascii_case("png")) {
                return Err("预览文件请使用 .png 扩展名".into());
            }
            let mut job = cargo(&root);
            job.args(["run", "--quiet"]);
            if let Some(name) = &bin { job.args(["--bin", name]); }
            flags.apply(&mut job);
            job.args(["--features", "aureole/agent", "--", "--aureole-agent", "snap"]).arg(output).arg("--cpu");
            for size in sizes { job.arg("--size").arg(size); }
            if let Some(theme) = theme { job.arg("--theme").arg(theme); }
            if !watch { return execute(&mut job); }
            let mut changes = subscribe(&root)?;
            loop {
                let timer = std::time::Instant::now();
                match execute(&mut job) {
                    Ok(()) => println!("预览已更新，耗时 {:?}", timer.elapsed()),
                    Err(err) => eprintln!("预览失败，等待修正。{err}"),
                }
                while !changes.pending(true)? {}
            }
        }
        _ => unreachable!(),
    }
}

#[derive(Clone, Copy)]
enum Template { Counter, Minimal, Settings }

impl Template {
    const ALL: [Self; 3] = [Self::Counter, Self::Minimal, Self::Settings];

    fn name(self) -> &'static str {
        match self {
            Self::Counter => "counter",
            Self::Minimal => "minimal",
            Self::Settings => "settings",
        }
    }

    fn description(self) -> &'static str {
        match self {
            Self::Counter => "声明式计数器，视图和样式支持热更新。",
            Self::Minimal => "纯 Rust 原生窗口，只启用 native。",
            Self::Settings => "Kit 设置页，包含表单、重置和开发时的状态恢复。",
        }
    }

    fn ui(self) -> &'static str {
        match self {
            Self::Counter => include_str!("template/counter.ui.json"),
            Self::Settings => include_str!("template/settings.ui.json"),
            Self::Minimal => include_str!("template/minimal.ui.json"),
        }
    }
}

fn dependency(package: Option<&Path>, name: &str) -> Result<String> {
    let Some(package) = package else {
        return Ok(format!("version = \"={}\"", env!("CARGO_PKG_VERSION")));
    };
    let path = fs::canonicalize(package).map_err(|e| format!("无法定位 {name} {}，{e}", package.display()))?;
    let manifest = fs::read_to_string(path.join("Cargo.toml")).map_err(|e| e.to_string())?;
    let expected = format!("name = \"{name}\"");
    if !manifest.lines().any(|line| line.trim() == expected) {
        return Err(format!("{} 应指向 {name} 包目录", path.display()));
    }
    let path = path.to_str().filter(|s| !s.chars().any(char::is_control)).ok_or("框架路径包含无效字符")?;
    Ok(format!("path = {path:?}"))
}

fn windows_device_name(name: &str) -> bool {
    let name = name.to_ascii_uppercase();
    matches!(name.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || matches!(name.as_bytes(), [b'C', b'O', b'M', b'1'..=b'9'] | [b'L', b'P', b'T', b'1'..=b'9'])
}

fn create(dir: &Path, name: Option<&str>, package: Option<&Path>, template: Template) -> Result<()> {
    let name = name.or_else(|| dir.file_name()?.to_str()).ok_or("无效项目目录，请用 --name 指定包名")?;
    if !name.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
        || !name.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))
        || matches!(name, "_" | "build" | "deps" | "examples" | "incremental" | "aureole")
        || (matches!(template, Template::Settings) && matches!(name, "aureole-kit" | "aureole_kit"))
    {
        return Err("包名需以英文字母或下划线开头，只包含字母、数字、连字符和下划线，并避开保留名称。可保留原目录并指定 --name my_app".into());
    }
    let crate_name = name.replace('-', "_");
    if matches!(name, "test" | "gen") || syn::parse_str::<syn::Ident>(&crate_name).is_err() {
        return Err(format!("{name} 是 Rust 或 Cargo 保留名称，请改用如 {name}_app 的名称"));
    }
    if windows_device_name(name) {
        return Err(format!("{name} 是 Windows 保留文件名，请改用如 {name}_app 的名称"));
    }
    let source = dependency(package, "aureole")?;
    let guide = format!("# {name}\n\n{}\n\n{}", template.description(), include_str!("template/readme.md.in").replace("$binary", name));
    let mut files = vec![(".gitignore", "/target\n/preview.png\n")];
    let dependencies = match template {
        Template::Counter => {
            files.extend([
                ("src/main.rs", include_str!("template/main.rs.in")),
                ("src/main.aur", include_str!("template/main.aur")),
                ("src/main.aurs", include_str!("template/main.aurs")),
                ("src/main.preview.json", include_str!("template/main.preview.json")),
            ]);
            // 保留文本输入的中文选词。计数器没有菜单、托盘或字符网格。
            format!("aureole = {{ {source}, default-features = false, features = [\"native\", \"markup\", \"cjk-words\"] }}")
        }
        Template::Minimal | Template::Settings => {
            let mut deps = format!("aureole = {{ {source}, default-features = false, features = [\"native\"] }}");
            if matches!(template, Template::Settings) {
                let kit = package.map(|p| p.join("../../packages/kit"));
                let kit = dependency(kit.as_deref(), "aureole-kit")?;
                deps.push_str(&format!("\naureole-kit = {{ {kit} }}"));
                files.push(("src/main.rs", include_str!("template/settings.rs.in")));
            } else {
                files.push(("src/main.rs", include_str!("template/minimal.rs.in")));
            }
            deps
        }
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
{dependencies}

[profile.dev]
incremental = true
debug = "line-tables-only"

# 应用保留行号和增量缓存，依赖不重复保存调试信息。
[profile.dev.package."*"]
debug = false
incremental = false
codegen-units = 32

[profile.release]
opt-level = "s"
codegen-units = 1
lto = "thin"
strip = "symbols"

[profile.compact]
inherits = "release"
opt-level = "z"
lto = "fat"
"#
    );
    files.push(("README.md", guide.as_str()));
    files.push(("aureole.ui.json", template.ui()));
    fs::create_dir(dir).map_err(|e| match e.kind() {
        std::io::ErrorKind::AlreadyExists => format!("{} 已存在。请另选新目录，已有文件不会被覆盖", dir.display()),
        _ => format!("无法新建 {}，{e}", dir.display()),
    })?;
    files.push(("Cargo.toml", manifest.as_str()));
    materialize(dir, &files)?;
    println!("已创建 {} · {}\n应用依赖 {source}", dir.display(), template.name());
    println!("检查项目  cargo aureole check \"{}\"\n启动开发  cargo aureole dev \"{}\"", dir.display(), dir.display());
    Ok(())
}

// 只写入新文件。失败后仅回收已完成且内容未改变的文件，不递归删除目录。
fn materialize(dir: &Path, files: &[(&str, &str)]) -> Result<()> {
    use std::io::Write;
    let src = dir.join("src");
    fs::create_dir(&src).map_err(|e| format!("无法创建 {}，{e}", src.display()))?;
    for (i, (name, contents)) in files.iter().enumerate() {
        let path = dir.join(name);
        if let Err(err) = fs::File::create_new(&path).and_then(|mut f| f.write_all(contents.as_bytes())) {
            for (name, expected) in &files[..i] {
                let written = dir.join(name);
                if written.symlink_metadata().is_ok_and(|m| m.is_file() && m.len() == expected.len() as u64)
                    && fs::read(&written).is_ok_and(|text| text == expected.as_bytes())
                {
                    let _ = fs::remove_file(written);
                }
            }
            let _ = fs::remove_dir(&src);
            let _ = fs::remove_dir(dir);
            return Err(format!("写入 {} 失败，{err}", path.display()));
        }
    }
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

fn develop(root: &Path, bin: Option<&str>, flags: build::Flags) -> Result<()> {
    let mut changes = subscribe(root)?;
    let build = || {
        let timer = std::time::Instant::now();
        let result = build::build(root, bin, "dev", flags);
        let outcome = match &result {
            Ok(Some(b)) if b.fresh => "复用产物",
            Ok(Some(_)) => "编译完成",
            _ => "编译失败",
        };
        eprintln!("Rust {outcome}，耗时 {:.1} ms", timer.elapsed().as_secs_f64() * 1000.);
        result
    };
    // Windows 重启会换进程号，由此处接手下一次启动，保持同一组源码订阅。
    #[cfg(windows)]
    let handoff = {
        let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos();
        env::temp_dir().join(format!("aureole-dev-{}-{stamp}.txt", std::process::id()))
    };
    let launch = |binary: &Path| {
        let mut cmd = Command::new(binary);
        cmd.current_dir(root);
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
    let mut binary = PathBuf::new();
    let mut failed = false;
    let mut pending = true;
    loop {
        if pending {
            match build()? {
                None => {
                    failed = true;
                    eprintln!("编译未通过，保存修正后将自动重试。");
                }
                Some(built) => {
                    if failed { changes.resume_live_markup(); }
                    failed = false;
                    match &mut app {
                        None => {
                            app = Some(launch(&built.binary)?);
                            binary = built.binary;
                        }
                        Some(child) if binary != built.binary => {
                            eprintln!("目标路径已改变，请关闭原窗口后重新启动开发命令");
                            return success(child.wait().map_err(|e| e.to_string())?);
                        }
                        _ => {}
                    }
                }
            }
        }
        if let Some(child) = &mut app
            && let Some(status) = child.try_wait().map_err(|e| e.to_string())?
        {
            #[cfg(windows)]
            if status.success() && handoff.is_file() {
                app = Some(launch(&binary)?);
                pending = false;
                continue;
            }
            return success(status);
        }
        pending = changes.pending(failed)?;
    }
}
