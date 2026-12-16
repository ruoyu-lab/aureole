//! 窗口顶上：内容铺满整个窗口、没有系统的标题栏，侧栏背后透出系统的材质。应用外壳读标题栏的度量，把顶上一条留出来；
//! 系统不留窗口按钮的平台（Windows、Linux）自己画最小化、最大化、关闭。

use std::cell::RefCell;
use std::collections::HashMap;

use aureole::prelude::*;
use aureole::{Builtin, PointerEvent, TitleBar, WindowMaterial, title_bar_info};

use crate::parts::window as part;

thread_local! {
    /// 每个窗口最初设好的系统按钮位置：浮起一体模式往下挪、切回贴边或单独标题栏时归位都以它为基准
    static BASE_CONTROLS: RefCell<HashMap<WindowHandle, [f32; 2]>> = RefCell::default();
}

/// 配应用外壳的窗口：内容铺满整个窗口，背后是系统的材质。侧栏透不透明由外观定
/// （`aureole_theme::Look`；框架自带的外观侧栏是不透明的）。
/// 顶上一条高 38；macOS 上要更高，接着挪红绿灯：`.window(|w| shell_window(w).title_bar_controls_position(17, 17))` 是 48
///
/// ```no_run
/// # use aureole::prelude::*;
/// # use aureole_kit::prelude::*;
/// App::new(|| shell(signal(0)).item(0, "首页", text("⌂"))).window(shell_window).run();
/// ```
pub fn shell_window(window: Window) -> Window {
    // 手机等无桌面窗口外框的平台直接铺满屏幕，不设置桌面无边框标题栏与窗口材质
    if !aureole::capabilities().supports_hidden_title_bar || aureole::capabilities().touch_primary {
        return window;
    }
    // macOS 上侧栏的材质偏灰，用亮一些、更透的
    let backdrop = if cfg!(target_os = "macos") { WindowMaterial::Popover } else { WindowMaterial::Window };
    // 红绿灯离左边和上边都是 12：顶上一条高 38
    window.title_bar(TitleBar::Hidden).title_bar_controls_position(12, 12).backdrop(backdrop)
}

/// 内容铺满了整个窗口（没有系统的标题栏）
pub(crate) fn is_full() -> bool {
    title_bar_info().height > 0.0
}

/// 把系统窗口按钮（macOS 红绿灯）在基准位置上同时向右下挪动 `offset`：
/// 浮起 + 一体时离上边与左边保持等距（如 `(18, 18)`），且与浮起卡片顶栏居中对齐；切回贴边或单独标题栏时归零
pub(crate) fn sync_controls_offset(window: Option<WindowHandle>, offset: f32) {
    let Some(w) = window else { return };
    let Some(c) = title_bar_info().controls else { return };
    let base = BASE_CONTROLS.with(|map| *map.borrow_mut().entry(w).or_insert([c.x, c.y]));
    let target = [base[0] + offset, base[1] + offset];
    if (c.x - target[0]).abs() > 0.5 || (c.y - target[1]).abs() > 0.5 {
        w.set_title_bar_controls_position(target[0], target[1]);
    }
}

/// 系统窗口按钮此刻比基准位置往下挪了多少（与 `title_bar_info()` 同帧读取，避免计算顶栏高度时差一帧）
pub(crate) fn controls_offset_y(window: Option<WindowHandle>) -> f32 {
    let Some(w) = window else { return 0.0 };
    let Some(c) = title_bar_info().controls else { return 0.0 };
    BASE_CONTROLS.with(|map| map.borrow().get(&w).map_or(0.0, |base| (c.y - base[1]).max(0.0)))
}

/// 收起侧栏的按钮放在哪（它的左边）：有系统窗口按钮（红绿灯）时，按钮左边贴在红绿灯右边 11 像素处
/// （里面的图标再多让出 5 像素内边距）；没有系统窗口按钮时图标和侧栏里的图标对齐
pub(crate) fn lead() -> f32 {
    use crate::parts::icon_button::{small_icon, small_size};
    match title_bar_info().controls {
        Some(c) => c.x + c.width + 11.0,
        None => {
            let m = aureole::theme::metrics();
            crate::parts::shell::sidebar_icon_x(&m) - (small_size(&m) - small_icon(&m)) / 2.0
        }
    }
}

/// 当前无系统标题栏窗口是否需要应用自绘最小化 / 最大化 / 关闭按钮（Windows、Linux 为 `true`，macOS 自带红绿灯为 `false`）
pub fn needs_window_controls() -> bool {
    is_full() && !aureole::capabilities().supports_title_bar_controls
}

/// 窗口按钮要自己画
pub(crate) fn owns_controls() -> bool {
    needs_window_controls()
}

/// 最小化、最大化（还原）、关闭窗口三键，[`window_controls`] 建。
///
/// 适用于自定义无边框顶栏（如工作台、独立工具窗），自动调用当前窗口的最小化/最大化/关闭动作、
/// 阻止在按钮上触发标题栏拖动，并在 Windows 11 上通过 `window_maximize_button(true)` 接入贴靠布局。
pub struct WindowControls {
    auto_hide: bool,
    button_style: Style,
    close_style: Style,
    after: crate::ElementCalls,
}

/// 可复用的窗口三键（最小化、最大化/还原、关闭）：放进自定义顶栏右侧即可。
/// 若想仅在缺少系统原生窗口按钮的平台自动显示，可链式调用 `.auto_hide(true)` 或配合 [`needs_window_controls`]
pub fn window_controls() -> WindowControls {
    WindowControls { auto_hide: false, button_style: Style::new(), close_style: Style::new(), after: Vec::new() }
}

impl WindowControls {
    /// 是否仅在 [`needs_window_controls`] 为 `true` 的平台（Windows/Linux 无边框窗）才渲染，macOS 下自动隐藏（默认 `false`）
    pub fn auto_hide(mut self, auto_hide: bool) -> Self {
        self.auto_hide = auto_hide;
        self
    }

    /// 覆写三个窗口控制按钮的公共样式
    pub fn button_style(mut self, style: &Style) -> Self {
        self.button_style = self.button_style.extend(style);
        self
    }

    /// 覆写关闭按钮的样式（叠在 `button_style` 与 `parts::window::CLOSE` 之上）
    pub fn close_style(mut self, style: &Style) -> Self {
        self.close_style = self.close_style.extend(style);
        self
    }

    /// 建成元素。一般不用调用：直接放进 `.child(..)`
    pub fn build(self) -> Element {
        let WindowControls { auto_hide, button_style, close_style, after } = self;
        let build_buttons = move || build_controls(&button_style, &close_style);
        let el = if auto_hide {
            row().shrink(0).child_when(needs_window_controls, build_buttons)
        } else {
            build_buttons()
        };
        crate::apply_after(el, after)
    }
}

impl View for WindowControls {
    fn into_element(self) -> Element {
        self.build()
    }
}

element_methods!([] WindowControls);

/// 最小化、最大化（还原）、关闭，排在窗口右上角。最大化按钮报告给窗口：Windows 11 上指着时弹出贴靠布局
pub(crate) fn controls() -> Element {
    window_controls().build()
}

fn build_controls(button_style: &Style, close_style: &Style) -> Element {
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
        .name("window:controls")
        .on_pointer_down(|e: &PointerEvent| e.prevent_builtin(Builtin::DRAG))
        .child(control(|| "M0 5.5 H10", "最小化", || crate::texts::with_kit_texts(|t| t.minimize.clone()), button_style).on_click(act(|w| w.set_minimized(true))))
        .child(
            // 最大化了：两个叠着的框
            control(
                move || if maximized() { "M0.5 2.5 H7.5 V9.5 H0.5 Z M2.5 2.5 V0.5 H9.5 V7.5 H7.5" } else { "M0.5 0.5 H9.5 V9.5 H0.5 Z" },
                "最大化",
                move || crate::texts::with_kit_texts(|t| if maximized() { t.restore.clone() } else { t.maximize.clone() }),
                button_style,
            )
            .window_maximize_button(true)
            .on_click(act(|w| w.set_maximized(!w.is_maximized()))),
        )
        .child(
            control(|| "M0 0 L10 10 M10 0 L0 10", "关闭", || crate::texts::with_kit_texts(|t| t.close.clone()), button_style)
                .style(&part::CLOSE.style())
                .style(close_style)
                .on_click(act(WindowHandle::close)),
        )
}

fn control(shape: impl Fn() -> &'static str + 'static, name: &'static str, a11y_name: impl Fn() -> String + 'static, button_style: &Style) -> Element {
    row()
        .style(&part::CONTROL.style())
        .style(button_style)
        .name(format!("window:{name}"))
        .focusable(true)
        .accessibility_role(Role::Button)
        .accessibility_name(a11y_name)
        .child(path(move || VectorPath::svg(shape()).view_box(0.0, 0.0, 10.0, 10.0)).size(10, 10).shrink(0).stroke(Stroke::new(1.0)))
}
