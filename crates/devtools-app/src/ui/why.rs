//! 属性为什么变了：元素检查器里有最近变化的属性那一行右边一个"为什么"，展开是这一次变化的来龙去脉——
//! 处理哪个事件时（时间线上的那一下）、写了哪个信号（写的那一行）、哪些派生值跟着重算、这个属性的绑定读到新值；
//! 读的是元素自己的状态（悬停、按下）时说此刻是哪个状态。下面是这个属性最近几次变化，点一次看那一次的。
//!
//! 反过来，时间线上点一次写信号，检查器列出谁跟着变了（这次写之后属性绑定读到新值的那些），点一个看那个元素。

use std::rc::Rc;

use aureole::prelude::*;
use devtools::protocol::{ChangeInfo, EventRecord, SourceLocation};

use super::inspector::{Header, blank, dot, line, seconds};
use super::theme::{self, ink2, ink3, mono, section};
use crate::model::{Model, Selection, short_file};

/// 多久以前
fn ago(model: Model, time: f64) -> String {
    let Some(now) = model.app_now() else { return seconds(time) };
    match (now - time).max(0.0) {
        a if a < 1.0 => "刚才".to_owned(),
        a if a < 60.0 => format!("{a:.1} 秒前"),
        a => format!("{:.0} 分钟前", (a / 60.0).floor()),
    }
}

/// 信号、派生值的名字：源码那一行里读到的，读不到时是那一行
pub(super) fn link_name(model: Model, location: &SourceLocation) -> String {
    model.signal_name(Some(location)).unwrap_or_else(|| location.short())
}

/// 事件写成话：`点击 button “完成”`
pub(super) fn event_words(event: &EventRecord) -> String {
    let what = match event.kind.as_str() {
        "click" => "点击",
        "pointer_down" => "按下",
        "pointer_up" => "松开",
        "pointer_enter" => "指针进来了",
        "pointer_leave" => "指针离开了",
        "pointer_move" => "指针移动",
        "key_down" => "按键",
        "text_insert" => "输入",
        "change" => "改了值",
        "commit" => "确认了值",
        "focus" => "焦点变了",
        "wheel" => "滚轮",
        other => other,
    };
    match event.path.first() {
        Some(target) => format!("{what} {}", target.label),
        None => what.to_owned(),
    }
}

/// 属性那一行右边的"为什么"：这个属性最近变过才有，点了展开、再点收起
pub fn link(model: Model, name: String) -> Element {
    let has = {
        let name = name.clone();
        memo(move || model.detail.with(|d| d.as_ref().is_some_and(|d| d.changes.iter().any(|c| c.property == name))))
    };
    row().child_keyed(move || has.get(), move |has| {
        if !has {
            return rect();
        }
        let name = name.clone();
        let open = {
            let name = name.clone();
            move || model.why_open.with(|w| w.as_ref().is_some_and(|(n, _)| *n == name))
        };
        let hovered = signal(false);
        text("为什么")
            .name(format!("why-{name}"))
            .margin_left(8)
            .font_size(12)
            .underline(true)
            .cursor(aureole::Cursor::Pointer)
            .color(move || if open() || hovered.get() { theme::mark() } else { ink3() })
            .on_hover(move |inside| hovered.set(inside))
            .on_click(move |e: &ClickEvent| {
                e.stop_propagation();
                let latest = model.changes_of(&name).first().map(|c| c.seq);
                model.why_open.update(|w| *w = if w.as_ref().is_some_and(|(n, _)| *n == name) { None } else { latest.map(|seq| (name.clone(), seq)) });
            })
    })
}

/// 展开着时属性那一行下面的来龙去脉
pub fn view(model: Model, name: String) -> Element {
    let shown = {
        let name = name.clone();
        memo(move || {
            let (open, seq) = model.why_open.get()?;
            if open != name {
                return None;
            }
            let changes = model.changes_of(&name);
            let current = changes.iter().find(|c| c.seq == seq).or(changes.first()).cloned()?;
            Some((current, changes))
        })
    };
    column().child_keyed(move || shown.get(), move |shown| match shown {
        Some((change, history)) => chain(model, &change, &history),
        None => rect(),
    })
}

/// 一步：圆点（颜色看是什么）、说的话、下面淡一点的代码，右边一个链接
struct Step {
    dot: Color,
    title: String,
    code: String,
    at: Option<(String, Box<dyn Fn()>)>,
}

fn step_view(i: usize, last: bool, step: Step) -> Element {
    let Step { dot, title, code, at } = step;
    row()
        .name(format!("why-step-{i}"))
        .gap(10)
        .align(Align::Start)
        .child(
            column()
                .width(12)
                .shrink(0)
                .align(Align::Center)
                .child(rect().size(10, 10).radius(5).margin_top(4).background(dot))
                .child_when(move || !last, || rect().width(1).height(26).background(theme::line2)),
        )
        .child(
            column()
                .grow(1)
                .min_width(0)
                .padding_bottom(if last { 0.0 } else { 8.0 })
                .child(text(title).font_size(12.5).max_lines(1))
                .children((!code.is_empty()).then(|| text(code).font_family(mono()).font_size(11.5).color(ink3).max_lines(1))),
        )
        .children(at.map(|(label, click)| theme::link(format!("why-at-{i}"), label, click).font_family(mono()).font_size(11.5).color(ink2).shrink(0)))
}

/// 一次变化的来龙去脉，和这个属性最近几次变化
fn chain(model: Model, change: &ChangeInfo, history: &[ChangeInfo]) -> Element {
    let mut steps: Vec<Step> = Vec::new();
    if let Some(write) = &change.write
        && let Some(event) = model.event_of_write(write.seq, write.time)
    {
        let seq = event.seq;
        steps.push(Step {
            dot: ink2(),
            title: event_words(&event),
            code: String::new(),
            at: Some((seconds(event.time), Box::new(move || model.select(Selection::Event(seq))))),
        });
    }
    match &change.state {
        Some(state) => steps.push(Step { dot: theme::code_name(), title: format!("元素的状态变了：此刻是{state}"), code: "样式对象按状态给的值".to_owned(), at: None }),
        None => {
            for (i, link) in change.links.iter().enumerate() {
                let name = link_name(model, &link.location);
                let (dot, title) = if link.memo { (theme::code_number(), format!("派生值 {name} 重算")) } else { (theme::code_name(), format!("写了信号 {name}")) };
                // 写的那一行（第一步是信号：写在哪），派生值是创建的那一行
                let at = if i == 0 { change.write.as_ref().map_or(link.location.clone(), |w| w.location.clone()) } else { link.location.clone() };
                let id = link.id;
                steps.push(Step { dot, title, code: String::new(), at: Some((at.short(), Box::new(move || model.select(Selection::Signal(id))))) });
            }
        }
    }
    let element = model.detail.with_untracked(|d| d.as_ref().and_then(|d| d.location.clone()));
    steps.push(Step {
        dot: theme::mark(),
        title: "属性绑定读到新值".to_owned(),
        code: format!(".{}({})", change.property, change.to),
        at: element.map(|at| (at.short(), Box::new(move || model.open_source(&at)) as Box<dyn Fn()>)),
    });
    let count = steps.len();
    let mut list = column().gap(2);
    for (i, step) in steps.into_iter().enumerate() {
        list = list.child(step_view(i, i + 1 == count, step));
    }
    let current = change.seq;
    let rows = history.iter().map(|h| {
        let seq = h.seq;
        let name = h.property.clone();
        let chosen = seq == current;
        let hovered = signal(false);
        let first = match (&h.state, h.links.first()) {
            (Some(state), _) => format!("状态：{state}"),
            (None, Some(link)) => format!("写了 {}", link_name(model, &link.location)),
            (None, None) => String::new(),
        };
        row()
            .name(format!("why-history-{seq}"))
            .height(26)
            .padding_x(6)
            .margin_x(-6)
            .radius(6)
            .gap(10)
            .align(Align::Center)
            .font_size(12)
            .cursor(aureole::Cursor::Pointer)
            .background(move || if chosen { theme::mark_soft() } else if hovered.get() { theme::hover() } else { Color::TRANSPARENT })
            .on_hover(move |inside| hovered.set(inside))
            .on_click(move || model.why_open.set(Some((name.clone(), seq))))
            .child(text(ago(model, h.time)).width(76).shrink(0).color(ink3).font_family(mono()).font_size(11.5))
            .child(text(format!("{} → {}", h.from, h.to)).font_family(mono()).font_size(11.5).max_lines(1).shrink(1).min_width(0))
            .child(rect().grow(1).min_width(6))
            .child(text(first).color(ink3).max_lines(1).shrink(0))
    });
    column()
        .name(format!("why-{}-view", change.property))
        .margin_left(16)
        .margin_top(2)
        .margin_bottom(8)
        .padding(12)
        .radius(10)
        .background(theme::band1)
        .child(
            row()
                .gap(8)
                .align(Align::Baseline)
                .margin_bottom(10)
                .child(text(format!("{} {}从 {} 变成 {}", change.property, ago(model, change.time), change.from, change.to)).font_size(12.5).font_weight(theme::SEMIBOLD).max_lines(1).shrink(1))
                .child(text("一路是这样来的").font_size(11.5).color(ink3).shrink(0)),
        )
        .child(list)
        .child(theme::hline().margin_top(10).margin_bottom(8))
        .child(
            column()
                .child(text(format!("这一行最近变过 {} 次", history.len())).font_size(12).color(ink2).margin_bottom(4))
                .children(rows),
        )
}

/// 时间线上选中的一次写：写了哪个信号、写在哪，处理哪个事件时写的，谁跟着变了
pub fn write_view(model: Model, seq: u64) -> Element {
    let Some(write) = untracked(|| model.writes.with(|w| w.iter().find(|w| w.seq == seq).cloned())) else { return blank("这次写已经滚出去了") };
    let name = untracked(|| model.signal(write.signal).map(|s| model.signal_title(&s)).or_else(|| model.signal_name(Some(&write.location))).unwrap_or_else(|| "信号".to_owned()));
    let event = untracked(|| model.event_of_write(seq, write.time));
    let signal_id = write.signal;
    let mut summary = line().child(text(seconds(write.time)));
    if let Some(event) = &event {
        let e = event.seq;
        summary = summary.child(dot()).child(text("处理")).child(theme::link("write-event", event_words(event), move || model.select(Selection::Event(e))).color(ink2));
    }
    let at = write.location.clone();
    let actions = row()
        .gap(6)
        .child(theme::small_button("write-signal", "看这个信号", move || model.select(Selection::Signal(signal_id))))
        .child(theme::small_button("write-source", "打开写的那一行", move || model.open_source(&at)));
    let place = format!("{}:{}", short_file(&write.location.file), write.location.line);
    column()
        .name("write-view")
        .child(Header { path: None, title: Box::new(move || format!("写了 {name}")), rest: Box::new(move || place.clone()), line: summary, actions }.view())
        .child(section("谁跟着变了", "这次写之后属性绑定读到新值的；指着一行应用里框出它，点了看那个元素", column().child_keyed(move || model.write_effects.get(), move |effects| downstream(model, seq, effects))))
}

fn downstream(model: Model, seq: u64, effects: Option<(u64, Rc<Vec<ChangeInfo>>)>) -> Element {
    let Some((got, changes)) = effects.filter(|(s, _)| *s == seq) else { return theme::empty("读取中…") };
    let _ = got;
    if changes.is_empty() {
        return theme::empty("没有属性跟着变（读它的没有变出新值，或者读它的不是界面的属性）");
    }
    column().children(changes.iter().enumerate().map(|(i, c)| {
        let node = c.node;
        let hovered = signal(false);
        row()
            .name(format!("downstream-{i}"))
            .min_height(28)
            .padding_x(8)
            .margin_x(-8)
            .radius(6)
            .gap(10)
            .align(Align::Center)
            .font_size(13)
            .cursor(aureole::Cursor::Pointer)
            .background(move || if hovered.get() { theme::hover() } else { Color::TRANSPARENT })
            .on_hover(move |inside| {
                hovered.set(inside);
                model.point_at(if inside { Some(node) } else { None });
            })
            .on_click(move || {
                model.point_at(None);
                model.select_element(node);
            })
            .child(text(c.label.clone()).width(180).shrink(0).max_lines(1))
            .child(text(format!(".{}", c.property)).font_family(mono()).font_size(12).color(ink2).shrink(0))
            .child(text(format!("{} → {}", c.from, c.to)).font_family(mono()).font_size(12).color(ink3).grow(1).min_width(0).max_lines(1))
    }))
}
