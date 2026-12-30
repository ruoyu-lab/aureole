//! 开发命令直接启动 Cargo 报告的目标，避免再次解析项目、检查依赖和排队等构建锁。
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use serde_json::Value;
use super::{Result, cargo, success};

// 所有编译路径共用同一个 Cargo 策略。只传给 Cargo，避免把构建选项传给应用。
#[derive(Clone, Copy, Default)]
pub(super) struct Flags {
    locked: bool,
    offline: bool,
}

impl Flags {
    pub(super) fn take(&mut self, option: &str) -> bool {
        let flag = match option {
            "--locked" => &mut self.locked,
            "--offline" => &mut self.offline,
            _ => return false,
        };
        !std::mem::replace(flag, true)
    }

    pub(super) fn apply(self, cmd: &mut Command) {
        if self.locked { cmd.arg("--locked"); }
        if self.offline { cmd.arg("--offline"); }
    }

    fn missing_lock(self, data: &Value) -> Option<String> {
        let root = Path::new(data["workspace_root"].as_str()?);
        if !self.locked || root.join("Cargo.lock").is_file() {
            return None;
        }
        let flag = if self.offline { " --offline" } else { "" };
        Some(format!("工作区缺少 Cargo.lock，请先运行 cargo generate-lockfile{flag}"))
    }
}

#[derive(Debug)]
pub(super) struct Build {
    pub binary: PathBuf,
    pub fresh: bool,
}

fn package<'a>(metadata: &'a Value, manifest: &Path) -> Option<&'a Value> {
    metadata["packages"].as_array()?.iter().find(|p| {
        p["manifest_path"].as_str().is_some_and(|s| {
            let path = Path::new(s);
            path == manifest || path.canonicalize().is_ok_and(|p| p == manifest)
        })
    })
}

// 仅在检查失败或存在多个可启动产物时查询清单，保留正常构建的单次 Cargo 调用。
// 即使用户传入 --locked --offline，错误诊断也不能更新锁文件或访问网络。
fn metadata(root: &Path) -> Result<Value> {
    let data = cargo(root)
        .args(["metadata", "--format-version=1", "--no-deps", "--locked", "--offline"])
        .output()
        .map_err(|e| format!("读取 Cargo 元数据失败，{e}"))?;
    success(data.status)?;
    serde_json::from_slice(&data.stdout).map_err(|e| e.to_string())
}

fn binaries(package: &Value) -> Vec<&str> {
    let mut names = package["targets"].as_array().into_iter().flatten()
        .filter(|target| target["kind"][0] == "bin")
        .filter_map(|target| target["name"].as_str())
        .collect::<Vec<_>>();
    names.sort_unstable();
    names
}

fn target_error(package: &Value, name: &str) -> Option<String> {
    let names = binaries(package);
    if names.contains(&name) {
        None
    } else if names.is_empty() {
        Some("当前包没有可执行目标，请选择含有 bin 的应用包".into())
    } else {
        Some(format!("当前应用没有名为 {name} 的可执行目标。可用目标为 {}，可指定 --bin {}", names.join("、"), names[0]))
    }
}

pub(super) fn check(root: &Path, bin: Option<&str>, flags: Flags) -> Result<()> {
    let manifest = root.join("Cargo.toml");
    for development in [false, true] {
        let stage = if development { "开发" } else { "静态" };
        let mut cmd = cargo(root);
        cmd.arg("check");
        if let Some(target) = bin {
            cmd.args(["--bin", target]);
        } else {
            cmd.arg("--all-targets");
        }
        if development { cmd.args(["--features", "dev"]); }
        flags.apply(&mut cmd);
        let status = cmd.status().map_err(|e| format!("启动 Cargo 失败，{e}"))?;
        if !status.success() {
            let mut reason = format!("{} 的{stage}配置检查失败，{status}", manifest.display());
            if let Ok(data) = metadata(root) {
                if let Some(p) = package(&data, &manifest) {
                    if let Some(error) = bin.and_then(|target| target_error(p, target)) {
                        return Err(format!("{reason}。{error}"));
                    }
                    if development && p["features"].get("dev").is_none() {
                        return Err(format!("{reason}。缺少 dev 特性。请在 [features] 中定义 dev = [\"aureole/devtools\"]"));
                    }
                }
                if let Some(hint) = flags.missing_lock(&data) {
                    reason.push('。');
                    reason.push_str(&hint);
                }
            }
            return Err(reason);
        }
    }
    Ok(())
}

fn artifact(line: &str, manifest: &Path) -> Option<Build> {
    let message: Value = serde_json::from_str(line).ok()?;
    if message["reason"] != "compiler-artifact" || message["profile"]["test"] == true
        || !message["target"]["kind"].as_array()?.iter().any(|kind| kind == "bin")
    {
        return None;
    }
    let path = Path::new(message["manifest_path"].as_str()?);
    if path != manifest && path.canonicalize().ok()? != manifest { return None; }
    Some(Build { binary: PathBuf::from(message["executable"].as_str()?), fresh: message["fresh"].as_bool()? })
}

pub(super) fn build(root: &Path, bin: Option<&str>, features: &str, flags: Flags) -> Result<Option<Build>> {
    let manifest = root.join("Cargo.toml");
    let mut cmd = cargo(root);
    cmd.args(["build", "--features", features, "--message-format=json-render-diagnostics"]);
    if let Some(bin) = bin { cmd.args(["--bin", bin]); }
    flags.apply(&mut cmd);
    let mut child = cmd.stdout(Stdio::piped()).spawn().map_err(|e| format!("启动 Cargo 失败，{e}"))?;
    let output = child.stdout.take().ok_or("没有收到构建输出")?;
    let mut targets = Vec::new();
    let mut output = BufReader::new(output);
    let mut line = String::new();
    loop {
        line.clear();
        match output.read_line(&mut line) {
            Ok(0) => break,
            Ok(_) => {}
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(error.to_string());
            }
        };
        // Cargo 的库和过程宏记录没有可执行文件，避免为每一条构造完整的 JSON 树。
        if !line.contains("\"executable\":null")
            && let Some(target) = artifact(&line, &manifest)
        {
            targets.push(target);
        }
    }
    if !child.wait().map_err(|e| e.to_string())?.success() {
        // 只在编译失败时保留订阅。参数或目标选错时，保存源码无法修复命令行。
        if (bin.is_some() || flags.locked) && let Ok(data) = metadata(root) {
            if let Some(p) = package(&data, &manifest)
                && let Some(error) = bin.and_then(|name|target_error(p, name))
            {
                return Err(error);
            }
            if let Some(hint) = flags.missing_lock(&data) {
                return Err(hint);
            }
        }
        return Ok(None);
    }
    if targets.len() > 1 {
        // 多目标包遵守 Cargo 的 default-run。同名工作区成员不能混用构建产物。
        let metadata = metadata(root)?;
        let p = package(&metadata, &manifest).ok_or("请指定应用所在的包目录")?;
        let default = p["default_run"].as_str().ok_or_else(|| {
            format!("有多个可执行目标，请用 --bin 指定。可选目标为 {}", binaries(p).join("、"))
        })?;
        targets.retain(|target| target.binary.file_stem().is_some_and(|s| s == default));
    }
    targets.pop().map(Some).ok_or_else(|| "没有找到当前包的可执行目标，请指定应用所在目录".to_owned())
}
