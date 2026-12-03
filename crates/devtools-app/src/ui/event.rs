//! 检查器里的事件：经过了谁（从外往里、到目标、再从里往外），每一步执行了哪个处理器、在哪一行登记的，谁停止了传播；
//! 事件的内容。

use aureole::prelude::*;
use devtools::protocol::{Category, EventRecord, EventStep, Phase};

use super::inspector::{Header, blank, dot, line, seconds};
use super::theme::{self, SEMIBOLD, chip, ink, ink2, ink3, kv, mono, section};
use crate::model::{Model, one_line};

/// 选中的事件
pub fn view(model: Model, seq: u64) -> Element {
    let Some(event) = untracked(|| model.event(seq)) else { return blank("这个事件已经滚出去了") };
    let target = event.path.first().map(|p| (p.id, p.label.clone()));
    let category = match event.category {
        Category::Pointer => "指针",
        Category::Keyboard => "键盘",
        Category::Focus => "焦点",
        Category::DragDrop => "拖放",
        _ => "别的",
    };
    let mut summary = line().child(text(seconds(event.time))).child(dot()).child(text(category));
    if event.repeats > 1 {
        summary = summary.child(dot()).child(text(format!("合了 {} 次", event.repeats)));
    }
    if event.stopped.is_some() {
        summary = summary.child(chip("停止了传播", false));
    } else if event.steps.is_empty() {
        summary = summary.child(chip("没人处理", true));
    }
    let actions = match target.clone() {
        Some((id, _)) => theme::small_button("show-target", "看目标元素", move || model.select_element(id)),
        None => rect(),
    };
    let kind = event.kind.clone();
    let rest = target.map(|(_, label)| format!("→ {label}")).unwrap_or_default();
    let note = if event.propagates { "先从外往里，到目标，再从里往外" } else { "只发给这个元素自己" };
    let fields = if event.fields.is_empty() { theme::empty("没有别的内容") } else { kv(event.fields.clone()) };
    column()
        .name("event-view")
        .child(Header { path: None, title: Box::new(move || kind.clone()), rest: Box::new(move || rest.clone()), line: summary, actions }.view())
        .child(section("经过了谁", note, route(model, &event)))
        .child(section("事件的内容", "", fields))
}

/// 一个位置：哪一段、路径里第几个
struct Stop {
    phase: Phase,
    index: usize,
}

/// 传播走过的每一步（捕获：根到目标的父元素；目标；冒泡：父元素到根），和每一步上执行了的处理器
fn route(model: Model, event: &EventRecord) -> Element {
    let path = &event.path;
    let mut stops: Vec<Stop> = Vec::new();
    if event.propagates {
        stops.extend((1..path.len()).rev().map(|index| Stop { phase: Phase::Capture, index }));
        stops.push(Stop { phase: Phase::Target, index: 0 });
        stops.extend((1..path.len()).map(|index| Stop { phase: Phase::Bubble, index }));
    } else {
        stops.push(Stop { phase: Phase::Target, index: 0 });
    }
    // 停止传播的那一步之后都没走到
    let stopped_at = event.stopped.as_ref().and_then(|s| stops.iter().position(|stop| stop.phase == s.phase && path.get(stop.index).is_some_and(|n| n.id == s.node)));
    let mut out = column().gap(2);
    for (i, stop) in stops.iter().enumerate() {
        let Some(node) = path.get(stop.index) else { continue };
        let reached = stopped_at.is_none_or(|at| i <= at);
        let steps: Vec<&EventStep> = event.steps.iter().filter(|s| s.node == node.id && s.phase == stop.phase).collect();
        let phase = match stop.phase {
            Phase::Capture => "捕获",
            Phase::Target => "目标",
            Phase::Bubble => "冒泡",
        };
        let target = stop.phase == Phase::Target;
        let ran = steps.iter().map(|s| s.handlers.len()).sum::<usize>();
        let status = if !reached {
            if stopped_at.is_some_and(|at| i == at + 1) { "没走到：上面停止了传播" } else { "没走到" }
        } else if ran == 0 {
            "没有处理器"
        } else {
            ""
        };
        let id = node.id;
        let indent = (path.len() - 1 - stop.index).min(6) as f32 * 12.0;
        out = out.child(
            row()
                .name(format!("route-{i}"))
                .min_height(28)
                .align(Align::Center)
                .font_size(13)
                .child(text(phase).width(44).shrink(0).font_size(12).color(move || if target { ink() } else { ink3() }).font_weight(if target { 600.0 } else { 400.0 }))
                .child(
                    theme::link(format!("route-node-{i}"), one_line(&node.label, 34), move || model.select_element(id))
                        .margin_left(indent)
                        .shrink(1)
                        .min_width(0)
                        .color(move || if reached { ink() } else { ink3() })
                        .font_weight(if target { SEMIBOLD } else { 400.0 }),
                )
                .child(text(status).font_size(12).color(ink3).margin_left(8).max_lines(1)),
        );
        for step in steps.into_iter().filter(|_| reached) {
            for (k, handler) in step.handlers.iter().enumerate() {
                let what = match (handler.builtin, handler.stopped) {
                    (false, true) => "处理了，停止传播",
                    (false, false) => "处理了",
                    (true, true) => "控件自己的，停止传播",
                    (true, false) => "控件自己的",
                };
                let method = format!("on_{}{}", event.kind, if step.phase == Phase::Capture { "_capture" } else { "" });
                let place: Element = match (&handler.location, handler.builtin) {
                    (Some(at), false) => {
                        let at = at.clone();
                        theme::link(format!("route-source-{i}-{k}"), at.short(), move || model.open_source(&at)).font_family(mono()).font_size(12).color(ink2)
                    }
                    (Some(at), true) => text(at.short()).font_family(mono()).font_size(12).color(ink3),
                    (None, _) => rect(),
                };
                let stopped = handler.stopped;
                out = out.child(
                    row()
                        .margin_left(44)
                        .margin_bottom(4)
                        .padding_x(10)
                        .padding_y(6)
                        .radius(7)
                        .gap(8)
                        .align(Align::Center)
                        .font_size(12.5)
                        // 停止了传播的那个深一档的底
                        .background(move || if stopped { theme::band2() } else { theme::band1() })
                        .child(text(method).font_family(mono()).shrink(0))
                        .child(text(what).color(ink2).grow(1).min_width(0).max_lines(1))
                        .child(place),
                );
            }
        }
        if event.stopped.as_ref().is_some_and(|s| s.builtin && s.node == node.id && s.phase == stop.phase) {
            out = out.child(text("元素自己的行为（输入框的编辑、浮层的 Esc……）停止了传播").margin_left(44).font_size(12).color(ink3));
        }
    }
    out
}
