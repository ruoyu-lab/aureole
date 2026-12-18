//! 出错退出前的提示框：macOS 是 NSAlert，Windows 是 MessageBoxW，Linux 回退 `zenity` / `kdialog`（不可用时记录错误日志）。

/// 弹出一个模态的错误提示框，用户关掉后返回。只在主线程调用（macOS 不在主线程时不弹）
pub(crate) fn show(title: &str, message: &str) {
    imp::alert(title, message);
}

#[cfg(target_os = "macos")]
mod imp {
    use objc2::runtime::NSObjectProtocol;
    use objc2::{MainThreadMarker, sel};
    use objc2_app_kit::{NSAlert, NSAlertStyle, NSApplication};
    use objc2_foundation::NSString;

    pub fn alert(title: &str, message: &str) {
        let Some(mtm) = MainThreadMarker::new() else { return };
        let alert = NSAlert::new(mtm);
        alert.setAlertStyle(NSAlertStyle::Critical);
        alert.setMessageText(&NSString::from_str(title));
        alert.setInformativeText(&NSString::from_str(message));
        // 应用可能还没有窗口、没被激活：提示框放到最前面；macOS 14 起用 activate，更早的系统退回 activateIgnoringOtherApps
        let app = NSApplication::sharedApplication(mtm);
        if app.respondsToSelector(sel!(activate)) {
            app.activate();
        } else {
            #[allow(deprecated)]
            app.activateIgnoringOtherApps(true);
        }
        alert.runModal();
    }
}

#[cfg(target_os = "windows")]
mod imp {
    use windows_sys::Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MB_OK, MB_SETFOREGROUND, MessageBoxW};

    pub fn alert(title: &str, message: &str) {
        let wide = |s: &str| s.encode_utf16().chain(Some(0)).collect::<Vec<u16>>();
        let (title, message) = (wide(title), wide(message));
        // SAFETY: 两个字符串都以 0 结尾，在调用期间有效；没有父窗口
        unsafe { MessageBoxW(std::ptr::null_mut(), message.as_ptr(), title.as_ptr(), MB_OK | MB_ICONERROR | MB_SETFOREGROUND) };
    }
}

#[cfg(target_os = "linux")]
mod imp {
    use std::process::{Command, Stdio};

    use crate::system::portable;

    fn has_display() -> bool {
        ["DISPLAY", "WAYLAND_DISPLAY"].into_iter().any(|key| std::env::var_os(key).is_some_and(|v| !v.is_empty()))
    }

    fn in_path(program: &str) -> bool {
        std::env::var_os("PATH").is_some_and(|paths| std::env::split_paths(&paths).any(|dir| dir.join(program).is_file()))
    }

    pub fn alert(title: &str, message: &str) {
        if has_display() {
            let desktop = std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default();
            for program in portable::linux_alert_tool_order(&desktop) {
                if !in_path(program) {
                    continue;
                }
                let args = match program {
                    "kdialog" => portable::kdialog_alert_args(title, message),
                    _ => portable::zenity_alert_args(title, message),
                };
                if let Ok(mut child) = Command::new(program).args(&args).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn() {
                    let (t, m) = (title.to_owned(), message.to_owned());
                    let _ = std::thread::Builder::new().name("错误提示框".into()).spawn(move || {
                        if let Ok(status) = child.wait()
                            && !status.success()
                        {
                            tracing::error!(title = %t, message = %m, tool = program, "系统错误提示框进程退出异常");
                        }
                    });
                    return;
                }
            }
        }
        tracing::error!(%title, %message, "系统错误提示框不可用，已回退到错误日志");
    }
}

#[cfg(target_os = "ios")]
mod imp {
    pub fn alert(title: &str, message: &str) {
        crate::ios::alert(title, message);
    }
}

#[cfg(target_os = "android")]
mod imp {
    pub fn alert(title: &str, message: &str) {
        crate::android::alert(title, message);
    }
}

#[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux", target_os = "ios", target_os = "android")))]
mod imp {
    pub fn alert(title: &str, message: &str) {
        tracing::error!(%title, %message, "当前平台不支持系统错误提示框");
    }
}
