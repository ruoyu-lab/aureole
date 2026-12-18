//! 屏幕常亮：守卫活着时屏幕不暗、系统不因为没人操作而睡，按个数算。

use std::cell::Cell;
use std::marker::PhantomData;

use crate::system::with_backend;

thread_local! {
    /// 还活着的 [`KeepAwake`] 有几个
    static AWAKE: Cell<usize> = const { Cell::new(0) };
}

/// 屏幕保持亮着、系统不因为没人操作而睡，直到它被丢掉（[`keep_awake`]）。几个同时活着时，最后一个丢掉才恢复
#[must_use = "丢掉就恢复了：留着它，播放、演示结束时再丢"]
pub struct KeepAwake {
    _main_thread: PhantomData<*const ()>,
}

impl std::fmt::Debug for KeepAwake {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("KeepAwake")
    }
}

/// 让屏幕保持亮着（看视频、演示、导航、跟着菜谱做饭时），返回的 [`KeepAwake`] 丢掉就恢复。在主线程上调用。
/// 不支持的平台什么都不做（看 `aureole::capabilities().supports_keep_awake`）
///
/// ```no_run
/// let awake = aureole::keep_awake();
/// // 播放中……
/// drop(awake);
/// ```
pub fn keep_awake() -> KeepAwake {
    let count = AWAKE.with(|count| {
        count.set(count.get() + 1);
        count.get()
    });
    if count == 1 {
        let _ = with_backend(|backend| backend.set_keep_awake(true));
    }
    KeepAwake { _main_thread: PhantomData }
}

impl Drop for KeepAwake {
    fn drop(&mut self) {
        let count = AWAKE.with(|count| {
            count.set(count.get().saturating_sub(1));
            count.get()
        });
        if count == 0 {
            let _ = with_backend(|backend| backend.set_keep_awake(false));
        }
    }
}
