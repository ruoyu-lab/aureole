//! 检查器里的元素：写成代码，没有标题（第一行建它的那一句就是它是什么，右边是在哪一行建的，点了在编辑器里打开）。左边是建它的那一句和设过的属性（链式方法），值能直接改（覆盖层：信号变了也不会盖回去），
//! 每一行右边标出值从哪来；处理器写成 `.on_click(…)`，点行号在编辑器里打开。属性名也能点：换成别的属性，清空是删掉（划掉，能还原）。
//! 元素上能加状态（悬停、按下、焦点、禁用）和那个状态下的值；每个状态的小标题右边"预览"让应用里的元素一直处在这个状态。
//! 能继承的属性被元素自己盖掉时，继承来的那一行留着、划掉。顶上三个页签：样式（按来源分块的代码）、
//! 已计算（大小：四边的外边距、内边距和内容的宽高，双击改；下面是每个属性最后的值）、事件（自己登记了处理器的）。

use aureole::prelude::*;
use devtools::protocol::{CurveInfo, ElementDetail, PropInfo, Source, SourceLocation};

use super::inspector::{activity, scrolled, seconds};
use aureole::{Overlay, Placement};

use super::theme::{self, float_shadow, ink, ink2, ink3, mono};
use super::{color_picker, nested, transition, why};
use super::value_editor::{Target, Write, editor, numeric_type};
use crate::code;
use crate::model::{ElementTab, Invalid, Model, Selection, display_kind};

/// 代码的一行多高
pub(super) const LINE: f32 = 26.0;
/// 页面左右的留白
const PAGE: f32 = 16.0;
/// 顶上页签那一条的高
const TABS: f32 = 30.0;
/// 元素上建它的那一句下面缩进多少
pub(super) const INDENT: f32 = 16.0;

/// 选中的元素
pub fn view(model: Model, id: u64) -> Element {
    let tab = |name: &'static str, label: &'static str, which: ElementTab| {
        theme::tab(name, label, TABS, move || model.element_tab.get() == which, move || model.show_element_tab(which))
    };
    column()
        .name("element-view")
        .min_height(0)
        .child(
            row()
                .name("element-tabs")
                .height(TABS)
                .shrink(0)
                .padding_left(4.0 + theme::TAB.2)
                .align(Align::End)
                // 比标题栏浅一档：两条页签不混在一起
                .background(theme::chrome)
                .child(tab("element-tab-styles", "样式", ElementTab::Styles))
                .child(tab("element-tab-layout", "布局", ElementTab::Layout))
                .child(tab("element-tab-computed", "已计算", ElementTab::Computed))
                .child(tab("element-tab-events", "事件", ElementTab::Events))
                .child(rect().grow(1))
                .child(theme::small_button("watch-layout", move || {
                    match model.layout_watch.get() {
                        Some(n) if n == id => "停止跟踪",
                        Some(_) => "改跟踪此项",
                        None => "跟踪布局",
                    }.to_owned()
                }, move || {
                    model.watch_layout((model.layout_watch.get_untracked() != Some(id)).then_some(id));
                }).margin_right(4).tooltip("记录后续帧的尺寸，点时间线上的帧进行对比")),
        )
        // 页签下面这一块自己滚，页签不跟着走；换页签时从顶上看起
        .child(column().grow(1).min_height(0).child_keyed(move || (model.detail.with(|d| d.as_ref().is_some_and(|d| d.id == id)), model.element_tab.get()), move |(ready, tab)| {
            if !ready {
                return column().padding_x(20).padding_y(16).child(theme::empty(move || if model.node(id).is_some() { "读取中…".to_owned() } else { "这个元素已经不在了".to_owned() }));
            }
            let page = match tab {
                ElementTab::Styles => styles_page(model, id),
                ElementTab::Layout => super::layout::view(model, id),
                ElementTab::Computed => computed_page(model),
                ElementTab::Events => events_section(model, id),
            };
            scrolled(page.name("element-page"))
        }))
}

/// 种类名：结构里那样（基础控件按角色叫）
fn kind_of(model: Model, id: u64) -> String {
    match model.node(id) {
        Some(n) => display_kind(&n),
        None => model.detail.with(|d| d.as_ref().map(|d| d.kind.clone()).unwrap_or_default()),
    }
}

/// 样式：按来源分块的代码
fn styles_page(model: Model, id: u64) -> Element {
    column().padding_x(PAGE).padding_top(6).padding_bottom(12)
        .child_when(move || model.detail.with(|d| d.as_ref().is_some_and(|d| !d.sources.is_empty())), move || super::author::sources(model, id))
        .child(blocks(model, id))
}

/// 按来源分块：元素上自己设的、每个样式对象（后用的在上面，它盖过前面的）、继承自哪个祖先的
fn blocks(model: Model, id: u64) -> Element {
    // 只按结构（哪几个样式对象、各设了哪些值）重建；值改了各行自己跟着变（改着的时候输入框不被重建）
    let styles = memo(move || {
        model.detail.with(|d| {
            d.iter().flat_map(|d| d.styles.iter()).map(|s| (s.location.clone(), s.declarations.iter().map(|x| (x.state.clone(), x.name.clone())).collect::<Vec<_>>())).collect::<Vec<_>>()
        })
    });
    let inherited = memo(move || {
        model.detail.with(|d| {
            let mut groups: Vec<(u64, Vec<String>)> = Vec::new();
            for p in d.iter().flat_map(|d| d.props.iter()).filter(|p| p.has_method) {
                let Some(from) = p.inherited.as_ref().map(|i| i.from) else { continue };
                match groups.iter_mut().find(|(f, _)| *f == from) {
                    Some((_, names)) => names.push(p.name.clone()),
                    None => groups.push((from, vec![p.name.clone()])),
                }
            }
            groups
        })
    });
    column()
        .font_family(mono())
        .font_size(12.8)
        .child_when(move || model.detail.with(|d| d.as_ref().is_some_and(|d| d.inspection.is_some())), move || inspection_block(model))
        .child(own_block(model, id))
        .child(column().child_keyed(move || styles.get(), move |styles| {
            let count = styles.len();
            column().children(styles.into_iter().enumerate().rev().map(move |(i, (location, decls))| column().child(divider()).child(style_block(model, id, i, count, location, decls))))
        }))
        .child(column().child_keyed(move || inherited.get(), move |groups| {
            column().children(groups.into_iter().map(move |(from, names)| {
                let header = row()
                    .gap(6)
                    .child(text("继承自").color(ink3))
                    .child(theme::link(format!("inherited-from-{from}"), model.element_label(from), move || model.select_element(from)).color(ink2));
                column().child(divider()).child(block(format!("block-inherited-{from}"), header, rect(), column().children(names.into_iter().map(move |name| inherited_line(model, name)))))
            }))
        }))
}

// 自定义对象的字段可能跟随动画变化。值更新时保留行和滚动位置。
fn inspection_block(model: Model) -> Element {
    let detail = move || model.detail.get();
    let title = move || detail().as_ref().and_then(|d| d.inspection.as_ref()).map(|i| i.title.clone()).unwrap_or_default();
    let point = move || detail().as_ref().and_then(|d| d.inspection.as_ref()?.point)
        .map(|[x, y]| format!("局部坐标 ({x:.1}, {y:.1})")).unwrap_or_default();
    let bounds = move || detail().as_ref().and_then(|d| d.inspection.as_ref()?.bounds);
    let count = move || detail().as_ref().and_then(|d| d.inspection.as_ref()).map_or(0, |i| i.fields.len());
    let lines = column().gap(4)
        .child_when(move || bounds().is_some(), move || {
            text(move || bounds().map(|[x, y, w, h]| format!("范围 ({x:.1}, {y:.1})  {w:.1} × {h:.1}")).unwrap_or_default())
                .name("inspection-bounds").color(ink2)
        })
        .child_keyed(count, move |n| {
            column().gap(4).children((0..n).map(move |k| {
                let field = move || detail().as_ref().and_then(|d| d.inspection.as_ref()?.fields.get(k)).cloned().unwrap_or_default();
                row().gap(8).align(Align::Baseline)
                    .child(text(move || field().0).color(ink2).max_width(160).min_width(0))
                    .child(text(move || field().1).name(format!("inspection-value-{k}")).grow(1).min_width(0).color(theme::code_number))
            }))
        });
    let heading = text(title).name("inspection-title").min_width(0).max_lines(1).color(ink);
    column().child(block("block-inspection".into(), heading, text(point).name("inspection-point").shrink(0), lines)).child(divider())
}

/// 一组：顶上一行淡色的说明（左边从哪来，右边代码的位置），下面一行行从最左边开始；组和组之间一条细线
fn block(name: String, title: Element, place: Element, lines: Element) -> Element {
    column()
        .name(name)
        .padding_top(8)
        .padding_bottom(6)
        .child(row().height(22).gap(8).align(Align::Center).font_family(theme::mono()).font_size(11.5).color(ink3).child(title).child(rect().grow(1)).child(place))
        .child(lines)
}

/// 组和组之间的线
fn divider() -> Element {
    theme::hline().margin_top(4)
}

/// 代码的位置：点了在编辑器里打开
fn source_place(model: Model, name: String, at: Option<SourceLocation>) -> Element {
    match at {
        Some(at) => {
            let short = at.short();
            theme::link(name, short, move || model.open_source(&at)).font_size(12).color(ink2)
        }
        None => rect(),
    }
}

/// 元素上：建它的那一句、自己设的值、处理器
fn own_block(model: Model, id: u64) -> Element {
    let own = memo(move || model.detail.with(|d| d.as_ref().map(|d| code::own_props(d).map(|p| p.name.clone()).collect::<Vec<_>>()).unwrap_or_default()));
    let handlers = memo(move || model.detail.with(|d| d.as_ref().map(|d| d.handlers.clone()).unwrap_or_default()));
    let location = move || model.detail.with(|d| d.as_ref().and_then(|d| d.location.clone())).or_else(|| model.node(id).and_then(|n| n.location));
    let lines = column()
        .child(head_line(model, id))
        // 建它的那一句下面的缩进一格，像写在它后面的链式调用（只这一块；样式对象、已计算里不缩）
        .child(column().child_keyed(move || own.get(), move |names| column().children(names.into_iter().map(move |name| own_line(model, id, name)))))
        .child(column().child_keyed(move || handlers.get(), move |list| {
            column().children(list.into_iter().map(move |h| {
                let method = format!("on_{}{}", h.event, if h.capture { "_capture" } else { "" });
                let at = h.location.clone();
                let tag: Element = if h.builtin {
                    text("控件自己的").color(ink3)
                } else {
                    let short = at.short();
                    theme::link(format!("handler-{method}"), short, move || model.open_source(&at)).color(ink2)
                };
                code_row(format!("handler-row-{method}"), INDENT, row().child(text(".").color(ink3)).child(text(method).color(ink)).child(text("(…)").color(ink3)), tag)
            }))
        }));
    // 元素上写的过渡（开发工具加的也在这里）
    let own_transitions = memo(move || model.detail.with(|d| d.iter().flat_map(|d| d.transitions.iter()).filter(|t| t.style.is_none()).map(|t| t.name.clone()).collect::<Vec<_>>()));
    let lines = lines.child(column().child_keyed(move || own_transitions.get(), move |names| column().children(names.into_iter().map(move |name| transition_line(model, id, name, None, INDENT)))));
    // 写错了、应用没收的（没有这个属性、新加的值读不懂）：划掉留着，接在后面
    let loose = memo(move || {
        let own = own.get();
        model.invalid.with(|v| v.iter().filter(|i| i.key.node == id && i.key.state.is_none() && !own.contains(&i.key.name)).cloned().collect::<Vec<_>>())
    });
    let states = memo(move || element_states(model, id));
    let lines = lines
        .child(column().child_keyed(move || loose.get(), move |list| column().children(list.into_iter().map(move |bad| loose_line(model, id, bad)))))
        .child(column().child_keyed(move || states.get(), move |list| column().children(list.into_iter().map(move |state| state_section(model, id, state)))))
        .child(add_line(model, id, None));
    let place = row().child_keyed(location, move |at| source_place(model, "element-source".to_owned(), at));
    block("block-element".to_owned(), text("元素上"), place, lines)
}

/// 文字在哪个元素上：文字元素是它自己，按钮、链接、页签是它里面第一个文字元素
fn text_holder(model: Model, id: u64) -> Option<u64> {
    let kind = kind_of(model, id);
    if kind == "text" {
        return Some(id);
    }
    if !matches!(kind.as_str(), "button" | "link" | "tab") {
        return None;
    }
    model.nodes.with(|nodes| {
        let at = nodes.iter().position(|n| n.id == id)?;
        let depth = nodes[at].depth;
        nodes[at + 1..].iter().take_while(|n| n.depth > depth).find(|n| n.kind == "text").map(|n| n.id)
    })
}

/// 建它的那一句：`row()`、`button("添加")`；有文字的，引号里的字点了现场改（按钮的字改的是它里面的文字元素）
fn head_line(model: Model, id: u64) -> Element {
    let summary = move || model.node(id).and_then(|n| n.summary).or_else(|| model.detail.with(|d| d.as_ref().and_then(|d| d.summary.clone())));
    let holder = memo(move || text_holder(model, id).filter(|_| summary().is_some()));
    row().name("head").height(LINE).align(Align::Center).child_keyed(move || (holder.get(), kind_of(model, id)), move |(holder, kind)| {
        let Some(holder) = holder else {
            return row().min_width(0).child(text(move || code::head(&kind_of(model, id), summary().as_deref())).max_lines(1).shrink(1).min_width(0).color(ink));
        };
        let editing = move || model.editing.with(|e| e.as_deref() == Some("文字"));
        let content = row().align(Align::Center).min_width(0).shrink(1).child_keyed(editing, move |on| {
            if on {
                let target = Target {
                    node: holder,
                    prop: "text".to_owned(),
                    write: Write::Element,
                    original: untracked(summary).unwrap_or_default(),
                    choices: Vec::new(),
                    numeric: false,
                    was_edited: model.edited_texts.with_untracked(|e| e.contains(&holder)),
                };
                return editor(model, "text-editor", target);
            }
            let hovered = signal(false);
            text(move || format!("{:?}", crate::model::one_line(&summary().unwrap_or_default(), 40)))
                .name("head-text")
                .max_lines(1)
                .shrink(1)
                .min_width(0)
                .underline(true)
                .cursor(aureole::Cursor::Text)
                .tooltip("点了改文字")
                .color(move || if hovered.get() { theme::mark() } else { theme::code_string() })
                .on_hover(move |inside| hovered.set(inside))
                .on_click(move || {
                    batch(|| {
                        model.draft.set(untracked(summary).unwrap_or_default());
                        model.editing.set(Some("文字".to_owned()));
                    });
                })
        });
        let edited = move || model.edited_texts.with(|e| e.contains(&holder));
        let tag = row().child_keyed(edited, move |on| {
            if !on {
                return rect();
            }
            row().gap(6).font_family(mono()).font_size(12).child(text("改过").color(theme::mark)).child(theme::link("restore-text", "还原", move || model.restore_property(holder, Some("text"))).color(ink2))
        });
        row()
            .grow(1)
            .min_width(0)
            .align(Align::Center)
            .child(text(format!("{kind}(")).color(ink).shrink(0))
            .child(content)
            .child(text(")").color(ink).shrink(0))
            .child(rect().grow(1).min_width(8))
            .child(tag)
    })
}

/// 最后一行"+ 添加属性"：先选属性名（列出能用、还没设的），再写值，和别的值一样现场换。`state` 是 `None` 时加在元素上
/// （旁边还有"+ 添加状态"），不然加在元素的这个状态下
fn add_line(model: Model, id: u64, state: Option<String>) -> Element {
    let names = {
        let state = state.clone();
        memo(move || {
            model.detail.with(|d| {
                let section = state.as_ref().map(|state| model.section_values(id, state)).unwrap_or_default();
                let taken = |p: &PropInfo| match &state {
                    None => p.removed.is_none() && matches!(p.source, Source::Static | Source::Bound | Source::Edited),
                    Some(_) => section.contains(&p.name),
                };
                let mut names: Vec<String> = d.iter().flat_map(|d| d.props.iter()).filter(|p| p.has_method && p.editable && !taken(p)).map(|p| p.name.clone()).collect();
                names.sort();
                names
            })
        })
    };
    // 正在改：选名字（`…添加属性`）或者写这个属性的值（`…添加 名字`）
    let prefix = state.as_ref().map(|s| format!("状态 {s} ")).unwrap_or_default();
    let (pick_key, value_prefix) = (format!("{prefix}添加属性"), format!("{prefix}添加 "));
    let phase = {
        let (pick_key, value_prefix) = (pick_key.clone(), value_prefix.clone());
        move || {
            model.editing.with(|e| match e.as_deref() {
                Some(k) if k == pick_key => Some(None),
                Some(other) => other.strip_prefix(value_prefix.as_str()).map(|name| Some(name.to_owned())),
                None => None,
            })
        }
    };
    // 选了名字（不在列表里的也接着写值，写错了划掉）：接着写值，值是空的
    let pick: std::rc::Rc<dyn Fn(String)> = {
        let value_prefix = value_prefix.clone();
        std::rc::Rc::new(move |name: String| {
            batch(|| {
                model.draft.set(String::new());
                model.editing.set(Some(format!("{value_prefix}{name}")));
            });
        })
    };
    let indent = if state.is_some() { INDENT * 2.0 } else { INDENT };
    let suffix = state.as_ref().map(|s| format!("-{s}")).unwrap_or_default();
    let state_none = state.is_none();
    let adding_transition = move || state_none && model.editing.with(|e| e.as_deref() == Some(ADD_TRANSITION));
    row().name(format!("add-line{suffix}")).height(LINE).padding_left(indent).gap(16).align(Align::Center).font_family(mono()).font_size(12.8).child_keyed(move || (phase(), adding_transition()), move |(phase, adding)| {
        let Some(detail) = model.detail.get_untracked() else { return rect() };
        if adding {
            return add_transition_row(model, detail.id);
        }
        match phase {
            Some(None) => row()
                .align(Align::Center)
                .child(text(".").color(ink3))
                .child(editor(model, "add-name", Target { node: detail.id, prop: String::new(), write: Write::Pick(pick.clone()), original: String::new(), choices: names.get_untracked(), numeric: false, was_edited: false })),
            Some(Some(name)) => {
                let p = detail.props.iter().find(|p| p.name == name && p.has_method && p.editable).cloned();
                let target = Target {
                    node: detail.id,
                    prop: name.clone(),
                    write: state.clone().map_or(Write::Element, Write::OwnState),
                    original: String::new(),
                    choices: p.as_ref().map(|p| p.choices.clone()).unwrap_or_default(),
                    numeric: p.as_ref().is_some_and(|p| numeric_type(&p.value_type)),
                    was_edited: false,
                };
                // 没有这个属性：名字先划掉（值照样能写，写完留着一行划掉的）
                let unknown = p.is_none();
                row()
                    .align(Align::Center)
                    .child(text(".").color(ink3))
                    .child(text(name.clone()).name("add-value-name").strikethrough(unknown).color(move || if unknown { theme::warn() } else { ink() }))
                    .child(text("(").color(ink3))
                    .child(editor(model, "add-value", target))
                    .child(text(")").color(ink3))
            }
            None => {
                let pick_key = pick_key.clone();
                let start = move || {
                    batch(|| {
                        model.draft.set(String::new());
                        model.editing.set(Some(pick_key.clone()));
                    })
                };
                let add = faint_action(format!("add-property{suffix}"), "+ 添加属性", start);
                if state.is_some() { row().child(add) } else { row().gap(16).child(add).child(add_state_button(model, id)).child(add_transition_button(model)) }
            }
        }
    })
}

/// 加过渡时正在改的名目
const ADD_TRANSITION: &str = "添加过渡";

/// "+ 添加过渡"：先选属性（只列能做动画、还没有过渡的），定下就加一条 200ms 的 ease_out，接着打开改曲线的浮层
fn add_transition_button(model: Model) -> Element {
    faint_action("add-transition".to_owned(), "+ 添加过渡", move || {
        batch(|| {
            model.draft.set(String::new());
            model.editing.set(Some(ADD_TRANSITION.to_owned()));
        })
    })
}

/// 加过渡时选属性的那一行：`.transition(Property::` 后面是选名字的输入框
fn add_transition_row(model: Model, id: u64) -> Element {
    let choices: Vec<String> = model.detail.with_untracked(|d| {
        let Some(d) = d.as_ref() else { return Vec::new() };
        let mut names: Vec<String> = d.props.iter().filter(|p| p.has_method && p.animatable && !d.transitions.iter().any(|t| t.name == p.name)).map(|p| p.name.clone()).collect();
        names.sort();
        names
    });
    let pick: std::rc::Rc<dyn Fn(String)> = std::rc::Rc::new(move |name: String| {
        model.set_transition(id, &name, transition::default_curve());
        model.curve_editing.set(Some((id, name)));
    });
    let target = Target { node: id, prop: String::new(), write: Write::Pick(pick), original: String::new(), choices, numeric: false, was_edited: false };
    row().align(Align::Center).child(text(".transition(Property::").color(ink3)).child(editor(model, "add-transition-name", target)).child(text(", …)").color(ink3))
}

/// 淡色的一句能点的话（"+ 添加属性"），指着时深一点
fn faint_action(name: String, label: &'static str, click: impl Fn() + 'static) -> Element {
    let hovered = signal(false);
    text(label).name(name).font_size(12).cursor(aureole::Cursor::Pointer).color(move || if hovered.get() { ink() } else { ink3() }).on_hover(move |inside| hovered.set(inside)).on_click(click)
}

/// "+ 添加状态"：列出还没加的状态，选一个就在元素上加一节，接着选这个状态下的属性
fn add_state_button(model: Model, id: u64) -> Element {
    let open = signal(false);
    faint_action("add-state".to_owned(), "+ 添加状态", move || open.update(|o| *o = !*o))
        .color(move || if open.get() { ink() } else { ink3() })
        .overlay(open, Overlay::new(move || state_menu(model, id, open)).placement(Placement::bottom().start()).offset(6).on_dismiss(move |_| open.set(false)))
}

/// 选状态的菜单：没有边，只有投影
fn state_menu(model: Model, id: u64, open: Signal<bool>) -> Element {
    let present = untracked(|| element_states(model, id));
    let left: Vec<&'static str> = ELEMENT_STATES.into_iter().filter(|s| !present.iter().any(|p| p == s)).collect();
    let note = if left.is_empty() { "四个状态都加了" } else { "元素处在这个状态时用这里的值" };
    column()
        .name("state-menu")
        .min_width(200)
        .padding(4)
        .radius(9)
        .background(theme::float)
        .shadow(float_shadow)
        .font_family(mono())
        .font_size(12.5)
        .color(ink)
        .children(left.into_iter().map(move |state| {
            let hovered = signal(false);
            row()
                .name(format!("pick-state-{state}"))
                .height(26)
                .padding_x(8)
                .gap(16)
                .radius(5)
                .align(Align::Center)
                .cursor(aureole::Cursor::Pointer)
                .background(move || if hovered.get() { theme::hover() } else { Color::TRANSPARENT })
                .on_hover(move |inside| hovered.set(inside))
                .on_click(move || {
                    open.set(false);
                    model.add_element_state(id, state);
                    batch(|| {
                        model.draft.set(String::new());
                        model.editing.set(Some(format!("状态 {state} 添加属性")));
                    });
                })
                .child(text(state_code(state)))
                .child(rect().grow(1))
                .child(text(state_words(state)).font_size(11.5).color(ink3))
        }))
        .child(text(note).font_size(10.5).color(ink3).padding_x(8).padding_top(4).padding_bottom(2))
}

/// 元素能加、能强制的状态（开发工具给元素补得上记状态的那四个），按这个顺序列
const ELEMENT_STATES: [&str; 4] = ["hovered", "pressed", "focused", "disabled"];

/// 元素上的状态：开发工具设了值的，和刚加还没写值的；按 [`ELEMENT_STATES`] 的顺序
fn element_states(model: Model, id: u64) -> Vec<String> {
    let mut states: Vec<String> = ELEMENT_STATES.into_iter().filter(|s| !model.section_values(id, s).is_empty()).map(str::to_owned).collect();
    states.extend(model.element_states.with(|s| s.iter().filter(|(n, _)| *n == id).map(|(_, st)| st.clone()).collect::<Vec<_>>()));
    let mut seen: Vec<String> = Vec::new();
    states.retain(|s| {
        let new = !seen.contains(s);
        seen.push(s.clone());
        new
    });
    states.sort_by_key(|s| ELEMENT_STATES.iter().position(|x| x == s).unwrap_or(ELEMENT_STATES.len()));
    states
}

/// 元素上的一个状态：小标题（右边预览、去掉），下面这个状态下的值，最后"+ 添加属性"
fn state_section(model: Model, id: u64, state: String) -> Element {
    let names = {
        let state = state.clone();
        memo(move || model.section_values(id, &state))
    };
    // 这一节里写错了的（属性名不对、值读不懂，还没有这一行的）
    let loose = {
        let state = state.clone();
        memo(move || {
            let names = names.get();
            model.invalid.with(|v| {
                v.iter().filter(|i| i.key.node == id && i.key.state.as_deref() == Some(state.as_str()) && !names.contains(&i.key.name) && model.is_own_state_value(id, &state, &i.key.name)).cloned().collect::<Vec<_>>()
            })
        })
    };
    let remove = {
        let state = state.clone();
        let hovered = signal(false);
        rect()
            .name(format!("remove-state-{state}"))
            .size(20, 20)
            .radius(5)
            .align(Align::Center)
            .justify(Justify::Center)
            .cursor(aureole::Cursor::Pointer)
            .tooltip("去掉这个状态下加的值")
            .color(move || if hovered.get() { ink() } else { ink3() })
            .background(move || if hovered.get() { theme::strip() } else { Color::TRANSPARENT })
            .on_hover(move |inside| hovered.set(inside))
            .on_click(move || model.remove_element_state(id, &state))
            .child(theme::icon(theme::icon::CLOSE, 12.0))
    };
    let lines = {
        let state = state.clone();
        column().child_keyed(move || names.get(), move |list| {
            let state = state.clone();
            column().children(list.into_iter().map(move |name| state_edit_line(model, id, state.clone(), name)))
        })
    };
    column()
        .name(format!("element-state-{state}"))
        .child(state_head_row(model, format!("element-state-head-{state}"), &state, INDENT, remove))
        .child(lines)
        .child(column().child_keyed(move || loose.get(), move |list| column().children(list.into_iter().map(move |bad| loose_line(model, id, bad)))))
        .child(add_line(model, id, Some(state)))
}

/// 元素在一个状态下的一个值：值点了改，名字点了换（清空是删掉），右边"删掉"
fn state_edit_line(model: Model, id: u64, state: String, name: String) -> Element {
    let value = {
        let (state, name) = (state.clone(), name.clone());
        memo(move || model.detail.with(|d| d.iter().flat_map(|d| d.state_edits.iter()).find(|e| e.state == state && e.name == name).map(|e| e.value.clone())))
    };
    let prop = {
        let name = name.clone();
        memo(move || model.detail.with(|d| d.as_ref().and_then(|d| d.props.iter().find(|p| p.name == name).cloned())))
    };
    let key = format!("状态 {state} {name}");
    let editing = {
        let key = key.clone();
        move || model.editing.with(|e| e.as_deref() == Some(key.as_str()))
    };
    let value_view = {
        let (state, name, key, editing) = (state.clone(), name.clone(), key.clone(), editing.clone());
        move || {
            let editing = editing.clone();
            let value_view = {
                let state = state.clone();
                let name = name.clone();
                let key = key.clone();
                row().align(Align::Center).min_width(0).shrink(1).child_keyed(editing, move |on| {
                    if on {
                        let p = prop.get_untracked();
                        let target = Target {
                            node: id,
                            prop: name.clone(),
                            write: Write::OwnState(state.clone()),
                            original: value.get_untracked().unwrap_or_default(),
                            choices: p.as_ref().map(|p| p.choices.clone()).unwrap_or_default(),
                            numeric: p.as_ref().is_some_and(|p| numeric_type(&p.value_type)),
                            was_edited: true,
                        };
                        return editor(model, "prop-editor", target);
                    }
                    let (key, state, name) = (key.clone(), state.clone(), name.clone());
                    let bad = memo(move || model.invalid_value(id, Some(&state), &name));
                    row().align(Align::Center).min_width(0).child_keyed(move || (value.get(), bad.get()), move |(v, bad)| {
                        let v = v.unwrap_or_default();
                        let key = key.clone();
                        // 写错了的接着改写错的字
                        let shown = bad.as_ref().map(|b| b.value.clone());
                        let start = move || {
                            if let Some(current) = shown.clone().or_else(|| value.get_untracked()) {
                                batch(|| {
                                    model.draft.set(current);
                                    model.editing.set(Some(key.clone()));
                                });
                            }
                        };
                        if let Some(bad) = bad {
                            return bad_value(&bad).on_click(start);
                        }
                        row().align(Align::Center).min_width(0).child(value_text(&v, false).color(theme::mark()).underline(true).cursor(aureole::Cursor::Text).on_click(start))
                    })
                })
            };
            // 色块在值的外面：拖着改颜色时不跟着值重建
            let (state2, name2, key2) = (state.clone(), name.clone(), key.clone());
            let target = move || {
                let p = prop.get_untracked();
                Some(Target {
                    node: id,
                    prop: name2.clone(),
                    write: Write::OwnState(state2.clone()),
                    original: value.get_untracked()?,
                    choices: p.map(|p| p.choices).unwrap_or_default(),
                    numeric: false,
                    was_edited: true,
                })
            };
            let bad = {
                let (state, name) = (state.clone(), name.clone());
                memo(move || model.invalid_value(id, Some(&state), &name))
            };
            let shown = move || if bad.get().is_some() || model.editing.with(|e| e.as_deref() == Some(key2.as_str())) { None } else { value.get() };
            row().align(Align::Center).min_width(0).shrink(1).child(color_picker::swatch(model, key.clone(), shown, target)).child(value_view)
        }
    };
    // 焦点环、几层投影这些：右边的箭头展开，一项一行地改
    let unfold = {
        let (state, name, key) = (state.clone(), name.clone(), key.clone());
        let bad = {
            let (state, name) = (state.clone(), name.clone());
            memo(move || model.invalid_value(id, Some(&state), &name))
        };
        let busy = key.clone();
        let shown = memo(move || if bad.with(Option::is_some) || model.editing.with(|e| e.as_deref() == Some(busy.as_str())) { None } else { value.get() });
        let target: std::rc::Rc<dyn Fn() -> Option<Target>> = {
            let name = name.clone();
            std::rc::Rc::new(move || {
                let p = prop.get_untracked();
                Some(Target { node: id, prop: name.clone(), write: Write::OwnState(state.clone()), original: value.get_untracked()?, choices: p.map(|p| p.choices).unwrap_or_default(), numeric: false, was_edited: true })
            })
        };
        let value_type = untracked(|| prop.with(|p| p.as_ref().map(|p| p.value_type.clone()))).unwrap_or_default();
        nested::Line { node: id, line: key, prop: name, value_type, value: shown, target, indent: INDENT * 2.0 }
    };
    let open = nested::open(model, &unfold);
    let rename: std::rc::Rc<dyn Fn(String)> = {
        let (state, from) = (state.clone(), name.clone());
        std::rc::Rc::new(move |to: String| {
            let current = value.get_untracked().unwrap_or_default();
            model.restore_style_property(id, &from, &state);
            if !to.is_empty() {
                model.set_own_state_value(id, &to, &state, &current);
                // 换成了有的属性：接着改值（全选着，回车留着原来的值）
                if known_name(model, &to) {
                    batch(|| {
                        model.draft.set(current);
                        model.editing.set(Some(format!("状态 {state} {to}")));
                    });
                }
            }
        })
    };
    let taken: Vec<String> = untracked(|| model.detail.with(|d| d.iter().flat_map(|d| d.state_edits.iter()).filter(|e| e.state == state && e.name != name).map(|e| e.name.clone()).collect()));
    let choices = move || {
        let mut names: Vec<String> = model.detail.with_untracked(|d| d.iter().flat_map(|d| d.props.iter()).filter(|p| p.has_method && p.editable && !taken.contains(&p.name)).map(|p| p.name.clone()).collect());
        names.sort();
        names
    };
    let code = row()
        .align(Align::Center)
        .min_width(0)
        .child(text(".").color(ink3))
        .child(name_view(model, id, format!("状态名字 {state} {name}"), name.clone(), false, || false, choices, rename))
        .child(text("(").color(ink3))
        .child(nested::value_or_head(&unfold, open, value_view));
    let tag = {
        let (state, name) = (state.clone(), name.clone());
        let bad = {
            let (state, name) = (state.clone(), name.clone());
            memo(move || model.invalid_value(id, Some(&state), &name))
        };
        row().align(Align::Center).child_keyed(move || bad.get(), move |bad| {
            let (state, name) = (state.clone(), name.clone());
            match bad {
                Some(bad) => bad_tag(format!("restore-{name}"), &bad, "撤掉", move || model.drop_invalid(id, Some(&state), &name)),
                None => theme::link(format!("remove-state-value-{state}-{name}"), "删掉", move || model.restore_style_property(id, &name, &state)).color(ink2),
            }
        })
    };
    let tag = row().align(Align::Center).child(tag).child(nested::chevron(model, &unfold, open));
    let line = layout_hover(model, &name, code_row(format!("state-edit-{state}-{name}"), INDENT * 2.0, code, tag));
    column().child(line).child(nested::body(model, unfold, open))
}

/// 属性名：点了变成输入框，从 `choices` 里换一个（清空回车是删掉），交给 `rename`；`removed` 时划掉、不能点；
/// `wrong`（没有这个属性）时划掉、警示色，能点了改
fn name_view(
    model: Model,
    _id: u64,
    key: String,
    name: String,
    wrong: bool,
    removed: impl Fn() -> bool + Copy + 'static,
    choices: impl Fn() -> Vec<String> + 'static,
    rename: std::rc::Rc<dyn Fn(String)>,
) -> Element {
    let editing = {
        let key = key.clone();
        move || model.editing.with(|e| e.as_deref() == Some(key.as_str()))
    };
    let choices = std::rc::Rc::new(choices);
    row().align(Align::Center).shrink(0).child_keyed(editing, move |on| {
        if on {
            let target = Target { node: _id, prop: name.clone(), write: Write::Rename(rename.clone()), original: name.clone(), choices: choices(), numeric: false, was_edited: false };
            return editor(model, "name-editor", target);
        }
        let hovered = signal(false);
        let (key, current) = (key.clone(), name.clone());
        text(name.clone())
            .name(format!("name-{name}"))
            .shrink(0)
            .radius(3)
            .tooltip("点了换成别的属性；清空回车是删掉")
            .strikethrough(move || wrong || removed())
            .cursor(move || if removed() { aureole::Cursor::Default } else { aureole::Cursor::Text })
            .color(move || if removed() { ink3() } else if hovered.get() { theme::mark() } else if wrong { theme::warn() } else { ink() })
            .background(move || if hovered.get() && !removed() { theme::mark_soft() } else { Color::TRANSPARENT })
            .on_hover(move |inside| hovered.set(inside))
            .on_click(move || {
                if !removed() {
                    batch(|| {
                        model.draft.set(current.clone());
                        model.editing.set(Some(key.clone()));
                    });
                }
            })
    })
}

/// 状态的小标题：`.hovered(|s| …)  悬停时`，右边"预览"（强制这个状态）和 `extra`
fn state_head_row(model: Model, name: String, state: &str, indent: f32, extra: Element) -> Element {
    let code = row().gap(8).align(Align::Center).child(text(state_code(state)).color(ink2)).child(text(state_words(state)).font_size(11.5).color(ink3));
    let tag = row().gap(4).align(Align::Center).child(preview_toggle(model, state)).child(extra);
    code_row(name, indent, code, tag)
}

/// "预览"：在应用里强制这个状态，看它在这个状态下的样子（元素没记这个状态时应用现补上）。
/// 和别的状态一起的（`checked+hovered`）强制不了，不显示
fn preview_toggle(model: Model, state: &str) -> Element {
    let Some(state) = ELEMENT_STATES.into_iter().find(|s| *s == state) else { return rect() };
    let forced = move || model.detail.with(|d| d.as_ref().is_some_and(|d| d.states.iter().any(|s| s.name == state && s.forced)));
    let hovered = signal(false);
    row()
        .name(format!("preview-{state}"))
        .focusable(true)
        .accessibility_role(Role::Switch)
        .accessibility_checked(forced)
        .accessibility_name(format!("预览 {state}"))
        .height(20)
        .padding_left(6)
        .padding_right(8)
        .gap(4)
        .radius(10)
        .align(Align::Center)
        .font_size(11.5)
        .cursor(aureole::Cursor::Pointer)
        .tooltip("在应用里一直处在这个状态，改的值马上看得到")
        .background(move || if forced() { theme::mark_soft() } else if hovered.get() { theme::strip() } else { Color::TRANSPARENT })
        .color(move || if forced() { theme::mark() } else if hovered.get() { ink() } else { ink3() })
        .on_hover(move |inside| hovered.set(inside))
        .on_click(move || model.toggle_state(state))
        .child(theme::icon(theme::icon::EYE, 13.0))
        .child(text(move || if forced() { "预览中" } else { "预览" }))
}

/// 元素上的一个属性：值点了改，名字点了换成别的属性（清空回车是删掉）。删掉的划掉，右边能还原；
/// 开发工具加的写"加的"，换了名字的写"从 height 改来"
fn own_line(model: Model, id: u64, name: String) -> Element {
    let prop = {
        let name = name.clone();
        memo(move || model.detail.with(|d| d.as_ref().and_then(|d| d.props.iter().find(|p| p.name == name).cloned())))
    };
    let removed = move || prop.with(|p| p.as_ref().is_some_and(|p| p.removed.is_some()));
    let renamed_from = {
        let name = name.clone();
        move || model.renamed.with(|r| r.iter().find(|(n, _, t)| *n == id && *t == name).map(|(_, f, _)| f.clone()))
    };
    let rename: std::rc::Rc<dyn Fn(String)> = {
        let from = name.clone();
        std::rc::Rc::new(move |to: String| {
            let current = prop.with_untracked(|p| p.as_ref().map(|p| p.value.clone())).unwrap_or_default();
            model.rename_property(id, &from, &to);
            // 换成了有的属性：接着改值（全选着，回车留着原来的值）
            if known_name(model, &to) {
                batch(|| {
                    model.draft.set(current);
                    model.editing.set(Some(to.clone()));
                });
            }
        })
    };
    let choices = {
        let current = name.clone();
        move || {
            let mut names: Vec<String> = model.detail.with_untracked(|d| {
                d.iter()
                    .flat_map(|d| d.props.iter())
                    .filter(|p| p.has_method && p.editable && (p.name == current || p.removed.is_some() || !matches!(p.source, Source::Static | Source::Bound | Source::Edited)))
                    .map(|p| p.name.clone())
                    .collect()
            });
            names.sort();
            names
        }
    };
    let value_view = {
        let name = name.clone();
        move || {
            let name = name.clone();
            column().child_keyed(removed, move |gone| {
                if gone {
                    let old = prop.with_untracked(|p| p.as_ref().and_then(|p| p.removed.clone()).unwrap_or_default());
                    let shown = old.clone();
                    return row().align(Align::Center).min_width(0).child(color_picker::swatch(model, format!("删掉前 {}", untracked(|| prop.with(|p| p.as_ref().map(|p| p.name.clone()))).unwrap_or_default()), move || Some(shown.clone()), || None)).child(value_text(&old, true));
                }
                editable_value(model, prop, name.clone())
            })
        }
    };
    let bad = {
        let name = name.clone();
        memo(move || model.invalid_value(id, None, &name))
    };
    // 焦点环、几层投影这些：右边的箭头展开，一项一行地改
    let unfold = {
        let editing = name.clone();
        let value = memo(move || {
            let busy = bad.with(Option::is_some) || removed() || model.editing.with(|e| e.as_deref() == Some(editing.as_str()));
            if busy { None } else { prop.with(|p| p.as_ref().map(|p| p.value.clone())) }
        });
        let target: std::rc::Rc<dyn Fn() -> Option<Target>> = std::rc::Rc::new(move || {
            let p = prop.get_untracked()?;
            p.editable.then(|| Target { node: id, prop: p.name.clone(), write: Write::Element, original: p.value.clone(), choices: p.choices.clone(), numeric: false, was_edited: p.source == Source::Edited })
        });
        let value_type = untracked(|| prop.with(|p| p.as_ref().map(|p| p.value_type.clone()))).unwrap_or_default();
        nested::Line { node: id, line: format!("元素 {name}"), prop: name.clone(), value_type, value, target, indent: INDENT }
    };
    let open = nested::open(model, &unfold);
    let tag = {
        let name = name.clone();
        row().align(Align::Center).child_keyed(move || (prop.with(|p| p.as_ref().map(|p| (p.source, p.in_code, p.removed.is_some()))), renamed_from(), bad.get()), move |(what, from, bad)| {
            let name = name.clone();
            let link = format!("restore-{name}");
            if let Some(bad) = bad {
                return bad_tag(link, &bad, "撤掉", move || model.drop_invalid(id, None, &name));
            }
            match (what, from) {
                (Some((_, _, true)), _) => edit_tag("删掉了".to_owned(), "还原", link, false, move || model.restore_removed(id, &name)),
                (Some((Source::Edited, ..)), Some(from)) => edit_tag(format!("从 {from} 改来"), "还原", link, true, move || model.undo_rename(id, &name)),
                (Some((Source::Edited, false, _)), None) => edit_tag("加的".to_owned(), "删掉", link, true, move || model.restore_property(id, Some(&name))),
                (Some((Source::Edited, true, _)), None) => edit_tag("改过".to_owned(), "还原", link, true, move || model.restore_property(id, Some(&name))),
                (Some((source, ..)), _) => text(source_label(source)).color(ink3),
                (None, _) => rect(),
            }
        })
    };
    let code = row()
        .align(Align::Center)
        .min_width(0)
        .child(text(".").color(ink3))
        .child(name_view(model, id, format!("名字 {name}"), name.clone(), false, removed, choices, rename))
        .child(text("(").color(ink3))
        .child(nested::value_or_head(&unfold, open, value_view))
        .child(transition_mark(model, name.clone()));
    let lit = name.clone();
    let tag = row().align(Align::Center).child(tag).child(why::link(model, name.clone())).child(nested::chevron(model, &unfold, open));
    let line = layout_hover(model, &name, code_row_lit(format!("prop-{name}"), INDENT, code, tag, move || model.lit_prop.with(|l| l.as_deref() == Some(lit.as_str()))));
    column().child(line).child(nested::body(model, unfold, open)).child(why::view(model, name))
}

/// 改过的值右边：说明（`marked` 时是强调色）和一个链接
fn edit_tag(note: String, action: &'static str, name: String, marked: bool, click: impl Fn() + 'static) -> Element {
    row().gap(6).child(text(note).color(move || if marked { theme::mark() } else { ink3() })).child(theme::link(name, action, click).color(ink2))
}

/// 继承来的一个值：写的是祖先给的值，在这里不能改（不然看着像在改祖先）：右边"在元素上改"是在元素上加这个属性盖掉它，
/// 要改祖先的点块头的名字过去。被元素上的值、元素此刻状态下的值、样式对象的值盖掉时划掉，右边说被谁盖掉了
fn inherited_line(model: Model, name: String) -> Element {
    let prop = {
        let name = name.clone();
        memo(move || model.detail.with(|d| d.as_ref().and_then(|d| d.props.iter().find(|p| p.name == name).cloned())))
    };
    let shown = move || {
        prop.with(|p| {
            let p = p.as_ref()?;
            let inherited = p.inherited.as_ref()?.value.clone();
            let by = match p.source {
                Source::Inherited | Source::Default => None,
                // 删掉了元素上的：回到继承的值就没被盖掉，不然是样式对象的
                _ if p.removed.is_some() => (p.value != inherited).then(|| "被样式盖掉了".to_owned()),
                // 元素在此刻的状态下有开发工具加的值（悬停时……）：被它盖掉
                Source::Style => Some(match active_state_value(model, &p.name) {
                    Some(state) => format!("被{}的值盖掉了", state_words(&state)),
                    None => "被样式盖掉了".to_owned(),
                }),
                _ => Some("被元素上的盖掉了".to_owned()),
            };
            Some((inherited, by))
        })
    };
    column().child_keyed(shown, move |shown| {
        let Some((value, by)) = shown else { return column() };
        let struck = by.is_some();
        let code = row()
            .align(Align::Center)
            .min_width(0)
            .child(text(".").color(ink3))
            .child(text(name.clone()).color(move || if struck { ink3() } else { ink() }).strikethrough(struck).shrink(0))
            .child(text("(").color(ink3))
            .child({
                let shown = value.clone();
                color_picker::swatch(model, format!("继承 {value}"), move || Some(shown.clone()), || None)
            })
            .child(value_text(&value, struck).name(format!("inherited-value-{name}")))
            .child(text(")").color(ink3));
        let tag = match by {
            Some(by) => text(by).name(format!("inherited-by-{name}")).color(ink3),
            None => {
                // 在元素上加这个属性（值先写着继承来的，全选着），盖掉继承的
                let (name, value) = (name.clone(), value.clone());
                faint_action(format!("override-{name}"), "在元素上改", move || {
                    batch(|| {
                        model.draft.set(value.clone());
                        model.editing.set(Some(format!("添加 {name}")));
                    });
                })
            }
        };
        column().child(code_row(format!("inherited-{name}"), 0.0, code, tag))
    })
}

/// 元素此刻的状态下开发工具加了这个属性的值：是哪个状态（悬停着、强制悬停着时的 `hovered`）
fn active_state_value(model: Model, name: &str) -> Option<String> {
    model.detail.with(|d| {
        let d = d.as_ref()?;
        let on = |state: &str| d.states.iter().any(|s| s.name == state && (s.active || s.forced));
        d.state_edits.iter().find(|e| e.name == name && e.state.split('+').all(on)).map(|e| e.state.clone())
    })
}

/// 一个样式对象：设的值，平时的在前；各状态下的在小标题下面（写成代码里的样子 `.hovered(|s| …)`）；被盖掉的划掉
fn style_block(model: Model, id: u64, index: usize, count: usize, location: Option<SourceLocation>, decls: Vec<(String, String)>) -> Element {
    let framework = location.as_ref().is_some_and(|l| l.framework);
    let title = if framework { "控件默认的样子".to_owned() } else if count > 1 { format!("样式 {}", index + 1) } else { "样式".to_owned() };
    // 它写的过渡：接在平时的值后面、各状态的前面
    let names = memo(move || model.detail.with(|d| d.as_ref().and_then(|d| d.styles.get(index)).map(|s| s.transitions.iter().map(|t| t.name.clone()).collect::<Vec<_>>()).unwrap_or_default()));
    let transitions = move || column().child_keyed(move || names.get(), move |names| column().children(names.into_iter().map(move |name| transition_line(model, id, name, Some(index), 0.0))));
    let mut lines = column();
    let mut current = String::new();
    let mut listed = false;
    for (state, name) in decls {
        if state != current {
            if !listed {
                lines = lines.child(transitions());
                listed = true;
            }
            current = state.clone();
            lines = lines.child(state_head_row(model, format!("state-head-{index}-{state}"), &state, 0.0, rect()));
        }
        let indent = if state.is_empty() { 0.0 } else { INDENT };
        lines = lines.child(declaration_line(model, index, state, name, indent));
    }
    if !listed {
        lines = lines.child(transitions());
    }
    let place = source_place(model, format!("style-source-{index}"), location);
    block(format!("block-style-{index}"), text(title).color(ink2), place, lines)
}

/// 状态写成代码：`hovered` → `.hovered(|s| …)`，`checked+hovered` → `.checked(|s| s.hovered(|s| …))`
fn state_code(state: &str) -> String {
    let parts: Vec<&str> = state.split('+').collect();
    let mut code = String::from("…");
    for (i, part) in parts.iter().enumerate().rev() {
        code = format!("{}{part}(|s| {code})", if i == 0 { "." } else { "s." });
    }
    code
}

/// 状态写成中文：`checked+hovered` → `勾选并且悬停时`
pub(super) fn state_words(state: &str) -> String {
    let words: Vec<&str> = state.split('+').map(state_word).collect();
    format!("{}时", words.join("并且"))
}

/// 一个状态的中文名
fn state_word(state: &str) -> &str {
    match state {
        "hovered" => "悬停",
        "focused" => "焦点",
        "pressed" => "按下",
        "selected" => "选中",
        "checked" => "勾选",
        "open" => "展开",
        "disabled" => "禁用",
        other => other,
    }
}

/// 样式对象里的一个值：点了改（只改这个元素在这个状态下的，别的状态、用这个样式对象的别的元素不变）；
/// 被盖掉的划掉、淡色，右边说被盖了，不能改
fn declaration_line(model: Model, index: usize, state: String, name: String, indent: f32) -> Element {
    let decl = {
        let (state, name) = (state.clone(), name.clone());
        memo(move || model.detail.with(|d| d.as_ref().and_then(|d| d.styles.get(index)).and_then(|s| s.declarations.iter().find(|x| x.state == state && x.name == name).cloned())))
    };
    let prop = {
        let name = name.clone();
        memo(move || model.detail.with(|d| d.as_ref().and_then(|d| d.props.iter().find(|p| p.name == name).cloned())))
    };
    // 元素上的状态那一节里给这个状态加了同一个属性：这一行被元素上的盖掉了
    let owned = {
        let (state, name) = (state.clone(), name.clone());
        memo(move || {
            !state.is_empty()
                && model.detail.with(|d| d.as_ref().is_some_and(|d| d.state_edits.iter().any(|e| e.state == state && e.name == name) && model.is_own_state_value(d.id, &state, &name)))
        })
    };
    let bad = {
        let (state, name) = (state.clone(), name.clone());
        memo(move || model.detail.with(|d| d.as_ref().map(|d| d.id)).and_then(|node| model.invalid_value(node, Some(&state), &name)).filter(|_| !owned.get()))
    };
    let struck = move || owned.get() || decl.with(|d| d.as_ref().is_some_and(|d| d.overridden));
    let edited = move || !owned.get() && decl.with(|d| d.as_ref().is_some_and(|d| d.edited.is_some()));
    let editable = move || !struck() && prop.with(|p| p.as_ref().is_some_and(|p| p.editable));
    let shown = move || decl.with(|d| d.as_ref().and_then(|d| if owned.get() { d.value.clone() } else { d.edited.clone().or_else(|| d.value.clone()) }));
    let key = format!("样式 {index} {state} {name}");
    let editing = {
        let key = key.clone();
        memo(move || model.editing.with(|e| e.as_deref() == Some(key.as_str())))
    };
    let start = {
        let key = key.clone();
        move || {
            if editable() && !editing.get_untracked() {
                // 写错了的接着改写错的字
                let draft = bad.get_untracked().map(|b| b.value).or_else(|| untracked(shown)).unwrap_or_default();
                batch(|| {
                    model.draft.set(draft);
                    model.editing.set(Some(key.clone()));
                });
            }
        }
    };
    let value_view = {
        let (state, name, key, start) = (state.clone(), name.clone(), key.clone(), start.clone());
        move || {
            let start = start.clone();
            let value_view = {
                let (state, name) = (state.clone(), name.clone());
                let value_name = format!("decl-value-{index}-{state}-{name}");
                row().align(Align::Center).min_width(0).shrink(1).child_keyed(move || editing.get(), move |on| {
                    if on && let (Some(d), p) = (model.detail.get_untracked(), prop.get_untracked()) {
                        let target = Target {
                            node: d.id,
                            prop: name.clone(),
                            write: Write::Style(state.clone()),
                            original: untracked(shown).unwrap_or_default(),
                            choices: p.as_ref().map(|p| p.choices.clone()).unwrap_or_default(),
                            numeric: p.as_ref().is_some_and(|p| numeric_type(&p.value_type)),
                            was_edited: untracked(edited),
                        };
                        return editor(model, "prop-editor", target);
                    }
                    let (start, value_name) = (start.clone(), value_name.clone());
                    row().align(Align::Center).min_width(0).child_keyed(move || (shown(), struck(), editable(), edited(), bad.get()), move |(value, struck, editable, edited, bad)| {
                        let (start, value_name) = (start.clone(), value_name.clone());
                        if let Some(bad) = bad {
                            return bad_value(&bad).name(value_name).on_click(start);
                        }
                        let view = match value.as_deref() {
                            Some(v) => {
                                let color = if struck { ink3() } else if edited { theme::mark() } else { token_color(v) };
                                value_text(v, struck).color(color)
                            }
                            None => text("move || …").color(ink3).strikethrough(struck),
                        };
                        row()
                            .align(Align::Center)
                            .min_width(0)
                            .child(view.name(value_name).underline(editable).cursor(if editable { aureole::Cursor::Text } else { aureole::Cursor::Default }).on_click(start))
                    })
                })
            };
            // 色块在值的外面：拖着改颜色时不跟着值重建（弹出来的选择器一直开着）
            let name2 = name.clone();
            let state2 = state.clone();
            let target = move || {
                let (d, p) = (model.detail.get_untracked()?, prop.get_untracked()?);
                (editable() && !editing.get_untracked()).then(|| Target {
                    node: d.id,
                    prop: name2.clone(),
                    write: Write::Style(state2.clone()),
                    original: untracked(shown).unwrap_or_default(),
                    choices: p.choices.clone(),
                    numeric: false,
                    was_edited: untracked(edited),
                })
            };
            let value = move || if bad.get().is_some() || editing.get() { None } else { shown() };
            row().align(Align::Center).min_width(0).shrink(1).child(color_picker::swatch(model, key.clone(), value, target)).child(value_view)
        }
    };
    // 焦点环、几层投影这些：右边的箭头展开，一项一行地改
    let unfold = {
        let value = memo(move || if bad.with(Option::is_some) || editing.get() { None } else { shown() });
        let target: std::rc::Rc<dyn Fn() -> Option<Target>> = {
            let (state, name) = (state.clone(), name.clone());
            std::rc::Rc::new(move || {
                let (d, p) = (model.detail.get_untracked()?, prop.get_untracked()?);
                untracked(editable).then(|| Target { node: d.id, prop: name.clone(), write: Write::Style(state.clone()), original: untracked(shown).unwrap_or_default(), choices: p.choices.clone(), numeric: false, was_edited: untracked(edited) })
            })
        };
        let value_type = untracked(|| prop.with(|p| p.as_ref().map(|p| p.value_type.clone()))).unwrap_or_default();
        let node = untracked(|| model.detail.with(|d| d.as_ref().map(|d| d.id))).unwrap_or_default();
        nested::Line { node, line: key.clone(), prop: name.clone(), value_type, value, target, indent }
    };
    let open = nested::open(model, &unfold);
    let code = row()
        .align(Align::Center)
        .min_width(0)
        .child(text(".").color(ink3))
        .child(text(name.clone()).color(move || if struck() { ink3() } else { ink() }).strikethrough(struck).shrink(0))
        .child(text("(").color(ink3))
        .child(nested::value_or_head(&unfold, open, value_view));
    let tag = {
        let (state, name) = (state.clone(), name.clone());
        row().align(Align::Center).child_keyed(move || (struck(), edited(), decl.with(|d| d.as_ref().is_some_and(|d| d.value.is_none())), owned.get(), bad.get()), move |(struck, edited, bound, owned, bad)| {
            let (state, name) = (state.clone(), name.clone());
            if let Some(bad) = bad {
                return bad_tag(format!("restore-style-{state}-{name}"), &bad, "撤掉", move || model.drop_invalid(bad.key.node, Some(&state), &name));
            }
            if owned {
                return text("被元素上的盖掉了").color(ink3);
            }
            if edited {
                row().gap(6).child(text("改过").color(theme::mark)).child(theme::link(format!("restore-style-{state}-{name}"), "还原", move || {
                    if let Some(d) = model.detail.get_untracked() {
                        model.restore_style_property(d.id, &name, &state);
                    }
                }).color(ink2))
            } else if struck {
                text("被盖掉了").color(ink3)
            } else if bound {
                text("跟着信号").color(ink3)
            } else {
                rect()
            }
        })
    };
    let tag = row().align(Align::Center).child(tag).child(nested::chevron(model, &unfold, open));
    let lit = name.clone();
    let plain = state.is_empty();
    let line = layout_hover(model, &name, code_row_lit(format!("decl-{index}-{state}-{name}"), indent, code, tag, move || plain && model.lit_prop.with(|l| l.as_deref() == Some(lit.as_str()))));
    column().child(line).child(nested::body(model, unfold, open))
}

/// 元素有这个属性（能改的）：换名字、加属性时写的是不是对的名字
fn known_name(model: Model, name: &str) -> bool {
    model.detail.with_untracked(|d| d.as_ref().is_some_and(|d| d.props.iter().any(|p| p.name == name && p.has_method && p.editable)))
}

/// 写错了的值：划掉、警示色，指着看原因；点了接着改
fn bad_value(bad: &Invalid) -> Element {
    text(crate::model::one_line(&bad.value, 48))
        .name(format!("bad-{}", bad.key.name))
        .max_lines(1)
        .shrink(1)
        .min_width(0)
        .strikethrough(true)
        .color(theme::warn)
        .cursor(aureole::Cursor::Text)
        .tooltip(bad.message.clone())
}

/// 写错了的那一行右边："写错了"（指着看原因）和一个链接（撤掉写错的、删掉这一行）
fn bad_tag(name: String, bad: &Invalid, action: &'static str, click: impl Fn() + 'static) -> Element {
    row().gap(6).child(text("写错了").color(theme::warn).tooltip(bad.message.clone())).child(theme::link(name, action, click).color(ink2))
}

/// 应用里还没有的一行（属性名不对，或者新加的值读不懂）：划掉留着。名字、值都能点了接着改，改对了变成真的一行；
/// 右边"删掉"是不要这一行了
fn loose_line(model: Model, id: u64, bad: Invalid) -> Element {
    let state = bad.key.state.clone();
    let name = bad.key.name.clone();
    let unknown = !known_name(model, &name);
    let place = state.as_ref().map(|s| format!("{s} ")).unwrap_or_default();
    let (name_key, value_key) = (format!("错名字 {place}{name}"), format!("错值 {place}{name}"));
    let write = move |model: Model, name: &str, value: &str, state: &Option<String>| match state {
        Some(state) => model.set_own_state_value(id, name, state, value),
        None => model.set_property(id, name, value),
    };
    let forget = {
        let (state, name) = (state.clone(), name.clone());
        move || match &state {
            Some(state) => model.restore_style_property(id, &name, state),
            None => model.drop_invalid(id, None, &name),
        }
    };
    // 换名字：写错的这一行不要了，用新名字写同一个值
    let rename: std::rc::Rc<dyn Fn(String)> = {
        let (state, value, forget) = (state.clone(), bad.value.clone(), forget.clone());
        std::rc::Rc::new(move |to: String| {
            forget();
            if !to.is_empty() {
                write(model, &to, &value, &state);
            }
        })
    };
    let choices = move || {
        let mut names: Vec<String> = model.detail.with_untracked(|d| d.iter().flat_map(|d| d.props.iter()).filter(|p| p.has_method && p.editable).map(|p| p.name.clone()).collect());
        names.sort();
        names
    };
    let name_view = name_view(model, id, name_key, name.clone(), unknown, || false, choices, rename);
    let value_view = {
        let (bad, state, name) = (bad.clone(), state.clone(), name.clone());
        let editing = {
            let value_key = value_key.clone();
            move || model.editing.with(|e| e.as_deref() == Some(value_key.as_str()))
        };
        row().align(Align::Center).min_width(0).shrink(1).child_keyed(editing, move |on| {
            if on {
                let p = model.detail.with_untracked(|d| d.as_ref().and_then(|d| d.props.iter().find(|p| p.name == name).cloned()));
                let target = Target {
                    node: id,
                    prop: name.clone(),
                    write: state.clone().map_or(Write::Element, Write::OwnState),
                    original: bad.value.clone(),
                    choices: p.as_ref().map(|p| p.choices.clone()).unwrap_or_default(),
                    numeric: p.as_ref().is_some_and(|p| numeric_type(&p.value_type)),
                    was_edited: false,
                };
                return editor(model, "prop-editor", target);
            }
            let (value, value_key) = (bad.value.clone(), value_key.clone());
            let start = move || {
                batch(|| {
                    model.draft.set(value.clone());
                    model.editing.set(Some(value_key.clone()));
                });
            };
            // 名字不对时值不划（错的是名字）
            if unknown { value_text(&bad.value, false).cursor(aureole::Cursor::Text).on_click(start) } else { bad_value(&bad).on_click(start) }
        })
    };
    let code = row().align(Align::Center).min_width(0).child(text(".").color(ink3)).child(name_view).child(text("(").color(ink3)).child(value_view).child(text(")").color(ink3));
    let note = if unknown { "没有这个属性" } else { "写错了" };
    let tag = row().gap(6).child(text(note).color(theme::warn).tooltip(bad.message.clone())).child(theme::link(format!("drop-{name}"), "删掉", forget).color(ink2));
    let indent = if state.is_some() { INDENT * 2.0 } else { INDENT };
    code_row(format!("loose-{place}{name}"), indent, code, tag)
}

/// 值的颜色（同 [`value_text`]）
pub(super) fn token_color(value: &str) -> Color {
    let v = value.trim();
    if v.starts_with('"') {
        theme::code_string()
    } else if v.starts_with('#') || v.starts_with(|c: char| c.is_ascii_digit() || c == '-' || c == '.') {
        theme::code_number()
    } else if v.chars().all(|c| c.is_ascii_lowercase() || c == '_') {
        theme::code_name()
    } else {
        ink()
    }
}

/// 值按种类着色：数、颜色、长度一种颜色，带引号的文字一种，固定写法（对齐、开关……）一种
fn value_text(value: &str, struck: bool) -> Element {
    let v = value.trim();
    let color = if struck {
        ink3()
    } else if v.starts_with('"') {
        theme::code_string()
    } else if v.starts_with('#') || v.starts_with(|c: char| c.is_ascii_digit() || c == '-' || c == '.') {
        theme::code_number()
    } else if v.chars().all(|c| c.is_ascii_lowercase() || c == '_') {
        theme::code_name()
    } else {
        ink()
    };
    text(crate::model::one_line(value, 48)).color(color).strikethrough(struck).max_lines(1).shrink(1).min_width(0)
}

/// 计算后：每个属性最后的值（默认的也在这里），右边是从哪来的；上面能找
fn computed_page(model: Model) -> Element {
    column().padding_x(PAGE).padding_y(12).child(size_section(model)).child(theme::hline().margin_y(12)).child(computed_list(model))
}

/// 同一个属性的几种写法合成一行：名字、写在一起的值、各边（展开时一行行列出来）
const SHORTHANDS: [(&str, [&str; 4]); 8] = [
    ("padding", ["padding_top", "padding_right", "padding_bottom", "padding_left"]),
    ("margin", ["margin_top", "margin_right", "margin_bottom", "margin_left"]),
    ("inset", ["inset_top", "inset_right", "inset_bottom", "inset_left"]),
    ("radius", ["radius_top_left", "radius_top_right", "radius_bottom_right", "radius_bottom_left"]),
    ("gap", ["gap_y", "gap_x", "", ""]),
    ("transform_origin", ["transform_origin_x", "transform_origin_y", "", ""]),
    ("translation", ["translation_x", "translation_y", "", ""]),
    ("image_position", ["image_position_x", "image_position_y", "", ""]),
];

/// 合起来的写法也算在一组里（`padding_x`、`padding_y` 展开时也列出来）
fn shorthand_of(name: &str) -> Option<&'static str> {
    SHORTHANDS.iter().find(|(group, parts)| name == *group || parts.contains(&name) || name.strip_prefix(group).is_some_and(|rest| rest == "_x" || rest == "_y")).map(|(g, _)| *g)
}

/// 合在一行里的值：四边一样写一个，上下、左右各一样写两个，不然写四个（两个分量的写两个）
fn shorthand_value(group: &str, read: impl Fn(&str) -> Option<String>) -> String {
    let Some((_, parts)) = SHORTHANDS.iter().find(|(g, _)| *g == group) else { return String::new() };
    let values: Vec<String> = parts.iter().filter(|p| !p.is_empty()).map(|p| read(p).unwrap_or_default()).collect();
    match values.as_slice() {
        [t, r, b, l] if t == r && r == b && b == l => t.clone(),
        [t, r, b, l] if t == b && r == l => format!("{t} {r}"),
        [a, b] if a == b => a.clone(),
        other => other.join(" "),
    }
}

/// 一行：一个属性，或者合起来的一组
#[derive(Clone, PartialEq)]
enum Computed {
    Prop(String),
    Group(&'static str, Vec<String>),
}

fn computed_list(model: Model) -> Element {
    let rows = memo(move || {
        let filter = model.computed_filter.get().trim().to_lowercase();
        model.detail.with(|d| {
            let mut out: Vec<Computed> = Vec::new();
            for p in d.iter().flat_map(|d| d.props.iter()).filter(|p| p.has_method && (filter.is_empty() || p.name.contains(&filter))) {
                match shorthand_of(&p.name) {
                    Some(group) if p.name != group => match out.iter_mut().find(|r| matches!(r, Computed::Group(g, _) if *g == group)) {
                        Some(Computed::Group(_, members)) => members.push(p.name.clone()),
                        _ => out.push(Computed::Group(group, vec![p.name.clone()])),
                    },
                    _ => out.push(Computed::Prop(p.name.clone())),
                }
            }
            out
        })
    });
    let open: Signal<Vec<&'static str>> = signal(Vec::new());
    column()
        .gap(8)
        .child(theme::search_field("computed-filter", model.computed_filter, "找属性").full_width(true))
        .child(column().font_family(mono()).font_size(12.8).child_keyed(move || rows.get(), move |rows| {
            column().children(rows.into_iter().map(move |row| match row {
                Computed::Prop(name) => prop_line(model, name, 0.0),
                Computed::Group(group, members) => group_line(model, group, members, open),
            }))
        }))
}

/// 合起来的一组：`.padding(5 6)`，右边一个箭头，点了在下面列出各边
fn group_line(model: Model, group: &'static str, members: Vec<String>, open: Signal<Vec<&'static str>>) -> Element {
    let expanded = move || open.with(|o| o.contains(&group));
    let value = move || model.detail.with(|d| shorthand_value(group, |name| d.as_ref()?.props.iter().find(|p| p.name == name).map(|p| p.value.clone())));
    let toggle = move || {
        open.update(|o| match o.iter().position(|g| *g == group) {
            Some(i) => {
                o.remove(i);
            }
            None => o.push(group),
        })
    };
    let arrow = rect()
        .name(format!("expand-{group}"))
        .size(18, 18)
        .align(Align::Center)
        .justify(Justify::Center)
        .color(ink3)
        .child_keyed(expanded, |on| theme::icon(if on { theme::icon::DOWN } else { theme::icon::RIGHT }, 13.0));
    let code = row()
        .align(Align::Center)
        .min_width(0)
        .child(text(".").color(ink3))
        .child(text(group).color(ink).shrink(0))
        .child(text("(").color(ink3))
        .child(text(value).color(theme::code_number).max_lines(1).shrink(1).min_width(0))
        .child(text(")").color(ink3));
    column()
        // 整行都能点（箭头太小不好点）
        .child(layout_hover(model, group, code_row(format!("group-{group}"), 0.0, code, arrow).cursor(aureole::Cursor::Pointer).on_click(toggle)))
        .child(column().child_keyed(expanded, move |on| {
            if !on {
                return column();
            }
            let members = members.clone();
            column().children(members.into_iter().map(move |name| prop_line(model, name, 14.0)))
        }))
}

/// 代码的一行：字从最左边（或者缩进 `indent`）开始，右边是说明；指着时的浅底是整行（缩进的那段也在里面，往两边多出一点）
fn code_row(name: String, indent: f32, code: Element, tag: Element) -> Element {
    code_row_lit(name, indent, code, tag, || false)
}

/// 同 [`code_row`]，`lit` 时也是浅底（指着过渡那一行时它管的属性一起亮）
fn code_row_lit(name: String, indent: f32, code: Element, tag: Element, lit: impl Fn() -> bool + 'static) -> Element {
    let hovered = signal(false);
    row()
        .name(name)
        .height(LINE)
        .margin_x(-6)
        .padding_left(6.0 + indent)
        .padding_right(6)
        .radius(6)
        .align(Align::Center)
        .background(move || if hovered.get() || lit() { theme::hover() } else { Color::TRANSPARENT })
        .on_hover(move |inside| hovered.set(inside))
        .child(code.shrink(1).min_width(0).align(Align::Center))
        .child(rect().grow(1).min_width(8))
        .child(tag.font_family(theme::mono()).font_size(12).shrink(0))
}

/// 布局属性（内外边距、间距、宽高）的一行：指着时应用里画出它占的那块（外边距橙色、内边距绿色、间距紫色、内容蓝色）
fn layout_hover(model: Model, name: &str, line: Element) -> Element {
    if crate::model::layout_part(name).is_none() {
        return line;
    }
    let name = name.to_owned();
    line.on_hover(move |inside| model.point_layout(&name, inside))
}

/// 有过渡的属性后面一张小曲线（淡色）：这个属性变的时候按它过渡
fn transition_mark(model: Model, name: String) -> Element {
    let curve = memo(move || model.detail.with(|d| d.as_ref().and_then(|d| d.transitions.iter().find(|t| t.name == name)).map(|t| t.curve.clone())));
    row().child_keyed(move || curve.with(Option::is_some), move |has| {
        if !has {
            return rect();
        }
        row().margin_left(6).tooltip("有过渡").child(transition::spark(move || curve.get(), 18.0, 11.0))
    })
}

/// 检查器至少这么宽时过渡写全 `Property::Padding`，窄了省掉前缀
const WIDE_INSPECTOR: f32 = 520.0;

/// 检查器此刻多宽：窗口宽减去这一页左栏的宽
fn inspector_width(model: Model) -> f32 {
    aureole::window_size()[0] - model.page_left_width().get()
}

/// 一条过渡：`.transition(Property::Padding, Tween::new(ms(300)).ease_out())`，曲线前面一张小图，点曲线打开改曲线的浮层；
/// 右边是改过、加的、被盖掉了、正在动，和 ▶ 在应用里放一遍。指着这一行时它管的那个属性的一行一起亮。
/// `style` 是写在第几个样式对象里（`None` 是元素上的）；这一行只按名字建，曲线变了各处自己跟着变（浮层不被重建）
fn transition_line(model: Model, id: u64, name: String, style: Option<usize>, indent: f32) -> Element {
    #[derive(Clone, PartialEq)]
    struct Shown {
        curve: CurveInfo,
        struck_by: Option<String>,
        edited: bool,
        added: bool,
        running: Option<u64>,
    }
    let shown = {
        let name = name.clone();
        memo(move || {
            model.detail.with(|d| {
                let d = d.as_ref()?;
                let effective = d.transitions.iter().find(|t| t.name == name);
                let (curve, struck_by) = match style {
                    None => (effective?.curve.clone(), None),
                    Some(i) => {
                        let declared = d.styles.get(i)?.transitions.iter().find(|t| t.name == name)?;
                        if declared.overridden {
                            let by = match effective.and_then(|t| t.style) {
                                Some(j) => format!("被样式 {} 盖掉了", j + 1),
                                None => "被元素上的盖掉了".to_owned(),
                            };
                            (declared.curve.clone(), Some(by))
                        } else {
                            (effective.filter(|t| t.style == Some(i)).map_or_else(|| declared.curve.clone(), |t| t.curve.clone()), None)
                        }
                    }
                };
                let mine = effective.filter(|t| struck_by.is_none() && t.style == style);
                let running = d.animations.iter().rev().find(|a| a.property == name && a.running).map(|a| a.seq).filter(|_| struck_by.is_none());
                Some(Shown { curve, edited: mine.is_some_and(|t| t.edited && !t.added), added: mine.is_some_and(|t| t.added), struck_by, running })
            })
        })
    };
    let struck = move || shown.with(|s| s.as_ref().is_some_and(|s| s.struck_by.is_some()));
    let suffix = style.map(|i| format!("-style{i}")).unwrap_or_default();
    let open = {
        let name = name.clone();
        memo(move || model.curve_editing.with(|e| e.as_ref().is_some_and(|(n, p)| *n == id && *p == name)))
    };
    // Esc 时怎么回去：打开浮层那一刻的样子定的
    let back = stored_value(transition::Back::Restore);
    let chip = {
        let hovered = signal(false);
        let name = name.clone();
        let (name2, name3) = (name.clone(), name.clone());
        row()
            .name(format!("curve-{name}{suffix}"))
            .gap(5)
            .padding_x(5)
            .padding_y(1)
            .radius(5)
            .align(Align::Center)
            // 窄的时候曲线这一块先缩（写法带省略号），小图一直留着
            .min_width(36)
            .shrink(50)
            .cursor(move || if struck() { aureole::Cursor::Default } else { aureole::Cursor::Pointer })
            .tooltip(move || if struck() { String::new() } else { "点了改曲线".to_owned() })
            .background(move || if !struck() && (hovered.get() || open.get()) { theme::mark_soft() } else { Color::TRANSPARENT })
            .on_hover(move |inside| hovered.set(inside))
            .on_click(move || {
                if !untracked(struck) {
                    let now = model.curve_editing.get_untracked();
                    let me = Some((id, name.clone()));
                    model.curve_editing.set(if now == me { None } else { me });
                }
            })
            .child(transition::spark(move || shown.get().map(|s| s.curve), 26.0, 14.0))
            .child(
                text(move || shown.with(|s| s.as_ref().map(|s| code::curve_value(&s.curve)).unwrap_or_default()))
                    .max_lines(1)
                    .shrink(1)
                    .min_width(0)
                    // 缩没了就整个不见，不留半个省略号
                    .clip(true)
                    .strikethrough(struck)
                    .color(move || if struck() { ink3() } else if hovered.get() || open.get() { theme::mark() } else { theme::code_number() }),
            )
            .overlay(
                move || open.get() && !struck(),
                Overlay::new(move || {
                    let Some(s) = shown.get_untracked() else { return column() };
                    back.set(if s.edited { transition::Back::Curve(s.curve.clone()) } else { transition::Back::Restore });
                    transition::editor(model, id, name2.clone(), s.curve)
                })
                .placement(Placement::bottom().start())
                .offset(6)
                .on_dismiss({
                    let name = name3;
                    move |reason| match reason {
                        aureole::Dismiss::Escape => back.with(|b| b.apply(model, id, &name)),
                        _ => model.curve_editing.set(None),
                    }
                }),
            )
    };
    // 检查器窄的时候：省掉 `Property::`，曲线的写法先缩（带省略号，小图留着），属性名一直完整；
    // 还放不下就从这一段的末尾裁掉，不压到右边的说明上
    let code = row()
        .name(format!("transition-code-{name}{suffix}"))
        .align(Align::Center)
        .min_width(0)
        .clip(true)
        .child(text(".").color(ink3).shrink(0))
        .child(text("transition").shrink(0).strikethrough(struck).color(move || if struck() { ink3() } else { ink() }))
        .child(text("(").color(ink3).shrink(0))
                // 检查器窄时省掉 `Property::`，属性名完整留着
        .child(row().shrink(0).child_keyed(move || inspector_width(model) >= WIDE_INSPECTOR, move |wide| {
            if !wide {
                return rect();
            }
            text("Property::").strikethrough(struck).color(move || if struck() { ink3() } else { ink() })
        }))
        .child(text(code::camel(&name)).name(format!("transition-prop-{name}{suffix}")).shrink(0).strikethrough(struck).color(move || if struck() { ink3() } else { ink() }))
        .child(text(", ").color(ink3).shrink(0))
        .child(chip)
        .child(text(")").color(ink3).shrink(0));
    let tag = {
        let name = name.clone();
        let tag_name = format!("transition-tag-{name}{suffix}");
        let (play_name, play_suffix) = (name.clone(), suffix.clone());
        let play = move || {
            let suffix = &play_suffix;
            let (name, hovered) = (play_name.clone(), signal(false));
            rect()
                .name(format!("play-{name}{suffix}"))
                .size(22, 22)
                .radius(6)
                .align(Align::Center)
                .justify(Justify::Center)
                .font_size(10)
                .child(text("▶"))
                .cursor(aureole::Cursor::Pointer)
                .tooltip("在应用里放一遍：动过的按此刻的曲线从头放最近那一次，没动过的到别的状态下的值再回来")
                .color(move || if hovered.get() { ink() } else { ink3() })
                .background(move || if hovered.get() { theme::fill() } else { Color::TRANSPARENT })
                .on_hover(move |inside| hovered.set(inside))
                .on_click(move || model.play_transition(id, &name))
        };
        let note = row().align(Align::Center).child_keyed(move || shown.get().map(|s| (s.struck_by, s.edited, s.added, s.running)), move |what| {
            let name = name.clone();
            match what {
                Some((Some(by), ..)) => text(by).color(ink3),
                // 正在动：绿点和"正在动"，点了看这段动画
                Some((None, _, _, Some(seq))) => row()
                    .gap(5)
                    .align(Align::Center)
                    .child(rect().size(6, 6).radius(3).background(theme::live))
                    .child(theme::link(format!("show-animation-{name}"), "正在动", move || model.select(Selection::Animation(seq))).color(theme::live).tooltip("点了看这段动画")),
                Some((None, _, true, None)) => edit_tag("加的".to_owned(), "删掉", format!("restore-transition-{name}"), true, move || model.restore_transition(id, &name)),
                Some((None, true, _, None)) => edit_tag("改过".to_owned(), "还原", format!("restore-transition-{name}"), true, move || model.restore_transition(id, &name)),
                _ => rect(),
            }
        });
        row().name(tag_name).gap(8).align(Align::Center).child(note).child(row().child_keyed(struck, move |gone| if gone { rect() } else { play() }))
    };
    let lit = name.clone();
    code_row(format!("transition-{name}{suffix}"), indent, code, tag).on_hover(move |inside| model.lit_prop.set(inside.then(|| lit.clone())))
}

/// 值从哪来
fn source_note(prop: &PropInfo) -> &'static str {
    source_label(prop.source)
}

/// 来源的说明
fn source_label(source: Source) -> &'static str {
    match source {
        Source::Static => "",
        Source::Bound => "跟着信号",
        Source::Style => "样式",
        Source::Inherited => "继承",
        Source::Default => "默认",
        Source::Animated => "动画中",
        Source::Edited => "改过",
    }
}

/// 一个属性：`.padding(6)`，值能点开改
pub(super) fn prop_line(model: Model, name: String, indent: f32) -> Element {
    let prop = {
        let name = name.clone();
        memo(move || model.detail.with(|d| d.as_ref().and_then(|d| d.props.iter().find(|p| p.name == name).cloned())))
    };
    let restore = {
        let name = name.clone();
        move || {
            if let Some(d) = model.detail.get_untracked() {
                model.restore_property(d.id, Some(&name));
            }
        }
    };
    let value_view = editable_value(model, prop, name.clone());
    let bad = {
        let name = name.clone();
        memo(move || model.detail.with(|d| d.as_ref().map(|d| d.id)).and_then(|node| model.invalid_value(node, None, &name)))
    };
    let tag = row().align(Align::Center).gap(6).child_keyed(move || (prop.with(|p| p.as_ref().map(|p| (p.source, source_note(p)))), bad.get()), move |(what, bad)| match (what, bad) {
        (_, Some(bad)) => {
            let node = bad.key.node;
            let name = bad.key.name.clone();
            bad_tag("restore".to_owned(), &bad, "撤掉", move || model.drop_invalid(node, None, &name))
        }
        (Some((Source::Edited, note)), None) => row().gap(6).child(text(note).color(theme::mark)).child(theme::link("restore", "还原", restore.clone()).color(ink2)),
        (Some((_, note)), None) => text(note).color(ink3),
        (None, None) => rect(),
    });
    // 继承和默认的值用淡一点的字（不用透明度：每行一层合成又慢又容易画坏）
    let code = row()
        .align(Align::Center)
        .min_width(0)
        .child(text(".").color(ink3))
        .child(super::author::drag_label(model, name.clone(), prop))
        .child(text("(").color(ink3))
        .child(value_view)
        .child(text(")").color(ink3))
        .child(transition_mark(model, name.clone()));
    layout_hover(model, &name, code_row(format!("prop-{name}"), indent, code, tag))
}

/// 属性的值：点了变成输入框（改的是元素上的值，盖过一切），改着时编辑的名目是属性名
fn editable_value(model: Model, prop: Memo<Option<PropInfo>>, name: String) -> Element {
    let editing = {
        let name = name.clone();
        move || model.editing.with(|e| e.as_deref() == Some(name.as_str()))
    };
    let bad = {
        let name = name.clone();
        memo(move || model.detail.with(|d| d.as_ref().map(|d| d.id)).and_then(|node| model.invalid_value(node, None, &name)))
    };
    let start = {
        let name = name.clone();
        move || {
            let Some(p) = prop.get_untracked() else { return };
            if p.editable && model.editing.with_untracked(|e| e.as_deref() != Some(name.as_str())) {
                // 写错了的接着改写错的字
                let draft = bad.get_untracked().map_or(p.value.clone(), |b| b.value);
                batch(|| {
                    model.draft.set(draft);
                    model.editing.set(Some(name.clone()));
                });
            }
        }
    };
    // 色块在值的外面：拖着改颜色时不跟着值重建（弹出来的选择器一直开着）
    let swatch = {
        let editing = editing.clone();
        let target = move || {
            let (p, d) = (prop.get_untracked()?, model.detail.get_untracked()?);
            p.editable.then(|| Target { node: d.id, prop: p.name.clone(), write: Write::Element, original: p.value.clone(), choices: p.choices.clone(), numeric: false, was_edited: p.source == Source::Edited })
        };
        let value = move || if bad.get().is_some() || editing() { None } else { prop.with(|p| p.as_ref().map(|p| p.value.clone())) };
        color_picker::swatch(model, format!("元素 {name}"), value, target)
    };
    {
        let hovered = signal(false);
        let mut controls = row().align(Align::Center).min_width(0).shrink(1).child(swatch);
        if matches!(name.as_str(), "background" | "border_color" | "color") { controls = controls.child(super::author::gradient(model, prop)); }
        controls.child_keyed(editing, move |on| {
            if on && let (Some(p), Some(d)) = (prop.get_untracked(), model.detail.get_untracked()) {
                let target = Target {
                    node: d.id,
                    prop: p.name.clone(),
                    write: Write::Element,
                    original: p.value.clone(),
                    choices: p.choices.clone(),
                    numeric: numeric_type(&p.value_type),
                    was_edited: p.source == Source::Edited,
                };
                return editor(model, "prop-editor", target);
            }
            // 写错了的：划掉的写错的字（改着的时候不看它，不然打第一个字时输入框被换掉）
            let start = start.clone();
            row().align(Align::Center).min_width(0).child_keyed(move || bad.get(), move |wrong| {
                if let Some(bad) = wrong {
                    return bad_value(&bad).on_click(start.clone());
                }
                let value = move || prop.with(|p| p.as_ref().map(|p| crate::model::one_line(&p.value, 48)).unwrap_or_default());
                let editable = move || prop.with(|p| p.as_ref().is_some_and(|p| p.editable));
                row()
                    .align(Align::Center)
                    .min_width(0)
                    .child(
                        text(value)
                            .name(format!("value-{}", prop.with_untracked(|p| p.as_ref().map(|p| p.name.clone()).unwrap_or_default())))
                            .max_lines(1)
                            .shrink(1)
                            .min_width(0)
                            .underline(editable)
                            .cursor(move || if editable() { aureole::Cursor::Text } else { aureole::Cursor::Default })
                            .color(move || {
                                if hovered.get() && editable() {
                                    theme::mark()
                                } else if prop.with(|p| p.as_ref().is_some_and(|p| p.source == Source::Default)) {
                                    ink3()
                                } else {
                                    prop.with(|p| p.as_ref().map(|p| token_color(&p.value)).unwrap_or_else(ink))
                                }
                            })
                            .on_hover(move |inside| hovered.set(inside))
                            .on_click(start.clone()),
                    )
            })
        })
    }
}

/// 挂上以后马上拿到焦点（点了值就能直接打字）
pub fn focused(field: Element) -> Element {
    let handle = FocusHandle::new();
    field.focus_handle(handle).on_mount(move || handle.focus())
}

/// 盒子：外边距一圈、内边距一圈、中间是内容的宽和高；每边的数双击改（改的是 `margin_top` 这些属性，改过的出现在代码里）
fn size_section(model: Model) -> Element {
    // 外边距、内边距各一圈浅灰的底（里面那圈深一档），中间内容是白的；不用框线
    let sides = |prefix: &'static str, values: fn(&ElementDetail) -> [f32; 4], inner_band: bool, inner: Element| {
        let value = move |i: usize, prop: &'static str| box_value(model, prop, move |d| values(d)[i]);
        column()
            .name(format!("box-{prefix}"))
            // 指着这一圈：应用里画出外边距（内边距）
            .on_hover(move |inside| model.point_layout(prefix, inside))
            .padding_x(4)
            .padding_top(3)
            .padding_bottom(4)
            .radius(9)
            .background(move || if inner_band { theme::band2() } else { theme::band1() })
            .child(
                row()
                    .height(18)
                    .align(Align::Center)
                    .child(text(if prefix == "margin" { "外边距" } else { "内边距" }).font_size(10.5).color(ink3).width(46).padding_left(4).shrink(0))
                    .child(rect().grow(1))
                    .child(value(0, if prefix == "margin" { "margin_top" } else { "padding_top" }))
                    .child(rect().grow(1))
                    .child(rect().width(46).shrink(0)),
            )
            .child(
                row()
                    .align(Align::Center)
                    // 左右两边至少 30 宽，改的时候跟着输入框里的字变宽（打 1000 也放得下），中间让出来
                    .child(row().min_width(30).padding_x(2).shrink(0).justify(Justify::Center).child(value(3, if prefix == "margin" { "margin_left" } else { "padding_left" })))
                    .child(inner.grow(1).min_width(0))
                    .child(row().min_width(30).padding_x(2).shrink(0).justify(Justify::Center).child(value(1, if prefix == "margin" { "margin_right" } else { "padding_right" }))),
            )
            .child(row().height(18).justify(Justify::Center).align(Align::Center).child(value(2, if prefix == "margin" { "margin_bottom" } else { "padding_bottom" })))
    };
    let content = row()
        .name("box-content")
        .on_hover(move |inside| model.point_layout("content", inside))
        .height(34)
        .margin_y(2)
        .radius(7)
        .gap(5)
        .align(Align::Center)
        .justify(Justify::Center)
        .background(theme::pane)
        .child(box_value(model, "width", |d| d.bounds[2] - d.padding[1] - d.padding[3] - d.border[1] - d.border[3]))
        .child(text("×").font_size(11).color(ink3))
        .child(box_value(model, "height", |d| d.bounds[3] - d.padding[0] - d.padding[2] - d.border[0] - d.border[2]));
    let padding = sides("padding", |d| d.padding, true, content);
    let margin = sides("margin", |d| d.margin, false, padding);
    let extra = text(move || {
        model
            .detail
            .get()
            .map(|d| {
                let border = d.border.iter().any(|b| *b > 0.0).then(|| format!("边框 {}", d.border.map(f32::round).map(|b| b.to_string()).join(" ")));
                let at = format!("在窗口的 ({}, {})", d.bounds[0].round(), d.bounds[1].round());
                [Some(at), border].into_iter().flatten().collect::<Vec<_>>().join(" · ")
            })
            .unwrap_or_default()
    })
    .font_size(12)
    .color(ink3)
    .margin_top(8);
    column().name("size").child(margin).child(extra)
}

/// 盒子里的一个数：双击变成输入框，回车改这个属性
fn box_value(model: Model, prop: &'static str, read: impl Fn(&ElementDetail) -> f32 + Copy + 'static) -> Element {
    let key = format!("盒子 {prop}");
    let editing = {
        let key = key.clone();
        move || model.editing.with(|e| e.as_deref() == Some(key.as_str()))
    };
    let hovered = signal(false);
    row().child_keyed(editing, move |on| {
        let shown = move || model.detail.with(|d| d.as_ref().map(|d| format!("{}", (read(d) * 10.0).round() / 10.0)).unwrap_or_default());
        if on && let Some(d) = model.detail.get_untracked() {
            let current = d.props.iter().find(|p| p.name == prop);
            let target = Target {
                node: d.id,
                prop: prop.to_owned(),
                write: Write::Element,
                original: untracked(shown),
                choices: Vec::new(),
                numeric: true,
                was_edited: current.is_some_and(|p| p.source == Source::Edited),
            };
            return row().child(editor(model, "box-editor", target));
        }
        let key = key.clone();
        row().child(
            text(shown)
                .name(format!("box-{prop}"))
                .font_family(mono())
                .font_size(11.5)
                .padding_x(3)
                .radius(3)
                .max_lines(1)
                .cursor(aureole::Cursor::Text)
                .color(move || if hovered.get() { theme::mark() } else { ink2() })
                .background(move || if hovered.get() { theme::mark_soft() } else { Color::TRANSPARENT })
                .tooltip("双击改")
                .on_hover(move |inside| {
                    hovered.set(inside);
                    model.point_layout(prop, inside);
                })
                .on_click(move |e: &ClickEvent| {
                    if e.clicks >= 2 {
                        let value = untracked(shown);
                        batch(|| {
                            model.draft.set(value);
                            model.editing.set(Some(key.clone()));
                        });
                    }
                }),
        )
    })
}

/// 事件：这个元素自己登记了处理器的（控件自带的不算），每个后面是最近一次和一共几次；点了看最近那一次，
/// 还没发生过的点了在编辑器里打开登记它的那一行
fn events_section(model: Model, id: u64) -> Element {
    #[derive(Clone, PartialEq)]
    struct Item {
        method: String,
        event: String,
        location: devtools::protocol::SourceLocation,
        last: Option<(u64, f64)>,
        count: usize,
    }
    let items = memo(move || {
        let handlers = model.detail.with(|d| d.as_ref().filter(|d| d.id == id).map(|d| d.handlers.clone()).unwrap_or_default());
        let mut out: Vec<Item> = Vec::new();
        for h in handlers.into_iter().filter(|h| !h.builtin) {
            let method = format!("on_{}{}", h.event, if h.capture { "_capture" } else { "" });
            if out.iter().any(|i| i.method == method) {
                continue;
            }
            let (last, count) = model.events.with(|events| {
                let mine = |e: &&devtools::protocol::EventRecord| e.kind == h.event && e.steps.iter().any(|s| s.node == id && s.handlers.iter().any(|r| !r.builtin));
                (events.iter().rev().find(mine).map(|e| (e.seq, e.time)), events.iter().filter(mine).count())
            });
            out.push(Item { method, event: h.event.clone(), location: h.location.clone(), last, count });
        }
        out
    });
    let list = column().child_keyed(move || items.get(), move |items| {
        if items.is_empty() {
            return column().child(theme::empty("这个元素没有自己登记的事件"));
        }
        column().children(items.into_iter().map(move |item| {
            let note = match item.count {
                0 => "还没发生".to_owned(),
                n => format!("{n} 次"),
            };
            let time = item.last.map(|(_, t)| seconds(t)).unwrap_or_default();
            let (last, location) = (item.last, item.location.clone());
            activity(format!("event-{}", item.event), time, item.method, note, move || match last {
                Some((seq, _)) => model.select(Selection::Event(seq)),
                None => model.open_source(&location),
            })
            .font_family(mono())
        }))
    });
    column().padding_x(PAGE).padding_y(10).child(list)
}
