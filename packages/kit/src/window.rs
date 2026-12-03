//! 窗口顶上：内容铺满整个窗口、没有系统的标题栏，侧栏背后透出系统的材质。应用外壳读标题栏的度量，把顶上一条留出来；
//! 系统不留窗口按钮的平台（Windows、Linux）自己画最小化、最大化、关闭。

use aureole::prelude::*;
use aureole::{TitleBar, WindowMaterial, title_bar_info};

use crate::parts::window as part;

/// 配应用外壳的窗口：内容铺满整个窗口，背后是系统的材质。侧栏透不透明由外观定
/// （`aureole_theme::Look`；框架自带的外观侧栏是不透明的）。
/// 顶上一条高 38；macOS 上要更高，接着挪红绿灯：`.window(|w| shell_window(w).title_bar_controls_position(18, 17))` 是 48
///
/// ```no_run
/// # use aureole::prelude::*;
/// # use aureole_kit::prelude::*;
/// App::new(|| shell(signal(0)).item(0, "首页", text("⌂"))).window(shell_window).run();
/// ```
pub fn shell_window(window: Window) -> Window {
    // macOS 上侧栏的材质偏灰，用亮一些、更透的
    let backdrop = if cfg!(target_os = "macos") { WindowMaterial::Popover } else { WindowMaterial::Window };
    // 红绿灯离左边 18（到右边收起侧栏的图标也是 18，见 `lead`），离上边 12：顶上一条高 38
    window.title_bar(TitleBar::Hidden).title_bar_controls_position(18, 12).backdrop(backdrop)
}

/// 内容铺满了整个窗口（没有系统的标题栏）
pub(crate) fn is_full() -> bool {
    title_bar_info().height > 0.0
}

/// 收起侧栏的按钮放在哪（它的左边）：图标离系统的窗口按钮（红绿灯）和红绿灯离窗口左边一样远；
/// 没有系统的窗口按钮时图标和侧栏里的图标对齐
pub(crate) fn lead() -> f32 {
    use crate::parts::icon_button::{SMALL, SMALL_ICON};
    let icon = title_bar_info().controls.map_or(20.0, |c| c.x + c.width + c.x);
    icon - (SMALL - SMALL_ICON) / 2.0
}

/// 窗口按钮要自己画
pub(crate) fn owns_controls() -> bool {
    is_full() && !aureole::capabilities().supports_title_bar_controls
}

/// 最小化、最大化（还原）、关闭，排在窗口右上角。最大化按钮报告给窗口：Windows 11 上指着时弹出贴靠布局
pub(crate) fn controls() -> Element {
    let me = current_window();
    let maximized = move || me.is_some_and(WindowHandle::is_maximized);
    let act = move |f: fn(WindowHandle)| {
        move || {
            if let Some(w) = me {
                f(w);
            }
        }
    };
    row()
        .style(&part::CONTROLS.style())
        .child(control(|| "M0 5.5 H10", "最小化").on_click(act(|w| w.set_minimized(true))))
        .child(
            // 最大化了：两个叠着的框
            control(move || if maximized() { "M0.5 2.5 H7.5 V9.5 H0.5 Z M2.5 2.5 V0.5 H9.5 V7.5 H7.5" } else { "M0.5 0.5 H9.5 V9.5 H0.5 Z" }, "最大化")
                .window_maximize_button(true)
                .on_click(act(|w| w.set_maximized(!w.is_maximized()))),
        )
        .child(control(|| "M0 0 L10 10 M10 0 L0 10", "关闭").style(&part::CLOSE.style()).on_click(act(WindowHandle::close)))
}

fn control(shape: impl Fn() -> &'static str + 'static, name: &'static str) -> Element {
    row()
        .style(&part::CONTROL.style())
        .name(format!("window:{name}"))
        .accessibility_role(Role::Button)
        .accessibility_name(name)
        .child(path(move || VectorPath::svg(shape()).view_box(0.0, 0.0, 10.0, 10.0)).size(10, 10).shrink(0).stroke(Stroke::new(1.0)))
}
