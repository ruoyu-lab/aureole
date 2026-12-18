//! macOS：屏幕常亮用电源管理的断言（"不让显示器因为没人操作而睡"，顺带系统也不睡），程序坞图标上的数字用程序坞图块的角标；
//! 开机自启：打包成 .app 时用系统的登录项服务（`SMAppService`，macOS 13 起，系统设置的“登录项”里看得到、关得掉），
//! 直接运行可执行文件时（开发时）在 `~/Library/LaunchAgents` 里写一个启动代理。

use std::ffi::c_void;
use std::sync::Mutex;

use objc2::msg_send;
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2_app_kit::NSApplication;
use objc2_foundation::{MainThreadMarker, NSString};

use crate::PlatformError;

#[link(name = "IOKit", kind = "framework")]
unsafe extern "C" {
    fn IOPMAssertionCreateWithName(kind: *const c_void, level: u32, name: *const c_void, id: *mut u32) -> i32;
    fn IOPMAssertionRelease(id: u32) -> i32;
}

/// 断言开着（`kIOPMAssertionLevelOn`）
const LEVEL_ON: u32 = 255;

/// 开着的断言的编号
static ASSERTION: Mutex<Option<u32>> = Mutex::new(None);

pub(super) fn set_keep_awake(on: bool) -> bool {
    let mut held = ASSERTION.lock().unwrap_or_else(|e| e.into_inner());
    match (on, *held) {
        (true, Some(_)) | (false, None) => true,
        (true, None) => {
            let kind = NSString::from_str("PreventUserIdleDisplaySleep");
            let name = NSString::from_str(&format!("{}: keep the screen on", super::app_identity()));
            let mut id = 0;
            // SAFETY: 两个字符串是和 CFString 通用的对象，调用期间活着；成功时写入断言编号
            let status = unsafe {
                IOPMAssertionCreateWithName(Retained::as_ptr(&kind).cast(), LEVEL_ON, Retained::as_ptr(&name).cast(), &mut id)
            };
            if status != 0 {
                tracing::warn!("屏幕常亮：电源断言建不了（{status}）");
                return false;
            }
            *held = Some(id);
            true
        }
        (false, Some(id)) => {
            // SAFETY: 编号是上面建的断言
            unsafe { IOPMAssertionRelease(id) };
            *held = None;
            true
        }
    }
}

pub(super) fn set_badge(count: u32) -> bool {
    let Some(mtm) = MainThreadMarker::new() else { return false };
    let app = NSApplication::sharedApplication(mtm);
    // SAFETY: 主线程上读应用的程序坞图块、设它的角标文字（`nil` 去掉）
    unsafe {
        let tile: Retained<AnyObject> = msg_send![&*app, dockTile];
        let label = (count > 0).then(|| NSString::from_str(&count.to_string()));
        let _: () = msg_send![&*tile, setBadgeLabel: label.as_deref()];
    }
    true
}

// ---------- 开机自启 ----------

#[link(name = "ServiceManagement", kind = "framework")]
unsafe extern "C" {}

/// `SMAppServiceStatus`
const ENABLED: isize = 1;
const REQUIRES_APPROVAL: isize = 2;

/// 打包成 .app、系统有登录项服务时是应用自己的那一项
fn main_app_service() -> Option<Retained<AnyObject>> {
    let bundle = objc2_foundation::NSBundle::mainBundle();
    if !bundle.bundlePath().to_string().ends_with(".app") {
        return None;
    }
    let class = objc2::runtime::AnyClass::get(c"SMAppService")?;
    // SAFETY: 类方法，返回应用自己的登录项
    unsafe { msg_send![class, mainAppService] }
}

pub(super) fn set_launch_at_login(on: bool) -> Result<(), PlatformError> {
    let Some(service) = main_app_service() else { return launch_agent(on) };
    let mut error: *mut AnyObject = std::ptr::null_mut();
    // SAFETY: 登记、取消应用自己的登录项；失败时 `error` 是自动释放的错误对象
    let done: bool = unsafe {
        if on { msg_send![&*service, registerAndReturnError: &mut error] } else { msg_send![&*service, unregisterAndReturnError: &mut error] }
    };
    if done {
        // SAFETY: 读状态
        let status: isize = unsafe { msg_send![&*service, status] };
        if on && status == REQUIRES_APPROVAL {
            tracing::warn!("开机自启：要用户在系统设置的“登录项”里允许");
        }
        return Ok(());
    }
    // 本来就没登记时取消算成功
    if !on && !launches_at_login() {
        return Ok(());
    }
    let reason = if error.is_null() {
        "系统没有说原因".to_owned()
    } else {
        // SAFETY: 错误对象活着（自动释放池里），读它的说明
        let text: Option<Retained<NSString>> = unsafe { msg_send![&*error, localizedDescription] };
        text.map(|text| text.to_string()).unwrap_or_default()
    };
    Err(PlatformError::Denied(format!("登录项：{reason}").into()))
}

pub(super) fn launches_at_login() -> bool {
    match main_app_service() {
        Some(service) => {
            // SAFETY: 读状态
            let status: isize = unsafe { msg_send![&*service, status] };
            status == ENABLED
        }
        None => agent_path().is_some_and(|path| path.exists()),
    }
}

/// 启动代理的位置：`~/Library/LaunchAgents/<应用的标识>.plist`
fn agent_path() -> Option<std::path::PathBuf> {
    let home = std::env::var_os("HOME")?;
    Some(std::path::Path::new(&home).join("Library/LaunchAgents").join(format!("{}.plist", super::app_identity())))
}

fn launch_agent(on: bool) -> Result<(), PlatformError> {
    let path = agent_path().ok_or_else(|| PlatformError::System("不知道用户的主目录".into()))?;
    if !on {
        return match std::fs::remove_file(&path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(PlatformError::System(format!("删不了 {}：{e}", path.display()).into())),
            _ => Ok(()),
        };
    }
    let program = super::launch_program()?;
    let escape = |text: &str| text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;");
    let plist = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
         <plist version=\"1.0\">\n<dict>\n\t<key>Label</key>\n\t<string>{}</string>\n\t<key>ProgramArguments</key>\n\t<array>\n\t\t<string>{}</string>\n\t</array>\n\
         \t<key>RunAtLoad</key>\n\t<true/>\n\t<key>ProcessType</key>\n\t<string>Interactive</string>\n</dict>\n</plist>\n",
        escape(&super::app_identity()),
        escape(&program.to_string_lossy()),
    );
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| PlatformError::System(format!("建不了 {}：{e}", parent.display()).into()))?;
    }
    std::fs::write(&path, plist).map_err(|e| PlatformError::System(format!("写不了 {}：{e}", path.display()).into()))
}
