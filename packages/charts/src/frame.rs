//! 各图表共用的外框：根容器与标题、图例行、互动舞台、空状态层、层级导航。

use aureole::prelude::*;
use aureole::{Cursor, Rect, Role};

use crate::legend::LegendPosition;
use crate::parts;

/// 对最终元素追加的调整（各图表 `ElementMethods` 攒下来的）。
pub(crate) type AfterFn = Box<dyn FnOnce(Element) -> Element>;

/// 图表最外层的容器：标题在上，正文依次往下。
pub(crate) struct ChartFrame {
    /// 根容器的名字。
    pub(crate) name: &'static str,
    /// 根容器的局部样式。
    pub(crate) style: Style,
    /// 主标题。
    pub(crate) title: Option<String>,
    /// 副标题。
    pub(crate) subtitle: Option<String>,
    /// 最后追加的调整。
    pub(crate) after: Vec<AfterFn>,
}

impl ChartFrame {
    /// 没有图例的图表：标题、正文。
    pub(crate) fn stack(mut self, body: impl IntoIterator<Item = Element>) -> Element {
        let mut root = self.root();
        if let Some(header) = self.header() {
            root = root.child(header);
        }
        root = body.into_iter().fold(root, Element::child);
        self.finish(root)
    }

    /// 有图例的图表：标题与顶部图例同一行（放不下就换行），底部图例排在正文之后。
    pub(crate) fn with_legend(
        mut self,
        position: LegendPosition,
        legend: impl Fn() -> Element,
        body: impl IntoIterator<Item = Element>,
    ) -> Element {
        let mut root = self.root();
        let header = self.header();
        if header.is_some() || position == LegendPosition::Top {
            let mut top_row = row().width(pct(100)).align(Align::End).justify(Justify::SpaceBetween).gap(12).wrap(true);
            if let Some(header) = header {
                top_row = top_row.child(header);
            }
            if position == LegendPosition::Top {
                top_row = top_row.child(legend());
            }
            root = root.child(top_row);
        }
        root = body.into_iter().fold(root, Element::child);
        if position == LegendPosition::Bottom {
            root = root.child(legend());
        }
        self.finish(root)
    }

    fn root(&self) -> Element {
        column().name(self.name).style(&parts::ROOT.style()).style(&self.style)
    }

    fn header(&mut self) -> Option<Element> {
        if self.title.is_none() && self.subtitle.is_none() {
            return None;
        }
        let mut header = column().style(&parts::HEADER.style());
        if let Some(title) = self.title.take() {
            header = header.child(text(title).style(&parts::TITLE.style()));
        }
        if let Some(subtitle) = self.subtitle.take() {
            header = header.child(text(subtitle).style(&parts::SUBTITLE.style()));
        }
        Some(header)
    }

    fn finish(self, root: Element) -> Element {
        self.after.into_iter().fold(root, |el, f| f(el))
    }
}

/// 图表的互动舞台：占满剩余空间、报告自己的位置大小，能互动时可以聚焦。
pub(crate) fn stage(name: &'static str, min_size: [f32; 2], bounds: Signal<Rect>, interactive: bool, label: String) -> Element {
    rect()
        .name(name)
        .grow(1)
        .min_width(min_size[0])
        .min_height(min_size[1])
        .report_bounds(bounds)
        .focusable(interactive)
        .cursor(if interactive { Cursor::Pointer } else { Cursor::Default })
        .accessibility_role(Role::Region)
        .accessibility_name(label)
}

/// 舞台的大小，给浮卡避让边界用。
pub(crate) fn stage_size(bounds: Signal<Rect>) -> impl Fn() -> [f32; 2] + Clone + 'static {
    move || {
        let b = bounds.get();
        [b.width, b.height]
    }
}

/// 没有数据时盖在舞台上的提示。
pub(crate) fn empty_layer(name: &'static str, has_data: Memo<bool>, label: String) -> Element {
    rect().position(px(0.0), px(0.0)).full_size(true).stack_order(15).child_when(move || !has_data.get(), move || {
        row().name(name).style(&parts::EMPTY.style()).full_size(true).child(text(label.clone()))
    })
}

/// 下钻图表顶部的层级导航：`crumbs` 给出每一级的名字和路径，点上级回到那一级。
///
/// `name` 是导航条的名字，每一项的名字是 `item_name:序号`。
pub(crate) fn breadcrumb(
    name: &'static str,
    item_name: &'static str,
    crumbs: impl Fn() -> Vec<(String, Vec<usize>)> + 'static,
    drill_to: impl Fn(Vec<usize>) + Clone + 'static,
) -> Element {
    rect().name(name).child_keyed(crumbs, move |crumbs: Vec<(String, Vec<usize>)>| {
        let mut bar = row().style(&parts::BREADCRUMB.style());
        let last = crumbs.len().saturating_sub(1);
        for (i, (label, path)) in crumbs.into_iter().enumerate() {
            if i > 0 {
                bar = bar.child(text("/").font_size(11.0).color(aureole::theme::tone(|p| p.muted)));
            }
            bar = bar.child(crumb(format!("{item_name}:{i}"), label, path, i == last, drill_to.clone()));
        }
        bar
    })
}

fn crumb(name: String, label: String, path: Vec<usize>, current: bool, drill_to: impl Fn(Vec<usize>) + 'static) -> Element {
    let tone = if current { aureole::theme::tone(|p| p.text) } else { aureole::theme::tone(|p| p.muted) };
    let item = row()
        .name(name)
        .style(&parts::BREADCRUMB_ITEM.style())
        .cursor(if current { Cursor::Default } else { Cursor::Pointer })
        .child(text(label).font_weight(if current { 600.0 } else { 400.0 }).color(tone));
    if current { item } else { item.on_click(move || drill_to(path.clone())) }
}
