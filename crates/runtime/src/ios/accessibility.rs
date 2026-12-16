//! iOS 无障碍（读屏）适配器：把核心无障碍树经 `accesskit_ios::Adapter` 接到根视图 `AureoleView` 上。
//!
//! 在系统辅助技术（VoiceOver / Switch Control / Speak Screen）第一次请求之前，
//! 适配器停在 `Inactive` 状态，不构建核心无障碍树也不做每帧增量计算；
//! 激活后由 `HostWindow::accessibility` 增量更新，并把读屏请求的点按、设值、滚动动作交回核心。

use std::ffi::c_void;

use accesskit::{ActionHandler, ActionRequest, ActivationHandler, DeactivationHandler, TreeUpdate};
use objc2::runtime::AnyObject;
use objc2_core_foundation::CGPoint;

use aureole_core::host::WeakWindowTree;

use crate::window::{self, WindowHandle};

use super::view::AureoleView;

struct IosActivationHandler {
    tree: WeakWindowTree,
}

impl ActivationHandler for IosActivationHandler {
    fn request_initial_tree(&mut self) -> Option<TreeUpdate> {
        self.tree.upgrade().map(|tree| tree.activate_accessibility())
    }
}

struct IosActionHandler {
    handle: WindowHandle,
    tree: WeakWindowTree,
}

impl ActionHandler for IosActionHandler {
    fn do_action(&mut self, request: ActionRequest) {
        let Some(tree) = self.tree.upgrade() else { return };
        window::with_current(self.handle, || {
            tree.perform_accessibility_action(request);
        });
        super::wake_for_accessibility();
    }
}

struct IosDeactivationHandler {
    tree: WeakWindowTree,
}

impl DeactivationHandler for IosDeactivationHandler {
    fn deactivate_accessibility(&mut self) {
        if let Some(tree) = self.tree.upgrade() {
            tree.deactivate_accessibility();
        }
    }
}

/// 绑定在主线程根视图上的 `accesskit_ios::Adapter` 封装；释放时自动摘除系统无障碍通知监听
pub(super) struct IosAccessibility {
    adapter: accesskit_ios::Adapter,
}

impl IosAccessibility {
    /// 为根视图建立无障碍适配器（必须在主线程调用，视图存活期不短于本对象）
    pub(super) fn new(view: &AureoleView, handle: WindowHandle, tree: WeakWindowTree) -> Self {
        let view_ptr = (view as *const AureoleView).cast_mut().cast::<c_void>();
        // SAFETY: 在主线程调用，`view_ptr` 指向有效且强持有至窗口关闭后的 `AureoleView` 实例
        let adapter = unsafe {
            accesskit_ios::Adapter::new(
                view_ptr,
                IosActivationHandler { tree: tree.clone() },
                IosActionHandler { handle, tree: tree.clone() },
                IosDeactivationHandler { tree },
            )
        };
        Self { adapter }
    }

    /// 增量更新无障碍树（仅在读屏已激活时调用闭包并派发系统无障碍事件）
    pub(super) fn update(&self, update: TreeUpdate) {
        if let Some(events) = self.adapter.update_if_active(|| update) {
            events.raise();
        }
    }

    /// 根视图显示到屏幕上时通知适配器（读屏已开时主动构建初始树，没开时零开销直接返回）
    pub(super) fn view_did_appear(&self) {
        if let Some(events) = self.adapter.view_did_appear() {
            events.raise();
        }
    }

    /// 对应 `UIView::isAccessibilityElement`
    pub(super) fn is_accessibility_element(&self) -> bool {
        self.adapter.is_accessibility_element()
    }

    /// 对应 `UIView::accessibilityElements`（返回 autoreleased Objective-C 数组指针）
    pub(super) fn accessibility_elements(&self) -> *mut AnyObject {
        self.adapter.accessibility_elements().cast::<AnyObject>()
    }

    /// 对应 `UIView::accessibilityHitTest:`（返回 autoreleased Objective-C 节点指针或空指针）
    pub(super) fn hit_test(&self, point: CGPoint) -> *mut AnyObject {
        let pt = accesskit_ios::CGPoint::new(point.x, point.y);
        self.adapter.hit_test(pt).cast::<AnyObject>()
    }
}
