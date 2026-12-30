//! macOS 上系统请应用退出（程序坞菜单里的"退出"、注销）：系统发退出事件，应用自带的处理是直接结束进程。
//! 换成送回 [`MenuItemId::QUIT`]，和应用菜单里的"退出"走同一条路，窗口才有机会问要不要保存。

use std::cell::RefCell;

use objc2::rc::Retained;
use objc2::runtime::NSObject;
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
use objc2_foundation::{NSAppleEventDescriptor, NSAppleEventManager};

use crate::backend::{MenuItemId, OnMenuItem};

/// kCoreEventClass、kAEQuitApplication
const CORE_EVENT: u32 = u32::from_be_bytes(*b"aevt");
const QUIT_APPLICATION: u32 = u32::from_be_bytes(*b"quit");

struct Ivars {
    on_item: OnMenuItem,
}

define_class!(
    // SAFETY: NSObject 没有子类化要求；QuitHandler 没有实现 Drop
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "AureoleQuitHandler"]
    #[ivars = Ivars]
    struct QuitHandler;

    impl QuitHandler {
        #[unsafe(method(handleQuit:withReplyEvent:))]
        fn handle_quit(&self, _event: &NSAppleEventDescriptor, _reply: Option<&NSAppleEventDescriptor>) {
            (self.ivars().on_item)(MenuItemId::QUIT);
        }
    }
);

thread_local! {
    static HANDLER: RefCell<Option<Retained<QuitHandler>>> = const { RefCell::new(None) };
}

/// 开始接收退出事件，换掉之前登记的。应用启动完以后调用：系统在启动过程中登记自带的处理
pub(super) fn listen(on_item: OnMenuItem) {
    let Some(mtm) = MainThreadMarker::new() else { return };
    let this = QuitHandler::alloc(mtm).set_ivars(Ivars { on_item });
    // SAFETY: init 是父类 NSObject 的初始化方法，不带参数，返回初始化好的同一个对象；实例变量在上一行已经设好
    let handler: Retained<QuitHandler> = unsafe { msg_send![super(this), init] };
    let manager = NSAppleEventManager::sharedAppleEventManager();
    // SAFETY: 处理函数的签名是 (事件, 回复)，四字符代码是 UInt32；处理对象存在 HANDLER 里，一直活着
    unsafe {
        let _: () = msg_send![&*manager, setEventHandler: &*handler, andSelector: sel!(handleQuit:withReplyEvent:),
            forEventClass: CORE_EVENT, andEventID: QUIT_APPLICATION];
    }
    HANDLER.with(|h| *h.borrow_mut() = Some(handler));
}
