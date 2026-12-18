//! 隐藏的标题栏和窗口材质在运行时这一侧的部分：建窗口时的窗口库属性、平台给的度量换成界面读的 [`TitleBarInfo`]、
//! Linux 上窗口边缘的调整大小。平台那一侧见 `aureole_platform::title_bar`。
//!
//! 还有框架替系统画的标题栏：Linux 上合成器不画装饰时（GNOME 的 Wayland），窗口库会自己画一套，那套的标题只用一种字体、
//! 不按字回退，中文显示成方块。这时窗口不要窗口库的装饰，标题栏由框架画在内容区的最上面（[`drawn`]），
//! 标题用框架的排版（按字回退到系统里有的字体）。它不算内容区：应用要的、读到的大小都不含它，和系统的标题栏一样

#[cfg(not(any(target_os = "ios", target_os = "android")))]
use aureole_core::{Rect, TitleBarInfo};
#[cfg(not(any(target_os = "ios", target_os = "android")))]
use platform::{TitleBar, TitleBarMetrics};
use platform::WindowMaterial;
#[cfg(not(any(target_os = "ios", target_os = "android")))]
use winit::window::WindowAttributes;

/// 建窗口时的属性：内容铺满整个窗口、标题栏透明（macOS），去掉标题栏但留着边框和阴影（Windows），去装饰（Linux）。
/// 有材质的窗口的内容画在系统合成的对象上，不要窗口自己的位图（Windows）
#[cfg(not(any(target_os = "ios", target_os = "android")))]
pub(crate) fn window_attributes(attributes: WindowAttributes, title_bar: TitleBar, backdrop: WindowMaterial) -> WindowAttributes {
    let hidden = title_bar == TitleBar::Hidden;
    #[cfg(target_os = "macos")]
    {
        use winit::platform::macos::WindowAttributesExtMacOS;
        let _ = backdrop;
        if hidden { attributes.with_titlebar_transparent(true).with_title_hidden(true).with_fullsize_content_view(true) } else { attributes }
    }
    #[cfg(target_os = "windows")]
    {
        use winit::platform::windows::WindowAttributesExtWindows;
        // 无边框：窗口库留着标题栏和边框的样式（贴靠、动画、阴影靠它），按"内容区就是整个窗口"换算大小。内容区由平台层的子类
        // 自己算（左、右、下留系统的边框，见 `aureole_platform` 的 `title_bar/windows.rs`），换算差的边框也由它补上。
        // 阴影的选项只在子类挂不上时起作用（窗口库自己的内容区，上边空 1 像素换阴影）
        let attributes = if hidden { attributes.with_decorations(false).with_undecorated_shadow(true) } else { attributes };
        if backdrop.is_opaque() { attributes } else { attributes.with_no_redirection_bitmap(true) }
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        let _ = backdrop;
        if hidden { attributes.with_decorations(false) } else { attributes }
    }
}

/// 框架画的标题栏：窗口按钮是直径 [`BUTTON`] 的圆，离标题栏的上边、下边和窗口的边一样远（[`MARGIN`]），按钮之间也隔这么远
const BUTTON: f32 = 24.0;
/// 按钮到标题栏上下边、窗口左右边的距离，也是按钮之间的距离
const MARGIN: f32 = 6.0;
/// 标题栏底下和内容隔开的一条线
const LINE: f32 = 1.0;
/// 框架画的标题栏的高度：按钮加上下一样的边距，再加底下的线（线在按钮那一条外面，不挤占按钮的边距）
pub(crate) const DRAWN_HEIGHT: f32 = BUTTON + 2.0 * MARGIN + LINE;

/// 标题栏一头的按钮占多宽：按钮、按钮之间的间隔，加上离窗口边的距离。没有按钮时是 0
#[cfg(target_os = "linux")]
fn buttons_width(buttons: &[Option<platform::WindowButton>; 3]) -> f32 {
    let count = buttons.iter().flatten().count() as f32;
    if count == 0.0 { 0.0 } else { count * BUTTON + (count - 1.0) * MARGIN + MARGIN }
}

/// 标题两边各让出多宽：两头取宽的那一头，标题在整个窗口里居中（按钮只在一头时也一样），和系统的标题栏一样
#[cfg(target_os = "linux")]
fn title_inset(buttons: &platform::WindowButtons) -> f32 {
    buttons_width(&buttons.left).max(buttons_width(&buttons.right))
}

/// 框架替系统画的标题栏（见模块的说明）：标题居中、窗口按钮按系统设置摆在两头，空白处拖动窗口、双击按系统设置缩放、
/// 右键弹系统的窗口菜单。挂在元素树内部根节点的最上面，应用的根元素在它下面占满剩下的地方；全屏时收起。
/// 窗口失去焦点时整条淡下去，和系统的一样
#[cfg(target_os = "linux")]
pub(crate) fn drawn(handle: crate::window::WindowHandle) -> aureole_core::Element {
    use aureole_core::theme::tone;
    use aureole_core::{Align, Justify, TextAlign, column, px, rect, row, text};

    let buttons = crate::system::backend().window().window_buttons();
    let inset = title_inset(&buttons);
    let chinese = crate::system::backend().environment().preferred_language().is_some_and(|l| l.starts_with("zh"));
    // 一头的按钮：贴着窗口的边，离边一个边距；两头一样宽（取宽的那头），按钮少的那头空着
    let side = move |row_buttons: [Option<platform::WindowButton>; 3], justify: Justify| {
        let edge = if inset > 0.0 { MARGIN } else { 0.0 };
        let mut side = row().width(inset).shrink(0).height(BUTTON).gap(MARGIN).justify(justify);
        side = if justify == Justify::Start { side.padding_left(edge) } else { side.padding_right(edge) };
        for button in row_buttons.into_iter().flatten() {
            side = side.child(window_button(handle, button, chinese));
        }
        side
    };
    let bar = row()
        .height(BUTTON + 2.0 * MARGIN)
        .shrink(0)
        .align(Align::Center)
        .window_drag_area(true)
        .opacity(move || if handle.is_focused() { 1.0 } else { 0.6 })
        .child(side(buttons.left, Justify::Start))
        .child(
            text(move || crate::window::title(handle))
                .grow(1)
                .min_width(0)
                .text_align(TextAlign::Center)
                .max_lines(1)
                .font_size(aureole_core::theme::metrics().font_size)
                .font_weight(700.0)
                .color(tone(|p| p.text)),
        )
        .child(side(buttons.right, Justify::End));
    column()
        .name("window:title-bar")
        .height(move || px(if handle.is_fullscreen() { 0.0 } else { DRAWN_HEIGHT }))
        .shrink(0)
        .clip(true)
        .background(tone(|p| p.fill))
        .child(bar)
        .child(rect().height(LINE).shrink(0).background(tone(|p| p.line)))
}

/// 框架画的标题栏上的一个窗口按钮：圆底，指着时深一点、按下时再深一点；不进 Tab 的顺序（和系统的标题栏一样）
#[cfg(target_os = "linux")]
fn window_button(handle: crate::window::WindowHandle, button: platform::WindowButton, chinese: bool) -> aureole_core::Element {
    use aureole_core::theme::tone;
    use aureole_core::{Align, Justify, Role, Stroke, Style, VectorPath, path, row};
    use platform::WindowButton;

    let maximized = move || handle.is_maximized();
    let shape = move || match button {
        WindowButton::Minimize => "M1 5.5 H9",
        // 最大化了：两个叠着的框
        WindowButton::Maximize if maximized() => "M1.5 3.5 H6.5 V8.5 H1.5 Z M3.5 3.5 V1.5 H8.5 V6.5 H6.5",
        WindowButton::Maximize => "M1.5 1.5 H8.5 V8.5 H1.5 Z",
        WindowButton::Close => "M1.5 1.5 L8.5 8.5 M8.5 1.5 L1.5 8.5",
    };
    let name = move || {
        let pick = |zh: &'static str, en: &'static str| if chinese { zh } else { en };
        match button {
            WindowButton::Minimize => pick("最小化", "Minimize"),
            WindowButton::Maximize if maximized() => pick("还原", "Restore"),
            WindowButton::Maximize => pick("最大化", "Maximize"),
            WindowButton::Close => pick("关闭", "Close"),
        }
        .to_owned()
    };
    let style = Style::new()
        .width(BUTTON)
        .height(BUTTON)
        .radius(BUTTON / 2.0)
        .align(Align::Center)
        .justify(Justify::Center)
        .background(tone(|p| p.fill_pressed))
        .color(tone(|p| p.text))
        .hovered(|s| s.background(tone(|p| p.track)))
        .pressed(|s| s.background(tone(|p| p.track_hover)));
    let control = row()
        .style(&style)
        .shrink(0)
        .name(match button {
            WindowButton::Minimize => "window:minimize",
            WindowButton::Maximize => "window:maximize",
            WindowButton::Close => "window:close",
        })
        .accessibility_role(Role::Button)
        .accessibility_name(name)
        .child(path(move || VectorPath::svg(shape()).view_box(0.0, 0.0, 10.0, 10.0)).size(10, 10).shrink(0).stroke(Stroke::new(1.0)));
    match button {
        WindowButton::Minimize => control.on_click(move || handle.set_minimized(true)),
        WindowButton::Maximize => control.on_click(move || handle.set_maximized(!handle.is_maximized())),
        WindowButton::Close => control.on_click(move || crate::window::request(crate::window::Request::AskClose(handle))),
    }
}

/// 平台给的度量换成界面读的值：内容从窗口按钮的另一边开始，和窗口边之间留多宽，和按钮之间也留多宽。
/// 按钮在窗口右半边时（从右到左的系统语言）让开的是右边
#[cfg(not(any(target_os = "ios", target_os = "android")))]
pub(crate) fn info(metrics: TitleBarMetrics, window_width: f32) -> TitleBarInfo {
    let (mut inset_left, mut inset_right) = (0.0, 0.0);
    if let Some([x, _, width, _]) = metrics.controls {
        if x + width / 2.0 <= window_width / 2.0 {
            inset_left = x + width + x;
        } else {
            let margin = window_width - (x + width);
            inset_right = margin + width + margin;
        }
    }
    let controls = metrics.controls.map(|[x, y, width, height]| Rect { x, y, width, height });
    let mut info = TitleBarInfo::default();
    info.height = metrics.height;
    info.controls = controls;
    info.inset_left = inset_left;
    info.inset_right = inset_right;
    info
}

/// 窗口的清屏颜色：有材质时没设背景色就是透明的（设了就是盖在材质上的一层，可以带透明度）；不透明时没设是调色板的窗口底色
/// （跟着应用的外观）
pub(crate) fn clear_color(background: Option<scene::Color>, backdrop: WindowMaterial) -> scene::Color {
    match background {
        Some(color) => color,
        None if backdrop.is_opaque() => aureole_core::theme::palette().background,
        None => scene::Color::TRANSPARENT,
    }
}

/// Linux：内容铺满的窗口没有系统的边框，窗口边缘这么宽（逻辑像素）算调整大小
#[cfg(target_os = "linux")]
const RESIZE_BORDER: f32 = 6.0;

/// Linux：指针在窗口的哪条边上（最大化、全屏时没有边框，不能改大小的窗口也没有）
#[cfg(target_os = "linux")]
pub(crate) fn resize_edge_at(window: &winit::window::Window, point: Option<[f32; 2]>) -> Option<platform::ResizeEdge> {
    if !window.is_resizable() || window.is_maximized() || window.fullscreen().is_some() {
        return None;
    }
    let size = window.inner_size().to_logical::<f32>(window.scale_factor());
    platform::title_bar::resize_edge(point?, [size.width, size.height], RESIZE_BORDER)
}

/// Linux：窗口的这条边对应的调整大小的方向
#[cfg(target_os = "linux")]
pub(crate) fn resize_direction(edge: platform::ResizeEdge) -> winit::window::ResizeDirection {
    use platform::ResizeEdge as E;
    use winit::window::ResizeDirection as D;
    match edge {
        E::Top => D::North,
        E::Bottom => D::South,
        E::Left => D::West,
        E::Right => D::East,
        E::TopLeft => D::NorthWest,
        E::TopRight => D::NorthEast,
        E::BottomLeft => D::SouthWest,
        E::BottomRight => D::SouthEast,
    }
}

/// Linux：窗口的这条边上的指针形状
#[cfg(target_os = "linux")]
pub(crate) fn resize_cursor(edge: platform::ResizeEdge) -> winit::window::CursorIcon {
    use platform::ResizeEdge as E;
    use winit::window::CursorIcon as C;
    match edge {
        E::Top | E::Bottom => C::NsResize,
        E::Left | E::Right => C::EwResize,
        E::TopLeft | E::BottomRight => C::NwseResize,
        E::TopRight | E::BottomLeft => C::NeswResize,
    }
}
