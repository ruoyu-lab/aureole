//! 开发命令直接启动 Cargo 报告的目标，避免再次解析项目、检查依赖和排队等构建锁。
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use serde_json::Value;
use super::{Result, cargo, success};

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

pub(super) fn build(root: &Path, bin: Option<&str>) -> Result<Option<Build>> {
    let manifest = root.join("Cargo.toml");
    let mut cmd = cargo(root);
    cmd.args(["build", "--features", "dev", "--message-format=json-render-diagnostics"]);
    if let Some(bin) = bin { cmd.args(["--bin", bin]); }
    let mut child = cmd.stdout(Stdio::piped()).spawn().map_err(|e| format!("启动 Cargo 失败，{e}"))?;
    let output = child.stdout.take().ok_or("没有收到构建输出")?;
    let mut targets = Vec::new();
    for line in BufReader::new(output).lines() {
        let line = match line {
            Ok(line) => line,
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(error.to_string());
            }
        };
        if let Some(target) = artifact(&line, &manifest) { targets.push(target); }
    }
    if !child.wait().map_err(|e| e.to_string())?.success() {
        // 只在编译失败时保留订阅。参数或目标选错时，保存源码无法修复命令行。
        if let Some(name) = bin {
            let data = cargo(root).args(["metadata", "--format-version=1", "--no-deps"]).output().map_err(|e| e.to_string())?;
            if data.status.success() {
                let metadata: Value = serde_json::from_slice(&data.stdout).map_err(|e| e.to_string())?;
                if let Some(package) = package(&metadata, &manifest)
                    && !package["targets"].as_array().is_some_and(|targets| targets.iter().any(|t| t["name"] == name && t["kind"][0] == "bin"))
                {
                    return Err(format!("当前应用没有名为 {name} 的可执行目标"));
                }
            }
        }
        return Ok(None);
    }
    if targets.len() > 1 {
        // 多目标包遵守 Cargo 的 default-run。同名工作区成员不能混用构建产物。
        let data = cargo(root).args(["metadata", "--format-version=1", "--no-deps"]).output().map_err(|e| e.to_string())?;
        success(data.status)?;
        let metadata: Value = serde_json::from_slice(&data.stdout).map_err(|e| e.to_string())?;
        let default = package(&metadata, &manifest).and_then(|p| p["default_run"].as_str()).ok_or("有多个可执行目标，请用 --bin 指定")?;
        targets.retain(|target| target.binary.file_stem().is_some_and(|s| s == default));
    }
    targets.pop().map(Some).ok_or_else(|| "没有找到当前包的可执行目标，请指定应用所在目录".to_owned())
}
