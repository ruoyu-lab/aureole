//! 左栏：结构、信号、控制台或性能（标题栏的页签切换），顶上一个找的框。控制台在 [`super::console`]，性能在 [`super::perf`]。
//!
//! 结构读起来像代码：每行是 `button “添加”`、`each 5 行`，右边是建它的那一行（`:176`）。列表的每一项、基础控件里面
//! 默认折着。鼠标经过一行，应用的窗口里就框出那个元素。最近一秒里一直在重画的元素后面标出来（红的引起整份重建，
//! 绿的只补了几块），在应用里画合成层时合成层后面标"合成层"。信号顶上按种类筛，按创建的文件分组，名字从源码那一行读；
//! 一行一个：种类的字母、名字、类型，右边是值，刚写过的那一行字母那一格闪一下。

use aureole::prelude::*;
use devtools::protocol::{SignalInfo, SignalKind, SourceLocation, flags};

use super::theme::{self, icon, ink, ink2, ink3, mono, pane};
use crate::model::{Left, Model, Selection, TreeRow, display_kind, display_label, has_flag, one_line, short_type};

/// 结构的一行多高
const ROW: f32 = 28.0;
/// 信号列表的一行多高（分组头与信号行等高，便于虚拟列表 O(1) 滚动计算）
const SIGNAL_ROW: f32 = 32.0;
/// 每深一层缩进多少
const INDENT: f32 = 14.0;

/// 页面通用骨架：顶部工具/搜索条固定，下面主体撑满
pub(super) fn page_shell(header: Element, body: Element) -> Element {
    column()
        .grow(1)
        .min_height(0)
        .child(column().shrink(0).padding_x(10).padding_top(10).padding_bottom(6).child(header))
        .child(body.grow(1).min_height(0))
}

/// 整个左栏
pub fn view(model: Model) -> Element {
    column().name("left").min_height(0).child_keyed(move || model.left.get(), move |left| match left {
        Left::Tree => page_shell(
            theme::search_field("tree-filter", model.tree_filter, "找元素：名字、文字、行号")
                .child(text(move || model.nodes.with(|n| n.iter().filter(|n| n.id != 0).count()).to_string()).font_family(mono()).font_size(11).color(ink3).shrink(0))
                .full_width(true),
            tree(model),
        ),
        Left::Signals => page_shell(theme::search_field("signal-filter", model.signal_filter, "找信号：名字、类型、值").full_width(true), signals(model)),
        Left::Console => super::console::page(model),
        Left::Performance => page_shell(super::perf::header(model), super::perf::body(model)),
    })
}

/// 结构
fn tree(model: Model) -> Element {
    let rows = memo(move || model.visible_rows());
    let scroller = ScrollHandle::new();
    // 选中的（选取的、⌘K 找到的、方向键走到的）滚进视口
    Effect::new(move || {
        let Some(node) = model.reveal.get() else { return };
        let index = rows.with(|rows| rows.iter().position(|r| r.node.as_ref().is_some_and(|n| n.id == node)));
        if let Some(index) = index {
            scroller.scroll_to_index(index);
            model.reveal.set(None);
        }
    });
    // 根元素在哪个文件：同一个文件里的只写行号
    let root_file = memo(move || model.nodes.with(|n| n.first().and_then(|n| n.location.as_ref().map(|l| l.file.clone()))));
    column()
        .child_when(move || rows.with(Vec::is_empty), move || {
            theme::empty(move || if model.tree_filter.with(|f| f.trim().is_empty()) { "读取中…".to_owned() } else { "没有对得上的".to_owned() }).margin(14)
        })
        .child(
            virtual_list(rows, |r: &TreeRow| r.key, ROW, move |r: TreeRow| tree_row(model, rows, root_file, r))
                .name("tree")
                .grow(1)
                .min_height(0)
                .padding_top(4)
                .padding_bottom(10)
                .scrollbar_color(theme::line2)
                .scroll_handle(scroller),
        )
}

/// 右边写的代码位置：同一个文件里的写 `:行`，别的写 `文件:行`；框架里的不写
fn place(location: Option<&SourceLocation>, root_file: Option<&str>) -> String {
    match location {
        Some(l) if l.framework => String::new(),
        Some(l) if Some(l.file.as_str()) == root_file => format!(":{}", l.line),
        Some(l) => l.short(),
        None => String::new(),
    }
}

/// 一行：key 不变就是同一行，里面的东西跟着元素变（焦点、悬停这些一直在变，不能每次都重建）
fn tree_row(model: Model, rows: Memo<Vec<TreeRow>>, root_file: Memo<Option<String>>, initial: TreeRow) -> Element {
    let key = initial.key;
    let current = memo(move || rows.with(|rows| rows.iter().find(|r| r.key == key).cloned()));
    let indent = 8.0 + initial.depth as f32 * INDENT;
    if let Some((_, group)) = initial.more {
        // "还有几行"：点了这一组全部显示
        let hovered = signal(false);
        return row()
            .name(format!("more-{key}"))
            .height(ROW)
            .padding_left(indent + 20.0)
            .align(Align::Center)
            .font_size(13)
            .color(ink2)
            .cursor(aureole::Cursor::Pointer)
            .background(move || if hovered.get() { theme::hover() } else { Color::TRANSPARENT })
            .on_hover(move |inside| hovered.set(inside))
            .on_click(move || model.expand_group(group))
            .child(text(move || current.with(|r| format!("还有 {} 行", r.as_ref().and_then(|r| r.more).map_or(0, |m| m.0)))));
    }
    let id = initial.node.as_ref().map_or(0, |n| n.id);
    let selected = move || id != 0 && model.selection.get() == Selection::Element(id);
    let hovered = signal(false);
    let has_children = move || current.with(|r| r.as_ref().is_some_and(|r| r.has_children));
    let collapsed = move || current.with(|r| r.as_ref().is_some_and(|r| r.collapsed));
    let node = move |f: fn(&devtools::protocol::NodeInfo) -> String| move || current.with(|r| r.as_ref().and_then(|r| r.node.as_ref()).map(f).unwrap_or_default());
    let moving = move || current.with(|r| r.as_ref().and_then(|r| r.node.as_ref()).is_some_and(|n| has_flag(n.flags, flags::ANIMATING)));
    let at = move || current.with(|r| root_file.with(|root| place(r.as_ref().and_then(|r| r.node.as_ref()).and_then(|n| n.location.as_ref()), root.as_deref())));
    // 最近一秒里一直在重画：(整份重建, 次数)；画合成层时它为什么成层
    let heat = move || {
        current.with(|r| {
            let [rebuilt, patched] = r.as_ref().and_then(|r| r.node.as_ref()).map_or([0, 0], |n| n.repaints);
            if rebuilt > 0 {
                Some((true, rebuilt))
            } else {
                (patched > 0).then_some((false, patched))
            }
        })
    };
    let layer = move || if model.layers.get() { current.with(|r| r.as_ref().and_then(|r| r.node.as_ref()).and_then(|n| n.layer.clone())) } else { None };
    let fore = move || if selected() { pane() } else { ink() };
    let dim = move || if selected() { pane().with_alpha(0.7) } else { ink2() };
    let faint = move || if selected() { pane().with_alpha(0.7) } else { ink3() };
    row()
        .name(format!("node-{key}"))
        .focusable(true)
        .accessibility_role(Role::TreeItem)
        .accessibility_selected(selected)
        .accessibility_expanded(move || has_children() && !collapsed())
        .accessibility_name(node(display_kind))
        .height(ROW)
        .padding_left(indent)
        .padding_right(12)
        .gap(6)
        .align(Align::Center)
        .font_size(13)
        .cursor(aureole::Cursor::Pointer)
        .background(move || if selected() { ink() } else if hovered.get() { theme::hover() } else { Color::TRANSPARENT })
        .color(fore)
        .on_hover(move |inside| {
            hovered.set(inside);
            if id != 0 {
                model.point_at(if inside { Some(id) } else { None });
            }
        })
        .on_click(move || if id != 0 { model.select(Selection::Element(id)) } else { model.toggle(key) })
        .child(
            rect()
                .name(format!("toggle-{key}"))
                .size(14, 14)
                .shrink(0)
                .align(Align::Center)
                .justify(Justify::Center)
                .color(faint)
                .on_click(move |e: &ClickEvent| {
                    if has_children() {
                        e.stop_propagation();
                        model.toggle(key);
                    }
                })
                .child_keyed(move || (has_children(), collapsed()), |(children, folded)| match (children, folded) {
                    (false, _) => rect(),
                    (true, true) => icon(icon::RIGHT, 12.0),
                    (true, false) => icon(icon::DOWN, 12.0),
                }),
        )
        .child(text(node(display_kind)).max_lines(1).shrink(0).color(move || if id == 0 && !selected() { ink2() } else { fore() }))
        .child_when(moving, || rect().size(6, 6).radius(3).shrink(0).background(theme::mark).tooltip("正在动画"))
        .child(text(node(|n| display_label(n).unwrap_or_default())).max_lines(1).shrink(1).min_width(0).color(dim))
        .child(row().shrink(0).child_keyed(heat, move |heat| match heat {
            Some((true, n)) => text(format!("重建 {n}/秒")).font_family(mono()).font_size(10.5).color(move || if selected() { pane() } else { theme::warn() }).tooltip("最近一秒里它引起了几次整份重建"),
            Some((false, n)) => text(format!("补 {n}/秒")).font_family(mono()).font_size(10.5).color(move || if selected() { pane() } else { theme::live() }).tooltip("最近一秒里它被补了几次（只改了几块图元）"),
            None => rect(),
        }))
        .child(row().shrink(0).child_keyed(layer, move |layer| match layer {
            Some(reason) => text("合成层").font_size(10.5).color(move || if selected() { pane() } else { theme::layer() }).tooltip(format!("合成层：{reason}")),
            None => rect(),
        }))
        .child(rect().grow(1).min_width(4))
        .child(text(at).font_family(mono()).font_size(11).max_lines(1).shrink(0).color(faint))
}

/// 虚拟列表里的信号骨架行：不含动态变化的值/写入次数，仅结构变化时触发列表更新
#[derive(Clone, Debug, PartialEq, Eq)]
enum SignalListRow {
    Header { file: String, count: usize },
    Signal { id: u64, kind: SignalKind, name: String, ty: String },
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum SignalRowKey {
    Header(String),
    Signal(u64),
}

impl SignalListRow {
    fn key(&self) -> SignalRowKey {
        match self {
            SignalListRow::Header { file, .. } => SignalRowKey::Header(file.clone()),
            SignalListRow::Signal { id, .. } => SignalRowKey::Signal(*id),
        }
    }
}

fn signal_display_meta(model: Model, info: &SignalInfo) -> (String, String) {
    let kind = match info.kind {
        SignalKind::Signal => "Signal",
        SignalKind::Memo => "Memo",
        SignalKind::Effect => "Effect",
        SignalKind::Stored => "StoredValue",
    };
    match model.signal_name(info.location.as_ref()) {
        Some(name) => (name, info.type_name.as_deref().map(short_type).unwrap_or_else(|| kind.to_owned())),
        None => (model.signal_title(info), kind.to_owned()),
    }
}

fn flatten_signal_rows(model: Model) -> Vec<SignalListRow> {
    let groups = model.signal_groups();
    let mut rows = Vec::with_capacity(groups.iter().map(|(_, list)| list.len() + 1).sum());
    for (file, list) in groups {
        rows.push(SignalListRow::Header { file, count: list.len() });
        for info in list {
            let (name, ty) = signal_display_meta(model, &info);
            rows.push(SignalListRow::Signal { id: info.id, kind: info.kind, name, ty });
        }
    }
    rows
}

/// 信号：顶上按种类筛，下面接入虚拟列表按文件分组，应用自己的在前面
fn signals(model: Model) -> Element {
    let rows = memo(move || flatten_signal_rows(model));
    let empty = move || rows.with(Vec::is_empty);
    column()
        .min_height(0)
        .child(kind_filter(model))
        .child_when(empty, move || {
            let text = if model.signal_filter.with(|f| f.trim().is_empty()) && model.signal_kind.get().is_none() { "还没有信号（或者还在读）" } else { "没有对得上的" };
            theme::empty(text).margin(14)
        })
        .child(
            virtual_list(rows, SignalListRow::key, SIGNAL_ROW, move |item: SignalListRow| match item {
                SignalListRow::Header { file, .. } => signal_group_header(rows, file),
                SignalListRow::Signal { id, kind, name, ty } => signal_row(model, id, kind, name, ty),
            })
            .name("signals")
            .grow(1)
            .min_height(0)
            .padding_bottom(12)
            .scrollbar_color(theme::line2),
        )
        .child(hidden_note(model))
}

/// 信号列表里的文件分组头：计数随骨架行响应式更新
fn signal_group_header(rows: Memo<Vec<SignalListRow>>, file: String) -> Element {
    let key = file.clone();
    let count = move || {
        rows.with(|all| {
            all.iter()
                .find_map(|r| match r {
                    SignalListRow::Header { file: f, count } if *f == key => Some(*count),
                    _ => None,
                })
                .unwrap_or(0)
                .to_string()
        })
    };
    row()
        .height(SIGNAL_ROW)
        .padding_x(14)
        .padding_top(10)
        .padding_bottom(4)
        .align(Align::Center)
        .font_family(mono())
        .font_size(11.5)
        .color(ink3)
        .child(text(file).grow(1).max_lines(1))
        .child(text(count))
}

/// 按种类筛：全部、信号、派生值、副作用（有存值时多一个），后面是个数；选着的浅灰的底
fn kind_filter(model: Model) -> Element {
    let count = move |kind: Option<SignalKind>| model.signals.with(|all| all.iter().filter(|s| kind.is_none_or(|k| s.kind == k)).count());
    let item = move |name: &'static str, label: &'static str, kind: Option<SignalKind>| {
        let hovered = signal(false);
        let chosen = move || model.signal_kind.get() == kind;
        row()
            .name(name)
            .focusable(true)
            .accessibility_role(Role::Tab)
            .accessibility_selected(chosen)
            .accessibility_name(label)
            .height(24)
            .padding_x(8)
            .gap(5)
            .radius(6)
            .shrink(0)
            .align(Align::Center)
            .font_size(12)
            .cursor(aureole::Cursor::Pointer)
            .background(move || if chosen() { theme::fill() } else if hovered.get() { theme::hover() } else { Color::TRANSPARENT })
            .color(move || if chosen() || hovered.get() { ink() } else { ink3() })
            .on_hover(move |inside| hovered.set(inside))
            .on_click(move || model.signal_kind.set(kind))
            .child(text(label))
            .child(text(move || count(kind).to_string()).font_family(mono()).font_size(11).color(ink3))
    };
    row()
        .name("signal-kinds")
        .shrink(0)
        .padding_x(10)
        .padding_bottom(6)
        .gap(2)
        .child(item("kind-all", "全部", None))
        .child(item("kind-signal", "信号", Some(SignalKind::Signal)))
        .child(item("kind-memo", "派生值", Some(SignalKind::Memo)))
        .child(item("kind-effect", "副作用", Some(SignalKind::Effect)))
        .child_when(move || count(Some(SignalKind::Stored)) > 0, move || item("kind-stored", "存值", Some(SignalKind::Stored)))
}

/// 种类的字母：信号 S、派生值 M、副作用 E、存值 V
pub fn kind_letter(kind: SignalKind) -> &'static str {
    match kind {
        SignalKind::Signal => "S",
        SignalKind::Memo => "M",
        SignalKind::Effect => "E",
        SignalKind::Stored => "V",
    }
}

/// 种类的字母那一格：浅灰的底；`fresh` 时（刚写过）是强调色，之后慢慢褪回去
pub fn kind_glyph(kind: SignalKind, size: f32, background: impl Fn() -> Color + 'static, color: impl Fn() -> Color + 'static) -> Element {
    rect()
        .size(size, size)
        .shrink(0)
        .radius(5)
        .align(Align::Center)
        .justify(Justify::Center)
        .background(background)
        .transition(Property::Background, Tween::new(std::time::Duration::from_millis(700)).ease_out())
        .child(text(kind_letter(kind)).font_family(mono()).font_size(size * 0.58).font_weight(600.0).color(color))
}

/// 一个信号：种类的字母、名字、类型，右边是值（副作用是跑过几次）；
/// 值与写入闪动均通过该信号自己的细粒度槽位更新，不订阅 30Hz `tick` 也不重建整行
fn signal_row(model: Model, id: u64, kind: SignalKind, name: String, ty: String) -> Element {
    let selected = move || model.selection.get() == Selection::Signal(id);
    let hovered = signal(false);
    let slot = model.signal_slot(id);
    let value = move || {
        let format_value = |info: &SignalInfo| match info.kind {
            SignalKind::Effect => format!("跑过 {} 次", info.runs),
            _ => info.value.as_deref().map(|v| one_line(v, 24)).unwrap_or_default(),
        };
        match slot {
            Some(slot) => slot.info.with(format_value),
            None => model.signal(id).as_ref().map(format_value).unwrap_or_default(),
        }
    };
    // 刚写过：仅当该信号自己的写入脉冲推进时亮一下，350ms 后自动熄灭，不订阅全局 30Hz tick
    let fresh = signal(false);
    let flash_gen = stored_value(0_u64);
    if let Some(slot) = slot {
        let first = stored_value(true);
        Effect::new(move || {
            slot.write_pulse.get();
            if first.get() {
                first.set(false);
                return;
            }
            let epoch = flash_gen.get().wrapping_add(1);
            flash_gen.set(epoch);
            fresh.set(true);
            aureole::after(std::time::Duration::from_millis(350), move || {
                if flash_gen.try_get() == Some(epoch) && fresh.try_get().is_some() {
                    fresh.set(false);
                }
            });
        });
    }
    let dim = move || if selected() { pane().with_alpha(0.7) } else { ink3() };
    let glyph = kind_glyph(
        kind,
        18.0,
        move || if fresh.get() { theme::mark() } else if selected() { pane().with_alpha(0.18) } else { theme::fill() },
        move || if fresh.get() { Color::WHITE } else if selected() { pane() } else { ink2() },
    );
    row()
        .name(format!("signal-{id}"))
        .focusable(true)
        .accessibility_role(Role::ListItem)
        .accessibility_selected(selected)
        .accessibility_name(name.clone())
        .height(SIGNAL_ROW)
        .padding_x(14)
        .gap(8)
        .align(Align::Center)
        .font_size(13)
        .cursor(aureole::Cursor::Pointer)
        .background(move || if selected() { ink() } else if hovered.get() { theme::hover() } else { Color::TRANSPARENT })
        .color(move || if selected() { pane() } else { ink() })
        .on_hover(move |inside| hovered.set(inside))
        .on_click(move || model.select(Selection::Signal(id)))
        .child(glyph)
        .child(text(name).max_lines(1).shrink(0))
        .child(text(ty).font_family(mono()).font_size(11.5).max_lines(1).shrink(1).min_width(0).color(dim))
        .child(rect().grow(1).min_width(8))
        .child(text(value).name(format!("signal-value-{id}")).font_family(mono()).font_size(12).max_lines(1).max_width(118).shrink(0).color(move || if selected() { pane().with_alpha(0.7) } else { ink2() }))
}

/// 框架内部的没列出来：几个，点了列出来
fn hidden_note(model: Model) -> Element {
    let hidden = move || {
        let shown = model.signals.with(|s| s.len()) as u32;
        model.signal_total.get().saturating_sub(shown)
    };
    column().shrink(0).child_when(move || hidden() > 0 || model.internals.get(), move || {
        column()
            .padding_x(14)
            .padding_y(10)
            .gap(4)
            .font_size(12)
            .color(ink3)
            .child(
                row()
                    .gap(8)
                    .child(text(move || if model.internals.get() { "框架里的也列出来了".to_owned() } else { format!("框架里的 {} 个没列出", hidden()) }).grow(1))
                    .child(theme::link("toggle-internals", move || if model.internals.get() { "收起".to_owned() } else { "列出来".to_owned() }, move || model.set_internals(!model.internals.get_untracked())).font_size(12)),
            )
            .child_when(move || hidden() > 0 && !model.internals.get(), || text("控件内部、属性绑定的信号；⌘K 也找得到"))
    })
}
