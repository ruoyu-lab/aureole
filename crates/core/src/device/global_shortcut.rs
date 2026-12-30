//! 全局快捷键：应用在后台时也能收到的组合键。

use std::cell::Cell;
use std::sync::Arc;

use crate::system::with_backend;

/// 按下全局快捷键时系统那一侧调用（可能在别的线程上）
pub type OnGlobalShortcut = Arc<dyn Fn() + Send + Sync>;

/// 全局快捷键登记不上（[`global_shortcut`]）
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum GlobalShortcutError {
    /// 写法不对，或者认不出键在键盘上的位置（`+`、中文）
    Invalid(String),
    /// 这个平台、这个环境没有（手机；Linux 的 Wayland 上门户没有全局快捷键）
    Unsupported(String),
    /// 被别的程序占了、这个应用已经登记过，或者用户在系统的确认窗口里没有允许
    Taken(String),
}

impl std::fmt::Display for GlobalShortcutError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Invalid(reason) | Self::Unsupported(reason) | Self::Taken(reason) => f.write_str(reason),
        }
    }
}

impl std::error::Error for GlobalShortcutError {}

/// 全局快捷键的句柄（[`global_shortcut`]）
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct GlobalShortcut(u64, std::marker::PhantomData<*const ()>);

/// 登记着的全局快捷键：句柄 → 系统那一侧的编号、回调
struct Registration {
    id: u32,
    callback: std::rc::Rc<dyn Fn()>,
    _cleanup: Option<reactive::CleanupRegistration>,
}

type Registered = std::collections::HashMap<u64, Registration>;

thread_local! {
    static GLOBAL: std::cell::RefCell<Registered> = std::cell::RefCell::new(Registered::new());
    static NEXT_GLOBAL: Cell<u64> = const { Cell::new(1) };
}

/// 登记一个全局快捷键：应用在后台、窗口不在前面时按下也会调用 `f`（在主线程上）。写法和 [`crate::shortcut`] 一样
/// （`"CmdOrCtrl+Shift+Space"`、`"Alt+F12"`），按键按它在键盘上的位置认（美式键盘）。在主线程上调用。
///
/// 在作用域内登记的全局快捷键随作用域释放，已经投递的回调也会失效。
/// 被别的程序占了时是 [`GlobalShortcutError::Taken`]。macOS、Windows、Linux 有；Linux 的 Wayland 上走门户，
/// 第一次登记时系统弹出窗口让用户确认（GNOME 48 起、KDE 有）。手机上没有
///
/// ```no_run
/// match aureole::global_shortcut("CmdOrCtrl+Shift+Space", || println!("呼出快速输入")) {
///     Ok(shortcut) => { /* 不要了时 shortcut.cancel() */ }
///     Err(error) => eprintln!("登记不上：{error}"),
/// }
/// ```
pub fn global_shortcut(chord: &str, f: impl Fn() + 'static) -> Result<GlobalShortcut, GlobalShortcutError> {
    let parsed = crate::interaction::Chord::parse(chord).ok_or_else(|| GlobalShortcutError::Invalid(format!("快捷键的写法不对：{chord}")))?;
    let key = parsed.physical_key().ok_or_else(|| GlobalShortcutError::Invalid(format!("认不出这个键在键盘上的位置：{chord}")))?;
    let handle = NEXT_GLOBAL.with(|next| {
        let id = next.get();
        next.set(id + 1);
        id
    });
    // 系统那一侧可能在别的线程上调用：转回主线程，按句柄找回调（取消了就什么都不做）
    let main = crate::main_thread_sender();
    let on_press: OnGlobalShortcut = Arc::new(move || {
        let _ = main.send(move || {
            let callback = GLOBAL.with(|global| global.borrow().get(&handle).map(|entry| entry.callback.clone()));
            if let Some(callback) = callback {
                callback();
            }
        });
    });
    let registered = with_backend(|backend| backend.register_global_shortcut(parsed.modifiers(), &key, on_press))
        .unwrap_or_else(|| Err(GlobalShortcutError::Unsupported("没有装上系统那一侧的实现".into())))?;
    let shortcut = GlobalShortcut(handle, std::marker::PhantomData);
    let scope = reactive::Scope::current();
    let registration = Registration {
        id: registered,
        callback: std::rc::Rc::new(move || match scope {
            Some(scope) => scope.run(&f),
            None => f(),
        }),
        _cleanup: reactive::CleanupRegistration::new(move || shortcut.cancel()),
    };
    GLOBAL.with(|global| global.borrow_mut().insert(handle, registration));
    Ok(shortcut)
}

impl GlobalShortcut {
    /// 取消；已经取消的不做任何事。在主线程上调用
    pub fn cancel(self) {
        if let Ok(Some(entry)) = GLOBAL.try_with(|global| global.borrow_mut().remove(&self.0)) {
            let _ = with_backend(|backend| backend.unregister_global_shortcut(entry.id));
        }
    }
}
