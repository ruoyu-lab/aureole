//! iOS 文字输入协议辅助类型（`UITextPosition` / `UITextRange` 子类、键盘特性转换与视图输入状态）。

use std::cell::{Cell, OnceCell, RefCell};
use std::ops::Range;

use objc2::rc::{Retained, Weak};
use objc2::runtime::{AnyObject, ProtocolObject};
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, Message, define_class, msg_send};
use objc2_foundation::{NSAttributedStringKey, NSDictionary, NSNotFound, NSObjectProtocol, NSRange, NSUInteger};
use objc2_ui_kit::{
    UIKeyboardType, UIReturnKeyType, UITextAutocapitalizationType, UITextAutocorrectionType, UITextContentType,
    UITextContentTypeEmailAddress, UITextContentTypePassword, UITextContentTypeTelephoneNumber, UITextContentTypeURL,
    UITextInputDelegate, UITextInputStringTokenizer, UITextPosition, UITextRange,
};

use aureole_core::{ImePurpose, Rect};

use crate::ios_text::{IosAutocapitalization, IosAutocorrection, IosContentType, IosKeyTranslator, IosKeyboardTraits, IosKeyboardType, IosReturnKey};
use crate::text_snapshot::TextInputSnapshot;

define_class!(
    // SAFETY: `UITextPosition` 允许子类化，仅在主线程使用且不实现自定义 Drop
    #[unsafe(super(UITextPosition))]
    #[thread_kind = MainThreadOnly]
    #[ivars = usize]
    #[name = "AureoleTextPosition"]
    pub(super) struct AureoleTextPosition;

    unsafe impl NSObjectProtocol for AureoleTextPosition {
        #[unsafe(method(isEqual:))]
        fn is_equal(&self, other: Option<&AnyObject>) -> bool {
            other
                .and_then(|obj| obj.downcast_ref::<Self>())
                .is_some_and(|rhs| self.offset() == rhs.offset())
        }

        #[unsafe(method(hash))]
        fn hash(&self) -> NSUInteger {
            self.offset()
        }
    }
);

impl AureoleTextPosition {
    pub(super) fn new(mtm: MainThreadMarker, offset: usize) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(offset);
        // SAFETY: 父类 `UITextPosition::init` 无参数，实例变量已初始化
        unsafe { msg_send![super(this), init] }
    }

    pub(super) fn offset(&self) -> usize {
        *self.ivars()
    }

    /// 校验并提取 UIKit 传入的 `UITextPosition` 里的 UTF-16 偏移（非本类实例安全返回 `None`）
    pub(super) fn extract(pos: &UITextPosition) -> Option<usize> {
        pos.downcast_ref::<Self>().map(Self::offset)
    }
}

pub(super) struct TextRangeIvars {
    start: usize,
    end: usize,
}

define_class!(
    // SAFETY: `UITextRange` 允许子类化，仅在主线程使用且不实现自定义 Drop
    #[unsafe(super(UITextRange))]
    #[thread_kind = MainThreadOnly]
    #[ivars = TextRangeIvars]
    #[name = "AureoleTextRange"]
    pub(super) struct AureoleTextRange;

    unsafe impl NSObjectProtocol for AureoleTextRange {
        #[unsafe(method(isEqual:))]
        fn is_equal(&self, other: Option<&AnyObject>) -> bool {
            other
                .and_then(|obj| obj.downcast_ref::<Self>())
                .is_some_and(|rhs| self.bounds() == rhs.bounds())
        }

        #[unsafe(method(hash))]
        fn hash(&self) -> NSUInteger {
            let b = self.bounds();
            b.start.rotate_left(16) ^ b.end
        }
    }

    impl AureoleTextRange {
        #[unsafe(method(isEmpty))]
        fn is_empty(&self) -> bool {
            let ivars = self.ivars();
            ivars.start == ivars.end
        }

        #[unsafe(method_id(start))]
        fn start_position(&self) -> Retained<UITextPosition> {
            let mtm = MainThreadMarker::from(self);
            AureoleTextPosition::new(mtm, self.ivars().start).into_super()
        }

        #[unsafe(method_id(end))]
        fn end_position(&self) -> Retained<UITextPosition> {
            let mtm = MainThreadMarker::from(self);
            AureoleTextPosition::new(mtm, self.ivars().end).into_super()
        }
    }
);

impl AureoleTextRange {
    pub(super) fn new(mtm: MainThreadMarker, start: usize, end: usize) -> Retained<Self> {
        let (lo, hi) = (start.min(end), start.max(end));
        let this = Self::alloc(mtm).set_ivars(TextRangeIvars { start: lo, end: hi });
        // SAFETY: 父类 `UITextRange::init` 无参数，实例变量已初始化
        unsafe { msg_send![super(this), init] }
    }

    pub(super) fn bounds(&self) -> Range<usize> {
        let ivars = self.ivars();
        ivars.start..ivars.end
    }

    /// 校验并提取 UIKit 传入的 `UITextRange` 里的 UTF-16 范围（非本类实例安全返回 `None`）
    pub(super) fn extract(range: &UITextRange) -> Option<Range<usize>> {
        range.downcast_ref::<Self>().map(Self::bounds)
    }
}

/// 把 `NSRange` 安全转换成 `Option<Range<usize>>`（`NSNotFound` 返回 `None`）
pub(super) fn ns_range_to_option(range: NSRange) -> Option<Range<usize>> {
    if range.location == NSNotFound as usize {
        return None;
    }
    Some(range.location..range.location.saturating_add(range.length))
}

/// 挂在 `AureoleView` 实例上的文字输入与外接键盘状态
#[derive(Default)]
pub(super) struct TextInputIvars {
    pub snapshot: RefCell<TextInputSnapshot>,
    pub caret_area: Cell<Rect>,
    pub purpose: Cell<ImePurpose>,
    pub active: Cell<bool>,
    pub input_delegate: RefCell<Option<Weak<ProtocolObject<dyn UITextInputDelegate>>>>,
    pub tokenizer: OnceCell<Retained<UITextInputStringTokenizer>>,
    pub marked_style: RefCell<Option<Retained<NSDictionary<NSAttributedStringKey, AnyObject>>>>,
    pub keys: RefCell<IosKeyTranslator>,
}

impl TextInputIvars {
    pub(super) fn traits(&self) -> IosKeyboardTraits {
        IosKeyboardTraits::from_purpose(self.purpose.get())
    }
}

pub(super) fn to_uikit_keyboard_type(kind: IosKeyboardType) -> UIKeyboardType {
    match kind {
        IosKeyboardType::Default => UIKeyboardType::Default,
        IosKeyboardType::AsciiCapable => UIKeyboardType::ASCIICapable,
        IosKeyboardType::DecimalPad => UIKeyboardType::DecimalPad,
        IosKeyboardType::EmailAddress => UIKeyboardType::EmailAddress,
        IosKeyboardType::Url => UIKeyboardType::URL,
        IosKeyboardType::PhonePad => UIKeyboardType::PhonePad,
    }
}

pub(super) fn to_uikit_return_key(kind: IosReturnKey) -> UIReturnKeyType {
    match kind {
        IosReturnKey::Default => UIReturnKeyType::Default,
        IosReturnKey::Go => UIReturnKeyType::Go,
        IosReturnKey::Search => UIReturnKeyType::Search,
    }
}

pub(super) fn to_uikit_autocorrection(kind: IosAutocorrection) -> UITextAutocorrectionType {
    match kind {
        IosAutocorrection::Default => UITextAutocorrectionType::Default,
        IosAutocorrection::No => UITextAutocorrectionType::No,
    }
}

pub(super) fn to_uikit_autocapitalization(kind: IosAutocapitalization) -> UITextAutocapitalizationType {
    match kind {
        IosAutocapitalization::None => UITextAutocapitalizationType::None,
        IosAutocapitalization::Sentences => UITextAutocapitalizationType::Sentences,
    }
}

pub(super) fn to_uikit_content_type(kind: IosContentType) -> Retained<UITextContentType> {
    // SAFETY: 这几个 `UITextContentType*` 都是 UIKit 导出的只读全局常量 `NSString`
    let constant = unsafe {
        match kind {
            IosContentType::Password => UITextContentTypePassword,
            IosContentType::EmailAddress => UITextContentTypeEmailAddress,
            IosContentType::Url => UITextContentTypeURL,
            IosContentType::TelephoneNumber => UITextContentTypeTelephoneNumber,
        }
    };
    constant.retain()
}
