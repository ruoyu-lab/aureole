//! Linux X11 多窗口协同（通过 `dlopen("libX11.so.6")` 运行时加载，零额外编译依赖，纯 Wayland 环境下优雅降级）：
//!
//! - `sort_windows_front_to_back`：读取根窗口的 `_NET_CLIENT_LIST_STACKING` 属性（从底到顶），按从前到后重排本应用窗口下标；
//! - `raise_inactive`：先确认窗口未最小化（`_NET_WM_STATE_HIDDEN` / `WM_STATE == IconicState`），再用 `XConfigureWindow(CWStackMode, Above)`
//!   在不抢键盘焦点的前提下将窗口置前；
//! - `set_cloaked`：仅在检测到活跃 X11 合成器（`_NET_WM_CM_S<screen>` 有拥有者）时通过 `_NET_WM_WINDOW_OPACITY` 设透明隐身或恢复；
//!   无合成器或非 X11 窗口时明确返回 `false`，供上层走降级交互策略；
//! - `prepare_show_inactive`：写入 `_NET_WM_USER_TIME = 0`，避免窗口首次映射时抢走正在拖拽窗口的焦点。

use std::ffi::{CStr, CString, c_char, c_int, c_long, c_uchar, c_uint, c_ulong, c_void};
use std::sync::{Mutex, OnceLock};

use raw_window_handle::{HasWindowHandle, RawWindowHandle};

use super::portable;

type Display = c_void;
type Window = c_ulong;
type Atom = c_ulong;
type Bool = c_int;

/// 与 `<X11/Xlib.h>` 的 `XWindowChanges` 布局一致
#[repr(C)]
struct XWindowChanges {
    x: c_int,
    y: c_int,
    width: c_int,
    height: c_int,
    border_width: c_int,
    sibling: Window,
    stack_mode: c_int,
}

const CW_STACK_MODE: c_uint = 1 << 6;
const STACK_MODE_ABOVE: c_int = 0;
const ANY_PROPERTY_TYPE: Atom = 0;
const PROP_MODE_REPLACE: c_int = 0;
const XA_CARDINAL: Atom = 6;
/// 单次读取窗口属性的最大 32 位元素个数（足够容纳海量客户端列表与状态原子）
const MAX_PROPERTY_ITEMS: c_long = 65_536;

type XOpenDisplayFn = unsafe extern "C" fn(*const c_char) -> *mut Display;
type XDefaultScreenFn = unsafe extern "C" fn(*mut Display) -> c_int;
type XDefaultRootWindowFn = unsafe extern "C" fn(*mut Display) -> Window;
type XInternAtomFn = unsafe extern "C" fn(*mut Display, *const c_char, Bool) -> Atom;
type XGetSelectionOwnerFn = unsafe extern "C" fn(*mut Display, Atom) -> Window;
type XGetWindowPropertyFn = unsafe extern "C" fn(
    *mut Display,
    Window,
    Atom,
    c_long,
    c_long,
    Bool,
    Atom,
    *mut Atom,
    *mut c_int,
    *mut c_ulong,
    *mut c_ulong,
    *mut *mut c_uchar,
) -> c_int;
type XChangePropertyFn = unsafe extern "C" fn(*mut Display, Window, Atom, Atom, c_int, c_int, *const c_uchar, c_int) -> c_int;
type XDeletePropertyFn = unsafe extern "C" fn(*mut Display, Window, Atom) -> c_int;
type XConfigureWindowFn = unsafe extern "C" fn(*mut Display, Window, c_uint, *mut XWindowChanges) -> c_int;
type XFlushFn = unsafe extern "C" fn(*mut Display) -> c_int;
type XFreeFn = unsafe extern "C" fn(*mut c_void) -> c_int;

struct X11Lib {
    open_display: XOpenDisplayFn,
    default_screen: XDefaultScreenFn,
    default_root_window: XDefaultRootWindowFn,
    intern_atom: XInternAtomFn,
    get_selection_owner: XGetSelectionOwnerFn,
    get_window_property: XGetWindowPropertyFn,
    change_property: XChangePropertyFn,
    delete_property: XDeletePropertyFn,
    configure_window: XConfigureWindowFn,
    flush: XFlushFn,
    free: XFreeFn,
}

// SAFETY: `X11Lib` 仅保存从常驻动态库加载的函数指针，可在多线程间共享读取
unsafe impl Send for X11Lib {}
// SAFETY: 同上，函数指针本身不可变
unsafe impl Sync for X11Lib {}

/// 从动态库句柄按符号名加载函数指针
///
/// # Safety
/// `handle` 必须来自有效的 `dlopen`，调用方保证符号名对应的实际 C 签名与类型 `T` 一致
unsafe fn load_symbol<T: Copy>(handle: *mut c_void, name: &CStr) -> Option<T> {
    // SAFETY: `handle` 和以 `\0` 结尾的 `name` 均有效
    let ptr = unsafe { libc::dlsym(handle, name.as_ptr()) };
    if ptr.is_null() {
        return None;
    }
    // SAFETY: 调用方保证 `T` 为对应 C 签名的函数指针，尺寸与 `ptr` 相同
    Some(unsafe { std::mem::transmute_copy(&ptr) })
}

fn x11_lib() -> Option<&'static X11Lib> {
    static LIB: OnceLock<Option<X11Lib>> = OnceLock::new();
    LIB.get_or_init(|| {
        // SAFETY: 以常量 C 字符串只读加载系统 X11 动态库，进程期间不卸载
        let handle = unsafe { libc::dlopen(c"libX11.so.6".as_ptr(), libc::RTLD_LAZY | libc::RTLD_LOCAL) };
        if handle.is_null() {
            return None;
        }
        // SAFETY: 所有符号均为标准 libX11 公开 ABI，签名与上方声明严格一致
        unsafe {
            Some(X11Lib {
                open_display: load_symbol(handle, c"XOpenDisplay")?,
                default_screen: load_symbol(handle, c"XDefaultScreen")?,
                default_root_window: load_symbol(handle, c"XDefaultRootWindow")?,
                intern_atom: load_symbol(handle, c"XInternAtom")?,
                get_selection_owner: load_symbol(handle, c"XGetSelectionOwner")?,
                get_window_property: load_symbol(handle, c"XGetWindowProperty")?,
                change_property: load_symbol(handle, c"XChangeProperty")?,
                delete_property: load_symbol(handle, c"XDeleteProperty")?,
                configure_window: load_symbol(handle, c"XConfigureWindow")?,
                flush: load_symbol(handle, c"XFlush")?,
                free: load_symbol(handle, c"XFree")?,
            })
        }
    })
    .as_ref()
}

struct X11Conn {
    display: *mut Display,
    root: Window,
    net_client_list_stacking: Atom,
    net_wm_state: Atom,
    net_wm_state_hidden: Atom,
    wm_state: Atom,
    net_wm_window_opacity: Atom,
    net_wm_user_time: Atom,
    cm_selection: Atom,
}

// SAFETY: `X11Conn` 独占它自己通过 `XOpenDisplay` 打开的连接，且始终由 `DISPLAY` 互斥锁串行访问
unsafe impl Send for X11Conn {}

static DISPLAY: Mutex<Option<X11Conn>> = Mutex::new(None);

fn with_conn<R>(f: impl FnOnce(&X11Lib, &X11Conn) -> R) -> Option<R> {
    let lib = x11_lib()?;
    let mut slot = DISPLAY.lock().unwrap_or_else(|e| e.into_inner());
    if slot.is_none() {
        // SAFETY: 传入空指针按 `DISPLAY` 环境变量连接默认 X 服务器
        let display = unsafe { (lib.open_display)(std::ptr::null()) };
        if display.is_null() {
            return None;
        }
        // SAFETY: `display` 为有效连接；所有原子名均为以 `\0` 结尾的常量或有效 CString
        let conn = unsafe {
            let screen = (lib.default_screen)(display);
            let root = (lib.default_root_window)(display);
            let intern = |name: &CStr, only_if_exists: bool| (lib.intern_atom)(display, name.as_ptr(), c_int::from(only_if_exists));
            let cm_name = CString::new(portable::x11_cm_selection_name(screen)).ok();
            let cm_selection = cm_name.as_deref().map_or(0, |name| intern(name, false));
            X11Conn {
                display,
                root,
                net_client_list_stacking: intern(c"_NET_CLIENT_LIST_STACKING", true),
                net_wm_state: intern(c"_NET_WM_STATE", true),
                net_wm_state_hidden: intern(c"_NET_WM_STATE_HIDDEN", true),
                wm_state: intern(c"WM_STATE", true),
                net_wm_window_opacity: intern(c"_NET_WM_WINDOW_OPACITY", false),
                net_wm_user_time: intern(c"_NET_WM_USER_TIME", false),
                cm_selection,
            }
        };
        *slot = Some(conn);
    }
    let conn = slot.as_ref()?;
    Some(f(lib, conn))
}

/// 提取 X11 窗口 XID（非 X11 句柄如 Wayland 返回 `None`）
fn window_xid(window: &dyn HasWindowHandle) -> Option<u64> {
    match window.window_handle().ok()?.as_raw() {
        #[allow(clippy::unnecessary_cast)]
        RawWindowHandle::Xlib(handle) => (handle.window != 0).then_some(handle.window as u64),
        RawWindowHandle::Xcb(handle) => Some(handle.window.get() as u64),
        _ => None,
    }
}

/// 保证 `XGetWindowProperty` 分配的缓冲区一定被 `XFree` 释放
struct XFreeGuard<'a> {
    lib: &'a X11Lib,
    ptr: *mut c_void,
}

impl Drop for XFreeGuard<'_> {
    fn drop(&mut self) {
        if !self.ptr.is_null() {
            // SAFETY: `ptr` 由 `XGetWindowProperty` 分配且只释放一次
            unsafe { (self.lib.free)(self.ptr) };
        }
    }
}

/// 读取窗口上 32 位格式属性（Xlib 约定：32 位属性在内存中按 `c_ulong` 数组返回，64 位系统上每项占 8 字节）
fn read_property_u32_list(lib: &X11Lib, display: *mut Display, window: Window, property: Atom) -> Option<Vec<u64>> {
    if property == 0 {
        return None;
    }
    let mut actual_type: Atom = 0;
    let mut actual_format: c_int = 0;
    let mut nitems: c_ulong = 0;
    let mut bytes_after: c_ulong = 0;
    let mut prop: *mut c_uchar = std::ptr::null_mut();
    // SAFETY: `display` 与输出指针均有效，返回的缓冲区立即交由 `XFreeGuard` 托管释放
    let status = unsafe {
        (lib.get_window_property)(
            display,
            window,
            property,
            0,
            MAX_PROPERTY_ITEMS,
            0,
            ANY_PROPERTY_TYPE,
            &mut actual_type,
            &mut actual_format,
            &mut nitems,
            &mut bytes_after,
            &mut prop,
        )
    };
    let _guard = XFreeGuard { lib, ptr: prop.cast() };
    if status != 0 || actual_type == 0 || actual_format != 32 || prop.is_null() {
        return None;
    }
    #[allow(clippy::unnecessary_cast)]
    let count = nitems as usize;
    // SAFETY: `XGetWindowProperty` 在 `actual_format == 32` 时返回 `count` 个按 `c_ulong` 对齐的元素
    let slice = unsafe { std::slice::from_raw_parts(prop.cast::<c_ulong>(), count) };
    #[allow(clippy::unnecessary_cast)]
    Some(slice.iter().map(|&v| v as u64).collect())
}

/// 读取根窗口 `_NET_CLIENT_LIST_STACKING`，按屏幕上从前到后重排窗口下标；
/// Wayland 窗口、无 X11 连接或窗口管理器不支持该属性时返回 `None`
pub(crate) fn sort_windows_front_to_back(windows: &[&dyn HasWindowHandle]) -> Option<Vec<usize>> {
    if windows.is_empty() {
        return with_conn(|_, _| Vec::new());
    }
    let xids: Vec<Option<u64>> = windows.iter().map(|w| window_xid(*w)).collect();
    if !xids.iter().any(Option::is_some) {
        return None;
    }
    with_conn(|lib, conn| {
        let stacking = read_property_u32_list(lib, conn.display, conn.root, conn.net_client_list_stacking)?;
        if stacking.is_empty() {
            return None;
        }
        Some(portable::sort_x11_windows_front_to_back(&xids, &stacking))
    })
    .flatten()
}

/// 在 X11 上不激活、不抢焦点地把窗口提到同层最前（已最小化/隐藏的窗口不动）
pub(crate) fn raise_inactive(window: &dyn HasWindowHandle) -> bool {
    let Some(xid) = window_xid(window) else { return false };
    let xid = xid as Window;
    with_conn(|lib, conn| {
        let states = read_property_u32_list(lib, conn.display, xid, conn.net_wm_state).unwrap_or_default();
        let wm_state = read_property_u32_list(lib, conn.display, xid, conn.wm_state).and_then(|v| v.first().copied());
        if portable::x11_is_window_hidden(&states, conn.net_wm_state_hidden, wm_state) {
            return false;
        }
        let mut changes = XWindowChanges { x: 0, y: 0, width: 0, height: 0, border_width: 0, sibling: 0, stack_mode: STACK_MODE_ABOVE };
        // SAFETY: `display` 与 `xid` 均有效，`changes` 完整初始化，只改叠放顺序不发激活/焦点请求
        unsafe {
            (lib.configure_window)(conn.display, xid, CW_STACK_MODE, &mut changes);
            (lib.flush)(conn.display);
        }
        true
    })
    .unwrap_or(false)
}

/// 仅当当前 X11 屏幕存在活跃合成器时通过 `_NET_WM_WINDOW_OPACITY` 暂时隐身窗口；
/// 无合成器或非 X11 窗口时返回 `false`，交由上层走降级策略
pub(crate) fn set_cloaked(window: &dyn HasWindowHandle, cloaked: bool) -> bool {
    let Some(xid) = window_xid(window) else { return false };
    let xid = xid as Window;
    with_conn(|lib, conn| {
        if conn.net_wm_window_opacity == 0 {
            return false;
        }
        if cloaked {
            // SAFETY: 查询屏幕合成器选择拥有者，无合成器时设透明度无效，必须返回 false
            let has_compositor = conn.cm_selection != 0 && unsafe { (lib.get_selection_owner)(conn.display, conn.cm_selection) != 0 };
            if !has_compositor {
                return false;
            }
            // Xlib 32 位属性按 c_ulong 传入
            let zero: c_ulong = 0;
            // SAFETY: `display`、`xid`、原子均有效，`zero` 位于栈上并按 format=32 传单个 c_ulong
            unsafe {
                (lib.change_property)(
                    conn.display,
                    xid,
                    conn.net_wm_window_opacity,
                    XA_CARDINAL,
                    32,
                    PROP_MODE_REPLACE,
                    (&raw const zero).cast::<c_uchar>(),
                    1,
                );
                (lib.flush)(conn.display);
            }
        } else {
            // SAFETY: 删除 `_NET_WM_WINDOW_OPACITY` 恢复窗口默认完全不透明
            unsafe {
                (lib.delete_property)(conn.display, xid, conn.net_wm_window_opacity);
                (lib.flush)(conn.display);
            }
        }
        true
    })
    .unwrap_or(false)
}

/// 映射不激活窗口前写入 `_NET_WM_USER_TIME = 0`，避免窗口管理器在显示时把键盘焦点切走
pub(crate) fn prepare_show_inactive(window: &dyn HasWindowHandle) {
    let Some(xid) = window_xid(window) else { return };
    let xid = xid as Window;
    let _ = with_conn(|lib, conn| {
        if conn.net_wm_user_time == 0 {
            return;
        }
        let zero: c_ulong = 0;
        // SAFETY: `display`、`xid`、原子均有效，`zero` 位于栈上并按 format=32 传单个 c_ulong
        unsafe {
            (lib.change_property)(
                conn.display,
                xid,
                conn.net_wm_user_time,
                XA_CARDINAL,
                32,
                PROP_MODE_REPLACE,
                (&raw const zero).cast::<c_uchar>(),
                1,
            );
            (lib.flush)(conn.display);
        }
    });
}
