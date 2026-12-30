//! 改一个属性的值的小输入框：深色的底、浅色的字、没有边，打开时全选，宽度跟着里面的字变（输入法正在组的字也算）。
//! 能写的值只有几个的（对齐、方向、开关……）、属性名在下面列出来：边打边筛（打的字已经是一个完整的值时只列跟它沾边的），
//! 上下键只是选（不往输入框里填、应用里也不换），Tab 补上选着的，回车定下（打了半截时用选着的那个），鼠标点一个也是定下它。
//! 选属性名时 Tab、回车定下名字，接着写值（值是空的）。数打对了马上换，上下键加一减一（透明度、缩放这些零点几的按 0.1，
//! 字重按 100；按着 Shift 十倍）。清空了定下来是这一行不要了；写错了（没有这个属性、值读不懂）不还原，那一行划掉留着。
//! 点别处和回车一样定下（选属性名时点别处是不加了），Esc 回到打开时的值。
//! 嵌套的值里的一项（[`Part`]）也用它：打对了拼回整个值马上换，打错了标红、划掉，不换（定下时留着最后打对的）。

use aureole::prelude::*;
use aureole::{Builtin, ElementHandle, Key, Modifiers, NamedKey, Overlay, Placement};

use super::theme::{self, float_shadow, ink, ink3, mono, pane};
use crate::model::Model;
use crate::nested::{self, Kind};

/// 输入框里字左右的留白（几乎贴着字）
const PAD: f32 = 2.0;

/// 改了往哪写
#[derive(Clone)]
pub enum Write {
    /// 元素上的值（盖过一切）
    Element,
    /// 样式对象在这个状态（空的是平时）下给这个元素的值
    Style(String),
    /// 元素上的状态那一节里的值（这个状态下的值，记着是在这一节里加的）
    OwnState(String),
    /// 不改值，只是选一个（例如添加属性时选属性名）：定下来时交给它（不在列表里的名字也交，写错了划掉）
    Pick(std::rc::Rc<dyn Fn(String)>),
    /// 换名字：同 `Pick`，清空了定下来也交给它（交出去空的是删掉）
    Rename(std::rc::Rc<dyn Fn(String)>),
    /// 嵌套的值里的一项：拼回整个值写过去
    Part(std::rc::Rc<Part>),
}

/// 嵌套的值里一项的字换成整个值（拆不开时是 `None`）
pub type Compose = std::rc::Rc<dyn Fn(&str) -> Option<String>>;

/// 嵌套的值里的一项（焦点环的 `width`、第二层投影的 `blur`）
pub struct Part {
    /// 整个属性：写到哪、打开时整个值是什么、打开时改过没有（Esc 回到它）
    pub whole: Target,
    /// 这一项是哪一种（打的字对不对、上下键怎么加减）
    pub kind: Kind,
    /// 这一项的字（规整过的）换成整个值
    pub compose: Compose,
    /// 这一项的颜色写法按哪一行记
    pub line: String,
}

impl Part {
    /// 写这一项：拼回整个值写过去
    pub fn write(&self, model: Model, text: &str) {
        if let Some(whole) = (self.compose)(text) {
            write_value(model, &self.whole, &whole);
        }
    }
}

impl Write {
    /// 选名字（不是改值）
    fn picking(&self) -> bool {
        matches!(self, Write::Pick(_) | Write::Rename(_))
    }
}

/// 要改的
#[derive(Clone)]
pub struct Target {
    /// 元素
    pub node: u64,
    /// 属性名
    pub prop: String,
    /// 改了往哪写
    pub write: Write,
    /// 打开时的值
    pub original: String,
    /// 能写的全部值（空的是随便写）
    pub choices: Vec<String>,
    /// 值是数（长度、大小……）：打成数时马上换
    pub numeric: bool,
    /// 打开时这个属性已经是开发工具改过的：Esc 时写回原来的值，不是还原
    pub was_edited: bool,
}

/// 往应用里写一个值（元素上的、样式对象这个状态下的、元素状态那一节的）
pub fn write_value(model: Model, target: &Target, value: &str) {
    match &target.write {
        Write::Element => model.set_property(target.node, &target.prop, value),
        Write::Style(state) => model.set_style_property(target.node, &target.prop, state, value),
        Write::OwnState(state) => model.set_own_state_value(target.node, &target.prop, state, value),
        Write::Part(part) => part.write(model, value),
        Write::Pick(_) | Write::Rename(_) => {}
    }
}

/// 回到打开时的样子：打开时已经是开发工具改过的写回原来的值，不然撤掉改动
pub fn undo(model: Model, target: &Target) {
    match (&target.write, target.was_edited) {
        (Write::Element, true) => model.set_property(target.node, &target.prop, &target.original),
        (Write::Element, false) => model.restore_property(target.node, Some(&target.prop)),
        (Write::Style(state) | Write::OwnState(state), true) => model.set_style_property(target.node, &target.prop, state, &target.original),
        (Write::Style(state) | Write::OwnState(state), false) => model.restore_style_property(target.node, &target.prop, state),
        (Write::Part(part), _) => undo(model, &part.whole),
        (Write::Pick(_) | Write::Rename(_), _) => {}
    }
}

/// 值的类型是数（数打对了马上换）
pub fn numeric_type(value_type: &str) -> bool {
    matches!(value_type, "f32" | "usize" | "i32" | "Length")
}

/// 值在 0 到 1 之间（或者是个比例）的属性：上下键按 0.1 走
const FRACTIONAL: [&str; 11] = [
    "opacity",
    "scale",
    "aspect_ratio",
    "line_height",
    "image_position_x",
    "image_position_y",
    "transform_origin_x",
    "transform_origin_y",
    "backdrop_saturation",
    "stroke_start",
    "stroke_end",
];
/// 只在 0 到 1 之间的
const UNIT: [&str; 5] = ["opacity", "stroke_start", "stroke_end", "image_position_x", "image_position_y"];

/// 不能是负的（外边距、平移、字距这些能）
fn non_negative(prop: &str) -> bool {
    FRACTIONAL.contains(&prop)
        || ["width", "height", "radius", "radius_top_left", "radius_top_right", "radius_bottom_right", "radius_bottom_left", "border_width", "blur", "backdrop_blur", "font_size", "perspective", "child_perspective", "grow", "shrink", "flow_gap"].contains(&prop)
        || ["padding", "gap", "min_", "max_"].iter().any(|p| prop.starts_with(p))
}

/// 拆成数和后面的单位（`50%` → 50、`%`）；不是数时是 `None`
fn split_number(value: &str) -> Option<(f32, &str)> {
    let v = value.trim();
    let unit = ["%", "px", "fr"].into_iter().find(|u| v.ends_with(u)).unwrap_or("");
    let number = v[..v.len() - unit.len()].trim();
    Some((number.parse::<f32>().ok().filter(|n| n.is_finite())?, unit))
}

/// 上下键：数加一步（`up` 是加）。一步是 1；零点几的属性、本来就带小数的值是 0.1；字重是 100；`big` 时十倍。
/// 写法不变（`50%` 还是百分比），小数只留到够用的位数
pub fn stepped(prop: &str, value: &str, up: bool, big: bool) -> Option<String> {
    let (n, unit) = split_number(value)?;
    let fraction = value.trim().trim_end_matches(unit).split_once('.').map_or(0, |(_, f)| f.len().min(3));
    let base = if prop == "font_weight" {
        100.0
    } else if FRACTIONAL.contains(&prop) || fraction > 0 {
        0.1
    } else {
        1.0
    };
    let size = if big && prop != "font_weight" { base * 10.0 } else { base };
    let mut next = if up { n + size } else { n - size };
    if UNIT.contains(&prop) {
        next = next.clamp(0.0, 1.0);
    } else if prop == "font_weight" {
        next = next.clamp(100.0, 900.0);
    } else if non_negative(prop) {
        next = next.max(0.0);
    }
    let places = fraction.max(if base < 1.0 { 1 } else { 0 }) as i32;
    let scale = 10f32.powi(places);
    let rounded = (next * scale).round() / scale;
    let text = format!("{:.*}", places as usize, rounded);
    let text = if text.contains('.') { text.trim_end_matches('0').trim_end_matches('.').to_owned() } else { text };
    let text = if text == "-0" { "0".to_owned() } else { text };
    Some(format!("{text}{unit}"))
}

/// 对得上的候选：开头一样的在前，含着的在后；没打字时列出全部
fn matching(choices: &[String], draft: &str) -> Vec<String> {
    let query = draft.trim().to_lowercase();
    if query.is_empty() {
        return choices.to_vec();
    }
    let mut first: Vec<String> = choices.iter().filter(|c| c.starts_with(&query)).cloned().collect();
    first.extend(choices.iter().filter(|c| !c.starts_with(&query) && c.contains(&query)).cloned());
    first
}

/// 回车定下的是哪个：上下键选过的用选着的；打的字正好是一个候选用它；打了半截用选着的（列表里第一个对得上的）；
/// 别的用打的字（空的是这一行不要了，对不上的应用不认，划掉）
fn entered(typed: &str, choices: &[String], highlighted: Option<String>, navigated: bool) -> String {
    let typed = typed.trim();
    match highlighted {
        Some(h) if navigated => h,
        _ if typed.is_empty() || choices.iter().any(|c| c == typed) => typed.to_owned(),
        Some(h) => h,
        None => typed.to_owned(),
    }
}

/// 输入框（打开时拿到焦点，全选）；`name` 是测试找它用的名字
pub fn editor(model: Model, name: &'static str, target: Target) -> Element {
    let whole = target.clone();
    let Target { node, prop, write, original, choices, numeric, was_edited: _ } = target;
    let picking = write.picking();
    // 嵌套的值里的一项：打的字对不对
    let part = match &write {
        Write::Part(part) => Some(part.kind),
        _ => None,
    };
    let wrong = memo(move || part.is_some_and(|kind| model.draft.with(|d| nested::check(kind, d).is_err())));
    // 选着第几个；上下键选过（回车用选着的，不管打的字）
    let index = signal(0_usize);
    let navigated = stored_value(false);
    // 改过值（应用里已经换了）：Esc 要回到原来的
    let touched = stored_value(false);
    let choices = std::rc::Rc::new(choices);
    // 改值时，输入框里还是打开时的值：列出全部（选着现在的）；别的时候按打的字筛
    let options = {
        let (choices, original) = (choices.clone(), original.clone());
        memo(move || model.draft.with(|d| if !picking && d == &original { choices.to_vec() } else { matching(&choices, d) }))
    };
    let apply = {
        let whole = whole.clone();
        move |value: &str| {
            // 选名字：不马上换什么
            if picking {
                return;
            }
            write_value(model, &whole, value);
            touched.set(true);
        }
    };
    // 打的字变了：选着的回到第一个（还是打开时的值时选着它）；打的是一个候选、是一个数：应用里马上换
    {
        let (choices, apply, original) = (choices.clone(), apply.clone(), original.clone());
        Effect::new(move || {
            let draft = model.draft.get();
            navigated.set(false);
            let at = if draft == original { untracked(|| options.with(|o| o.iter().position(|c| *c == draft))).unwrap_or(0) } else { 0 };
            index.set(at);
            // 改回打开时的值也要换回去（之前换过别的）
            if draft == original && !touched.get() {
                return;
            }
            let value = draft.trim();
            let live = match part {
                // 随便写的（轨道、网格线）打了半截应用不认：定下时才写
                Some(kind) => kind != Kind::Text && nested::check(kind, value).is_ok(),
                None => choices.iter().any(|c| c == value) || (numeric && split_number(value).is_some()),
            };
            if live {
                apply(value);
            }
        });
    }
    // 这个输入框的名目：失去焦点时只关自己（选了名字马上打开的下一个不关）
    let mine = model.editing.get_untracked();
    let close = move || model.editing.set(None);
    // 定下一个值：空的是这一行不要了
    let finish = {
        let (apply, original, write, prop, line) = (apply.clone(), original.clone(), write.clone(), prop.clone(), mine.clone());
        std::rc::Rc::new(move |value: String| {
            let value = value.trim().to_owned();
            match &write {
                Write::Part(p) => {
                    // 打错了：留着最后一次打对的
                    if nested::check(p.kind, &value).is_ok() {
                        if p.kind == Kind::Color {
                            model.note_typed_color(node, &p.line, &value);
                        }
                        if value != original || touched.get() {
                            apply(&value);
                        }
                    }
                    close();
                }
                Write::Rename(rename) => {
                    // 先关上再交出去：交出去的可能马上打开下一个输入框
                    close();
                    if value != original {
                        rename(value);
                    }
                }
                Write::Pick(pick) => {
                    close();
                    if !value.is_empty() {
                        pick(value);
                    }
                }
                // 本来就没有、也没写：什么都不用做（加属性时写值写了个空的）
                _ if value.is_empty() && original.is_empty() && !touched.get() => close(),
                // 文字清空了就是空的文字
                _ if value.is_empty() && prop != "text" => {
                    close();
                    match &write {
                        Write::Style(state) | Write::OwnState(state) => model.restore_style_property(node, &prop, state),
                        _ => model.clear_property(node, &prop),
                    }
                }
                _ => {
                    // 打的是颜色：这一行以后按打的写法显示（`rgb(…)` 就一直是 rgb）
                    let line = match &write {
                        Write::Element => Some(format!("元素 {prop}")),
                        _ => line.clone(),
                    };
                    if let Some(line) = line {
                        model.note_typed_color(node, &line, &value);
                    }
                    if value != original || touched.get() {
                        apply(&value);
                    }
                    close();
                }
            }
        })
    };
    let highlighted = move || options.with_untracked(|o| o.get(index.get_untracked()).cloned());
    let submit = {
        let (finish, choices) = (finish.clone(), choices.clone());
        move |typed: String| finish(entered(&typed, &choices, highlighted(), navigated.get()))
    };
    let cancel = move || {
        if touched.get() {
            undo(model, &whole);
        }
        close();
    };
    // 点别处：和回车一样定下打的字（不用选着的）；选属性名时是不加了
    let blur = {
        let (finish, original, write) = (finish.clone(), original.clone(), write.clone());
        move || {
            let typed = model.draft.get_untracked();
            match &write {
                Write::Pick(_) => close(),
                _ if typed == original && !touched.get() => close(),
                _ => finish(typed),
            }
        }
    };
    let keys = {
        let (cancel, prop, finish) = (cancel.clone(), prop.clone(), finish.clone());
        move |e: &KeyEvent| {
            let count = options.with_untracked(Vec::len);
            let step = |delta: isize| {
                let next = (index.get_untracked() as isize + delta).rem_euclid(count as isize) as usize;
                index.set(next);
                navigated.set(true);
            };
            match &e.key {
                Key::Named(key @ (NamedKey::ArrowUp | NamedKey::ArrowDown)) if count > 0 => {
                    // 只是选：输入框里的字不动，应用里也不换
                    e.stop_propagation();
                    e.prevent_builtin(Builtin::ARROWS);
                    step(if *key == NamedKey::ArrowDown { 1 } else { -1 });
                }
                Key::Named(key @ (NamedKey::ArrowUp | NamedKey::ArrowDown)) if numeric => {
                    // 数：加一步减一步，应用里马上换（上面的 Effect 换）
                    let (up, big) = (*key == NamedKey::ArrowUp, e.modifiers.contains(Modifiers::SHIFT));
                    let next = model.draft.with_untracked(|d| match part {
                        Some(kind) => nested::step(kind, d, up, big),
                        None => stepped(&prop, d, up, big),
                    });
                    if let Some(next) = next {
                        e.stop_propagation();
                        // 插入点不跟着上下键跳到开头、末尾
                        e.prevent_builtin(Builtin::ARROWS);
                        model.draft.set(next);
                    }
                }
                Key::Named(NamedKey::Tab) if count > 0 => {
                    // 补上选着的：选名字时定下它、接着写值；改值时填进输入框（应用里马上换），接着改
                    e.stop_propagation();
                    e.prevent_builtin(Builtin::TAB);
                    if let Some(value) = highlighted() {
                        if picking { finish(value) } else { model.draft.set(value) }
                    }
                }
                Key::Named(NamedKey::Tab) if picking => {
                    // 列表里没有对得上的：照打的定下（写错了划掉）
                    e.stop_propagation();
                    e.prevent_builtin(Builtin::TAB);
                    finish(model.draft.get_untracked());
                }
                Key::Named(NamedKey::Escape) => {
                    e.stop_propagation();
                    cancel();
                }
                _ => {}
            }
        }
    };
    let handle = FocusHandle::new();
    let has_choices = !choices.is_empty();
    let hint = match &write {
        Write::Rename(_) => "↑↓ 选 · Tab、回车换名字 · 清空回车删掉 · Esc 取消",
        Write::Pick(_) => "↑↓ 选 · Tab、回车定下 · Esc 取消",
        Write::Part(_) => "↑↓ 选 · Tab 补上 · 回车定下 · Esc 回到打开时",
        _ => "↑↓ 选 · Tab 补上 · 回车定下 · Esc 还原",
    };
    // 宽度跟着里面的字（输入法正在组的字也算），字左右留白一样；高是一行
    let field = text_field(model.draft)
        .name(name)
        .width(auto())
        .min_width(12)
        .max_width(420)
        .height(18)
        .padding_x(PAD)
        .padding_y(1)
        .radius(3)
        .font_family(mono())
        .font_size(12.8)
        .line_height(1.25)
        // 嵌套的值里的一项打错了：标红、划掉
        .background(move || if wrong.get() { theme::warn() } else { ink() })
        .strikethrough(move || wrong.get())
        .border_width(0)
        .color(pane)
        .selection_color(move || pane().with_alpha(0.3))
        .select_on_focus(true)
        .focus_handle(handle)
        .on_mount(move || handle.focus())
        .on_submit(submit)
        .on_key_down(keys)
        .on_focus(move |focused| {
            if !focused && model.editing.with_untracked(|e| e.is_some() && *e == mine) {
                blur();
            }
        });
    // 点一个候选：定下它
    let choose: std::rc::Rc<dyn Fn(String)> = std::rc::Rc::new(move |v: String| finish(v));
    row()
        .shrink(0)
        .align(Align::Center)
        .child(field)
        .overlay(
            move || has_choices && options.with(|o| !o.is_empty()),
            Overlay::new(move || suggestions(options, index, choose.clone(), hint)).placement(Placement::bottom().start()).offset(4).passthrough(false),
        )
}

/// 下面的候选：选着的那个是浅灰的底（上下键选到看不见的地方时滚过去）；点一个就用它。按下时焦点留在输入框里
fn suggestions(options: Memo<Vec<String>>, index: Signal<usize>, choose: std::rc::Rc<dyn Fn(String)>, hint: &'static str) -> Element {
    let list = column().child_keyed(move || options.get(), move |list| {
        let choose = choose.clone();
        column().children(list.into_iter().enumerate().map(move |(i, value)| {
            let chosen = move || index.get() == i;
            let (pick, choose) = (value.clone(), choose.clone());
            let handle = ElementHandle::new();
            Effect::new(move || {
                if chosen() {
                    handle.jump_into_view();
                }
            });
            row()
                .name(format!("suggestion-{value}"))
                .element_handle(handle)
                .height(24)
                .padding_x(8)
                .radius(5)
                .align(Align::Center)
                .cursor(aureole::Cursor::Pointer)
                .background(move || if chosen() { theme::hover() } else { Color::TRANSPARENT })
                .on_hover(move |inside| {
                    if inside {
                        index.set(i);
                    }
                })
                .on_click(move || choose(pick.clone()))
                .child(text(value.clone()).max_lines(1).color(ink))
        }))
    });
    column()
        .name("suggestions")
        .min_width(120)
        .padding(4)
        .radius(9)
        .background(theme::float)
        .shadow(float_shadow)
        .font_family(mono())
        .font_size(12.5)
        // 按在候选上：焦点不离开输入框（不然输入框以为点了别处，先关上了）
        .on_pointer_down(|e: &PointerEvent| e.prevent_builtin(Builtin::FOCUS))
        // 候选多时（属性名）只露出一段，滚着看
        .child(scroll_y_fit(list).max_height(264))
        .child(text(hint).font_family(theme::mono()).font_size(10.5).color(ink3).padding_x(8).padding_top(4))
}
