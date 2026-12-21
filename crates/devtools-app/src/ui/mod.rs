//! 工具窗口的界面：应用在它自己的窗口里照常用，这里是另一个窗口，不放应用的画面。
//!
//! - 标题栏：结构、信号、控制台、性能四个页签（独立的页：标题栏下面整块一起换，各记各的选中的和左栏的宽），右边是找东西（⌘K）、在应用里选取、轮廓、时间线（⌘J）四个图标和连着哪个应用；
//!   模拟慢的机器时前面多一个"模拟中"
//! - 主区域：结构/信号页为左栏列表加右侧检查器；控制台页为全宽日志列表加可选左侧观察栏；性能页为左侧慢机模拟加右侧曲线
//! - 检查器：选中的那一个——元素写成代码，值能直接改；事件的传播；帧的分段；动画的曲线；信号的值
//! - 时间线：帧、输入、动画、信号的写在同一条时间上，点一个记号就选中它；空格暂停，拖动看任意一刻
//!
//! 应用的窗口里只在指认的时候画框（[`crate::model::Model::highlight_wanted`]）。

mod animation;
mod author;
mod color_picker;
mod console;
mod element;
mod event;
mod frame;
mod inspector;
mod layout;
mod left;
mod nested;
mod palette;
mod perf;
mod signal;
pub mod theme;
mod timeline;
mod transition;
mod value_editor;
mod why;

use std::time::Duration;

use aureole::prelude::*;
use aureole::{Overlay, Placement, title_bar_info};

use crate::model::{Left, Model, Selection, Step};
use theme::{hline, icon, ink, ink2, ink3, mono, pane};

/// 弹簧是框架现成的哪一种（`smooth`、`snappy`、`bouncy`）
pub fn spring_preset(response_ms: f64, damping_ratio: f32) -> Option<&'static str> {
    transition::SPRINGS.iter().find(|(_, r, d)| (r - response_ms).abs() < 1e-6 && (d - damping_ratio).abs() < 1e-6).map(|(n, _, _)| *n)
}

/// 结构页左栏默认的宽（结构页左栏宽、检查器窄）
pub const LEFT_WIDTH: f32 = 420.0;
/// 信号页左栏默认的宽（信号页左栏窄、检查器宽）
pub const SIGNALS_LEFT_WIDTH: f32 = 300.0;
/// 左栏最窄、检查器最窄
const LEFT_MIN: f32 = 200.0;
const INSPECTOR_MIN: f32 = 280.0;

/// 整个窗口
pub fn root(model: Model) -> Element {
    model.start_effects();
    // 提示过一会儿自己消失
    Effect::new(move || {
        if let Some(shown) = model.notice.get() {
            aureole::after(Duration::from_millis(2600), move || {
                if model.notice.get_untracked().as_ref() == Some(&shown) {
                    model.notice.set(None);
                }
            });
        }
    });
    shortcuts(model);
    column()
        .name("root")
        .full_size(true)
        .background(pane)
        .color(ink)
        .font_size(14)
        .child(title_bar(model))
        .child(
            column().grow(1).min_height(0).child_keyed(move || (model.connected.with(Option::is_some), matches!(model.left.get(), Left::Console | Left::Performance)), move |(connected, full)| {
                if connected && full {
                    // 控制台、性能没有检查器：占满整个宽（控制台点开的详情接在那一行下面）
                    left::view(model).grow(1).min_width(0)
                } else if connected {
                    row()
                        .grow(1)
                        .min_height(0)
                        .child(left::view(model).width(move || px(model.page_left_width().get())).shrink(0))
                        .child(divider(model))
                        .child(inspector::view(model).grow(1).min_width(0))
                } else {
                    not_connected(model).grow(1)
                }
            }),
        )
        .child_when(move || model.timeline_shown.get(), move || timeline::view(model))
        // 提示挂在最底下一条线上：时间线收起来时也看得到
        .child(rect().height(0).shrink(0).overlay(
            move || model.notice.with(Option::is_some),
            Overlay::new(move || notice(model)).placement(Placement::top().center()).offset(12).passthrough(true),
        ))
}

/// 左栏和检查器中间的分界线：看得见的是一条细线，抓的范围左右各宽出 4 像素（外边距是负的，不占排列）；按住左右拖改这一页左栏的宽
fn divider(model: Model) -> Element {
    let start = stored_value(LEFT_WIDTH);
    let width = stored_value(model.left_width);
    let hovered = signal(false);
    let dragging = signal(false);
    let grab = 4.0;
    row()
        .name("divider")
        .focusable(true)
        .accessibility_role(Role::Slider)
        .accessibility_name("调整左栏宽度")
        .accessibility_value(move || {
            let w = model.page_left_width().get();
            aureole::RangeValue::new(f64::from(w.round()), f64::from(LEFT_MIN), 800.0).step(16.0)
        })
        .width(1.0 + grab * 2.0)
        .margin_x(-grab)
        .shrink(0)
        .justify(Justify::Center)
        .stack_order(2)
        .cursor(aureole::Cursor::ColumnResize)
        .on_hover(move |inside| hovered.set(inside))
        .on_key_down(move |e: &KeyEvent| {
            let step = if e.modifiers.has_shift() { 40.0 } else { 16.0 };
            let delta = match &e.key {
                Key::Named(NamedKey::ArrowLeft) => -step,
                Key::Named(NamedKey::ArrowRight) => step,
                _ => return,
            };
            let page = untracked(|| model.page_left_width());
            let window = untracked(aureole::window_size)[0];
            let max = if window > 0.0 { (window - INSPECTOR_MIN).max(LEFT_MIN) } else { f32::MAX };
            page.set((page.get_untracked() + delta).clamp(LEFT_MIN, max));
            e.stop_propagation();
        })
        .on_drag(move |e: &DragEvent| match e.phase {
            GesturePhase::Start => {
                let page = untracked(|| model.page_left_width());
                width.set(page);
                start.set(page.get_untracked());
                dragging.set(true);
            }
            GesturePhase::Move => {
                let window = untracked(aureole::window_size)[0];
                let max = if window > 0.0 { (window - INSPECTOR_MIN).max(LEFT_MIN) } else { f32::MAX };
                width.get().set((start.get() + e.translation[0]).clamp(LEFT_MIN, max));
            }
            _ => dragging.set(false),
        })
        .child(rect().width(move || px(if hovered.get() || dragging.get() { 2.0 } else { 1.0 })).background(move || {
            if dragging.get() {
                theme::mark()
            } else if hovered.get() {
                theme::line2()
            } else {
                theme::line()
            }
        }))
}

/// 快捷键：⌘K 找东西，⇧⌘C 在应用里选取，⌘J 收起、显示时间线，空格暂停，方向键在结构里走，Esc 退出选取
fn shortcuts(model: Model) {
    aureole::shortcut("CmdOrCtrl+K", move || model.set_palette(!model.palette.get_untracked()));
    aureole::shortcut("CmdOrCtrl+J", move || model.timeline_shown.update(|s| *s = !*s));
    aureole::shortcut("CmdOrCtrl+Shift+C", move || model.set_picking(!model.picking.get_untracked()));
    aureole::shortcut("Space", move || {
        if !model.palette.get_untracked() {
            model.toggle_pause();
        }
    });
    aureole::shortcut("Escape", move || {
        if model.picking.get_untracked() {
            model.set_picking(false);
        } else if model.palette.get_untracked() {
            model.set_palette(false);
        }
    });
    for (chord, step) in [("ArrowUp", Step::Parent), ("ArrowDown", Step::Child), ("ArrowLeft", Step::Previous), ("ArrowRight", Step::Next)] {
        aureole::shortcut(chord, move || {
            if model.palette.get_untracked() {
                return;
            }
            let Selection::Element(id) = model.selection.get_untracked() else { return };
            if let Some(next) = model.neighbor(id, step) {
                model.select_element(next);
            }
        });
    }
}

/// 标题栏的高
pub const TITLE_BAR: f32 = 32.0;

/// 标题栏：拖动窗口的地方，比内容深一点。左边红绿灯让开后是"结构、信号、控制台、性能"四个页签：选中的那个和下面的
/// 内容同一个底色、上面两个圆角，连成一片。右边是找东西、在应用里选取、在应用里画什么（轮廓、重画的地方、合成层）、
/// 时间线几个图标和连着哪个应用；系统不留窗口按钮的平台（Windows、Linux）最右边是自己画的窗口按钮。
/// ⌘K 的浮层挂在它下面的正中
fn title_bar(model: Model) -> Element {
    let menu = signal(false);
    let connected = move || model.connected.with(Option::is_some);
    let own_controls = || !aureole::capabilities().supports_title_bar_controls;
    row()
        .name("title-bar")
        .window_drag_area(true)
        .height(TITLE_BAR)
        .shrink(0)
        .align(Align::Stretch)
        .gap(6)
        .padding_left(move || {
            // 第一个页签离红绿灯和红绿灯离窗口左边一样远（没有系统的窗口按钮时按让开的距离）
            let info = title_bar_info();
            px(info.controls.map_or(info.inset_left.max(8.0) + theme::TAB.2, |c| c.x + c.width + c.x))
        })
        // 自己画的窗口按钮贴着窗口的右边
        .padding_right(move || px(if own_controls() { 0.0 } else { title_bar_info().inset_right.max(0.0) + 10.0 }))
        .background(theme::strip)
        .child_when(connected, move || {
            row()
                .accessibility_role(Role::TabList)
                .align(Align::End)
                .child(theme::tab("left-tree", "结构", TITLE_BAR, move || model.left.get() == Left::Tree, move || model.show_page(Left::Tree)))
                .child(theme::tab("left-signals", "信号", TITLE_BAR, move || model.left.get() == Left::Signals, move || model.show_page(Left::Signals)))
                .child(theme::tab_with("left-console", "控制台", TITLE_BAR, move || model.left.get() == Left::Console, move || model.show_page(Left::Console), Some(console_badge(model))))
                .child(theme::tab("left-performance", "性能", TITLE_BAR, move || model.left.get() == Left::Performance, move || model.show_page(Left::Performance)))
        })
        .child(rect().grow(1))
        .child(perf::simulating_chip(model))
        .child(
            row()
                .gap(2)
                .align(Align::Center)
                .child(theme::icon_button("search", icon::SEARCH, "找元素、信号、代码行（⌘K）", move || model.palette.get(), move || model.set_palette(true)))
                .child(theme::icon_button("pick", icon::POINTER, "在应用里选取：到应用的窗口里点一个元素（⇧⌘C，Esc 取消）", move || model.picking.get(), move || {
                    model.set_picking(!model.picking.get_untracked());
                }))
                .child(draw_button(model))
                .child(timeline_button(model))
                .child(rect().width(1).height(14).margin_x(8).background(theme::line2))
                .child(connection(model, menu)),
        )
        .child_when(own_controls, window_controls)
        .overlay(
            move || model.palette.get(),
            Overlay::new(move || palette::view(model)).placement(Placement::bottom().center()).offset(8).modal(true).backdrop(move || Color::BLACK.with_alpha(0.12)).on_dismiss(move |_| model.set_palette(false)),
        )
}

/// 窗口按钮的宽（高和标题栏一样）
const WINDOW_BUTTON: f32 = 46.0;

/// 窗口按钮里的图形：10 的画布，1 像素的线
mod window_glyph {
    pub const MINIMIZE: &str = "M0 5.5 H10";
    pub const MAXIMIZE: &str = "M0.5 0.5 H9.5 V9.5 H0.5 Z";
    /// 最大化了：两个叠着的框
    pub const RESTORE: &str = "M0.5 2.5 H7.5 V9.5 H0.5 Z M2.5 2.5 V0.5 H9.5 V7.5 H7.5";
    pub const CLOSE: &str = "M0 0 L10 10 M10 0 L0 10";
}

/// 最小化、最大化（还原）、关闭：系统不留窗口按钮的平台自己画，高和标题栏一样。最大化按钮报告给窗口
/// （`window_maximize_button`），Windows 11 上指着时弹出贴靠布局；关闭指着时红底白字
fn window_controls() -> Element {
    let me = current_window();
    let maximized = move || me.is_some_and(WindowHandle::is_maximized);
    let control = move |name: &'static str, label: &'static str, glyph: Box<dyn Fn() -> &'static str>, close: bool| {
        let hovered = signal(false);
        let pressed = signal(false);
        rect()
            .name(name)
            .focusable(true)
            .accessibility_role(Role::Button)
            .accessibility_name(label)
            .width(WINDOW_BUTTON)
            .shrink(0)
            .align(Align::Center)
            .justify(Justify::Center)
            .background(move || match (close, hovered.get(), pressed.get()) {
                (true, true, false) => Color::hex(0xc42b1c),
                (true, true, true) => Color::hex(0xc42b1c).with_alpha(0.8),
                (false, true, false) => theme::strip_hover(),
                (false, true, true) => theme::fill_focus(),
                _ => Color::TRANSPARENT,
            })
            .color(move || if close && hovered.get() { Color::WHITE } else { ink() })
            .on_hover(move |inside| {
                hovered.set(inside);
                if !inside {
                    pressed.set(false);
                }
            })
            .on_pointer_down(move |_: &PointerEvent| pressed.set(true))
            .on_pointer_up(move |_: &PointerEvent| pressed.set(false))
            .child(path(move || VectorPath::svg(glyph()).view_box(0.0, 0.0, 10.0, 10.0)).size(10, 10).shrink(0).stroke(Stroke::new(1.0)))
    };
    row()
        .shrink(0)
        .margin_left(10)
        .align(Align::Stretch)
        .child(control("window-minimize", "最小化", Box::new(|| window_glyph::MINIMIZE), false).on_click(move || {
            if let Some(w) = me {
                w.set_minimized(true);
            }
        }))
        .child(
            control("window-maximize", "最大化或还原", Box::new(move || if maximized() { window_glyph::RESTORE } else { window_glyph::MAXIMIZE }), false)
                .window_maximize_button(true)
                .on_click(move || {
                    if let Some(w) = me {
                        w.set_maximized(!w.is_maximized());
                    }
                }),
        )
        .child(control("window-close", "关闭窗口", Box::new(|| window_glyph::CLOSE), true).on_click(move || {
            if let Some(w) = me {
                w.close();
            }
        }))
        .into_element()
}

/// 在应用里画什么：点开一个菜单，轮廓、重画的地方闪一下、合成层各一个开关；开着任何一个时图标是强调色
fn draw_button(model: Model) -> Element {
    let open = signal(false);
    let any = move || model.outlines.get() || model.repaints.get() || model.layers.get();
    // 菜单挂在外面这一层上：菜单里的点击冒泡到这里时不会碰到按钮的开关
    row()
        .child(
            theme::icon_button("draw", icon::DRAW, "在应用里画什么：轮廓、重画的地方、合成层", move || any() || open.get(), move || open.update(|o| *o = !*o))
                .accessibility_expanded(move || open.get()),
        )
        .overlay(open, Overlay::new(move || draw_menu(model)).placement(Placement::bottom().end()).offset(6).on_dismiss(move |_| open.set(false)))
}

/// 画什么的菜单：每一项一个勾和名字，名字右边的问号指着看说明；点一项开关（菜单不收起，可以接着开别的）
fn draw_menu(model: Model) -> Element {
    let item = move |name: &'static str, label: &'static str, note: &'static str, on: Signal<bool>| {
        let hovered = signal(false);
        let help = signal(false);
        row()
            .name(name)
            .focusable(true)
            .accessibility_role(Role::MenuItemCheckBox)
            .accessibility_checked(move || on.get())
            .accessibility_name(label)
            .height(32)
            .padding_x(8)
            .radius(6)
            .gap(9)
            .align(Align::Center)
            .cursor(aureole::Cursor::Pointer)
            .background(move || if hovered.get() { theme::hover() } else { Color::TRANSPARENT })
            .on_hover(move |inside| hovered.set(inside))
            .on_click(move || on.update(|o| *o = !*o))
            .child(
                // 没勾的框指着这一行时深一点：和这一行的浅底分得开
                rect()
                    .size(16, 16)
                    .shrink(0)
                    .radius(4)
                    .align(Align::Center)
                    .justify(Justify::Center)
                    .background(move || if on.get() { theme::mark() } else if hovered.get() { theme::line2() } else { theme::fill() })
                    .color(pane)
                    // 勾的外框正好在框的中心：14 放在 16 里两边各留整 1 像素
                    .child_when(move || on.get(), || icon(icon::CHECK, 14.0)),
            )
            .child(text(label).shrink(0))
            .child(
                // 紧挨着名字
                rect()
                    .name(format!("{name}-help"))
                    .size(18, 18)
                    .margin_left(-6)
                    .shrink(0)
                    .align(Align::Center)
                    .justify(Justify::Center)
                    .color(move || if help.get() { ink2() } else { ink3() })
                    .tooltip(note)
                    .on_hover(move |inside| help.set(inside))
                    // 点问号不开关
                    .on_click(|e: &ClickEvent| e.stop_propagation())
                    .child(icon(icon::HELP, 14.0)),
            )
            .child(rect().grow(1))
    };
    theme::menu_panel("draw-menu", 220.0)
        .font_size(13)
        .child(item("draw-outlines", "轮廓", "每个看得见的元素画一圈边", model.outlines))
        .child(item("draw-repaints", "重画的地方闪一下", "只补了几块的绿色闪；整份重建时整个窗口一圈红，引起它的元素标红", model.repaints))
        .child(item("draw-layers", "合成层", "单独成层的元素画橙色的框，写着为什么成层", model.layers))
}

/// 收起、显示时间线：图标底下那一条有没有字看得出时间线在不在（它平时就显示着，不用强调色）
fn timeline_button(model: Model) -> Element {
    let shown = move || model.timeline_shown.get();
    row().child_keyed(shown, move |on| {
        let (glyph, tip) = if on { (icon::TIMELINE_SHOWN, "收起时间线（⌘J）") } else { (icon::TIMELINE_HIDDEN, "显示时间线（⌘J）") };
        theme::icon_button("timeline-toggle", glyph, tip, || false, move || model.timeline_shown.update(|s| *s = !*s))
    })
}

/// 连着哪个应用：小圆点（实心是连着），名字 · 窗口；点开换应用、换窗口
fn connection(model: Model, open: Signal<bool>) -> Element {
    let label = move || match model.connected.get() {
        Some(app) => {
            let window = model.window.get();
            let title = model.windows.with(|w| w.iter().find(|w| Some(w.id) == window).map(|w| w.title.clone()));
            match title {
                Some(title) if !title.is_empty() => format!("{} · {title}", app.app),
                _ => app.app,
            }
        }
        None if model.apps.with(Vec::is_empty) => "在找应用…".to_owned(),
        None => "正在连接…".to_owned(),
    };
    let connected = move || model.connected.with(Option::is_some);
    let hovered = signal(false);
    row()
        .name("connection")
        .focusable(true)
        .accessibility_role(Role::Button)
        .accessibility_expanded(move || open.get())
        .accessibility_name(label)
        .height(24)
        .padding_left(8)
        .padding_right(6)
        .gap(7)
        .radius(6)
        .shrink(0)
        .align(Align::Center)
        .font_size(12.5)
        .background(move || if hovered.get() || open.get() { theme::strip_hover() } else { Color::TRANSPARENT })
        .cursor(aureole::Cursor::Pointer)
        .on_hover(move |inside| hovered.set(inside))
        .on_click(move || open.update(|o| *o = !*o))
        .child(rect().size(7, 7).radius(3.5).background(move || if connected() { theme::live() } else { ink3() }))
        .child(text(label).max_lines(1).max_width(220))
        .child(rect().color(ink3).child(icon(icon::DOWN, 13.0)))
        .overlay(open, Overlay::new(move || connection_menu(model, open)).placement(Placement::bottom().start()).offset(6).on_dismiss(move |_| open.set(false)))
}

/// 选应用、选窗口的菜单
fn connection_menu(model: Model, open: Signal<bool>) -> Element {
    let item = move |name: String, label: String, on: bool, pick: Box<dyn Fn()>| {
        let hovered = signal(false);
        row()
            .name(name)
            .focusable(true)
            .accessibility_role(Role::MenuItemRadio)
            .accessibility_checked(on)
            .accessibility_name(label.clone())
            .height(30)
            .padding_x(10)
            .radius(6)
            .gap(8)
            .align(Align::Center)
            .cursor(aureole::Cursor::Pointer)
            .background(move || if hovered.get() { theme::hover() } else { Color::TRANSPARENT })
            .on_hover(move |inside| hovered.set(inside))
            .on_click(move || {
                pick();
                open.set(false);
            })
            .child(text(if on { "✓" } else { "" }).width(14).color(ink2))
            .child(text(label).max_lines(1))
    };
    let apps = model.apps.get_untracked();
    let connected = model.connected.get_untracked().map(|c| c.pid);
    let windows = model.windows.get_untracked();
    let current = model.window.get_untracked();
    theme::menu_panel("connection-menu", 260.0)
        .font_size(13)
        .child(text("应用").font_size(12).color(ink3).margin(6))
        .children(apps.into_iter().map(move |app| {
            let pid = app.pid;
            item(format!("app-{pid}"), format!("{}（进程 {pid}）", app.app), Some(pid) == connected, Box::new(move || model.wanted_app.set(Some(pid))))
        }))
        .child_when(move || model.apps.with(Vec::is_empty), || text("没有找到。应用要装 DevtoolsPlugin（devtools 特性）").color(ink2).margin(8))
        .child_when(move || !model.windows.with(Vec::is_empty), || hline().margin_y(6))
        .child_when(move || !model.windows.with(Vec::is_empty), || text("窗口").font_size(12).color(ink3).margin(6))
        .children(windows.into_iter().map(move |w| {
            let id = w.id;
            let label = if w.title.is_empty() { format!("窗口 {id}") } else { w.title.clone() };
            item(format!("window-{id}"), label, Some(id) == current, Box::new(move || model.set_window(Some(id))))
        }))
}

/// 还没连上：说明怎么连
fn not_connected(model: Model) -> Element {
    column()
        .name("not-connected")
        .align(Align::Center)
        .justify(Justify::Center)
        .gap(10)
        .padding(40)
        .child(text(move || if model.apps.with(Vec::is_empty) { "还没有找到应用" } else { "正在连接" }).font_size(20).font_weight(theme::SEMIBOLD))
        .child(text("应用装上插件、打开 devtools 特性，运行起来以后这里会自己连上：").color(ink2))
        .child(
            text("App::new(app).plugin(aureole::devtools::DevtoolsPlugin).run();")
                .font_family(mono())
                .font_size(13)
                .padding_x(14)
                .padding_y(10)
                .radius(9)
                .background(theme::band1)
                .selectable(true),
        )
}

/// 时间线上面的一条提示
fn notice(model: Model) -> Element {
    text(move || model.notice.get().unwrap_or_default())
        .name("notice")
        .max_lines(2)
        .max_width(560)
        .padding_x(14)
        .padding_y(8)
        .radius(8)
        .font_size(13)
        .background(ink)
        .color(pane)
}

/// 控制台页签上的红色的数：不在控制台页时新来了几条错误
fn console_badge(model: Model) -> Element {
    let unseen = move || model.console_unseen.get();
    row().child_when(move || unseen() > 0, move || {
        text(move || unseen().to_string())
            .name("console-badge")
            .margin_left(6)
            .height(16)
            .min_width(16)
            .padding_x(5)
            .radius(8)
            .text_align(TextAlign::Center)
            .font_size(10.5)
            .font_weight(600.0)
            .background(theme::warn)
            .color(Color::WHITE)
    })
}
