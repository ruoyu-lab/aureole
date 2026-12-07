//! 工具怎么找到应用：应用的代理在一个只有当前用户能读的文件夹里放一个文件，写着端口和令牌。
//! 工具扫这个文件夹；连不上的是崩溃后留下的，工具把它删掉。
//!
//! 读写与删除前会做路径与权限安全预检：拒绝越界（`..`）、符号链接目录或文件、非当前用户目录、权限过宽及超大异常文件。

use std::fs;
use std::io::{self, Read};
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};

/// 改放发现文件的文件夹（测试用）
pub const DIR_VAR: &str = "AUREOLE_DEVTOOLS_DIR";

/// 单个发现文件的最大字节数（正常 JSON 约百余字节，防止异常超大文件耗尽内存）
const MAX_ENTRY_BYTES: u64 = 16 * 1024;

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

/// 清理用户名环境变量，仅保留安全文件名字符，避免拼接目录名时出现路径穿越
fn sanitize_user(raw: &str) -> String {
    let cleaned: String = raw.chars().filter(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.')).collect();
    if cleaned.is_empty() || cleaned == "." || cleaned == ".." || cleaned.contains("..") { "user".to_owned() } else { cleaned }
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
    std::env::temp_dir().join(format!("aureole-devtools-{}", sanitize_user(&user)))
}

#[cfg(unix)]
fn current_uid() -> u32 {
    // SAFETY: geteuid 无参数无前提条件，总是返回当前有效用户编号
    unsafe { libc::geteuid() }
}

/// 路径本身不含空路径与 `..` 穿越段
fn validate_path_clean(dir: &Path) -> io::Result<()> {
    if dir.as_os_str().is_empty() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "发现目录路径不能为空"));
    }
    if dir.components().any(|c| matches!(c, Component::ParentDir)) {
        return Err(io::Error::new(io::ErrorKind::PermissionDenied, "发现目录路径不能包含上级目录跳转"));
    }
    Ok(())
}

/// 校验已存在的发现目录：非符号链接、确实是目录，Unix 下属主为当前用户且不向同组/其他用户开放权限
fn validate_dir(dir: &Path) -> io::Result<()> {
    validate_path_clean(dir)?;
    let meta = fs::symlink_metadata(dir)?;
    if meta.file_type().is_symlink() {
        return Err(io::Error::new(io::ErrorKind::PermissionDenied, "发现目录不能是符号链接"));
    }
    if !meta.is_dir() {
        return Err(io::Error::new(io::ErrorKind::PermissionDenied, "发现路径不是目录"));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if meta.uid() != current_uid() {
            return Err(io::Error::new(io::ErrorKind::PermissionDenied, "放发现文件的文件夹是别的用户的"));
        }
        if (meta.mode() & 0o077) != 0 {
            return Err(io::Error::new(io::ErrorKind::PermissionDenied, "放发现文件的文件夹权限过宽"));
        }
    }
    Ok(())
}

/// 确保发现目录存在且满足安全要求
fn ensure_safe_dir(dir: &Path) -> io::Result<()> {
    validate_path_clean(dir)?;
    match fs::symlink_metadata(dir) {
        Ok(_) => validate_dir(dir),
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            let mut builder = fs::DirBuilder::new();
            builder.recursive(true);
            #[cfg(unix)]
            std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
            builder.create(dir)?;
            validate_dir(dir)
        }
        Err(err) => Err(err),
    }
}

/// 校验目录内普通发现文件的元信息：非符号链接、普通文件、大小不超过上限、Unix 属主与权限受限
fn is_safe_entry_meta(meta: &fs::Metadata) -> bool {
    if meta.file_type().is_symlink() || !meta.is_file() || meta.len() > MAX_ENTRY_BYTES {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if meta.uid() != current_uid() || (meta.mode() & 0o077) != 0 {
            return false;
        }
    }
    true
}

/// 开着代理的应用（可能有崩溃后留下的），按进程号排
pub fn list() -> Vec<AppEntry> {
    list_in(&directory())
}

pub(crate) fn list_in(dir: &Path) -> Vec<AppEntry> {
    if validate_dir(dir).is_err() {
        return Vec::new();
    }
    let Ok(files) = fs::read_dir(dir) else { return Vec::new() };
    let mut apps: Vec<AppEntry> = files
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name();
            let name = name.to_str()?;
            if !name.ends_with(".json") || name.contains('/') || name.contains('\\') {
                return None;
            }
            let path = dir.join(name);
            let meta = fs::symlink_metadata(&path).ok()?;
            if !is_safe_entry_meta(&meta) {
                return None;
            }
            let mut options = fs::OpenOptions::new();
            options.read(true);
            #[cfg(unix)]
            std::os::unix::fs::OpenOptionsExt::custom_flags(&mut options, libc::O_NOFOLLOW);
            let file = options.open(&path).ok()?;
            let opened = file.metadata().ok()?;
            if !is_safe_entry_meta(&opened) {
                return None;
            }
            let mut bytes = Vec::new();
            file.take(MAX_ENTRY_BYTES + 1).read_to_end(&mut bytes).ok()?;
            if bytes.len() as u64 > MAX_ENTRY_BYTES {
                return None;
            }
            serde_json::from_slice::<AppEntry>(&bytes).ok()
        })
        .collect();
    apps.sort_by_key(|app| app.pid);
    apps
}

/// 这个应用的发现文件
fn path_of_in(dir: &Path, pid: u32) -> PathBuf {
    dir.join(format!("{pid}.json"))
}

/// 删掉发现文件：应用退出了，或者连不上了
pub fn remove(pid: u32) {
    remove_in(&directory(), pid);
}

pub(crate) fn remove_in(dir: &Path, pid: u32) {
    if validate_dir(dir).is_err() {
        return;
    }
    let path = path_of_in(dir, pid);
    let Ok(meta) = fs::symlink_metadata(&path) else { return };
    if meta.file_type().is_symlink() || !meta.is_file() {
        return;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if meta.uid() != current_uid() {
            return;
        }
    }
    let _ = fs::remove_file(path);
}

/// 放上发现文件。文件夹和文件只有当前用户能读；文件夹是别人的（放在公共的临时文件夹里）或为符号链接时不放
pub(crate) fn publish(entry: &AppEntry) -> io::Result<()> {
    publish_in(&directory(), entry)
}

pub(crate) fn publish_in(dir: &Path, entry: &AppEntry) -> io::Result<()> {
    ensure_safe_dir(dir)?;
    let path = path_of_in(dir, entry.pid);
    if let Ok(meta) = fs::symlink_metadata(&path)
        && (meta.file_type().is_symlink() || !meta.is_file())
    {
        return Err(io::Error::new(io::ErrorKind::PermissionDenied, "发现文件目标不是普通文件"));
    }
    let mut options = fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }
    let file = options.open(&path)?;
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(io::Error::new(io::ErrorKind::PermissionDenied, "发现文件不是普通文件"));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if meta.uid() != current_uid() || validate_dir(dir).is_err() {
            let _ = fs::remove_file(&path);
            return Err(io::Error::new(io::ErrorKind::PermissionDenied, "放发现文件的文件夹是别的用户的"));
        }
    }
    serde_json::to_writer(file, entry).map_err(io::Error::other)
}
