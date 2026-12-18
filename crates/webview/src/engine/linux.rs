//! Linux 上启动内核要定的：运行文件在哪、开不开沙箱。
//!
//! 运行文件（`libcef.so`、资源包、ICU 数据、语言包、子进程程序、`chrome-sandbox`）在同一个目录里：开发时在可执行文件旁边，
//! 打成包以后在 `/usr/lib/<应用>/`（可执行文件在 `/usr/bin`，按 rpath 找到 `libcef.so`）。所以按 `libcef.so` 实际从哪
//! 加载的找（[`runtime_dir`]），资源、语言包、子进程程序都告诉内核在那里。
//!
//! 沙箱（[`sandbox`]）：内核在 Linux 上有两种。用户命名空间（不用特权；Ubuntu 24.04 起默认只给有 AppArmor 配置的程序用），
//! 或者 setuid 的 `chrome-sandbox`（属于 root、带 setuid 位）。内核自身只会从启动前已有的 `CHROME_DEVEL_SANDBOX` 环境变量
//! 或主程序所在目录（`/proc/self/exe` 旁）查找 setuid 沙箱；CEF 视图是按需懒初始化的，此时应用已是多线程进程，
//! 不得在运行期修改进程环境变量，所以仅在内核自身能定位到可用沙箱时才启用。两种都用不了时内核会直接退出，这里先看出来、
//! 不开沙箱、记一条警告。

use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::Path;
#[cfg(target_os = "linux")]
use std::path::PathBuf;

/// `libcef.so` 所在的目录（看这个进程加载了哪些库）；找不到时 `None`
#[cfg(target_os = "linux")]
pub(super) fn runtime_dir() -> Option<PathBuf> {
    let maps = std::fs::read_to_string("/proc/self/maps").ok()?;
    maps.lines().filter_map(|line| line.split_whitespace().nth(5)).find(|path| path.ends_with("/libcef.so")).and_then(|path| Path::new(path).parent().map(Path::to_path_buf))
}

/// 用得了的沙箱
#[cfg(target_os = "linux")]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Sandbox {
    /// 用户命名空间
    Namespaces,
    /// setuid 的 `chrome-sandbox`（内核已能通过 `CHROME_DEVEL_SANDBOX` 或可执行文件旁直接定位）
    Setuid,
    /// 都用不了：为什么
    Unavailable(String),
}

/// 这台机器上、这个进程能用哪种沙箱。`runtime` 是 `libcef.so` 所在目录（仅用于诊断提示，不在运行期修改环境变量）
#[cfg(target_os = "linux")]
pub(super) fn sandbox(runtime: Option<&Path>) -> Sandbox {
    let env_sandbox = std::env::var_os("CHROME_DEVEL_SANDBOX").filter(|v| !v.is_empty()).map(PathBuf::from);
    let exe_dir = std::env::current_exe().ok().and_then(|exe| exe.parent().map(Path::to_path_buf));
    resolve_sandbox(env_sandbox.as_deref(), exe_dir.as_deref(), runtime, namespaces_blocked(), setuid_ready)
}

/// 判断 CEF 在不改动运行期环境变量的前提下能否直接找到可用沙箱
#[cfg(target_os = "linux")]
fn resolve_sandbox(
    env_sandbox: Option<&Path>,
    exe_dir: Option<&Path>,
    runtime_dir: Option<&Path>,
    namespaces_blocked: Option<String>,
    is_setuid_ready: impl Fn(&Path) -> bool,
) -> Sandbox {
    if let Some(path) = env_sandbox.filter(|p| !p.as_os_str().is_empty())
        && is_setuid_ready(path)
    {
        return Sandbox::Setuid;
    }
    if let Some(dir) = exe_dir
        && is_setuid_ready(&dir.join("chrome-sandbox"))
    {
        return Sandbox::Setuid;
    }
    match namespaces_blocked {
        None => Sandbox::Namespaces,
        Some(reason) => {
            if let Some(dir) = runtime_dir
                && exe_dir != Some(dir)
                && is_setuid_ready(&dir.join("chrome-sandbox"))
            {
                let helper = dir.join("chrome-sandbox");
                return Sandbox::Unavailable(format!(
                    "{reason}；{} 虽然已设成属于 root、带 setuid 位，但不在可执行文件旁边且启动前未设 CHROME_DEVEL_SANDBOX（运行期多线程下不再修改环境变量）",
                    helper.display()
                ));
            }
            let expected = runtime_dir
                .or(exe_dir)
                .map(|dir| dir.join("chrome-sandbox"))
                .unwrap_or_else(|| Path::new("chrome-sandbox").to_path_buf());
            Sandbox::Unavailable(format!("{reason}，{} 也没有设成属于 root、带 setuid 位", expected.display()))
        }
    }
}

/// `chrome-sandbox` 属于 root、带 setuid 位、能执行
#[cfg(target_os = "linux")]
fn setuid_ready(path: &Path) -> bool {
    std::fs::metadata(path).is_ok_and(|meta| meta.is_file() && meta.uid() == 0 && meta.permissions().mode() & 0o4111 == 0o4111)
}

/// 不用特权的用户命名空间被系统关掉了的原因；能用时 `None`
#[cfg(target_os = "linux")]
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
