//! macOS 无障碍节点补丁：给 `accesskit_macos` 的 `AccessKitNode` 补上 `setAccessibilitySelectedText:`，
//! 并同步更新 `isAccessibilitySelectorAllowed:` 的回答。
//!
//! 原因：`accesskit_macos` 尚未实现 `setAccessibilitySelectedText:`，部分辅助、听写与自动化工具通过修改
//! `AXSelectedText` 写入文字时会被静默忽略。本模块在不修改第三方库、不依赖其私有字段布局的前提下：
//! - 校验类与方法签名后，只在进程生命周期内补装一次；
//! - 只对**此刻有键盘焦点**（节点 `isAccessibilityFocused` 为真且对应窗口焦点位于可编辑文字输入元素上）的节点回答允许并转发，
//!   通过事件循环异步投递 `Action::ReplaceSelectedText` 走核心的 `provided` 路径，绝不在借用元素树时重入；
//! - 找不到类或方法签名不匹配（如库升级后改名或已原生支持）时记录一条调试日志并安静跳过。

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::ffi::CStr;
use std::ptr;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{LazyLock, Mutex};

use accesskit::{Action, ActionData, ActionRequest, TreeId};
use accesskit_winit::WindowEvent as AccessibilityEvent;
use aureole_core::host::WeakWindowTree;
use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject, Bool, Imp, Method, Sel};
use objc2::{MainThreadMarker, ffi, msg_send, sel};
use objc2_foundation::NSString;
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use winit::event_loop::EventLoopProxy;
use winit::window::WindowId;

use crate::window::UserEvent;

const NODE_CLASS_NAME: &CStr = c"AccessKitNode";
const VOID_OBJ_ENCODING: &CStr = c"v@:@";

#[derive(Clone, Copy)]
struct OrigSelectorAllowed {
    imp: Imp,
    /// `true` 表示原方法返回 C99 `_Bool` / Rust `bool`（编码 `B`）；`false` 表示返回 `signed char`（编码 `c`）
    returns_c_bool: bool,
}

static ORIG_SELECTORS: LazyLock<Mutex<HashMap<usize, OrigSelectorAllowed>>> = LazyLock::new(|| Mutex::new(HashMap::new()));
static NODE_PATCH_INSTALLED: AtomicBool = AtomicBool::new(false);
static LOGGED_UNAVAILABLE: AtomicBool = AtomicBool::new(false);

type ActionDispatcher = Rc<dyn Fn(ActionRequest)>;

struct RegisteredWindow {
    tree: WeakWindowTree,
    dispatch: ActionDispatcher,
}

thread_local! {
    /// 主线程窗口登记表：以 `NSWindow`（即 `[ns_view accessibilityParent]`）地址为键，指向对应元素树与异步投递函数
    static WINDOWS: RefCell<HashMap<usize, RegisteredWindow>> = RefCell::new(HashMap::new());
    /// 防止在补丁方法执行期间重入自身
    static IN_PATCH: Cell<bool> = const { Cell::new(false) };
}

/// 窗口在 macOS 无障碍补丁登记表中的守卫；窗口关闭或释放时自动摘除
pub(crate) struct WindowRegistration {
    key: usize,
}

impl Drop for WindowRegistration {
    fn drop(&mut self) {
        let _ = WINDOWS.try_with(|map| {
            map.borrow_mut().remove(&self.key);
        });
    }
}

struct ReentryGuard;

impl ReentryGuard {
    fn enter() -> Option<Self> {
        IN_PATCH.with(|flag| {
            if flag.replace(true) {
                None
            } else {
                Some(Self)
            }
        })
    }
}

impl Drop for ReentryGuard {
    fn drop(&mut self) {
        IN_PATCH.with(|flag| flag.set(false));
    }
}

#[inline]
fn on_allowed_thread() -> bool {
    {
        MainThreadMarker::new().is_some()
    }
}

/// 登记桌面窗口供 macOS 无障碍补丁按 `accessibilityWindow` 查找对应的元素树，并返回自动注销守卫
pub(crate) fn register_window(
    window: &winit::window::Window,
    window_id: WindowId,
    tree: WeakWindowTree,
    proxy: EventLoopProxy<UserEvent>,
) -> Option<WindowRegistration> {
    MainThreadMarker::new()?;
    let Ok(handle) = window.window_handle() else { return None };
    let RawWindowHandle::AppKit(appkit) = handle.as_raw() else { return None };
    // SAFETY: `winit::window::Window` 在存活期间保证 `ns_view` 指向有效的 `NSView`（ObjC 对象），且已确认位于主线程
    let view: &AnyObject = unsafe { appkit.ns_view.cast().as_ref() };
    // SAFETY: `NSView` 实现了 `accessibilityParent`（与 `AccessKitNode::window` 一致）与 `window`，均返回可选对象指针
    let ax_window: Option<Retained<AnyObject>> = unsafe {
        let parent: Option<Retained<AnyObject>> = msg_send![view, accessibilityParent];
        parent.or_else(|| msg_send![view, window])
    };
    let ax_window = ax_window?;
    let key = ptr::from_ref(&*ax_window) as usize;
    let dispatch: ActionDispatcher = Rc::new(move |request| {
        let _ = proxy.send_event(UserEvent::Accessibility(accesskit_winit::Event {
            window_id,
            window_event: AccessibilityEvent::ActionRequested(request),
        }));
    });
    WINDOWS.with(|map| {
        map.borrow_mut().insert(key, RegisteredWindow { tree, dispatch });
    });
    // 如果 `AccessKitNode` 此时已注册就顺手装上；尚未注册时待首次激活无障碍后再安装
    let _ = try_install(false);
    Some(WindowRegistration { key })
}

/// 尝试给 `AccessKitNode` 安装 `setAccessibilitySelectedText:` 补丁（只安装一次，失败安静跳过）
pub(crate) fn install() -> bool {
    try_install(true)
}

fn try_install(log_missing: bool) -> bool {
    if NODE_PATCH_INSTALLED.load(Ordering::Acquire) {
        return true;
    }
    if MainThreadMarker::new().is_none() {
        return false;
    }
    let Some(class) = AnyClass::get(NODE_CLASS_NAME) else {
        if log_missing && !LOGGED_UNAVAILABLE.swap(true, Ordering::AcqRel) {
            tracing::debug!("未找到 macOS 无障碍节点类 AccessKitNode，跳过 setAccessibilitySelectedText: 补丁");
        }
        return false;
    };
    if install_on_class(class) {
        NODE_PATCH_INSTALLED.store(true, Ordering::Release);
        true
    } else {
        false
    }
}

fn is_bool_encoding(bytes: &[u8]) -> bool {
    matches!(bytes, b"B" | b"c")
}

fn verify_bool_getter(method: &Method) -> bool {
    method.arguments_count() == 2
        && is_bool_encoding(method.return_type().to_bytes())
        && method.argument_type(0).is_some_and(|t| t.to_bytes() == b"@")
        && method.argument_type(1).is_some_and(|t| t.to_bytes() == b":")
}

fn verify_object_getter(method: &Method) -> bool {
    method.arguments_count() == 2
        && method.return_type().to_bytes() == b"@"
        && method.argument_type(0).is_some_and(|t| t.to_bytes() == b"@")
        && method.argument_type(1).is_some_and(|t| t.to_bytes() == b":")
}

fn verify_selector_allowed(method: &Method) -> Option<bool> {
    if method.arguments_count() != 3 {
        return None;
    }
    let ret = method.return_type();
    let returns_c_bool = match ret.to_bytes() {
        b"B" => true,
        b"c" => false,
        _ => return None,
    };
    if !method.argument_type(0).is_some_and(|t| t.to_bytes() == b"@")
        || !method.argument_type(1).is_some_and(|t| t.to_bytes() == b":")
        || !method.argument_type(2).is_some_and(|t| t.to_bytes() == b":")
    {
        return None;
    }
    Some(returns_c_bool)
}

/// 给指定类安装 `setAccessibilitySelectedText:` 并包裹它自己的 `isAccessibilitySelectorAllowed:`。
/// 幂等：同一个类重复调用返回 `true` 且无副作用；签名不符或类已自带该方法时安静跳过并返回 `false`。
fn install_on_class(class: &'static AnyClass) -> bool {
    if !on_allowed_thread() {
        return false;
    }
    let class_key = ptr::from_ref(class) as usize;
    let mut map = ORIG_SELECTORS.lock().unwrap_or_else(|e| e.into_inner());
    if map.contains_key(&class_key) {
        return true;
    }

    let own_methods = class.instance_methods();
    if own_methods.iter().any(|m| m.name() == sel!(setAccessibilitySelectedText:)) {
        tracing::debug!(class = ?class.name(), "无障碍节点类已自带 setAccessibilitySelectedText:，跳过补丁");
        return false;
    }

    let Some(allowed_method) = own_methods.iter().copied().find(|m| m.name() == sel!(isAccessibilitySelectorAllowed:)) else {
        tracing::debug!(class = ?class.name(), "无障碍节点类未直接定义 isAccessibilitySelectorAllowed:，跳过补丁");
        return false;
    };
    let Some(returns_c_bool) = verify_selector_allowed(allowed_method) else {
        tracing::debug!(class = ?class.name(), "isAccessibilitySelectorAllowed: 方法签名不符合预期，跳过补丁");
        return false;
    };

    if !class.instance_method(sel!(isAccessibilityFocused)).is_some_and(verify_bool_getter) {
        tracing::debug!(class = ?class.name(), "isAccessibilityFocused 方法缺失或签名不符合预期，跳过补丁");
        return false;
    }
    if !class.instance_method(sel!(accessibilityWindow)).is_some_and(verify_object_getter) {
        tracing::debug!(class = ?class.name(), "accessibilityWindow 方法缺失或签名不符合预期，跳过补丁");
        return false;
    }

    let orig_imp = allowed_method.implementation();
    type SetSelectedTextFn = unsafe extern "C-unwind" fn(&AnyObject, Sel, *mut AnyObject);
    type IsSelectorAllowedFn = unsafe extern "C-unwind" fn(&AnyObject, Sel, Sel) -> Bool;
    // SAFETY: 两个函数指针的调用约定、参数和返回值均与 Objective-C 方法 `v@:@` 和 `B@::`/`c@::` 严格一致；
    // `Imp` 只是 ObjC 运行时的不透明函数指针，运行时按选择子调用时会按声明签名还原调用
    let (set_imp, allowed_imp): (Imp, Imp) = unsafe {
        (
            std::mem::transmute::<SetSelectedTextFn, Imp>(set_accessibility_selected_text),
            std::mem::transmute::<IsSelectorAllowedFn, Imp>(is_accessibility_selector_allowed),
        )
    };

    let class_ptr = ptr::from_ref(class).cast_mut();
    // SAFETY: `class_ptr` 指向 ObjC 运行时永久存活的已注册类；类型编码以 NUL 结尾且与 `set_accessibility_selected_text` 签名匹配
    let added = unsafe { ffi::class_addMethod(class_ptr, sel!(setAccessibilitySelectedText:), set_imp, VOID_OBJ_ENCODING.as_ptr()) };
    if !added.as_bool() {
        tracing::debug!(class = ?class.name(), "无法为无障碍节点类添加 setAccessibilitySelectedText:，跳过补丁");
        return false;
    }

    // 先登记原实现再替换，确保替换生效后第一次调用就能查到原 IMP
    map.insert(class_key, OrigSelectorAllowed { imp: orig_imp, returns_c_bool });

    // SAFETY: 上文已通过 `class.instance_methods()` 确认 `isAccessibilitySelectorAllowed:` 直接定义在 `class` 本身（非父类），
    // 因此 `class_getInstanceMethod` 返回的是本类的方法条目；替换后的 `allowed_imp` 签名与原方法 ABI 一致
    let raw_method = unsafe { ffi::class_getInstanceMethod(class_ptr, sel!(isAccessibilitySelectorAllowed:)) };
    if raw_method.is_null() {
        map.remove(&class_key);
        return false;
    }
    // SAFETY: `raw_method` 非空且归属于本类，`allowed_imp` 生命周期为整个进程
    let _ = unsafe { ffi::method_setImplementation(raw_method, allowed_imp) };
    true
}

fn lookup_original_imp(class: &AnyClass) -> Option<OrigSelectorAllowed> {
    let map = ORIG_SELECTORS.lock().unwrap_or_else(|e| e.into_inner());
    let mut current = Some(class);
    while let Some(cls) = current {
        if let Some(&entry) = map.get(&(ptr::from_ref(cls) as usize)) {
            return Some(entry);
        }
        current = cls.superclass();
    }
    None
}

fn node_is_focused(this: &AnyObject) -> bool {
    // SAFETY: 安装前已校验 `this` 所属类实现了 `isAccessibilityFocused` 且签名为无参返回布尔值（`B`/`c`）
    unsafe { msg_send![this, isAccessibilityFocused] }
}

fn node_window_key(this: &AnyObject) -> Option<usize> {
    // SAFETY: 安装前已校验 `this` 所属类实现了 `accessibilityWindow` 且签名为无参返回对象指针（`@`）
    let window: Option<Retained<AnyObject>> = unsafe { msg_send![this, accessibilityWindow] };
    window.map(|w| ptr::from_ref(&*w) as usize)
}

fn focused_target_for_node(this: &AnyObject) -> Option<(accesskit::NodeId, ActionDispatcher)> {
    if !on_allowed_thread() {
        return None;
    }
    if !node_is_focused(this) {
        return None;
    }
    let key = node_window_key(this)?;
    let (tree_weak, dispatch) = WINDOWS.with(|map| {
        let map = map.borrow();
        let entry = map.get(&key)?;
        Some((entry.tree.clone(), entry.dispatch.clone()))
    })?;
    let tree = tree_weak.upgrade()?;
    // `focused_text_input_accessibility_id` 内部使用 `try_borrow`，借用中返回 `None` 绝不重入或 panic
    let target_node = tree.focused_text_input_accessibility_id()?;
    Some((target_node, dispatch))
}

unsafe extern "C-unwind" fn is_accessibility_selector_allowed(this: &AnyObject, cmd: Sel, selector: Sel) -> Bool {
    if selector == sel!(setAccessibilitySelectedText:) {
        let allowed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let Some(_guard) = ReentryGuard::enter() else { return false };
            focused_target_for_node(this).is_some()
        }))
        .unwrap_or(false);
        return Bool::new(allowed);
    }

    let Some(orig) = lookup_original_imp(this.class()) else {
        return Bool::NO;
    };
    if orig.returns_c_bool {
        type OrigBool = unsafe extern "C-unwind" fn(&AnyObject, Sel, Sel) -> bool;
        // SAFETY: 安装时已验证原方法签名为 `B@::`，与 `OrigBool` 一致，且 `this`/`cmd`/`selector` 由 ObjC 运行时合法传入
        let func: OrigBool = unsafe { std::mem::transmute::<Imp, OrigBool>(orig.imp) };
        // SAFETY: 按验证后的原签名透传调用原实现
        Bool::new(unsafe { func(this, cmd, selector) })
    } else {
        type OrigChar = unsafe extern "C-unwind" fn(&AnyObject, Sel, Sel) -> Bool;
        // SAFETY: 安装时已验证原方法签名为 `c@::`，与 `OrigChar` 一致，且 `this`/`cmd`/`selector` 由 ObjC 运行时合法传入
        let func: OrigChar = unsafe { std::mem::transmute::<Imp, OrigChar>(orig.imp) };
        // SAFETY: 按验证后的原签名透传调用原实现
        unsafe { func(this, cmd, selector) }
    }
}

unsafe extern "C-unwind" fn set_accessibility_selected_text(this: &AnyObject, _cmd: Sel, value: *mut AnyObject) {
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let Some(_guard) = ReentryGuard::enter() else { return };
        if value.is_null() {
            return;
        }
        // SAFETY: 已确认 `value` 非空；调用方按 `setAccessibilitySelectedText:` 签名传入有效的 ObjC 对象，
        // 随后用 `downcast_ref::<NSString>()` 做运行时类型检查，非字符串对象直接忽略
        let obj: &AnyObject = unsafe { &*value };
        let Some(ns_text) = obj.downcast_ref::<NSString>() else {
            return;
        };
        let Some((target_node, dispatch)) = focused_target_for_node(this) else {
            return;
        };
        let text = ns_text.to_string();
        dispatch(ActionRequest {
            action: Action::ReplaceSelectedText,
            target_tree: TreeId::ROOT,
            target_node,
            data: Some(ActionData::Value(text.into())),
        });
    }));
}
