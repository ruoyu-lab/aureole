//! iOS 软键盘通知观察：监听 `UIKeyboardWillChangeFrameNotification` 与 `UIKeyboardWillHideNotification`，
//! 把键盘最终矩形换算到根视图坐标系后计算挡住底部的高度并通知宿主更新 `keyboard_inset`。

use std::panic::AssertUnwindSafe;
use std::ptr::NonNull;

use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, ProtocolObject};
use objc2_foundation::{NSNotification, NSNotificationCenter, NSObjectProtocol, NSOperationQueue, NSValue};
use objc2_ui_kit::{
    NSValueUIGeometryExtensions, UIKeyboardFrameEndUserInfoKey, UIKeyboardWillChangeFrameNotification, UIKeyboardWillHideNotification, UIView, UIWindow,
};

use crate::ios_touch::keyboard_overlap_height;

/// 软键盘通知订阅守卫：释放时从通知中心摘除两个观察者
pub(super) struct KeyboardObserver {
    change: Retained<ProtocolObject<dyn NSObjectProtocol>>,
    hide: Retained<ProtocolObject<dyn NSObjectProtocol>>,
}

impl KeyboardObserver {
    /// 在主队列上订阅键盘框架变化与隐藏通知
    pub(super) fn register(window: Retained<UIWindow>, view: Retained<UIView>) -> Self {
        let center = NSNotificationCenter::defaultCenter();
        let main_queue = NSOperationQueue::mainQueue();

        let change_block = RcBlock::new(move |note: NonNull<NSNotification>| {
            // SAFETY: 系统通知中心传来的 `NSNotification` 指针在回调期间有效。
            let note = unsafe { note.as_ref() };
            let _ = std::panic::catch_unwind(AssertUnwindSafe(|| {
                let Some(user_info) = note.userInfo() else { return };
                // SAFETY: `UIKeyboardFrameEndUserInfoKey` 是 UIKit 导出的全局常量键。
                let key = unsafe { UIKeyboardFrameEndUserInfoKey };
                let Some(raw) = user_info.objectForKey(key) else { return };
                let Ok(value) = raw.downcast::<NSValue>() else { return };
                // SAFETY: 键盘框架通知的值类型为包装 `CGRect` 的 `NSValue`，先已通过 `downcast` 校验类型。
                let end_frame = unsafe { value.CGRectValue() };
                // 从屏幕坐标转到窗口坐标，再转到根视图坐标，自动适配横竖屏与分屏
                let in_window = window.convertRect_fromWindow(end_frame, None);
                let in_view = view.convertRect_fromView(in_window, None);
                let view_height = view.bounds().size.height as f32;
                let inset = keyboard_overlap_height(view_height, in_view.origin.y as f32, in_view.size.height as f32);
                super::on_keyboard_inset(inset);
            }));
        });

        let hide_block = RcBlock::new(move |_note: NonNull<NSNotification>| {
            let _ = std::panic::catch_unwind(AssertUnwindSafe(|| {
                super::on_keyboard_inset(0.0);
            }));
        });

        // SAFETY: 通知名为 UIKit 导出的全局常量，目标队列为主队列，block 持有有效引用且内部包了 `catch_unwind`。
        let change = unsafe {
            center.addObserverForName_object_queue_usingBlock(
                Some(UIKeyboardWillChangeFrameNotification),
                None,
                Some(&main_queue),
                &change_block,
            )
        };
        // SAFETY: 同上。
        let hide = unsafe {
            center.addObserverForName_object_queue_usingBlock(
                Some(UIKeyboardWillHideNotification),
                None,
                Some(&main_queue),
                &hide_block,
            )
        };

        Self { change, hide }
    }
}

impl Drop for KeyboardObserver {
    fn drop(&mut self) {
        let center = NSNotificationCenter::defaultCenter();
        let change: &AnyObject = self.change.as_ref();
        let hide: &AnyObject = self.hide.as_ref();
        // SAFETY: `change` 和 `hide` 均为上面 `addObserverForName:object:queue:usingBlock:` 返回的观察者令牌。
        unsafe {
            center.removeObserver(change);
            center.removeObserver(hide);
        }
    }
}
