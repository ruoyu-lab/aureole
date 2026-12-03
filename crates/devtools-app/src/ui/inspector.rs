//! 检查器：选中的那一个。顶上是它是什么（路径、名字、在哪一行、操作），下面一节一节，每节一条细线隔开。

use aureole::prelude::*;

use super::theme::{self, SEMIBOLD, hline, ink, ink2, ink3};
use super::{animation, element, event, frame, signal, why};
use crate::model::{Left, Model, Selection};

/// 检查器：跟着选中的换。元素顶上的页签不跟着滚（元素自己分出页签那一条和下面滚的部分），别的整页滚
pub fn view(model: Model) -> Element {
    column().name("inspector").min_height(0).child_keyed(move || (model.selection.get(), model.left.get()), move |(selection, page)| match selection {
        Selection::None if page == Left::Signals => scrolled(blank("在左边选一个信号，看它的值、谁在读、在哪写")),
        Selection::None => scrolled(blank("在左边的结构里选一个元素，或者点“在应用里选取”到应用的窗口里点一个")),
        Selection::Element(id) => element::view(model, id).grow(1).min_height(0),
        Selection::Event(seq) => scrolled(event::view(model, seq)),
        Selection::Frame(n) => scrolled(frame::view(model, n)),
        Selection::Animation(seq) => scrolled(animation::view(model, seq)),
        Selection::Signal(id) => scrolled(signal::view(model, id)),
        Selection::Write(seq) => scrolled(why::write_view(model, seq)),
        // 控制台那一页没有检查器（点开的详情在列表里）
        Selection::Console(_) => column(),
    })
}

/// 占满检查器剩下的高、能上下滚的一块
pub fn scrolled(content: Element) -> Element {
    scroll_y(content).grow(1).min_height(0).scrollbar_color(theme::line2)
}

/// 没东西看
pub fn blank(message: &'static str) -> Element {
    column().padding_x(20).padding_y(18).child(theme::empty(message))
}

/// 顶上一块：`path` 是路径那一行（可以没有），标题（种类和淡一点的名字），下面一行说明，右边是操作
pub struct Header {
    /// 路径
    pub path: Option<Element>,
    /// 标题前半（粗）
    pub title: Box<dyn Fn() -> String>,
    /// 标题后半（淡）
    pub rest: Box<dyn Fn() -> String>,
    /// 说明那一行
    pub line: Element,
    /// 右边的按钮
    pub actions: Element,
}

impl Header {
    /// 画出来
    pub fn view(self) -> Element {
        column()
            .child(
                column()
                    .name("inspector-header")
                    .padding_x(20)
                    .padding_y(14)
                    .gap(8)
                    .children(self.path)
                    .child(
                        row()
                            .gap(12)
                            .align(Align::Start)
                            .child(
                                column()
                                    .grow(1)
                                    .min_width(0)
                                    .gap(6)
                                    .child(
                                        row()
                                            .gap(8)
                                            .align(Align::Baseline)
                                            .min_width(0)
                                            .child(text(self.title).font_size(21).font_weight(SEMIBOLD).max_lines(1).shrink(0))
                                            .child(text(self.rest).font_size(21).font_weight(450.0).color(ink2).max_lines(1).shrink(1).min_width(0)),
                                    )
                                    .child(self.line.font_size(13).color(ink2)),
                            )
                            .child(self.actions.shrink(0)),
                    ),
            )
            .child(hline())
    }
}

/// 说明那一行：几段，中间用点隔开
pub fn line() -> Element {
    row().gap(8).align(Align::Center).wrap(true).min_width(0)
}

/// 说明里的分隔点
pub fn dot() -> Element {
    text("·").color(ink3)
}

/// 检查器里的一行：左边时刻，中间说明，右边淡色的（"最近"、"谁在读"）；点了做 `click`
pub fn activity(name: impl Into<String>, time: impl IntoProp<String>, what: impl IntoProp<String>, note: impl IntoProp<String>, click: impl Fn() + 'static) -> Element {
    let hovered = signal(false);
    let name = name.into();
    row()
        .name(name.clone())
        .min_height(30)
        .padding_x(8)
        .radius(6)
        .gap(8)
        .align(Align::Center)
        .font_size(13)
        .cursor(aureole::Cursor::Pointer)
        .background(move || if hovered.get() { theme::hover() } else { Color::TRANSPARENT })
        .on_hover(move |inside| hovered.set(inside))
        .on_click(click)
        // 时间一列至少 46 宽，长了（"179 秒前"）跟着变宽，不折行
        .child(text(time).name(format!("{name}-time")).min_width(46).shrink(0).max_lines(1).font_family(theme::mono()).font_size(11.5).color(ink3))
        .child(text(what).grow(1).min_width(0).max_lines(1).color(ink))
        .child(text(note).shrink(0).max_lines(1).font_size(12).color(ink2))
}

/// 秒数写成 `3.4s`
pub fn seconds(t: f64) -> String {
    format!("{t:.1}s")
}
