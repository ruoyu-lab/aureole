//! 工具怎么找到应用：应用的代理在一个只有当前用户能读的文件夹里放一个文件，写着端口和令牌。
//! 工具扫这个文件夹；连不上的是崩溃后留下的，工具把它删掉。

use std::fs;
use std::io;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

/// 改放发现文件的文件夹（测试用）
pub const DIR_VAR: &str = "AUREOLE_DEVTOOLS_DIR";

/// 一个开着代理的应用
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppEntry {
    /// 进程号
    pub pid: u32,
    /// 回环地址上的端口
    pub port: u16,
    /// 连接的第一条消息要带上的令牌
    pub token: String,
    /// 应用的名字
    pub app: String,
    /// 协议的版本
    pub protocol: u32,
}

/// 放发现文件的文件夹
pub fn directory() -> PathBuf {
    if let Some(dir) = std::env::var_os(DIR_VAR) {
        return PathBuf::from(dir);
    }
    if let Some(dir) = std::env::var_os("XDG_RUNTIME_DIR") {
        return PathBuf::from(dir).join("aureole-devtools");
    }
    let user = std::env::var("USER").or_else(|_| std::env::var("USERNAME")).unwrap_or_default();
    std::env::temp_dir().join(format!("aureole-devtools-{user}"))
}

/// 开着代理的应用（可能有崩溃后留下的），按进程号排
pub fn list() -> Vec<AppEntry> {
    let Ok(files) = fs::read_dir(directory()) else { return Vec::new() };
    let mut apps: Vec<AppEntry> = files
        .flatten()
        .filter(|file| file.path().extension().is_some_and(|e| e == "json"))
        .filter_map(|file| serde_json::from_slice(&fs::read(file.path()).ok()?).ok())
        .collect();
    apps.sort_by_key(|app| app.pid);
    apps
}

/// 这个应用的发现文件
fn path_of(pid: u32) -> PathBuf {
    directory().join(format!("{pid}.json"))
}

/// 删掉发现文件：应用退出了，或者连不上了
pub fn remove(pid: u32) {
    let _ = fs::remove_file(path_of(pid));
}

/// 放上发现文件。文件夹和文件只有当前用户能读；文件夹是别人的（放在公共的临时文件夹里）时不放
pub(crate) fn publish(entry: &AppEntry) -> io::Result<()> {
    let dir = directory();
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(&dir)?;
    let path = path_of(entry.pid);
    let mut options = fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let file = options.open(&path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if fs::metadata(&dir)?.uid() != file.metadata()?.uid() {
            let _ = fs::remove_file(&path);
            return Err(io::Error::new(io::ErrorKind::PermissionDenied, "放发现文件的文件夹是别的用户的"));
        }
    }
    serde_json::to_writer(file, entry).map_err(io::Error::other)
}
