//! 嵌套的值（焦点环、描边、几层投影、曲线、网格的轨道和位置、无障碍的数值）展开改。那一行最右边一个箭头（左边的字照旧对齐），
//! 点了展开成嵌套的写法：`.focus_ring(FocusRing {` 下面一项一行（`width: 2,`），最后 `})`；几层投影一层一行
//! （`Shadow { x: 0, y: 2, … },`），指着一层时右边能改成内阴影、删掉这层，最后"+ 加一层"。每一项单独点了改：
//! 数打对了马上换、上下键加减；颜色前面的色块点了弹出颜色选择器；只有几种写法的从列表里选。
//! 展开、收着按元素和那一行记着（[`Model::nested_open`]）。拆开、拼回见 [`crate::nested`]

use std::rc::Rc;

use aureole::prelude::*;

use super::color_picker::{self, ColorEdit};
use super::element::{INDENT, LINE, token_color};
use super::theme::{self, ink, ink2, ink3};
use super::value_editor::{Compose, Part, Target, Write, editor, undo, write_value};
use crate::color;
use crate::model::Model;
use crate::nested::{self, Kind, Path, Shape};

/// 能展开的一行
#[derive(Clone)]
pub struct Line {
    /// 元素
    pub node: u64,
    /// 那一行的名目（`元素 focus_ring`、`样式 0 hovered shadow`、`状态 hovered stroke`）：展开着的、各项的颜色写法按它记
    pub line: String,
    /// 属性名
    pub prop: String,
    /// 值的类型（`FocusRing`）
    pub value_type: String,
    /// 此刻的值（写错了、正在改整个值时是 `None`：不展开）
    pub value: Memo<Option<String>>,
    /// 能改时整个属性写到哪（不能改的只是看）
    pub target: Rc<dyn Fn() -> Option<Target>>,
    /// 那一行的缩进
    pub indent: f32,
}

impl Line {
    /// 拆开的样子
    fn shape(&self) -> Memo<Option<Shape>> {
        let (value, ty) = (self.value, self.value_type.clone());
        memo(move || value.with(|v| v.as_deref().and_then(|v| nested::parse(&ty, v))))
    }

    /// 换掉一项、加一个、删掉一个以后整个值写过去（拆不开、不能改时什么都不做）
    fn write(&self, model: Model, change: impl FnOnce(&str, &str) -> Option<String>) {
        let Some(target) = (self.target)() else { return };
        if let Some(next) = self.value.get_untracked().and_then(|v| change(&self.value_type, &v)) {
            write_value(model, &target, &next);
        }
    }
}

/// 展开着（能展开、展开过、值拆得开）
pub fn open(model: Model, l: &Line) -> Memo<bool> {
    let (node, line, value, ty) = (l.node, l.line.clone(), l.value, l.value_type.clone());
    let expandable = nested::expandable(&ty);
    memo(move || expandable && model.nested_is_open(node, &line) && value.with(|v| v.as_deref().is_some_and(|v| nested::parse(&ty, v).is_some())))
}

/// 那一行最右边的箭头：点了展开、收起（不能展开的、值拆不开时没有）
pub fn chevron(model: Model, l: &Line, open: Memo<bool>) -> Element {
    if !nested::expandable(&l.value_type) {
        return rect();
    }
    let (node, line, value, ty) = (l.node, l.line.clone(), l.value, l.value_type.clone());
    let parses = memo(move || value.with(|v| v.as_deref().is_some_and(|v| nested::parse(&ty, v).is_some())));
    row().child_when(move || parses.get() || open.get(), move || {
        let hovered = signal(false);
        let line = line.clone();
        rect()
            .name(format!("expand-{}", line.replace(' ', "-")))
            .size(18, 18)
            .margin_left(6)
            .radius(4)
            .align(Align::Center)
            .justify(Justify::Center)
            .cursor(aureole::Cursor::Pointer)
            .tooltip("展开、收起：展开时一项一行地改")
            .background(move || if hovered.get() { theme::fill() } else { Color::TRANSPARENT })
            .color(move || if hovered.get() { ink() } else { ink3() })
            .on_hover(move |inside| hovered.set(inside))
            .on_click(move |e: &ClickEvent| {
                e.stop_propagation();
                // 改着的一项跟着收起来：关上
                let prefix = format!("{line} ");
                if model.editing.with_untracked(|e| e.as_deref().is_some_and(|e| e.starts_with(&prefix))) {
                    model.editing.set(None);
                }
                model.toggle_nested(node, &line);
            })
            .child_keyed(move || open.get(), |on| theme::icon(if on { theme::icon::DOWN } else { theme::icon::RIGHT }, 13.0))
    })
}

/// 值和右括号：收着时是 `value` 和 `)`，展开时是 `FocusRing {`（一串是 `[`）
pub fn value_or_head(l: &Line, open: Memo<bool>, value: impl Fn() -> Element + 'static) -> Element {
    let shape = l.shape();
    row().align(Align::Center).min_width(0).shrink(1).child_keyed(move || open.get(), move |on| {
        if !on {
            return row().align(Align::Center).min_width(0).shrink(1).child(value().shrink(1).min_width(0)).child(text(")").color(ink3));
        }
        let type_name = move || shape.with(|s| if let Some(Shape::Struct { type_name, .. }) = s { (*type_name).to_owned() } else { String::new() });
        let list = move || shape.with(|s| matches!(s, Some(Shape::List { .. })));
        row().align(Align::Center).child(text(type_name).color(theme::code_name)).child(text(move || if list() { "[" } else { " {" }).color(ink3))
    })
}

/// 展开时各项是怎么排的：结构的各项、一串有几个。只有它变了才重建（加一层、删一层），改一项的值时各行留着
/// （拖着改颜色时弹出来的选择器一直开着）
#[derive(Clone, PartialEq)]
enum Outline {
    Struct(Vec<(&'static str, Kind)>),
    List { item: &'static str, count: usize },
}

fn outline(shape: &Shape) -> Outline {
    match shape {
        Shape::Struct { fields, .. } => Outline::Struct(fields.iter().map(|f| (f.name, f.kind)).collect()),
        Shape::List { item, items } => Outline::List { item, count: items.len() },
    }
}

/// 展开着时下面的各项和最后的 `})`（一串是 `])`）
pub fn body(model: Model, l: Line, open: Memo<bool>) -> Element {
    let shape = l.shape();
    let layout = memo(move || if open.get() { shape.with(|s| s.as_ref().map(outline)) } else { None });
    column().child_keyed(move || layout.get(), move |layout| {
        let Some(layout) = layout else { return column() };
        let l = l.clone();
        let inner = l.indent + INDENT;
        let editable = untracked(|| (l.target)().is_some());
        match layout {
            Outline::Struct(fields) => column()
                .children(fields.into_iter().map(|(field, kind)| {
                    let at = Path { item: None, field };
                    let code = row()
                        .align(Align::Center)
                        .min_width(0)
                        .child(text(field).color(ink).shrink(0))
                        .child(text(": ").color(ink3))
                        .child(field_value(model, &l, shape, at, kind))
                        .child(text(",").color(ink3));
                    part_row(format!("field-{}-{field}", l.prop), inner, code, rect)
                }))
                .child(part_row(format!("field-{}-end", l.prop), l.indent, text("})").color(ink3), rect)),
            Outline::List { item, count } => {
                let shadows = item == "Shadow";
                let rows = (0..count).map(|i| {
                    let code = if shadows { shadow_code(model, &l, shape, i) } else { track_code(model, &l, shape, i) };
                    let actions = {
                        let l = l.clone();
                        move || {
                            if !editable {
                                return row();
                            }
                            let inset = Path { item: Some(i), field: "inset" };
                            let off = shadows && shape.with_untracked(|s| s.as_ref().and_then(|s| s.field(inset)).is_some_and(|f| f.value.is_empty()));
                            let (l1, l2) = (l.clone(), l.clone());
                            row()
                                .gap(10)
                                .child_when(move || off, move || {
                                    let l = l1.clone();
                                    action(format!("inset-{}-{i}", l.prop), "改成内阴影", move || l.write(model, |ty, v| nested::set(ty, v, inset, "inset")))
                                })
                                .child(action(format!("remove-{}-{i}", l.prop), if shadows { "删掉这层" } else { "删掉" }, move || {
                                    l2.write(model, |ty, v| nested::add_or_remove(ty, v, Some(i)))
                                }))
                        }
                    };
                    part_row(format!("item-{}-{i}", l.prop), inner, code, actions)
                });
                let add = {
                    let l = l.clone();
                    let label = if shadows { "+ 加一层" } else { "+ 加一条" };
                    if editable {
                        action(format!("add-{}", l.prop), label, move || l.write(model, |ty, v| nested::add_or_remove(ty, v, None)))
                    } else {
                        rect()
                    }
                };
                column()
                    .children(rows)
                    .child(if editable { part_row(format!("add-row-{}", l.prop), inner, add, rect) } else { rect() })
                    .child(part_row(format!("item-{}-end", l.prop), l.indent, text("])").color(ink3), rect))
            }
        }
    })
}

/// 一层投影：`Shadow { inset, x: 0, y: 2, blur: 8, spread: 0, color: ■ #00000033 },`（`inset` 开着时才写，点了去掉）
fn shadow_code(model: Model, l: &Line, shape: Memo<Option<Shape>>, i: usize) -> Element {
    let inset = Path { item: Some(i), field: "inset" };
    let on = memo(move || shape.with(|s| s.as_ref().and_then(|s| s.field(inset)).is_some_and(|f| !f.value.is_empty())));
    let editable = untracked(|| (l.target)().is_some());
    let mut code = row().align(Align::Center).min_width(0).child(text("Shadow").color(theme::code_name).shrink(0)).child(text(" { ").color(ink3)).child_when(move || on.get(), {
        let l = l.clone();
        move || {
            let l = l.clone();
            let word = text("inset").name(format!("inset-word-{}-{i}", l.prop)).color(theme::code_name);
            let word = if editable {
                word.underline(true).cursor(aureole::Cursor::Pointer).tooltip("点了去掉：变回外投影").on_click(move || l.write(model, |ty, v| nested::set(ty, v, inset, "")))
            } else {
                word
            };
            row().align(Align::Center).child(word).child(text(", ").color(ink3))
        }
    });
    let fields = [("x", Kind::Number { min: None }), ("y", Kind::Number { min: None }), ("blur", Kind::Number { min: Some(0.0) }), ("spread", Kind::Number { min: None }), ("color", Kind::Color)];
    for (n, (field, kind)) in fields.into_iter().enumerate() {
        if n > 0 {
            code = code.child(text(", ").color(ink3));
        }
        code = code.child(text(field).color(ink).shrink(0)).child(text(": ").color(ink3)).child(field_value(model, l, shape, Path { item: Some(i), field }, kind));
    }
    code.child(text(" },").color(ink3))
}

/// 一条轨道：`1fr,`
fn track_code(model: Model, l: &Line, shape: Memo<Option<Shape>>, i: usize) -> Element {
    row().align(Align::Center).min_width(0).child(field_value(model, l, shape, Path { item: Some(i), field: "track" }, Kind::Text)).child(text(",").color(ink3))
}

/// 一项的值：点了变成输入框（打对了马上换），颜色前面有色块（点了弹出颜色选择器），可以没有的数没有时写一句话
fn field_value(model: Model, l: &Line, shape: Memo<Option<Shape>>, at: Path, kind: Kind) -> Element {
    let node = l.node;
    // 认这一项：正在改的、颜色写法、颜色选择器开着的都按它
    let key = format!("{} {}", l.line, at.key());
    let value = memo(move || shape.with(|s| s.as_ref().and_then(|s| s.field(at)).map(|f| f.value.clone())));
    let format = {
        let key = key.clone();
        memo(move || model.color_format(node, &key))
    };
    // 显示的：颜色按这一项记的写法
    let shown = move || value.get().map(|v| if kind == Kind::Color { color::shown(&v, format.get()) } else { v });
    let editing = {
        let key = key.clone();
        memo(move || model.editing.with(|e| e.as_deref() == Some(key.as_str())))
    };
    let target = l.target.clone();
    let editable = {
        let target = target.clone();
        untracked(|| target().is_some())
    };
    let label = match at.item {
        Some(i) => format!("{}[{i}].{}", l.prop, at.field),
        None => format!("{}.{}", l.prop, at.field),
    };
    // 这一项改成 `text`：拼回整个值（此刻的，别的项不动）
    let compose: Compose = {
        let (ty, whole) = (l.value_type.clone(), l.value);
        Rc::new(move |text: &str| whole.get_untracked().and_then(|v| nested::set(&ty, &v, at, text)))
    };
    let swatch = if kind == Kind::Color {
        let (line, target, compose, label) = (key.clone(), target.clone(), compose.clone(), label.clone());
        let edit = move || {
            let whole = target()?;
            let (write_to, compose) = (whole.clone(), compose.clone());
            Some(ColorEdit {
                node,
                line: line.clone(),
                label: label.clone(),
                code: Rc::new(move |c| format!("{}: {c},", at.field)),
                original: value.get_untracked()?,
                was_edited: whole.was_edited,
                write: Rc::new(move |c| {
                    if let Some(next) = compose(c) {
                        write_value(model, &write_to, &next);
                    }
                }),
                revert: Rc::new(move || undo(model, &whole)),
            })
        };
        let shown = move || if editing.get() { None } else { value.get() };
        color_picker::swatch_with(model, key.clone(), shown, edit)
    } else {
        rect()
    };
    let start = {
        let (key, target) = (key.clone(), target.clone());
        move || {
            // 这一行此刻还能改（样式对象的值后来被盖掉了就不能了）
            if !editing.get_untracked() && target().is_some() {
                batch(|| {
                    model.draft.set(untracked(shown).unwrap_or_default());
                    model.editing.set(Some(key.clone()));
                });
            }
        }
    };
    let view = row().align(Align::Center).min_width(0).child_keyed(move || editing.get(), move |on| {
        if on && let Some(whole) = target() {
            let part = Part { whole: whole.clone(), kind, compose: compose.clone(), line: key.clone() };
            let t = Target {
                node,
                prop: whole.prop.clone(),
                write: Write::Part(Rc::new(part)),
                original: untracked(shown).unwrap_or_default(),
                choices: match kind {
                    Kind::Choice(list) => list.iter().map(|c| (*c).to_owned()).collect(),
                    _ => Vec::new(),
                },
                numeric: matches!(kind, Kind::Number { .. } | Kind::Optional { .. } | Kind::Duration),
                was_edited: whole.was_edited,
            };
            return editor(model, "field-editor", t);
        }
        let hovered = signal(false);
        let start = start.clone();
        let words = move || match (shown(), kind) {
            (Some(v), Kind::Optional { none }) if v.is_empty() => none.to_owned(),
            (Some(v), _) => v,
            (None, _) => String::new(),
        };
        let faint = move || value.with(|v| v.as_deref().is_some_and(str::is_empty));
        text(words)
            .name(format!("field-value-{}-{}", label_name(&label), at.key().replace(' ', "-")))
            .max_lines(1)
            .shrink(1)
            .min_width(0)
            .underline(editable)
            .cursor(if editable { aureole::Cursor::Text } else { aureole::Cursor::Default })
            .color(move || {
                if hovered.get() && editable {
                    theme::mark()
                } else if faint() {
                    ink3()
                } else {
                    value.with(|v| v.as_deref().map_or_else(ink2, token_color))
                }
            })
            .on_hover(move |inside| hovered.set(inside))
            .on_click(start)
    });
    row().align(Align::Center).min_width(0).shrink(1).child(swatch).child(view)
}

/// 测试找一项用的名字里属性那一段（`shadow[1].color` → `shadow`）
fn label_name(label: &str) -> &str {
    label.split(['[', '.']).next().unwrap_or(label)
}

/// 指着时才出来的淡色动作（删掉这层、改成内阴影、加一层）
fn action(name: String, label: &'static str, click: impl Fn() + 'static) -> Element {
    let hovered = signal(false);
    text(label)
        .name(name)
        .font_size(12)
        .shrink(0)
        .cursor(aureole::Cursor::Pointer)
        .color(move || if hovered.get() { theme::mark() } else { ink3() })
        .on_hover(move |inside| hovered.set(inside))
        .on_click(click)
}

/// 展开的一行：字从缩进 `indent` 开始，右边的动作指着这一行时才出来；指着时整行浅底（同检查器里别的代码行）
fn part_row(name: String, indent: f32, code: Element, actions: impl Fn() -> Element + 'static) -> Element {
    let hovered = signal(false);
    row()
        .name(name)
        .height(LINE)
        .margin_x(-6)
        .padding_left(6.0 + indent)
        .padding_right(6)
        .radius(6)
        .align(Align::Center)
        .background(move || if hovered.get() { theme::hover() } else { Color::TRANSPARENT })
        .on_hover(move |inside| hovered.set(inside))
        .child(code.shrink(1).min_width(0))
        .child(rect().grow(1).min_width(8))
        .child(row().align(Align::Center).shrink(0).child_when(move || hovered.get(), actions))
}
