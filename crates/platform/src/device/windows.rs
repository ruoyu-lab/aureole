//! Windows：屏幕常亮用线程的执行状态（主线程上设，"要显示器、要系统"一直有效到关掉）；
//! 应用图标上的数字画成一个小图标，叠在这个进程此刻开着的窗口的任务栏按钮上（任务栏的覆盖图标）；
//! 安全存储是凭据管理器里的通用凭据，名字是"应用的标识/键"，内容最多 2560 字节；
//! 开机自启是当前用户的 `Run` 注册表项（名字是应用的标识，值是带引号的可执行文件路径），用户在任务管理器的“启动应用”里禁用了的算没开。

use std::ffi::c_void;

use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize};
use windows::Win32::UI::Shell::{ITaskbarList3, TaskbarList};
use windows::Win32::UI::WindowsAndMessaging::HICON;
use windows::core::PCWSTR;
use windows_sys::Win32::Foundation::{ERROR_NOT_FOUND, GetLastError, LPARAM, RECT};
use windows_sys::Win32::Graphics::Gdi::{
    ANTIALIASED_QUALITY, BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CLIP_DEFAULT_PRECIS, CreateBitmap, CreateCompatibleDC, CreateDIBSection, CreateFontW,
    DEFAULT_CHARSET, DEFAULT_PITCH, DIB_RGB_COLORS, DT_CENTER, DT_SINGLELINE, DT_VCENTER, DeleteDC, DeleteObject, DrawTextW, FW_BOLD, GdiFlush,
    OUT_DEFAULT_PRECIS, SelectObject, SetBkMode, SetTextColor, TRANSPARENT,
};
use windows_sys::Win32::Security::Credentials::{CRED_PERSIST_LOCAL_MACHINE, CRED_TYPE_GENERIC, CREDENTIALW, CredDeleteW, CredFree, CredReadW, CredWriteW};
use windows_sys::Win32::System::Power::{ES_CONTINUOUS, ES_DISPLAY_REQUIRED, ES_SYSTEM_REQUIRED, SetThreadExecutionState};
use windows_sys::Win32::System::Threading::GetCurrentProcessId;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateIconIndirect, DestroyIcon, EnumWindows, GW_OWNER, GetSystemMetrics, GetWindow, GetWindowThreadProcessId, ICONINFO, IsWindowVisible, SM_CXSMICON,
};

use crate::PlatformError;

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(Some(0)).collect()
}

pub(super) fn set_keep_awake(on: bool) -> bool {
    let flags = if on { ES_CONTINUOUS | ES_DISPLAY_REQUIRED | ES_SYSTEM_REQUIRED } else { ES_CONTINUOUS };
    // SAFETY: 只改调用线程的执行状态
    unsafe { SetThreadExecutionState(flags) != 0 }
}

// ---------- 任务栏按钮上的数字 ----------

pub(super) fn set_badge(count: u32) -> bool {
    let windows = own_windows();
    // SAFETY: 主线程上（窗口库已经初始化过 COM，这里再进一次、配对退出）用任务栏的接口；图标在设完以后销毁（任务栏自己留了一份）
    unsafe {
        let entered = CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok();
        let done = (|| {
            let taskbar: ITaskbarList3 = CoCreateInstance(&TaskbarList, None, CLSCTX_INPROC_SERVER).ok()?;
            taskbar.HrInit().ok()?;
            let icon = if count > 0 { badge_icon(count) } else { std::ptr::null_mut() };
            let label = wide(&format!("{count} 条未读"));
            let description = if count > 0 { PCWSTR(label.as_ptr()) } else { PCWSTR::null() };
            for hwnd in &windows {
                let _ = taskbar.SetOverlayIcon(HWND(*hwnd), HICON(icon), description);
            }
            if !icon.is_null() {
                DestroyIcon(icon);
            }
            Some(())
        })();
        if entered {
            CoUninitialize();
        }
        done.is_some() && !windows.is_empty()
    }
}

/// 这个进程看得见的顶层窗口（有任务栏按钮的那些：没有所有者）
pub(crate) fn own_windows() -> Vec<*mut c_void> {
    unsafe extern "system" fn collect(hwnd: *mut c_void, found: LPARAM) -> i32 {
        // SAFETY: `found` 是下面传进来的列表；只读窗口的属性
        unsafe {
            let mut pid = 0;
            GetWindowThreadProcessId(hwnd, &mut pid);
            if pid == GetCurrentProcessId() && IsWindowVisible(hwnd) != 0 && GetWindow(hwnd, GW_OWNER).is_null() {
                (*(found as *mut Vec<*mut c_void>)).push(hwnd);
            }
        }
        1
    }
    let mut found: Vec<*mut c_void> = Vec::new();
    // SAFETY: 回调在返回之前跑完，列表一直活着
    unsafe { EnumWindows(Some(collect), &mut found as *mut _ as LPARAM) };
    found
}

/// 画一个红底白字的小圆（三位数时是胶囊形），系统小图标的大小
unsafe fn badge_icon(count: u32) -> *mut c_void {
    // SAFETY: 都是 GDI 的建对象、画、删对象，句柄在这里建、在这里删
    unsafe {
        let size = GetSystemMetrics(SM_CXSMICON).max(16);
        let text = if count > 99 { "99+".to_owned() } else { count.to_string() };
        let side = size as usize;
        let mut info: BITMAPINFO = std::mem::zeroed();
        info.bmiHeader = BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: size,
            biHeight: -size,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB,
            ..std::mem::zeroed()
        };
        let dc = CreateCompatibleDC(std::ptr::null_mut());
        // 先把字画成黑底白字，拿它当字的覆盖度（GDI 画字不写透明度）
        let mut text_bits: *mut c_void = std::ptr::null_mut();
        let text_bitmap = CreateDIBSection(dc, &info, DIB_RGB_COLORS, &mut text_bits, std::ptr::null_mut(), 0);
        let previous = SelectObject(dc, text_bitmap);
        let height = if text.chars().count() > 2 { size * 9 / 16 } else { size * 3 / 4 };
        let face = wide("Segoe UI");
        let font = CreateFontW(
            -height, 0, 0, 0, FW_BOLD as i32, 0, 0, 0, DEFAULT_CHARSET as u32, OUT_DEFAULT_PRECIS as u32, CLIP_DEFAULT_PRECIS as u32,
            ANTIALIASED_QUALITY as u32, DEFAULT_PITCH as u32, face.as_ptr(),
        );
        let previous_font = SelectObject(dc, font);
        SetTextColor(dc, 0x00ff_ffff);
        SetBkMode(dc, TRANSPARENT as i32);
        let mut rect = RECT { left: 0, top: 0, right: size, bottom: size };
        let label: Vec<u16> = text.encode_utf16().collect();
        DrawTextW(dc, label.as_ptr(), label.len() as i32, &mut rect, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
        GdiFlush();
        let coverage: Vec<u8> = std::slice::from_raw_parts(text_bits.cast::<u8>(), side * side * 4).chunks(4).map(|px| px[2]).collect();
        SelectObject(dc, previous_font);
        DeleteObject(font);
        SelectObject(dc, previous);
        DeleteObject(text_bitmap);

        // 再画底：红色的圆或胶囊，边缘按距离抗锯齿，字的地方混成白色
        let mut color_bits: *mut c_void = std::ptr::null_mut();
        let color_bitmap = CreateDIBSection(dc, &info, DIB_RGB_COLORS, &mut color_bits, std::ptr::null_mut(), 0);
        let pixels = std::slice::from_raw_parts_mut(color_bits.cast::<u8>(), side * side * 4);
        let radius = size as f32 / 2.0;
        let pill = text.chars().count() > 2;
        for y in 0..side {
            for x in 0..side {
                let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
                // 胶囊：两头的圆心之间是直的；一位、两位数时两个圆心重合（圆）
                let half = if pill { radius * 0.15 } else { 0.0 };
                let cx = px.clamp(radius - half, radius + half);
                let distance = ((px - cx).powi(2) + (py - radius).powi(2)).sqrt();
                let shape = (radius - distance).clamp(0.0, 1.0);
                let ink = coverage[y * side + x] as f32 / 255.0;
                let blend = |base: f32| (base + (255.0 - base) * ink).round() as u8;
                let i = (y * side + x) * 4;
                pixels[i] = blend(0x38 as f32);
                pixels[i + 1] = blend(0x34 as f32);
                pixels[i + 2] = blend(0xd1 as f32);
                pixels[i + 3] = (shape * 255.0).round() as u8;
            }
        }
        let mask = CreateBitmap(size, size, 1, 1, std::ptr::null());
        let icon_info = ICONINFO { fIcon: 1, xHotspot: 0, yHotspot: 0, hbmMask: mask, hbmColor: color_bitmap };
        let icon = CreateIconIndirect(&icon_info);
        DeleteObject(mask);
        DeleteObject(color_bitmap);
        DeleteDC(dc);
        icon
    }
}

// ---------- 凭据管理器 ----------

/// 凭据内容的上限（`CRED_MAX_CREDENTIAL_BLOB_SIZE`）
const MAX_BLOB: usize = 5 * 512;

fn target(service: &str, key: &str) -> Vec<u16> {
    wide(&format!("{service}/{key}"))
}

/// 没有登录会话（`ERROR_NO_SUCH_LOGON_SESSION`）：服务、远程登录进来的会话里没有凭据管理器
const NO_SUCH_LOGON_SESSION: u32 = 1312;

fn last_error(what: &str) -> PlatformError {
    // SAFETY: 读调用线程上一次的错误码
    let code = unsafe { GetLastError() };
    if code == NO_SUCH_LOGON_SESSION {
        return PlatformError::Unsupported(format!("{what}：这个登录会话没有凭据管理器（服务、远程登录的会话里没有）").into());
    }
    PlatformError::System(format!("{what}：凭据管理器返回错误 {code}").into())
}

pub(super) fn read_secret(service: &str, key: &str) -> Result<Option<Vec<u8>>, PlatformError> {
    let name = target(service, key);
    let mut credential: *mut CREDENTIALW = std::ptr::null_mut();
    // SAFETY: 名字以 0 结尾；成功时 `credential` 指向系统分配的凭据，用完 `CredFree`
    unsafe {
        if CredReadW(name.as_ptr(), CRED_TYPE_GENERIC, 0, &mut credential) == 0 {
            return if GetLastError() == ERROR_NOT_FOUND { Ok(None) } else { Err(last_error("读凭据")) };
        }
        let blob = &*credential;
        let value = if blob.CredentialBlob.is_null() {
            Vec::new()
        } else {
            std::slice::from_raw_parts(blob.CredentialBlob, blob.CredentialBlobSize as usize).to_vec()
        };
        CredFree(credential.cast());
        Ok(Some(value))
    }
}

pub(super) fn write_secret(service: &str, key: &str, value: &[u8]) -> Result<(), PlatformError> {
    if value.len() > MAX_BLOB {
        return Err(PlatformError::System(format!("凭据管理器一条最多 {MAX_BLOB} 字节，这一条 {} 字节", value.len()).into()));
    }
    let mut name = target(service, key);
    let mut user = wide(service);
    // SAFETY: 结构体里的指针在调用期间都活着；系统拷一份存起来
    unsafe {
        let mut credential: CREDENTIALW = std::mem::zeroed();
        credential.Type = CRED_TYPE_GENERIC;
        credential.TargetName = name.as_mut_ptr();
        credential.UserName = user.as_mut_ptr();
        credential.CredentialBlobSize = value.len() as u32;
        credential.CredentialBlob = value.as_ptr().cast_mut();
        credential.Persist = CRED_PERSIST_LOCAL_MACHINE;
        if CredWriteW(&credential, 0) == 0 {
            return Err(last_error("写凭据"));
        }
    }
    Ok(())
}

pub(super) fn delete_secret(service: &str, key: &str) -> Result<(), PlatformError> {
    let name = target(service, key);
    // SAFETY: 名字以 0 结尾
    unsafe {
        if CredDeleteW(name.as_ptr(), CRED_TYPE_GENERIC, 0) == 0 && GetLastError() != ERROR_NOT_FOUND {
            return Err(last_error("删凭据"));
        }
    }
    Ok(())
}

// ---------- 开机自启 ----------

const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const APPROVED_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run";

pub(super) fn set_launch_at_login(on: bool) -> Result<(), PlatformError> {
    use windows_sys::Win32::System::Registry::{HKEY_CURRENT_USER, REG_SZ, RegDeleteKeyValueW, RegSetKeyValueW};
    let key = wide(RUN_KEY);
    let name = wide(&super::app_identity());
    // SAFETY: 名字都以 0 结尾；值是以 0 结尾的 UTF-16，长度按字节算
    let status = unsafe {
        if on {
            let program = super::launch_program()?;
            let value = wide(&format!("\"{}\"", program.display()));
            RegSetKeyValueW(HKEY_CURRENT_USER, key.as_ptr(), name.as_ptr(), REG_SZ, value.as_ptr().cast(), (value.len() * 2) as u32)
        } else {
            let status = RegDeleteKeyValueW(HKEY_CURRENT_USER, key.as_ptr(), name.as_ptr());
            if status == windows_sys::Win32::Foundation::ERROR_FILE_NOT_FOUND { 0 } else { status }
        }
    };
    if status == 0 { Ok(()) } else { Err(PlatformError::System(format!("改注册表的启动项失败：{status}").into())) }
}

pub(super) fn launches_at_login() -> bool {
    use windows_sys::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_ANY, RegGetValueW};
    let name = wide(&super::app_identity());
    let read = |key: &str| -> Option<Vec<u8>> {
        let key = wide(key);
        let mut size = 0u32;
        // SAFETY: 先问大小，再读进足够大的缓冲区
        unsafe {
            if RegGetValueW(HKEY_CURRENT_USER, key.as_ptr(), name.as_ptr(), RRF_RT_ANY, std::ptr::null_mut(), std::ptr::null_mut(), &mut size) != 0 {
                return None;
            }
            let mut data = vec![0u8; size as usize];
            if RegGetValueW(HKEY_CURRENT_USER, key.as_ptr(), name.as_ptr(), RRF_RT_ANY, std::ptr::null_mut(), data.as_mut_ptr().cast(), &mut size) != 0 {
                return None;
            }
            data.truncate(size as usize);
            Some(data)
        }
    };
    if read(RUN_KEY).is_none() {
        return false;
    }
    // 任务管理器禁用时第一个字节是单数（3），启用是双数（2、6）
    !read(APPROVED_KEY).is_some_and(|flags| flags.first().is_some_and(|first| first % 2 == 1))
}
