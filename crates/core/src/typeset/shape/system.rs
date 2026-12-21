//! macOS 的窗口共享 Fontique 系统目录。查询状态、应用字体和字形缓存归各自窗口。
use super::FontContext;
use fontique::{Collection, SourceCache};
use objc2_core_foundation::{
    CFDictionary, CFNotificationCenter, CFNotificationName, CFNotificationSuspensionBehavior,
};
use objc2_core_text::kCTFontManagerRegisteredFontsChangedNotification;
use std::ffi::c_void;
use std::sync::{
    Mutex, OnceLock,
    atomic::{AtomicU64, Ordering},
};

static GENERATION: AtomicU64 = AtomicU64::new(0);
static DIRECTORY: Mutex<Option<FontContext>> = Mutex::new(None);

extern "C-unwind" fn changed(
    _: *mut CFNotificationCenter,
    _: *mut c_void,
    _: *const CFNotificationName,
    _: *const c_void,
    _: *const CFDictionary,
) {
    // CoreText 在枚举过程中也可以发通知，回调里不取扫描锁。
    GENERATION.fetch_add(1, Ordering::Release);
}

fn observe() -> bool {
    static OBSERVING: OnceLock<bool> = OnceLock::new();
    *OBSERVING.get_or_init(|| {
        let (Some(local), Some(distributed)) = (
            CFNotificationCenter::local_center(),
            CFNotificationCenter::distributed_center(),
        ) else {
            return false;
        };
        for center in [local, distributed] {
            // SAFETY: 观察者是进程期静态地址，回调不解引用参数。通知名为 CoreText 常量，
            // 空 object 表示所有发送者。进程内注册与用户、会话级安装分别由两个中心通知。
            unsafe {
                center.add_observer(
                    std::ptr::addr_of!(GENERATION).cast(),
                    Some(changed),
                    Some(kCTFontManagerRegisteredFontsChangedNotification),
                    std::ptr::null(),
                    CFNotificationSuspensionBehavior::DeliverImmediately,
                );
            }
        }
        true
    })
}

pub(super) fn current() -> u64 {
    GENERATION.load(Ordering::Acquire)
}

fn scan(generation: u64) -> FontContext {
    FontContext {
        generation,
        collection: Collection::new(Default::default()),
        sources: SourceCache::new_shared(),
        faces: Default::default(),
    }
}

pub(super) fn context() -> FontContext {
    if !observe() {
        return scan(current());
    }
    let mut slot = DIRECTORY
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let generation = current();
    if let Some(context) = slot.as_ref()
        && context.generation == generation
    {
        return context.clone();
    }
    // 仅保存系统初始值。Fontique 通过弱引用共享文件，窗口各自注册应用字体。
    let context = scan(generation);
    *slot = Some(context.clone());
    context
}
