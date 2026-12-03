//! Linux 上启动内核要定的：运行文件在哪、开不开沙箱。
//!
//! 运行文件（`libcef.so`、资源包、ICU 数据、语言包、子进程程序、`chrome-sandbox`）在同一个目录里：开发时在可执行文件旁边，
//! 打成包以后在 `/usr/lib/<应用>/`（可执行文件在 `/usr/bin`，按 rpath 找到 `libcef.so`）。所以按 `libcef.so` 实际从哪
//! 加载的找（[`runtime_dir`]），资源、语言包、子进程程序都告诉内核在那里。
//!
//! 沙箱（[`sandbox`]）：内核在 Linux 上有两种。用户命名空间（不用特权；Ubuntu 24.04 起默认只给有 AppArmor 配置的程序用），
//! 或者 setuid 的 `chrome-sandbox`（属于 root、带 setuid 位，`.deb` 装好时设上）。两种都用不了时（AppImage 在 Ubuntu 上、
//! 开发时没设 `chrome-sandbox`）内核会直接退出，这里先看出来、不开沙箱、记一条警告。

use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};

/// `libcef.so` 所在的目录（看这个进程加载了哪些库）；找不到时 `None`
pub(super) fn runtime_dir() -> Option<PathBuf> {
    let maps = std::fs::read_to_string("/proc/self/maps").ok()?;
    maps.lines().filter_map(|line| line.split_whitespace().nth(5)).find(|path| path.ends_with("/libcef.so")).and_then(|path| Path::new(path).parent().map(Path::to_path_buf))
}

/// 用得了的沙箱
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Sandbox {
    /// 用户命名空间
    Namespaces,
    /// setuid 的 `chrome-sandbox`
    Setuid(PathBuf),
    /// 都用不了：为什么
    Unavailable(String),
}

/// 这台机器上、这个进程能用哪种沙箱。`dir` 是运行文件的目录（找 `chrome-sandbox`）
pub(super) fn sandbox(dir: &Path) -> Sandbox {
    let helper = dir.join("chrome-sandbox");
    if setuid_ready(&helper) {
        return Sandbox::Setuid(helper);
    }
    match namespaces_blocked() {
        None => Sandbox::Namespaces,
        Some(reason) => Sandbox::Unavailable(format!("{reason}，{} 也没有设成属于 root、带 setuid 位", helper.display())),
    }
}

/// `chrome-sandbox` 属于 root、带 setuid 位、能执行
fn setuid_ready(path: &Path) -> bool {
    std::fs::metadata(path).is_ok_and(|meta| meta.is_file() && meta.uid() == 0 && meta.permissions().mode() & 0o4111 == 0o4111)
}

/// 不用特权的用户命名空间被系统关掉了的原因；能用时 `None`
fn namespaces_blocked() -> Option<String> {
    let read = |path: &str| std::fs::read_to_string(path).ok().map(|text| text.trim().to_owned());
    // Debian 系的老开关
    if read("/proc/sys/kernel/unprivileged_userns_clone").is_some_and(|v| v == "0") {
        return Some("系统关掉了不用特权的用户命名空间".into());
    }
    // Ubuntu 24.04 起：只给有 AppArmor 配置、配置里许了 userns 的程序用。这个进程没在配置下（unconfined）时用不了
    if read("/proc/sys/kernel/apparmor_restrict_unprivileged_userns").is_some_and(|v| v == "1") {
        let label = read("/proc/self/attr/apparmor/current").or_else(|| read("/proc/self/attr/current")).unwrap_or_default();
        if label.is_empty() || label == "unconfined" {
            return Some("系统只给有 AppArmor 配置的程序用户命名空间（这个程序没有）".into());
        }
    }
    None
}
