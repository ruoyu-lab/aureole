//! 控制台：应用打印的，一行一条。
//!
//! 顶上一行：左边的开关（左边放 `console::watch` 盯着的值，变了原地换）、清空（只清工具里的）、级别的菜单（错误、警告、信息、调试
//! 勾哪几个看哪几个）、找的框。
//! 一行一条，每一行下面一条细线（左边从字的位置开始），左右留白一样：左边一列正好放下一个图标（警告、错误的图标，连着一样的几条时是个数），中间是内容，
//! 右边是打印的那一行（点了在编辑器里打开）。警告、错误是一块淡淡的底色的圆角，四边离得一样远。打印的值（结构、列表……）收成一行，▸ 展开一项一行；终端颜色画成颜色；`console::link` 的信号是链接。
//! 往上翻着时来了新的，底下写"↓ 新的 N 条"。
//!
//! 这一页没有检查器，列表占满整个宽。有终端里看不到的东西的行，字前面一个 ▶，点它展开（再点收起），详情接在它下面：当时在处理什么
//! （事件、哪个信号变了、后台线程，点了过去），调用栈（应用自己的代码加粗，框架和标准库的收着），同名计时的前几次。
//! 别的行点了什么都不做。

use std::collections::HashSet;
use std::rc::Rc;

use aureole::prelude::*;
use devtools::protocol::{ConsoleEntry, ConsoleLevel, ConsoleSource, SourceLocation, StackFrame};

use super::theme::{self, icon, ink, ink2, ink3, mono};
use aureole::{Overlay, Placement};
use super::why;
use crate::ansi::{self, Paint};
use crate::debug_value::{self, Piece, Segment, Tone, Value};
use crate::model::{Model, Selection};

/// 级别：筛选的名字、字
const LEVELS: [(&str, &str); 4] = [("level-error", "错误"), ("level-warn", "警告"), ("level-info", "信息"), ("level-debug", "调试")];
/// 每一行左边空出的一列多宽：正好放下一个图标（14）或者连着几条的个数（16 的小圆，到三位数时撑宽一点）
const GUTTER: f32 = 16.0;
/// 左边那一列离块的左边、离后面的字一样远，图标看着在正中间
const ICON_GAP: f32 = 6.0;
/// 字前面的 ▶ 占多宽（三角加上和字之间的空）
const LEAD_WIDTH: f32 = 14.0;
/// 警告、错误的圆角块离左右两头多远
const BLOCK_INSET: f32 = 2.0;
/// 警告、错误的圆角块离上下的分割线多远（块里留的和左右一样，这一行比别的高一点）
const BLOCK_INSET_Y: f32 = 4.0;
/// 一行里左右、上下留的空（分割线两头已经缩进了 6）：普通的行和块里的字在同一处
const ROW_PAD_X: f32 = BLOCK_INSET + ICON_GAP;
/// 字从哪里开始（离两头缩进的 6 算起）：分割线的左边也从这里开始
const TEXT_X: f32 = ROW_PAD_X + GUTTER + ICON_GAP;
const ROW_PAD_Y: f32 = 7.0;

/// 字前面的东西（▶）：内容按展开的值重新排时再造一个
type Lead = Rc<dyn Fn() -> Element>;
/// 一条打印离一个事件这么近（秒），算是处理它时打的
const EVENT_NEAR: f64 = 0.05;

/// 级别在 [`LEVELS`] 里第几个（追踪算调试）
pub fn level_index(level: ConsoleLevel) -> usize {
    match level {
        ConsoleLevel::Error => 0,
        ConsoleLevel::Warn => 1,
        ConsoleLevel::Info => 2,
        ConsoleLevel::Debug | ConsoleLevel::Trace => 3,
    }
}

/// 级别的颜色（时间线上的记号、筛选的小圆点）
pub fn level_color(level: ConsoleLevel) -> Color {
    match level {
        ConsoleLevel::Error => theme::warn(),
        ConsoleLevel::Warn => theme::layer(),
        ConsoleLevel::Info => ink3(),
        ConsoleLevel::Debug | ConsoleLevel::Trace => theme::line2(),
    }
}

/// 列表里的一行：连着一样的几条合在一起
#[derive(Clone, Debug, PartialEq)]
pub struct Item {
    /// 第一条
    pub entry: Rc<ConsoleEntry>,
    /// 几条
    pub count: usize,
    /// 最后一条
    pub last: Rc<ConsoleEntry>,
}

/// 两条一样（合成一行）：计时、调用栈不合
fn same(a: &ConsoleEntry, b: &ConsoleEntry) -> bool {
    a.level == b.level
        && a.source == b.source
        && a.text == b.text
        && a.location == b.location
        && a.target == b.target
        && a.expression == b.expression
        && a.fields == b.fields
        && a.stopwatch.is_none()
        && b.stopwatch.is_none()
        && a.stack.is_empty()
        && b.stack.is_empty()
}

/// 这一条里有没有这个词：文字（去掉颜色）、模块、位置、表达式、函数、字段
fn contains(e: &ConsoleEntry, query: &str) -> bool {
    let has = |s: &str| s.to_lowercase().contains(query);
    has(&ansi::strip(&e.text))
        || e.target.as_deref().is_some_and(has)
        || e.location.as_ref().is_some_and(|l| has(&l.short()))
        || e.expression.as_deref().is_some_and(has)
        || e.function.as_deref().is_some_and(has)
        || e.fields.iter().any(|(k, v)| has(k) || has(v))
        || e.stopwatch.as_ref().is_some_and(|(name, _)| has(name))
}

/// 筛过、合过的一行行
pub fn items(model: Model) -> Vec<Item> {
    let levels = model.console_levels.get();
    let query = model.console_filter.with(|f| f.trim().to_lowercase());
    model.console.with(|all| {
        let mut out: Vec<Item> = Vec::new();
        for e in all.iter() {
            if !levels[level_index(e.level)] || (!query.is_empty() && !contains(e, &query)) {
                continue;
            }
            if let Some(last) = out.last_mut()
                && same(&last.entry, e)
            {
                last.count += 1;
                last.last = e.clone();
                continue;
            }
            out.push(Item { entry: e.clone(), count: 1, last: e.clone() });
        }
        out
    })
}

// ---- 顶上一行、左边的盯着的值 ----

/// 整页控制台：顶栏计数与列表共享同一份 `memo` 筛选结果，避免重复扫描
pub fn page(model: Model) -> Element {
    let rows = memo(move || items(model));
    super::left::page_shell(header(model, rows), left(model, rows))
}

/// 这一页的内容：开着左边时左边是盯着的值，右边一行行
fn left(model: Model, rows: Memo<Vec<Item>>) -> Element {
    row()
        .min_height(0)
        .child_when(move || model.console_sidebar.get(), move || row().shrink(0).child(watches(model)).child(theme::vline()))
        .child(list(model, rows).grow(1).min_width(0).min_height(0))
}

/// 搜索框右边的数：筛出来几行（与列表共享同一份 `rows`）
fn shown_count(rows: Memo<Vec<Item>>) -> Element {
    text(move || rows.with(Vec::len).to_string()).font_family(mono()).font_size(11).color(ink3).shrink(0)
}

/// 顶上一行：左边开关、清空、级别的菜单，右边找的框
fn header(model: Model, rows: Memo<Vec<Item>>) -> Element {
    let dropped = move || model.console_dropped.get();
    row()
        .name("console-toolbar")
        .gap(4)
        .align(Align::Center)
        .child(tool_button("console-sidebar", theme::icon::SIDEBAR, "左边：盯着的值", move || model.console_sidebar.get(), move || model.console_sidebar.update(|s| *s = !*s)))
        .child(tool_button("console-clear", theme::icon::CLEAR, "清空（只清工具里的）", || false, move || model.clear_console()))
        .child(levels_button(model).margin_right(4))
        .child(theme::search_field("console-filter", model.console_filter, "筛选：文字、模块、文件").child(shown_count(rows)).grow(1).min_width(0))
        .child_when(move || dropped() > 0, move || text(move || format!("丢了最早的 {} 条", dropped())).font_size(11.5).color(ink3).margin_left(6).shrink(0).tooltip("应用里最多留 5000 条"))
}

/// 顶上一行的图标按钮：和级别的菜单、找的框一样高，一样的浅灰底；开着时强调色（性能页也用）
pub(super) fn tool_button(name: &'static str, glyph: &'static str, tip: &'static str, on: impl Fn() -> bool + Copy + 'static, click: impl Fn() + 'static) -> Element {
    let hovered = signal(false);
    rect()
        .name(name)
        .focusable(true)
        .accessibility_role(Role::Button)
        .accessibility_name(tip)
        .size(30, 30)
        .shrink(0)
        .radius(8)
        .align(Align::Center)
        .justify(Justify::Center)
        .cursor(aureole::Cursor::Pointer)
        .tooltip(tip)
        .background(move || if on() { theme::mark_soft() } else if hovered.get() { theme::fill_focus() } else { theme::fill() })
        .color(move || if on() { theme::mark() } else if hovered.get() { ink() } else { ink2() })
        .on_hover(move |inside| hovered.set(inside))
        .on_click(click)
        .child(icon(glyph, 16.0))
}

/// 级别的菜单：按钮上写着现在筛成什么样，点开四个能勾的
fn levels_button(model: Model) -> Element {
    let open = signal(false);
    let hovered = signal(false);
    let label = move || {
        let levels = model.console_levels.get();
        match levels {
            [true, true, true, true] => "全部级别".to_owned(),
            [true, true, true, false] => "默认级别".to_owned(),
            [false, false, false, false] => "什么都不看".to_owned(),
            _ => LEVELS.iter().zip(levels).filter(|(_, on)| *on).map(|((_, l), _)| *l).collect::<Vec<_>>().join("、"),
        }
    };
    row()
        .name("console-levels")
        .focusable(true)
        .accessibility_role(Role::Button)
        .accessibility_expanded(move || open.get())
        .accessibility_name("按日志级别筛选")
        .height(30)
        .padding_x(10)
        .gap(4)
        .radius(8)
        .shrink(0)
        .align(Align::Center)
        .font_size(12.5)
        .cursor(aureole::Cursor::Pointer)
        .background(move || if hovered.get() || open.get() { theme::fill_focus() } else { theme::fill() })
        .color(ink)
        .on_hover(move |inside| hovered.set(inside))
        .on_click(move || open.update(|o| *o = !*o))
        .child(text(label).name("console-levels-label").max_lines(1))
        .child(rect().color(ink3).child(icon(theme::icon::DOWN, 12.0)))
        .overlay(move || open.get(), Overlay::new(move || levels_menu(model)).placement(Placement::bottom().start()).offset(4).on_dismiss(move |_| open.set(false)))
}

fn levels_menu(model: Model) -> Element {
    theme::menu_panel("console-level-menu", 180.0).children((0..LEVELS.len()).map(move |i| {
        let (name, label) = LEVELS[i];
        let hovered = signal(false);
        let on = move || model.console_levels.with(|l| l[i]);
        let count = memo(move || model.console.with(|all| all.iter().filter(|e| level_index(e.level) == i).count()));
        let dot = [ConsoleLevel::Error, ConsoleLevel::Warn, ConsoleLevel::Info, ConsoleLevel::Debug][i];
        row()
            .name(name)
            .focusable(true)
            .accessibility_role(Role::MenuItemCheckBox)
            .accessibility_checked(on)
            .accessibility_name(label)
            .height(28)
            .padding_x(8)
            .gap(8)
            .radius(6)
            .align(Align::Center)
            .cursor(aureole::Cursor::Pointer)
            .background(move || if hovered.get() { theme::hover() } else { Color::TRANSPARENT })
            .on_hover(move |inside| hovered.set(inside))
            .on_click(move || model.console_levels.update(|l| l[i] = !l[i]))
            .child(rect().size(14, 14).color(theme::mark).child_when(on, || icon(theme::icon::CHECK, 14.0)))
            .child(rect().size(7, 7).radius(3.5).background(move || level_color(dot)))
            .child(text(label).color(ink).grow(1))
            .child(text(move || count.get().to_string()).font_family(mono()).font_size(11).color(ink3))
    }))
}

/// 左边：`console::watch` 盯着的值，一个一块，变了原地换、亮一下
fn watches(model: Model) -> Element {
    let ids = memo(move || model.watches.with(|w| w.iter().map(|w| w.info.id).collect::<Vec<_>>()));
    column()
        .name("console-watches")
        .width(240)
        .min_height(0)
        .padding_x(10)
        .padding_y(8)
        .gap(2)
        .child(text("盯着的值").font_size(11.5).color(ink3).padding_x(8).padding_bottom(4).shrink(0))
        .child(
            scroll_y(column().gap(2).child_keyed(move || ids.get(), move |ids| {
                if ids.is_empty() {
                    return column().padding_x(8).child(text("代码里用 console::watch(\"名字\", 信号) 盯着一个信号，它的值就在这里原地变").font_size(12).color(ink3));
                }
                column().gap(2).children(ids.into_iter().map(move |id| watch_row(model, id)))
            }))
            .name("console-watches-scroll")
            .grow(1)
            .min_height(0)
            .scrollbar_color(theme::line2),
        )
}

fn watch_row(model: Model, id: u64) -> Element {
    let watch = memo(move || model.watches.with(|all| all.iter().find(|w| w.info.id == id).map(|w| w.info.clone())));
    let value = memo(move || watch.with(|w| w.as_ref().map(|w| w.value.clone()).unwrap_or_default()));
    let flash = signal(false);
    let first = stored_value(true);
    // 变了：这一块亮一下
    Effect::new(move || {
        value.with(|_| ());
        if first.get() {
            first.set(false);
            return;
        }
        flash.set(true);
        aureole::after(std::time::Duration::from_millis(600), move || flash.set(false));
    });
    let location = untracked(|| watch.get().map(|w| w.location));
    let expanded = signal(false);
    let target = move || watch.with(|w| w.as_ref().and_then(|w| w.signal));
    column()
        .name(format!("watch-{id}"))
        .padding_x(8)
        .padding_y(6)
        .gap(2)
        .radius(6)
        .background(move || if flash.get() { theme::mark_soft() } else { Color::TRANSPARENT })
        .transition(Property::Background, Tween::new(std::time::Duration::from_millis(400)).ease_out())
        .child(
            row()
                .gap(6)
                .align(Align::Baseline)
                .font_family(mono())
                .font_size(12.5)
                .child(text(move || watch.with(|w| w.as_ref().map(|w| w.name.clone()).unwrap_or_default())).color(ink).grow(1).min_width(0).max_lines(1))
                .child(theme::link(format!("watch-expand-{id}"), move || if expanded.get() { "收起" } else { "展开" }.to_owned(), move || expanded.update(|v| *v = !*v)).font_size(11.5).shrink(0))
                .child_when(move || target().is_some(), move || {
                    theme::link(format!("watch-signal-{id}"), "信号", move || {
                        if let Some(signal) = target() {
                            model.select(Selection::Signal(signal));
                        }
                    }).font_size(11.5).shrink(0)
                }),
        )
        .child(
            text(move || value.get())
                .name(format!("watch-value-{id}"))
                .font_family(mono())
                .font_size(12.5)
                .max_lines(move || if expanded.get() { 0 } else { 2 })
                .min_width(0)
                .color(theme::code_number),
        )
        .child(
            row()
                .gap(8)
                .align(Align::Center)
                .font_size(11.5)
                .child(text(move || watch.with(|w| w.as_ref().map(|w| format!("变了 {} 次", w.changes)).unwrap_or_default())).color(ink3))
                .child(rect().grow(1))
                .children(location.map(|l| place_link(model, l))),
        )
}

/// 一行行：新的来了、在最底下时跟着滚；往上翻着时底下写"↓ 新的 N 条"
fn list(model: Model, rows: Memo<Vec<Item>>) -> Element {
    let scroller = ScrollHandle::new();
    let follow = signal(true);
    let missed = signal(0_usize);
    let known = stored_value(0_usize);
    Effect::new(move || {
        let n = rows.with(Vec::len);
        let before = known.get();
        known.set(n);
        if n <= before {
            if n < before {
                missed.set(0);
            }
            return;
        }
        if untracked(|| follow.get()) {
            scroller.jump_to_index(n - 1);
        } else {
            missed.update(|m| *m += n - before);
        }
    });
    // 时间线上点的那一条滚进视口；在列表里点的不滚（点了就跳很难受）
    Effect::new(move || {
        let Some(seq) = model.console_reveal.get() else { return };
        if let Some(i) = untracked(|| rows.with(|r| r.iter().position(|it| it.entry.seq <= seq && it.last.seq >= seq))) {
            scroller.scroll_to_index(i);
        }
        model.console_reveal.set(None);
    });
    let empty = move || rows.with(Vec::is_empty);
    column()
        .min_height(0)
        .child_when(empty, move || {
            let message = move || {
                if model.console.with(|c| c.is_empty()) {
                    "还没打印过：println!、dbg!、tracing、panic、console::log! 都会出现在这里".to_owned()
                } else {
                    "筛掉了全部：换个级别或者文字".to_owned()
                }
            };
            theme::empty(message).name("console-empty").margin(14)
        })
        .child(
            virtual_list(rows, |it: &Item| it.entry.seq, measured(), move |it: Item| line(model, rows, it))
                .name("console-lines")
                .grow(1)
                .min_height(0)
                .padding_bottom(8)
                .scrollbar_color(theme::line2)
                .scroll_handle(scroller)
                .on_scroll(move |_: &ScrollEvent| {
                    let bottom = scroller.offset_y() >= scroller.max_offset()[1] - 30.0;
                    if follow.get_untracked() != bottom {
                        follow.set(bottom);
                    }
                    if bottom && missed.get_untracked() > 0 {
                        missed.set(0);
                    }
                }),
        )
        .child_when(move || missed.get() > 0, move || {
            let hovered = signal(false);
            row()
                .name("console-newer")
                .height(30)
                .shrink(0)
                .justify(Justify::Center)
                .align(Align::Center)
                .font_size(12)
                .cursor(aureole::Cursor::Pointer)
                .background(move || if hovered.get() { theme::fill_focus() } else { theme::fill() })
                .color(ink)
                .on_hover(move |inside| hovered.set(inside))
                .on_click(move || {
                    follow.set(true);
                    missed.set(0);
                    let n = rows.with_untracked(Vec::len);
                    if n > 0 {
                        scroller.jump_to_index(n - 1);
                    }
                })
                .child(text(move || format!("↓ 新的 {} 条", missed.get())))
        })
}

/// 一行。左边永远空出一列，正好放下一个图标：警告、错误的实心图标，或者连着一样的几条的个数（按级别上色）；普通的打印这一列空着，
/// 所以每一行的字都从同一处开始。字一律是正常的颜色（错误是红的、调试是淡的），警告、错误靠图标和淡淡的底色认，底色是一块圆角，
/// 离左右两头 2、离上下的线 4。每一行下面一条淡淡的细线（警告、错误也是），左边从字的位置开始，右边不到边。字能选中；有终端里看不到的东西的行，字前面一个 ▶（排在字里），
/// 点它才展开、收起详情。右边是打印的那一行（蓝色的链接）
fn line(model: Model, rows: Memo<Vec<Item>>, item: Item) -> Element {
    let e = item.entry.clone();
    let seq = e.seq;
    let initial_count = item.count;
    let count = memo(move || rows.with(|r| r.binary_search_by_key(&seq, |it| it.entry.seq).ok().map_or(initial_count, |idx| r[idx].count)));
    let selected = move || model.selection.get() == Selection::Console(seq);
    let level = e.level;
    let tint = move || match level {
        ConsoleLevel::Error => error_ground(),
        ConsoleLevel::Warn => warn_ground(),
        _ => Color::TRANSPARENT,
    };
    let ink_of = move || match level {
        ConsoleLevel::Error => theme::warn(),
        ConsoleLevel::Debug | ConsoleLevel::Trace => ink3(),
        _ => ink(),
    };
    // 左边那一列：连着几条时原地更新计数，不重建整行；否则警告、错误是图标，别的空着
    let slot = row()
        .min_width(GUTTER)
        .height(20)
        .shrink(0)
        .align(Align::Center)
        .justify(Justify::Center)
        .child_keyed(move || count.get() > 1, move |many| {
            if many {
                let ground = move || match level {
                    ConsoleLevel::Error => theme::warn(),
                    ConsoleLevel::Warn => theme::layer(),
                    _ => theme::fill_focus(),
                };
                let number = move || if matches!(level, ConsoleLevel::Error | ConsoleLevel::Warn) { Color::WHITE } else { ink2() };
                let shown = move || {
                    let c = count.get();
                    if c > 999 { "999+".to_owned() } else { c.to_string() }
                };
                row()
                    .height(16)
                    .min_width(16)
                    .padding_x(4)
                    .radius(8)
                    .align(Align::Center)
                    .justify(Justify::Center)
                    .background(ground)
                    .child(text(shown).name(format!("console-count-{seq}")).font_family(mono()).font_size(10).color(number))
            } else {
                match level {
                    ConsoleLevel::Error => level_icon(true),
                    ConsoleLevel::Warn => level_icon(false),
                    _ => rect(),
                }
            }
        });
    let place = e.location.clone().map(|l| place_link(model, l).margin_top(1));
    let detail_key = format!("d{seq}");
    let detail_open = memo(move || model.console_open.with(|o| o.contains(&detail_key)));
    let detail_entry = e.clone();
    // 有终端里看不到的东西（调用栈、当时在处理什么、计时的前几次）才有 ▶，排在字的最前面
    let lead: Option<Lead> = untracked(|| has_details(model, &e)).then(|| {
        let name = format!("console-expand-{seq}");
        Rc::new(move || disclosure(name.clone(), move || detail_open.get(), move || model.toggle_console_detail(seq))) as Lead
    });
    // 警告、错误是一块圆角，离左右两头 2、离上下的线 4；块里少留那么多，字和别的行在同一处
    let tinted = matches!(level, ConsoleLevel::Error | ConsoleLevel::Warn);
    let inset = if tinted { BLOCK_INSET } else { 0.0 };
    let content = row()
        .margin_x(inset)
        .margin_y(if tinted { BLOCK_INSET_Y } else { 0.0 })
        .radius(if tinted { 6.0 } else { 0.0 })
        .padding_x(ROW_PAD_X - inset)
        .padding_y(ROW_PAD_Y - inset)
        .gap(ICON_GAP)
        .align(Align::Start)
        .font_size(12.5)
        .line_height(1.6)
        .color(ink_of)
        .background(move || if selected() { theme::mark_soft() } else { tint() })
        .child(slot)
        .child(column().grow(1).shrink(1).min_width(0).font_family(mono()).child(body(model, &e, format!("{seq}"), lead, ink_of)).child_when(move || detail_open.get(), move || details(model, &detail_entry)))
        .children(place.map(|p| p.margin_left(2)));
    column().name(format!("console-{seq}")).padding_x(6).child(content).child(rect().height(1).shrink(0).margin_left(TEXT_X).background(theme::line))
}

/// 警告那一块的底：淡淡的黄（深色时是不透明的暗黄：半透明的颜色叠在深色上显得重得多）
fn warn_ground() -> Color {
    if aureole::system_appearance().is_dark() { Color::hex(0x2f2a1b) } else { Color::hex(0xfff6d6) }
}

/// 错误那一块的底：淡淡的红
fn error_ground() -> Color {
    if aureole::system_appearance().is_dark() { Color::hex(0x352022) } else { Color::hex(0xfdeeee) }
}

/// 警告、错误的实心图标：橙色三角里一个白的感叹号、红色圆里一个白的叉
fn level_icon(error: bool) -> Element {
    canvas(move |cx| {
        let white = Color::WHITE;
        if error {
            cx.fill_circle(7.0, 7.0, 6.5, theme::warn());
            let stroke = Stroke::new(1.6).round();
            cx.line([4.7, 4.7], [9.3, 9.3], stroke, white);
            cx.line([9.3, 4.7], [4.7, 9.3], stroke, white);
        } else {
            cx.fill_path(&VectorPath::svg("M7 0.8 L13.6 12.8 Q13.9 13.4 13.2 13.4 L0.8 13.4 Q0.1 13.4 0.4 12.8 Z"), theme::layer());
            cx.fill_round_rect(6.25, 4.6, 1.5, 4.8, 0.75, white);
            cx.fill_circle(7.0, 11.2, 0.85, white);
        }
    })
    .size(14, 14)
    .shrink(0)
}

/// 字前面的 ▶：实心的小三角，开着时朝下。排在字里（和字的中线对齐），右边空出一点再接字
fn disclosure(name: String, open: impl Fn() -> bool + Copy + 'static, click: impl Fn() + 'static) -> Element {
    let hovered = signal(false);
    canvas(move |cx| {
        let color = if hovered.get() { ink() } else { ink2() };
        let path = if open() { "M1 3.5 L8 3.5 L4.5 8 Z" } else { "M2 1.5 L6.5 5 L2 8.5 Z" };
        cx.fill_path(&VectorPath::svg(path), color);
    })
    .name(name)
    .size(LEAD_WIDTH, 10.0)
    .shrink(0)
    .inline_align(InlineAlign::Center)
    .cursor(aureole::Cursor::Pointer)
    .on_hover(move |inside| hovered.set(inside))
    .on_click(move |e: &ClickEvent| {
        e.stop_propagation();
        click();
    })
}

/// 点了在编辑器里打开的位置（`main.rs:52`）
fn place_link(model: Model, location: SourceLocation) -> Element {
    let label = location.short();
    theme::link(format!("open-{label}"), label, move || model.open_source(&location)).font_family(mono()).font_size(11.5).color(theme::mark).shrink(0)
}

/// 打印时在处理的事件：时间线上它前面最近的、离得很近的那一个（在主线程上打的）
fn event_of(model: Model, e: &ConsoleEntry) -> Option<devtools::protocol::EventRecord> {
    if e.thread.is_some() {
        return None;
    }
    model.events.with_untracked(|all| all.iter().rev().find(|ev| ev.time <= e.time + 0.001 && e.time - ev.time <= EVENT_NEAR).cloned())
}

// ---- 内容：文字、颜色、链接、值 ----

/// 一条的内容：第一行是字（值收成一行），展开的值一项一行跟在下面。`key` 认展开的值（`第几条` 或者检查器里的 `i第几条`）
fn body(model: Model, e: &ConsoleEntry, key: String, lead: Option<Lead>, color: impl Fn() -> Color + Copy + 'static) -> Element {
    let e = Rc::new(e.clone());
    let prefix = format!("{key}:");
    let open = {
        let prefix = prefix.clone();
        memo(move || {
            let mut keys: Vec<String> = model.console_open.with(|o| o.iter().filter(|k| k.starts_with(&prefix)).cloned().collect());
            keys.sort();
            keys
        })
    };
    column().min_width(0).child_keyed(move || open.get(), move |keys| {
        let open: HashSet<String> = keys.into_iter().collect();
        content(model, &e, &key, &open, lead.as_ref(), color)
    })
}

/// 一段字里的一块
enum Part {
    /// 字和终端颜色
    Text(String, Option<ansi::Look>),
    /// 信号的链接：编号、显示的字
    Signal(u64, String),
    /// 值
    Value(Value),
}

/// 拆开一条的文字：颜色（有转义码时不找值）、链接、值
fn parts(text: &str) -> Vec<Part> {
    if ansi::has_codes(text) {
        return ansi::segments(text).into_iter().map(|(t, look)| Part::Text(t, Some(look))).collect();
    }
    let mut out = Vec::new();
    let mut rest = text;
    loop {
        let (before, link) = match rest.find('\u{E000}') {
            Some(start) => {
                let after = &rest[start + '\u{E000}'.len_utf8()..];
                match (after.find('\u{E001}'), after.find('\u{E002}')) {
                    (Some(label), Some(end)) if label < end => {
                        let id = after[..label].strip_prefix('s').and_then(|n| n.parse::<u64>().ok());
                        let shown = after[label + '\u{E001}'.len_utf8()..end].to_owned();
                        let next = &after[end + '\u{E002}'.len_utf8()..];
                        (&rest[..start], Some((id, shown, next)))
                    }
                    _ => (rest, None),
                }
            }
            None => (rest, None),
        };
        for piece in debug_value::split(before) {
            match piece {
                Piece::Text(t) => out.push(Part::Text(t, None)),
                Piece::Value(v, _) => out.push(Part::Value(v)),
            }
        }
        match link {
            Some((id, shown, next)) => {
                match id {
                    Some(id) => out.push(Part::Signal(id, shown)),
                    None => out.push(Part::Text(shown, None)),
                }
                rest = next;
            }
            None => return out,
        }
    }
}

/// 行里能点的字（值的 ▸、信号的链接）：放进排版里的元素，点了只做它自己的事
fn inline_action(name: String, label: impl Into<String>, click: impl Fn() + 'static) -> Element {
    let hovered = signal(false);
    let label = label.into();
    let toggle = label.starts_with('▸') || label.starts_with('▾');
    text(label)
        .name(name)
        .cursor(aureole::Cursor::Pointer)
        .color(move || if toggle { if hovered.get() { ink() } else { ink3() } } else { theme::mark() })
        .underline(move || hovered.get() && !toggle)
        .on_hover(move |inside| hovered.set(inside))
        .on_click(move |e: &ClickEvent| {
            e.stop_propagation();
            click();
        })
}

fn tone_color(tone: Tone) -> fn() -> Color {
    match tone {
        Tone::Plain => ink,
        Tone::Faint | Tone::Count => ink3,
        Tone::Name => theme::code_name,
        Tone::Number => theme::code_number,
        Tone::Text => theme::code_string,
    }
}

fn paint_color(paint: Paint) -> Color {
    match paint {
        Paint::Rgb(r, g, b) => Color([r, g, b, 255]),
        Paint::Basic(n) => match n % 8 {
            0 => ink(),
            1 => theme::warn(),
            2 => theme::live(),
            3 => theme::layer(),
            4 => theme::mark(),
            5 => theme::code_name(),
            6 => theme::code_number(),
            _ => ink2(),
        },
    }
}

fn add_segments(mut rich: Element, segments: &[Segment]) -> Element {
    for s in segments {
        rich = rich.span(span(s.text.clone()).color(tone_color(s.tone)));
    }
    rich
}

/// 内容：▶、前缀（dbg!、panic、模块、计时、调用栈）、字、值、字段。展开的值一项一行插在中间，值后面的字接在收尾的括号下面
fn content(model: Model, e: &ConsoleEntry, key: &str, open: &HashSet<String>, lead: Option<&Lead>, color: impl Fn() -> Color + Copy + 'static) -> Element {
    if let Some((name, ms)) = &e.stopwatch {
        return row()
            .align(Align::Center)
            .children(lead.map(|l| l()))
            .child(text(format!("⏱ {name}")).color(ink).margin_right(8))
            .child(text(format!("{ms:.1} ms")).color(theme::code_number));
    }
    let fresh = move || rich_text().color(color).min_width(0).selectable(true);
    let mut rich = fresh().name(format!("console-text-{key}"));
    if let Some(lead) = lead {
        rich = rich.inline(lead());
    }
    let mut filled = false;
    let mut blocks: Vec<Element> = Vec::new();
    if e.expression.is_some() || (matches!(e.source, ConsoleSource::Stderr | ConsoleSource::Terminal) && e.location.is_some()) {
        rich = rich.span(span("dbg! ").color(ink3));
        if let Some(expr) = &e.expression {
            rich = rich.span(span(expr.clone()).color(ink)).span(span(" = ").color(ink3));
        }
        filled = true;
    }
    if e.source == ConsoleSource::Panic {
        rich = rich.span(span("panic ").font_weight(700.0));
        filled = true;
    }
    if !e.stack.is_empty() && e.source == ConsoleSource::Console {
        rich = rich.span(span("↳ ").color(ink3));
        filled = true;
    }
    // 值单独一整条（dbg!、{:#?}）时也要能展开：先整个读一次
    let whole = (e.text.contains('\n') || e.expression.is_some()).then(|| debug_value::parse(&e.text)).flatten();
    let pieces = match whole {
        Some(v) => vec![Part::Value(v)],
        None => parts(&e.text),
    };
    let mut index = 0;
    for part in pieces {
        filled = true;
        match part {
            Part::Text(t, look) => {
                let mut s = span(t);
                if let Some(look) = look {
                    match (look.paint, look.dim) {
                        (Some(paint), dim) => {
                            let c = paint_color(paint);
                            s = s.color(if dim { c.with_alpha(0.6) } else { c });
                        }
                        (None, true) => s = s.color(ink3),
                        (None, false) => {}
                    }
                    if look.bold {
                        s = s.font_weight(700.0);
                    }
                    if look.underline {
                        s = s.underline(true);
                    }
                }
                rich = rich.span(s);
            }
            Part::Signal(id, shown) => {
                rich = rich.inline(inline_action(format!("console-signal-{key}-{id}"), format!("信号 {shown}"), move || model.select(Selection::Signal(id))));
            }
            Part::Value(v) => {
                let k = format!("{key}:{index}");
                index += 1;
                if !v.is_open_able() {
                    rich = add_segments(rich, &debug_value::summary(&v, 0));
                    continue;
                }
                let is_open = open.contains(&k);
                let toggle = k.clone();
                rich = rich.inline(inline_action(format!("console-toggle-{k}"), if is_open { "▾ " } else { "▸ " }, move || model.toggle_console_open(&toggle)));
                if is_open {
                    let (opener, _) = v.ends();
                    rich = rich.span(span(opener).color(ink3));
                    blocks.push(std::mem::replace(&mut rich, fresh()));
                    blocks.push(tree(model, &v, &k, open));
                    filled = false;
                } else {
                    rich = add_segments(rich, &debug_value::summary(&v, 0));
                }
            }
        }
    }
    if !e.stack.is_empty() && e.source == ConsoleSource::Console {
        if let Some(function) = &e.function {
            rich = rich.span(span(" 在 ").color(ink3)).span(span(function.clone()).color(theme::code_name)).span(span(" 里").color(ink3));
        }
        rich = rich.span(span(format!("  调用栈 {} 层", e.stack.len())).color(ink3));
        filled = true;
    }
    for (k, v) in &e.fields {
        rich = rich.span(span(format!("  {k}")).color(ink3)).span(span("=").color(ink3)).span(span(v.clone()).color(if v.starts_with('"') { theme::code_string } else { theme::code_number }));
        filled = true;
    }
    if filled || blocks.is_empty() {
        blocks.push(rich);
    }
    column().min_width(0).children(blocks)
}

/// 展开的值：里面一项一行（每一层能再收起来），最后一行是收尾的括号
fn tree(model: Model, v: &Value, key: &str, open: &HashSet<String>) -> Element {
    let (_, close) = v.ends();
    column()
        .min_width(0)
        .children(v.children().into_iter().enumerate().map(|(i, (label, child))| node(model, child, &format!("{key}.{i}"), &label, 1, open)))
        .child(text(close).color(ink3).padding_left(14))
}

fn node(model: Model, v: &Value, key: &str, label: &str, depth: usize, open: &HashSet<String>) -> Element {
    let indent = 14.0 + depth as f32 * 16.0;
    let mut rich = rich_text().min_width(0).shrink(1);
    if !label.is_empty() {
        rich = rich.span(span(label.to_owned()).color(ink)).span(span(": ").color(ink3));
    }
    if !v.is_open_able() {
        let row_line = row().padding_left(indent).child(add_segments(rich, &debug_value::summary(v, 0)));
        return column().min_width(0).child(row_line);
    }
    let is_open = open.contains(key);
    let toggle = key.to_owned();
    let glyph = text(if is_open { "▾" } else { "▸" })
        .width(14)
        .margin_left(-14)
        .shrink(0)
        .color(ink3)
        .cursor(aureole::Cursor::Pointer)
        .on_click(move |e: &ClickEvent| {
            e.stop_propagation();
            model.toggle_console_open(&toggle);
        });
    if !is_open {
        let line = row().padding_left(indent).align(Align::Start).child(glyph).child(add_segments(rich, &debug_value::summary(v, 0)));
        return column().min_width(0).child(line);
    }
    let (opener, close) = v.ends();
    let head = row().padding_left(indent).align(Align::Start).child(glyph).child(rich.span(span(opener).color(ink3)));
    column()
        .min_width(0)
        .child(head)
        .children(v.children().into_iter().enumerate().map(|(i, (label, child))| node(model, child, &format!("{key}.{i}"), &label, depth + 1, open)))
        .child(text(close).color(ink3).padding_left(indent))
}

// ---- 点开一行：下面的详情 ----

/// 这一条点得开：有调用栈、知道当时在处理什么（事件、哪个信号变了、后台线程），或者同名的计时不止一次
fn has_details(model: Model, e: &ConsoleEntry) -> bool {
    !e.stack.is_empty() || !e.cause.is_empty() || e.thread.is_some() || event_of(model, e).is_some() || e.stopwatch.as_ref().is_some_and(|(name, _)| model.console.with_untracked(|c| c.iter().any(|x| x.seq != e.seq && x.stopwatch.as_ref().is_some_and(|(n, _)| n == name))))
}

/// 点开一行时接在它下面，只放终端里看不到的：当时在处理什么（事件、哪个信号变了、后台线程，点了过去）、调用栈、同名计时的前几次
fn details(model: Model, e: &ConsoleEntry) -> Element {
    let seq = e.seq;
    let faint = |t: &str| text(t.to_owned()).color(ink3);
    // 不另起一块：接在那一行下面，和 ▶ 后面的字对齐
    let mut out = column()
        .name(format!("console-detail-{seq}"))
        .margin_top(4)
        .margin_bottom(2)
        .padding_left(LEAD_WIDTH)
        .gap(5)
        .font_size(12)
        .cursor(aureole::Cursor::Default)
        // 点在详情里（点链接、展开调用栈）不收起
        .on_click(|e: &ClickEvent| e.stop_propagation());
    let mut when = row().gap(8).wrap(true).align(Align::Baseline);
    let mut known = false;
    if let Some(event) = event_of(model, e) {
        known = true;
        let event_seq = event.seq;
        when = when.child(faint("在处理")).child(theme::link(format!("console-event-{seq}"), why::event_words(&event), move || model.select(Selection::Event(event_seq))));
    }
    if !e.cause.is_empty() {
        known = true;
        when = when.child(faint("因为"));
        for (i, link) in e.cause.iter().enumerate() {
            if i > 0 {
                when = when.child(faint("→"));
            }
            let (id, name) = (link.id, why::link_name(model, &link.location));
            when = when.child(theme::link(format!("console-cause-{seq}-{i}"), format!("{}{name}", if link.memo { "派生值 " } else { "信号 " }), move || model.select(Selection::Signal(id))));
        }
        when = when.child(faint("变了"));
    }
    if let Some(thread) = &e.thread {
        known = true;
        when = when.child(faint("在后台线程")).child(text(thread.clone()).font_family(mono()).color(ink2));
    }
    if known {
        out = out.child(when);
    }
    if !e.stack.is_empty() {
        out = out.child(stack(model, seq, e.stack.clone()));
    }
    if let Some((name, _)) = &e.stopwatch
        && let Some(history) = stopwatch_history(model, name, seq)
    {
        out = out.child(history);
    }
    out
}

/// 调用栈：应用自己的代码加粗、点了打开；框架和标准库的收着，点了展开
fn stack(model: Model, seq: u64, frames: Vec<StackFrame>) -> Element {
    let shown = signal(false);
    let theirs = frames.iter().filter(|f| !f.app).count();
    let frame_row = move |f: StackFrame| {
        let place = match &f.location {
            Some(l) if f.app => place_link(model, l.clone()),
            Some(l) => text(l.short()).font_size(11.5).color(ink3).shrink(0),
            None => rect(),
        };
        row()
            .gap(10)
            .align(Align::Baseline)
            .child(text(f.function.clone()).max_lines(1).shrink(1).min_width(0).font_weight(if f.app { 650.0 } else { 400.0 }).color(if f.app { ink } else { ink3 }))
            .child(rect().grow(1))
            .child(place)
    };
    let mine: Vec<StackFrame> = frames.iter().filter(|f| f.app).cloned().collect();
    let others: Vec<StackFrame> = frames.into_iter().filter(|f| !f.app).collect();
    column()
        .name(format!("console-stack-{seq}"))
        .gap(2)
        .font_family(mono())
        .font_size(12)
        .children(mine.into_iter().map(frame_row))
        .child(column().gap(2).child_when(move || shown.get(), move || column().gap(2).children(others.clone().into_iter().map(frame_row))))
        .child_when(move || theirs > 0, move || {
            theme::link(format!("console-stack-more-{seq}"), move || if shown.get() { "收起框架和标准库里的".to_owned() } else { format!("框架和标准库里的 {theirs} 层") }, move || shown.update(|s| *s = !*s))
                .font_size(12)
                .color(ink3)
                .margin_top(2)
        })
}

/// 同一个名字的计时前几次用了多久（不止一次时）
fn stopwatch_history(model: Model, name: &str, seq: u64) -> Option<Element> {
    let all: Vec<f64> = model.console.with_untracked(|c| c.iter().filter(|e| e.seq != seq).filter_map(|e| e.stopwatch.as_ref().filter(|(n, _)| n == name).map(|(_, ms)| *ms)).collect());
    if all.is_empty() {
        return None;
    }
    let list: Vec<String> = all.iter().rev().take(12).map(|ms| format!("{ms:.1}")).collect();
    Some(text(format!("前几次（毫秒）：{}", list.join("、"))).color(ink3))
}
