//! UIKit 根视图控制器（[`AureoleViewController`]）与 Metal 根视图（[`AureoleView`]）。
//!
//! - [`AureoleViewController`]：状态栏文字深浅随应用外观切换，支持全部屏幕方向，
//!   并在 `viewDidAppear:` 里通知无障碍适配器激活（读屏未开时零开销）。
//! - [`AureoleView`]：`+layerClass` 返回 `CAMetalLayer`，全屏铺满场景；覆写布局、安全区、
//!   触摸、外接键盘按键（`pressesBegan/Ended/Cancelled:`）、无障碍容器方法以及完整系统文字输入协议
//!   （`UIKeyInput` / `UITextInput` / `UITextInputTraits`）。

use std::cell::Cell;
use std::panic::AssertUnwindSafe;

use objc2::rc::{Retained, Weak};
use objc2::runtime::{AnyClass, AnyObject, ProtocolObject};
use objc2::{ClassType, DefinedClass, MainThreadMarker, MainThreadOnly, Message, define_class, msg_send};
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use objc2_foundation::{
    NSArray, NSAttributedStringKey, NSComparisonResult, NSDictionary, NSInteger, NSObjectProtocol, NSRange, NSSet, NSString,
};
use objc2_quartz_core::CAMetalLayer;
use objc2_ui_kit::{
    NSWritingDirection, UIEvent, UIInterfaceOrientationMask, UIKeyInput, UIKeyboardType, UIPress, UIPressesEvent, UIReturnKeyType,
    UIStatusBarStyle, UITextAutocapitalizationType, UITextAutocorrectionType, UITextContentType, UITextInput, UITextInputDelegate,
    UITextInputStringTokenizer, UITextInputTokenizer, UITextInputTraits, UITextLayoutDirection, UITextPosition, UITextRange,
    UITextSelectionRect, UITextStorageDirection, UITouch, UITraitCollection, UIView, UIViewController,
};
use aureole_inline::InlineVec;

use aureole_core::{ImeRequest, InputEvent, Insets, TextInputState, host};

use crate::ios_text::{KeyRoute, RawIosKey};
use crate::text_snapshot::{TextEditAction, utf16_slice};
use crate::ios_touch::TouchPhase;

use super::text_input::{
    AureoleTextPosition, AureoleTextRange, TextInputIvars, ns_range_to_option, to_uikit_autocapitalization, to_uikit_autocorrection,
    to_uikit_content_type, to_uikit_keyboard_type, to_uikit_return_key,
};

pub(super) struct ViewControllerIvars {
    dark: Cell<bool>,
}

define_class!(
    // SAFETY: `UIViewController` 允许子类化，本类在主线程使用且不实现自定义 Drop
    #[unsafe(super(UIViewController))]
    #[thread_kind = MainThreadOnly]
    #[ivars = ViewControllerIvars]
    #[name = "AureoleViewController"]
    pub(super) struct AureoleViewController;

    unsafe impl NSObjectProtocol for AureoleViewController {}

    impl AureoleViewController {
        #[unsafe(method(preferredStatusBarStyle))]
        fn preferred_status_bar_style(&self) -> UIStatusBarStyle {
            if self.ivars().dark.get() { UIStatusBarStyle::LightContent } else { UIStatusBarStyle::DarkContent }
        }

        #[unsafe(method(supportedInterfaceOrientations))]
        fn supported_interface_orientations(&self) -> UIInterfaceOrientationMask {
            // 应用锁定的方向（`set_orientation`），没锁时是全部
            UIInterfaceOrientationMask(platform::ios::orientation_mask())
        }

        #[unsafe(method(viewDidAppear:))]
        fn view_did_appear(&self, animated: bool) {
            // SAFETY: 调用父类 `UIViewController::viewDidAppear:` 是 UIKit 覆写规范要求
            let _: () = unsafe { msg_send![super(self), viewDidAppear: animated] };
            let _ = std::panic::catch_unwind(AssertUnwindSafe(|| {
                super::on_view_did_appear();
            }));
        }
    }
);

impl AureoleViewController {
    pub(super) fn new(mtm: MainThreadMarker, dark: bool) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(ViewControllerIvars { dark: Cell::new(dark) });
        // SAFETY: 父类 `UIViewController::init` 无参数，返回初始化后的自身对象；实例变量已提前写入。
        unsafe { msg_send![super(this), init] }
    }

    /// 切换状态栏深浅风格：深色界面配浅色状态栏文字，浅色界面配深色状态栏文字
    pub(super) fn set_dark(&self, dark: bool) {
        if self.ivars().dark.replace(dark) != dark {
            self.setNeedsStatusBarAppearanceUpdate();
        }
    }
}

define_class!(
    // SAFETY: `UIView` 允许子类化，本类在主线程使用且不实现自定义 Drop
    #[unsafe(super(UIView))]
    #[thread_kind = MainThreadOnly]
    #[ivars = TextInputIvars]
    #[name = "AureoleView"]
    pub(super) struct AureoleView;

    unsafe impl NSObjectProtocol for AureoleView {}

    unsafe impl UITextInputTraits for AureoleView {
        #[unsafe(method(keyboardType))]
        fn keyboard_type(&self) -> UIKeyboardType {
            to_uikit_keyboard_type(self.ivars().traits().keyboard_type)
        }

        #[unsafe(method(returnKeyType))]
        fn return_key_type(&self) -> UIReturnKeyType {
            to_uikit_return_key(self.ivars().traits().return_key)
        }

        #[unsafe(method(autocorrectionType))]
        fn autocorrection_type(&self) -> UITextAutocorrectionType {
            to_uikit_autocorrection(self.ivars().traits().autocorrection)
        }

        #[unsafe(method(autocapitalizationType))]
        fn autocapitalization_type(&self) -> UITextAutocapitalizationType {
            to_uikit_autocapitalization(self.ivars().traits().autocapitalization)
        }

        #[unsafe(method(isSecureTextEntry))]
        fn is_secure_text_entry(&self) -> bool {
            self.ivars().traits().secure
        }
    }

    unsafe impl UIKeyInput for AureoleView {
        #[unsafe(method(hasText))]
        fn has_text(&self) -> bool {
            std::panic::catch_unwind(AssertUnwindSafe(|| {
                let ivars = self.ivars();
                ivars.snapshot.borrow().has_text(ivars.purpose.get())
            }))
            .unwrap_or(false)
        }

        #[unsafe(method(insertText:))]
        fn insert_text(&self, text: &NSString) {
            let _ = std::panic::catch_unwind(AssertUnwindSafe(|| {
                let inserted = text.to_string();
                let action = self.ivars().snapshot.borrow_mut().apply_insert_text(&inserted);
                super::on_text_edit_action(action);
            }));
        }

        #[unsafe(method(deleteBackward))]
        fn delete_backward(&self) {
            let _ = std::panic::catch_unwind(AssertUnwindSafe(|| {
                let action = self.ivars().snapshot.borrow_mut().apply_delete_backward();
                super::on_text_edit_action(action);
            }));
        }
    }

    unsafe impl UITextInput for AureoleView {
        #[unsafe(method_id(textInRange:))]
        fn text_in_range(&self, range: &UITextRange) -> Option<Retained<NSString>> {
            std::panic::catch_unwind(AssertUnwindSafe(|| {
                let bounds = AureoleTextRange::extract(range)?;
                let snap = self.ivars().snapshot.borrow();
                Some(NSString::from_str(utf16_slice(&snap.text, bounds)))
            }))
            .unwrap_or(None)
        }

        #[unsafe(method(replaceRange:withText:))]
        fn replace_range_with_text(&self, range: &UITextRange, text: &NSString) {
            let _ = std::panic::catch_unwind(AssertUnwindSafe(|| {
                let Some(bounds) = AureoleTextRange::extract(range) else { return };
                let replacement = text.to_string();
                let ime = self.ivars().snapshot.borrow_mut().apply_replace_range(bounds, &replacement);
                super::on_text_edit_action(TextEditAction::Ime(ime));
            }));
        }

        #[unsafe(method_id(selectedTextRange))]
        fn selected_text_range(&self) -> Option<Retained<UITextRange>> {
            std::panic::catch_unwind(AssertUnwindSafe(|| {
                let mtm = MainThreadMarker::from(self);
                let sel = self.ivars().snapshot.borrow().selection.clone();
                Some(AureoleTextRange::new(mtm, sel.start, sel.end).into_super())
            }))
            .unwrap_or(None)
        }

        #[unsafe(method(setSelectedTextRange:))]
        fn set_selected_text_range(&self, selected_text_range: Option<&UITextRange>) {
            let _ = std::panic::catch_unwind(AssertUnwindSafe(|| {
                let Some(range) = selected_text_range.and_then(AureoleTextRange::extract) else { return };
                let ime = self.ivars().snapshot.borrow_mut().apply_set_selection(range);
                super::on_text_edit_action(TextEditAction::Ime(ime));
            }));
        }

        #[unsafe(method_id(markedTextRange))]
        fn marked_text_range(&self) -> Option<Retained<UITextRange>> {
            std::panic::catch_unwind(AssertUnwindSafe(|| {
                let mtm = MainThreadMarker::from(self);
                let composing = self.ivars().snapshot.borrow().composing.clone()?;
                if composing.is_empty() {
                    return None;
                }
                Some(AureoleTextRange::new(mtm, composing.start, composing.end).into_super())
            }))
            .unwrap_or(None)
        }

        #[unsafe(method_id(markedTextStyle))]
        fn marked_text_style(&self) -> Option<Retained<NSDictionary<NSAttributedStringKey, AnyObject>>> {
            self.ivars().marked_style.borrow().clone()
        }

        #[unsafe(method(setMarkedTextStyle:))]
        unsafe fn set_marked_text_style(&self, marked_text_style: Option<&NSDictionary<NSAttributedStringKey, AnyObject>>) {
            *self.ivars().marked_style.borrow_mut() = marked_text_style.map(Message::retain);
        }

        #[unsafe(method(setMarkedText:selectedRange:))]
        fn set_marked_text_selected_range(&self, marked_text: Option<&NSString>, selected_range: NSRange) {
            let _ = std::panic::catch_unwind(AssertUnwindSafe(|| {
                let text = marked_text.map(|s| s.to_string()).unwrap_or_default();
                let selected = ns_range_to_option(selected_range);
                let ime = self.ivars().snapshot.borrow_mut().apply_set_marked_text(&text, selected);
                super::on_text_edit_action(TextEditAction::Ime(ime));
            }));
        }

        #[unsafe(method(unmarkText))]
        fn unmark_text(&self) {
            let _ = std::panic::catch_unwind(AssertUnwindSafe(|| {
                let ime = self.ivars().snapshot.borrow_mut().apply_unmark_text();
                if let Some(ime) = ime {
                    super::on_text_edit_action(TextEditAction::Ime(ime));
                }
            }));
        }

        #[unsafe(method_id(beginningOfDocument))]
        fn beginning_of_document(&self) -> Retained<UITextPosition> {
            let mtm = MainThreadMarker::from(self);
            AureoleTextPosition::new(mtm, 0).into_super()
        }

        #[unsafe(method_id(endOfDocument))]
        fn end_of_document(&self) -> Retained<UITextPosition> {
            let mtm = MainThreadMarker::from(self);
            let len = self.ivars().snapshot.borrow().utf16_len();
            AureoleTextPosition::new(mtm, len).into_super()
        }

        #[unsafe(method_id(textRangeFromPosition:toPosition:))]
        fn text_range_from_position_to_position(&self, from_position: &UITextPosition, to_position: &UITextPosition) -> Option<Retained<UITextRange>> {
            std::panic::catch_unwind(AssertUnwindSafe(|| {
                let mtm = MainThreadMarker::from(self);
                let len = self.ivars().snapshot.borrow().utf16_len();
                let a = AureoleTextPosition::extract(from_position)?.min(len);
                let b = AureoleTextPosition::extract(to_position)?.min(len);
                Some(AureoleTextRange::new(mtm, a, b).into_super())
            }))
            .unwrap_or(None)
        }

        #[unsafe(method_id(positionFromPosition:offset:))]
        fn position_from_position_offset(&self, position: &UITextPosition, offset: NSInteger) -> Option<Retained<UITextPosition>> {
            std::panic::catch_unwind(AssertUnwindSafe(|| self.offset_position(position, offset))).unwrap_or(None)
        }

        #[unsafe(method_id(positionFromPosition:inDirection:offset:))]
        fn position_from_position_in_direction_offset(
            &self,
            position: &UITextPosition,
            direction: UITextLayoutDirection,
            offset: NSInteger,
        ) -> Option<Retained<UITextPosition>> {
            std::panic::catch_unwind(AssertUnwindSafe(|| {
                let signed = match direction {
                    UITextLayoutDirection::Left | UITextLayoutDirection::Up => offset.checked_neg()?,
                    UITextLayoutDirection::Right | UITextLayoutDirection::Down => offset,
                    _ => return None,
                };
                self.offset_position(position, signed)
            }))
            .unwrap_or(None)
        }

        #[unsafe(method(comparePosition:toPosition:))]
        fn compare_position_to_position(&self, position: &UITextPosition, other: &UITextPosition) -> NSComparisonResult {
            let a = AureoleTextPosition::extract(position).unwrap_or(0);
            let b = AureoleTextPosition::extract(other).unwrap_or(0);
            match a.cmp(&b) {
                std::cmp::Ordering::Less => NSComparisonResult::Ascending,
                std::cmp::Ordering::Equal => NSComparisonResult::Same,
                std::cmp::Ordering::Greater => NSComparisonResult::Descending,
            }
        }

        #[unsafe(method(offsetFromPosition:toPosition:))]
        fn offset_from_position_to_position(&self, from: &UITextPosition, to_position: &UITextPosition) -> NSInteger {
            let a = AureoleTextPosition::extract(from).unwrap_or(0) as isize;
            let b = AureoleTextPosition::extract(to_position).unwrap_or(0) as isize;
            b.saturating_sub(a)
        }

        #[unsafe(method_id(inputDelegate))]
        fn input_delegate(&self) -> Option<Retained<ProtocolObject<dyn UITextInputDelegate>>> {
            self.load_input_delegate()
        }

        #[unsafe(method(setInputDelegate:))]
        fn set_input_delegate(&self, input_delegate: Option<&ProtocolObject<dyn UITextInputDelegate>>) {
            *self.ivars().input_delegate.borrow_mut() = input_delegate.map(Weak::from);
        }

        #[unsafe(method_id(tokenizer))]
        fn tokenizer(&self) -> Retained<ProtocolObject<dyn UITextInputTokenizer>> {
            let mtm = MainThreadMarker::from(self);
            let tok = self.ivars().tokenizer.get_or_init(|| {
                // SAFETY: `self` 实现了 `UITextInput` 协议，满足 `UITextInputStringTokenizer::initWithTextInput:` 前置要求
                unsafe { UITextInputStringTokenizer::initWithTextInput(UITextInputStringTokenizer::alloc(mtm), self) }
            });
            ProtocolObject::from_retained(tok.clone())
        }

        #[unsafe(method_id(positionWithinRange:farthestInDirection:))]
        fn position_within_range_farthest_in_direction(&self, range: &UITextRange, direction: UITextLayoutDirection) -> Option<Retained<UITextPosition>> {
            std::panic::catch_unwind(AssertUnwindSafe(|| {
                let mtm = MainThreadMarker::from(self);
                let bounds = AureoleTextRange::extract(range)?;
                let pos = match direction {
                    UITextLayoutDirection::Left | UITextLayoutDirection::Up => bounds.start,
                    _ => bounds.end,
                };
                Some(AureoleTextPosition::new(mtm, pos).into_super())
            }))
            .unwrap_or(None)
        }

        #[unsafe(method_id(characterRangeByExtendingPosition:inDirection:))]
        fn character_range_by_extending_position_in_direction(&self, position: &UITextPosition, direction: UITextLayoutDirection) -> Option<Retained<UITextRange>> {
            std::panic::catch_unwind(AssertUnwindSafe(|| {
                let mtm = MainThreadMarker::from(self);
                let len = self.ivars().snapshot.borrow().utf16_len();
                let pos = AureoleTextPosition::extract(position)?.min(len);
                let (start, end) = match direction {
                    UITextLayoutDirection::Left | UITextLayoutDirection::Up => (0, pos),
                    _ => (pos, len),
                };
                Some(AureoleTextRange::new(mtm, start, end).into_super())
            }))
            .unwrap_or(None)
        }

        #[unsafe(method(baseWritingDirectionForPosition:inDirection:))]
        fn base_writing_direction_for_position_in_direction(
            &self,
            _position: &UITextPosition,
            _direction: UITextStorageDirection,
        ) -> NSWritingDirection {
            NSWritingDirection::LeftToRight
        }

        #[unsafe(method(setBaseWritingDirection:forRange:))]
        fn set_base_writing_direction_for_range(&self, _writing_direction: NSWritingDirection, _range: &UITextRange) {}

        #[unsafe(method(firstRectForRange:))]
        fn first_rect_for_range(&self, _range: &UITextRange) -> CGRect {
            self.caret_cg_rect()
        }

        #[unsafe(method(caretRectForPosition:))]
        fn caret_rect_for_position(&self, _position: &UITextPosition) -> CGRect {
            self.caret_cg_rect()
        }

        #[unsafe(method_id(selectionRectsForRange:))]
        fn selection_rects_for_range(&self, _range: &UITextRange) -> Retained<NSArray<UITextSelectionRect>> {
            NSArray::new()
        }

        #[unsafe(method_id(closestPositionToPoint:))]
        fn closest_position_to_point(&self, _point: CGPoint) -> Option<Retained<UITextPosition>> {
            let mtm = MainThreadMarker::from(self);
            let caret = self.ivars().snapshot.borrow().selection.end;
            Some(AureoleTextPosition::new(mtm, caret).into_super())
        }

        #[unsafe(method_id(closestPositionToPoint:withinRange:))]
        fn closest_position_to_point_within_range(&self, _point: CGPoint, range: &UITextRange) -> Option<Retained<UITextPosition>> {
            std::panic::catch_unwind(AssertUnwindSafe(|| {
                let mtm = MainThreadMarker::from(self);
                let bounds = AureoleTextRange::extract(range)?;
                let caret = self.ivars().snapshot.borrow().selection.end.clamp(bounds.start, bounds.end);
                Some(AureoleTextPosition::new(mtm, caret).into_super())
            }))
            .unwrap_or(None)
        }

        #[unsafe(method_id(characterRangeAtPoint:))]
        fn character_range_at_point(&self, _point: CGPoint) -> Option<Retained<UITextRange>> {
            let mtm = MainThreadMarker::from(self);
            let caret = self.ivars().snapshot.borrow().selection.end;
            Some(AureoleTextRange::new(mtm, caret, caret).into_super())
        }
    }

    impl AureoleView {
        #[unsafe(method(layerClass))]
        fn layer_class() -> &'static AnyClass {
            CAMetalLayer::class()
        }

        #[unsafe(method(canBecomeFirstResponder))]
        fn can_become_first_responder(&self) -> bool {
            true
        }

        /// 可选的 `UITextInputTraits::textContentType`：放在类方法上以便普通用途返回 `nil`
        #[unsafe(method_id(textContentType))]
        fn text_content_type(&self) -> Option<Retained<UITextContentType>> {
            self.ivars().traits().content_type.map(to_uikit_content_type)
        }

        #[unsafe(method(layoutSubviews))]
        fn layout_subviews(&self) {
            // SAFETY: 调用父类 `UIView::layoutSubviews` 是 UIKit 覆写规范要求。
            let _: () = unsafe { msg_send![super(self), layoutSubviews] };
            let bounds = self.bounds();
            let scale = self.contentScaleFactor();
            let _ = std::panic::catch_unwind(AssertUnwindSafe(|| {
                super::on_layout(bounds.size.width as f32, bounds.size.height as f32, scale);
            }));
        }

        #[unsafe(method(safeAreaInsetsDidChange))]
        fn safe_area_insets_did_change(&self) {
            // SAFETY: 调用父类 `UIView::safeAreaInsetsDidChange` 是 UIKit 覆写规范要求。
            let _: () = unsafe { msg_send![super(self), safeAreaInsetsDidChange] };
            let insets = read_safe_area(self);
            let _ = std::panic::catch_unwind(AssertUnwindSafe(|| {
                super::on_safe_area(insets);
            }));
        }

        #[unsafe(method(traitCollectionDidChange:))]
        fn trait_collection_did_change(&self, previous: Option<&UITraitCollection>) {
            // SAFETY: 调用父类 `UIView::traitCollectionDidChange:` 是 UIKit 覆写规范要求。
            let _: () = unsafe { msg_send![super(self), traitCollectionDidChange: previous] };
            let _ = std::panic::catch_unwind(AssertUnwindSafe(|| {
                super::on_trait_collection_changed(self);
            }));
        }

        #[unsafe(method(touchesBegan:withEvent:))]
        fn touches_began(&self, touches: &NSSet<UITouch>, _event: Option<&UIEvent>) {
            self.forward_touches(touches, TouchPhase::Began);
        }

        #[unsafe(method(touchesMoved:withEvent:))]
        fn touches_moved(&self, touches: &NSSet<UITouch>, _event: Option<&UIEvent>) {
            self.forward_touches(touches, TouchPhase::Moved);
        }

        #[unsafe(method(touchesEnded:withEvent:))]
        fn touches_ended(&self, touches: &NSSet<UITouch>, _event: Option<&UIEvent>) {
            self.forward_touches(touches, TouchPhase::Ended);
        }

        #[unsafe(method(touchesCancelled:withEvent:))]
        fn touches_cancelled(&self, touches: &NSSet<UITouch>, _event: Option<&UIEvent>) {
            self.forward_touches(touches, TouchPhase::Cancelled);
        }

        #[unsafe(method(pressesBegan:withEvent:))]
        fn presses_began(&self, presses: &NSSet<UIPress>, event: Option<&UIPressesEvent>) {
            let pass = self.handle_presses(presses, true);
            if let Some(remaining) = pass {
                // SAFETY: 交由 UIKit 默认响应链处理未拦截按键（文字输入系统借此触发 `insertText:` / `setMarkedText:`）
                let _: () = unsafe { msg_send![super(self), pressesBegan: &*remaining, withEvent: event] };
            }
        }

        #[unsafe(method(pressesEnded:withEvent:))]
        fn presses_ended(&self, presses: &NSSet<UIPress>, event: Option<&UIPressesEvent>) {
            let pass = self.handle_presses(presses, false);
            if let Some(remaining) = pass {
                // SAFETY: 与 `pressesBegan:withEvent:` 对称，把未拦截按键交还父类
                let _: () = unsafe { msg_send![super(self), pressesEnded: &*remaining, withEvent: event] };
            }
        }

        #[unsafe(method(pressesCancelled:withEvent:))]
        fn presses_cancelled(&self, presses: &NSSet<UIPress>, event: Option<&UIPressesEvent>) {
            let pass = self.handle_presses(presses, false);
            if let Some(remaining) = pass {
                // SAFETY: 与 `pressesBegan:withEvent:` 对称，把未拦截按键交还父类
                let _: () = unsafe { msg_send![super(self), pressesCancelled: &*remaining, withEvent: event] };
            }
        }

        #[unsafe(method(isAccessibilityElement))]
        fn is_accessibility_element(&self) -> bool {
            std::panic::catch_unwind(AssertUnwindSafe(super::accessibility_is_element)).unwrap_or(false)
        }

        #[unsafe(method(accessibilityElements))]
        fn accessibility_elements(&self) -> *mut AnyObject {
            std::panic::catch_unwind(AssertUnwindSafe(super::accessibility_elements)).unwrap_or(std::ptr::null_mut())
        }

        #[unsafe(method(accessibilityHitTest:))]
        fn accessibility_hit_test(&self, point: CGPoint) -> *mut AnyObject {
            std::panic::catch_unwind(AssertUnwindSafe(|| super::accessibility_hit_test(point))).unwrap_or(std::ptr::null_mut())
        }
    }
);

impl AureoleView {
    pub(super) fn new(mtm: MainThreadMarker, frame: CGRect) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(TextInputIvars::default());
        // SAFETY: 调用父类指定初始化方法 `initWithFrame:`，返回初始化后的自身对象。
        unsafe { msg_send![super(this), initWithFrame: frame] }
    }

    /// 同步核心发来的 `ImeRequest`：更新插入点区域、键盘类型，并在激活/失活时切换第一响应者
    pub(super) fn apply_ime_request(&self, ime: Option<ImeRequest>) {
        let ivars = self.ivars();
        match ime {
            Some(req) => {
                ivars.caret_area.set(req.area);
                let was_active = ivars.active.replace(true);
                let prev_purpose = ivars.purpose.replace(req.purpose);
                if !was_active || !self.isFirstResponder() {
                    let ok = self.becomeFirstResponder();
                    tracing::info!(purpose = ?req.purpose, ok, "iOS 视图成为第一响应者（打开软键盘）");
                } else if prev_purpose != req.purpose {
                    self.reloadInputViews();
                    tracing::info!(from = ?prev_purpose, to = ?req.purpose, "iOS 文字输入用途切换，刷新软键盘");
                }
            }
            None => {
                let was_active = ivars.active.replace(false);
                if was_active || self.isFirstResponder() {
                    let ok = self.resignFirstResponder();
                    tracing::info!(ok, "iOS 视图交出第一响应者（收起软键盘）");
                }
            }
        }
    }

    /// 核心推来最新文字快照：和本地快照完全一致时不打扰 UIKit，有差异时通知 `inputDelegate` 重新同步
    pub(super) fn sync_text_input_state(&self, state: Option<&TextInputState>) {
        let (next, sync) = self.ivars().snapshot.borrow().diff_core(state);
        if !sync.any_changed() {
            return;
        }
        let delegate = self.load_input_delegate();
        let view_proto = ProtocolObject::from_ref(self);
        if let Some(ref d) = delegate {
            if sync.selection_changed {
                d.selectionWillChange(Some(view_proto));
            }
            if sync.text_changed {
                d.textWillChange(Some(view_proto));
            }
        }
        *self.ivars().snapshot.borrow_mut() = next;
        if let Some(ref d) = delegate {
            if sync.text_changed {
                d.textDidChange(Some(view_proto));
            }
            if sync.selection_changed {
                d.selectionDidChange(Some(view_proto));
            }
        }
    }

    /// 核心放弃组字：清本地快照里的组字并通知 `inputDelegate`，必要时重新绑定第一响应者让输入法丢掉未确定字
    pub(super) fn reset_ime(&self) {
        let cleared = self.ivars().snapshot.borrow().cleared_composing();
        let Some(next) = cleared else { return };
        let delegate = self.load_input_delegate();
        let view_proto = ProtocolObject::from_ref(self);
        if let Some(ref d) = delegate {
            d.selectionWillChange(Some(view_proto));
            d.textWillChange(Some(view_proto));
        }
        *self.ivars().snapshot.borrow_mut() = next;
        if let Some(ref d) = delegate {
            d.textDidChange(Some(view_proto));
            d.selectionDidChange(Some(view_proto));
        }
        if self.isFirstResponder() {
            let still_active = self.ivars().active.get();
            let _ = self.resignFirstResponder();
            if still_active {
                let _ = self.becomeFirstResponder();
            }
        }
    }

    /// 失焦或进后台时重置外接键盘状态
    pub(super) fn reset_hardware_keys(&self) {
        self.ivars().keys.borrow_mut().reset();
    }

    fn load_input_delegate(&self) -> Option<Retained<ProtocolObject<dyn UITextInputDelegate>>> {
        self.ivars().input_delegate.borrow().as_ref().and_then(Weak::load)
    }

    fn offset_position(&self, position: &UITextPosition, offset: NSInteger) -> Option<Retained<UITextPosition>> {
        let mtm = MainThreadMarker::from(self);
        let base = AureoleTextPosition::extract(position)?;
        let next = self.ivars().snapshot.borrow().position_by_offset(base, offset)?;
        Some(AureoleTextPosition::new(mtm, next).into_super())
    }

    fn caret_cg_rect(&self) -> CGRect {
        let area = self.ivars().caret_area.get();
        CGRect::new(
            CGPoint::new(f64::from(area.x), f64::from(area.y)),
            CGSize::new(f64::from(area.width.max(1.0)), f64::from(area.height.max(1.0))),
        )
    }

    fn forward_touches(&self, touches: &NSSet<UITouch>, phase: TouchPhase) {
        let mut batch = Vec::with_capacity(touches.count());
        for touch in touches {
            let addr = (&*touch as *const UITouch) as usize;
            let point = touch.locationInView(Some(self));
            batch.push((addr, [point.x as f32, point.y as f32]));
        }
        let _ = std::panic::catch_unwind(AssertUnwindSafe(|| {
            super::on_touches(phase, &batch);
        }));
    }

    /// 处理一批外接键盘按键：交核心的先派发，交 UIKit 的返回供调用方转给 `super`
    fn handle_presses(&self, presses: &NSSet<UIPress>, began: bool) -> Option<Retained<NSSet<UIPress>>> {
        let mtm = MainThreadMarker::from(self);
        let time = host::clock::now_duration();
        let active = self.ivars().active.get();
        let composing = self.ivars().snapshot.borrow().composing.is_some();

        let mut core_events: InlineVec<InputEvent, 4> = InlineVec::new();
        let mut pass_to_super: Vec<Retained<UIPress>> = Vec::new();
        let mut any_handled = false;

        let _ = std::panic::catch_unwind(AssertUnwindSafe(|| {
            for press in presses {
                let Some(ui_key) = press.key(mtm) else {
                    pass_to_super.push(press);
                    continue;
                };
                let chars = ui_key.characters().to_string();
                let unmod = ui_key.charactersIgnoringModifiers().to_string();
                let raw = RawIosKey {
                    key_code: ui_key.keyCode().0,
                    characters: &chars,
                    characters_ignoring_modifiers: &unmod,
                    modifier_bits: ui_key.modifierFlags().0,
                };
                let route = {
                    let mut translator = self.ivars().keys.borrow_mut();
                    if began {
                        translator.began(raw, active, composing, time)
                    } else {
                        translator.ended(raw, time)
                    }
                };
                match route {
                    KeyRoute::Core(events) => {
                        any_handled = true;
                        core_events.extend(events);
                    }
                    KeyRoute::System => pass_to_super.push(press),
                }
            }
        }));

        if !core_events.is_empty() {
            let _ = std::panic::catch_unwind(AssertUnwindSafe(|| {
                super::on_key_events(&core_events);
            }));
        }

        if pass_to_super.is_empty() {
            None
        } else if !any_handled {
            Some(presses.retain())
        } else {
            let refs: Vec<&UIPress> = pass_to_super.iter().map(Retained::as_ref).collect();
            Some(NSSet::from_slice(&refs))
        }
    }
}

/// 读取视图当前的安全区内缩（逻辑像素）
pub(super) fn read_safe_area(view: &UIView) -> Insets {
    let e = view.safeAreaInsets();
    Insets { top: e.top as f32, right: e.right as f32, bottom: e.bottom as f32, left: e.left as f32 }
}
