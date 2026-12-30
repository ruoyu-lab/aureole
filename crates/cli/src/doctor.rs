//! 环境探测只读取配置，不安装工具，不输出完整环境或项目路径。
use super::Result;
use serde_json::json;
use std::{
    env,
    ffi::OsString,
    fs::OpenOptions,
    io::Write,
    path::{Path, PathBuf},
    process::Command,
};

// 不隐式搜索当前项目，也不执行 PATH 中相对于工作目录的工具。
fn installed(tool: &str) -> Option<PathBuf> {
    let name = format!("{tool}{}", env::consts::EXE_SUFFIX);
    env::split_paths(&env::var_os("PATH")?)
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join(&name))
        .find(|path| executable(path))
}

fn executable(path: &Path) -> bool {
    let Ok(metadata) = path.metadata() else {
        return false;
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if metadata.permissions().mode() & 0o111 == 0 {
            return false;
        }
    }
    metadata.is_file()
}

fn output(tool: &str, args: &[&str]) -> Option<String> {
    let out = Command::new(installed(tool)?).args(args).output().ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

// 工具的版本横幅可能附加本机路径或构建标记，只保留数字版本。
fn release(tool: &str, banner: &str) -> Option<String> {
    let mut words = banner.split_whitespace();
    if words.next()? != tool {
        return None;
    }
    let mut fields = words.next()?.split('-').next()?.split('.');
    let mut number = || fields.next()?.parse::<u32>().ok();
    let (major, minor, patch) = (number()?, number()?, number()?);
    fields
        .next()
        .is_none()
        .then(|| format!("{major}.{minor}.{patch}"))
}

fn save_report(path: &Path, contents: &[u8]) -> Result<()> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path).map_err(|e| match e.kind() {
        std::io::ErrorKind::AlreadyExists => "诊断报告已存在，请指定新文件",
        _ => "无法创建诊断报告，请检查父目录和写入权限",
    })?;
    file.write_all(contents)
        .map_err(|_| "诊断报告写入失败，请检查磁盘空间".into())
}

fn server_version_matches(path: &Path) -> Option<bool> {
    use std::process::Stdio;
    use std::time::{Duration, Instant};
    let mut child = Command::new(path).arg("--version")
        .stdin(Stdio::null()).stderr(Stdio::null()).stdout(Stdio::piped()).spawn().ok()?;
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(10)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
    let result = child.wait_with_output().ok()?;
    let banner = std::str::from_utf8(&result.stdout).ok()?;
    let mut words = banner.split_whitespace();
    if !result.status.success() || words.next()? != "aureole-lsp" {
        return None;
    }
    Some(words.next()? == env!("CARGO_PKG_VERSION"))
}

// 只对直接精确锁定的包做结论。宽范围和本地路径不能从清单推断最终解析版本。
fn pinned_tools_match(meta: &serde_json::Value, expected: &str) -> Option<bool> {
    let mut any = false;
    for package in meta["packages"].as_array()? {
        for dep in package["dependencies"].as_array()? {
            let name = dep["name"].as_str()?;
            if (name == "aureole" || name.starts_with("aureole-"))
                && let Some(pin) = dep["req"].as_str()?.strip_prefix('=')
            {
                any = true;
                if pin != expected { return Some(false); }
            }
        }
    }
    any.then_some(true)
}

fn developer_tools(check: &mut impl FnMut(&str, bool, bool, &str)) {
    for (name, hint) in [
        ("git", "使用版本控制时安装 Git 并加入 PATH"),
        (
            "rust-analyzer",
            "启用 Rust 补全和诊断可运行 rustup component add rust-analyzer",
        ),
        (
            "rustfmt",
            "需要 Rust 格式化时运行 rustup component add rustfmt",
        ),
        (
            "clippy-driver",
            "需要静态检查时运行 rustup component add clippy",
        ),
    ] {
        check(name, output(name, &["--version"]).is_some(), false, hint);
    }
    // 优先检查实际可从命令行启动的工具。独立安装的工具集也可能在 CLI 旁边。
    let server = installed("aureole-lsp").or_else(|| {
        let path = env::current_exe().ok()?.with_file_name(format!("aureole-lsp{}", env::consts::EXE_SUFFIX));
        executable(&path).then_some(path)
    });
    let compatible = server.as_deref().and_then(server_version_matches);
    let hint = match compatible {
        Some(false) => "语言服务和 CLI 版本不同。请从同一份源码安装 crates/lsp 和 crates/cli",
        None if server.is_some() => "无法确认版本。请检查 aureole-lsp --version",
        _ => "将 aureole-lsp 加入 PATH，启用 .aur 和 .aurs 补全与诊断",
    };
    check("aureole-lsp", compatible == Some(true), false, hint);
    check(
        "lldb-dap",
        if cfg!(target_os = "macos") {
            output("xcrun", &["--find", "lldb-dap"]).is_some()
        } else {
            installed("lldb-dap").is_some()
        },
        false,
        "需要断点调试时安装带 lldb-dap 的 LLVM 工具，macOS 可用 xcode-select 选择 Xcode",
    );
}

fn version(s: &str) -> Option<(u32, u32)> {
    let mut parts = s.split('.');
    Some((parts.next()?.parse().ok()?, parts.next()?.parse().ok()?))
}

fn rust_target(name: &str) -> bool {
    output("rustc", &["--print", "target-libdir", "--target", name])
        .and_then(|dir| std::fs::read_dir(dir).ok())
        .is_some_and(|files| {
            files
                .flatten()
                .any(|f| f.file_name().to_string_lossy().starts_with("libcore-"))
        })
}

fn desktop(check: &mut impl FnMut(&str, bool, bool, &str)) {
    match env::consts::OS {
        "macos" => {
            check(
                "macOS SDK",
                output("xcrun", &["--sdk", "macosx", "--show-sdk-path"]).is_some(),
                true,
                "用 xcode-select 选择可用的 Xcode 或命令行工具",
            );
            check(
                "Metal",
                output("system_profiler", &["SPDisplaysDataType", "-json"])
                    .is_some_and(|s| s.contains("spdisplays_metal")),
                false,
                "查看系统图形卡信息，确认支持 Metal",
            );
            check(
                "系统字体",
                Path::new("/System/Library/Fonts").is_dir(),
                false,
                "核对系统字体目录",
            );
        }
        "linux" => {
            for package in ["fontconfig", "xkbcommon", "wayland-client", "x11"] {
                check(
                    package,
                    output("pkg-config", &["--exists", package]).is_some(),
                    false,
                    "安装 pkg-config 与对应桌面开发包",
                );
            }
            check(
                "字体",
                output("fc-match", &["sans"]).is_some_and(|s| !s.is_empty()),
                false,
                "安装 fontconfig 及字体",
            );
            check(
                "Vulkan",
                output("vulkaninfo", &["--summary"]).is_some(),
                false,
                "核对 Vulkan 驱动与 vulkan-tools",
            );
        }
        "windows" => {
            check(
                "链接器",
                output("where.exe", &["link.exe"]).is_some()
                    || output("where.exe", &["gcc.exe"]).is_some(),
                false,
                "可从 Visual Studio 开发者终端运行本检查",
            );
            check(
                "系统字体",
                env::var_os("WINDIR").is_some_and(|p| Path::new(&p).join("Fonts").is_dir()),
                false,
                "核对 Windows 字体目录",
            );
            check(
                "显示适配器",
                output(
                    "powershell.exe",
                    &[
                        "-NoProfile",
                        "-NonInteractive",
                        "-Command",
                        "(Get-CimInstance Win32_VideoController).Name",
                    ],
                )
                .is_some_and(|s| !s.is_empty()),
                false,
                "在交互桌面检查显卡驱动",
            );
        }
        _ => check(
            "宿主",
            false,
            false,
            "本工具仅探测 macOS、Windows 与 Linux 的桌面环境",
        ),
    }
}

pub(super) fn run(mut args: impl Iterator<Item = OsString>) -> Result<()> {
    let mut target = None;
    let mut machine = false;
    let mut report_path = None;
    while let Some(flag) = args.next() {
        match flag.to_str() {
            Some("--help" | "-h") => {
                println!("{}", super::HELP);
                return Ok(());
            }
            Some("--json") if !machine => machine = true,
            Some("--report") if report_path.is_none() => {
                let path = args
                    .next()
                    .filter(|v| !v.is_empty() && !v.to_string_lossy().starts_with("--"))
                    .ok_or("--report 缺少报告路径")?;
                report_path = Some(PathBuf::from(path));
            }
            Some("--target") if target.is_none() => {
                target = Some(
                    args.next()
                        .ok_or("缺少目标")?
                        .into_string()
                        .map_err(|_| "无效目标")?,
                )
            }
            _ => return Err(super::HELP.into()),
        }
    }
    let target = target.as_deref().unwrap_or("desktop");
    if !matches!(target, "desktop" | "android" | "ios" | "ios-sim" | "wasm") {
        return Err("目标可选 desktop、android、ios、ios-sim 或 wasm".into());
    }
    let mut rows = Vec::new();
    let rust = output("rustc", &["-V"]).and_then(|s| release("rustc", &s));
    let cargo = output("cargo", &["-V"]).and_then(|s| release("cargo", &s));
    let minimum = env!("CARGO_PKG_RUST_VERSION");
    let mut check = |name: &str, ok: bool, required: bool, hint: &str| {
        let state = if ok {
            "ok"
        } else if required {
            "error"
        } else {
            "warning"
        };
        rows.push(
            json!({"name":name,"state":state,"required":required,"hint":if ok {""} else {hint}}),
        );
    };
    check(
        "Rust",
        rust.as_deref()
            .and_then(version)
            .is_some_and(|v| Some(v) >= version(minimum)),
        true,
        &format!("安装 Rust {minimum} 或更新版本"),
    );
    check(
        "Cargo",
        cargo.is_some(),
        true,
        "检查 Cargo 所在目录是否在 PATH 中",
    );
    if Path::new("Cargo.toml").is_file() {
        let meta = output(
            "cargo",
            &["metadata", "--no-deps", "--offline", "--format-version=1"],
        );
        let data = meta.and_then(|s| serde_json::from_str(&s).ok());
        check(
            "项目清单",
            data.is_some(),
            true,
            "运行 cargo metadata --no-deps 查看错误",
        );
        if let Some(ok) = data.as_ref().and_then(|m| pinned_tools_match(m, env!("CARGO_PKG_VERSION"))) {
            check("Aureole 精确版本", ok, false,
                "框架或组件与 CLI 版本不同，请核对 Cargo.toml 和 cargo aureole --version");
        }
    }
    desktop(&mut |name, ok, fatal, hint| check(name, ok, fatal && target == "desktop", hint));
    developer_tools(&mut check);
    for (kind, triple) in [
        ("android", "aarch64-linux-android"),
        ("ios", "aarch64-apple-ios"),
        ("ios-sim", "aarch64-apple-ios-sim"),
        ("wasm", "wasm32-unknown-unknown"),
    ] {
        let required = target == kind;
        if required || target == "desktop" {
            check(
                triple,
                rust_target(triple),
                required,
                &format!("rustup target add {triple}"),
            );
        }
    }
    if matches!(target, "desktop" | "wasm") {
        check(
            "wasm-bindgen",
            output("wasm-bindgen", &["--version"]).is_some()
                || executable(
                    &Path::new("target/wasm-tools/bin")
                        .join(format!("wasm-bindgen{}", env::consts::EXE_SUFFIX)),
                ),
            target == "wasm",
            "安装与项目依赖版本一致的 wasm-bindgen-cli",
        );
    }
    if matches!(target, "desktop" | "android") {
        let sdk = env::var_os("ANDROID_HOME")
            .or_else(|| env::var_os("ANDROID_SDK_ROOT"))
            .map(std::path::PathBuf::from)
            .or_else(|| {
                env::var_os("HOME").map(|p| {
                    Path::new(&p).join(if cfg!(target_os = "macos") {
                        "Library/Android/sdk"
                    } else {
                        "Android/Sdk"
                    })
                })
            });
        let tool = |p: &Path| p.join("toolchains/llvm/prebuilt").is_dir();
        let has = |p: &Path, file: &str| {
            p.read_dir()
                .is_ok_and(|files| files.flatten().any(|f| f.path().join(file).is_file()))
        };
        let ndk = env::var_os("ANDROID_NDK_HOME")
            .or_else(|| env::var_os("ANDROID_NDK_ROOT"))
            .map_or_else(
                || {
                    sdk.as_ref().is_some_and(|s| {
                        s.join("ndk")
                            .read_dir()
                            .is_ok_and(|files| files.flatten().any(|f| tool(&f.path())))
                    })
                },
                |p| tool(Path::new(&p)),
            );
        check(
            "Android SDK",
            sdk.is_some_and(|s| {
                has(&s.join("platforms"), "android.jar")
                    && has(
                        &s.join("build-tools"),
                        if cfg!(windows) { "aapt2.exe" } else { "aapt2" },
                    )
            }),
            target == "android",
            "设置 ANDROID_HOME 并安装平台与构建工具",
        );
        check(
            "Android NDK",
            ndk,
            target == "android",
            "安装 NDK 或配置 ANDROID_NDK_HOME",
        );
        check(
            "JDK",
            output("javac", &["-version"]).is_some(),
            target == "android",
            "安装 JDK 并将 javac 加入 PATH",
        );
    }
    if matches!(target, "desktop" | "ios" | "ios-sim") {
        for (kind, sdk) in [("ios", "iphoneos"), ("ios-sim", "iphonesimulator")] {
            if target == "desktop" || target == kind {
                check(
                    sdk,
                    output("xcrun", &["--sdk", sdk, "--show-sdk-path"]).is_some(),
                    target == kind,
                    "在 macOS 上安装 Xcode 和对应平台 SDK",
                );
            }
        }
    }
    let errors = rows.iter().filter(|r| r["state"] == "error").count();
    let warnings = rows.iter().filter(|r| r["state"] == "warning").count();
    let aureole = env!("CARGO_PKG_VERSION");
    if machine || report_path.is_some() {
        let report = json!({
            "aureole": aureole, "rust": rust, "cargo": cargo,
            "host": { "os": env::consts::OS, "arch": env::consts::ARCH },
            "target": target, "checks": rows, "errors": errors, "warnings": warnings,
        });
        if machine {
            println!("{report}");
        }
        if let Some(path) = report_path {
            save_report(&path, format!("{report:#}\n").as_bytes())?;
        }
    }
    if !machine {
        println!(
            "Aureole  {aureole}  {target}  Rust {}",
            rust.as_deref().unwrap_or("未知")
        );
        for row in &rows {
            let field = |k: &str| row[k].as_str().unwrap_or_default();
            println!("{:8} {}  {}", field("state"), field("name"), field("hint"));
        }
        println!("{errors} 个错误，{warnings} 个警告。可选工具缺失不影响检查结果。");
    }
    if errors == 0 {
        Ok(())
    } else {
        Err(format!("{errors} 个必需项未通过"))
    }
}
