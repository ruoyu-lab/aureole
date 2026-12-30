//! 检查器里的帧：主线程花在哪（输入、动画、布局、绘制、写回和副作用、交出去）、渲染线程花在哪（上传、合成层的动画、
//! 编码和提交、呈现），竖线是预算；为什么重画（整份重建还是只补了几块、谁引起的）、此刻的合成层和分组的纹理用了几次缓存；
//! 为什么布局（哪个元素、什么变了）。指着一行，应用的窗口里框出那个元素，点了选中它。

mod geometry;

use aureole::prelude::*;
use devtools::protocol::{FrameSample, PaintCauseInfo};

use super::inspector::{Header, blank, dot, line, seconds};
use super::theme::{self, chip, ink, ink2, ink3, mono, section};
use crate::model::{Model, frame_total};

/// 一段：名字、毫秒、深浅
struct Piece {
    name: &'static str,
    ms: f32,
    shade: f32,
}

fn main_pieces(frame: &FrameSample) -> Vec<Piece> {
    let Some(m) = frame.main else { return Vec::new() };
    vec![
        Piece { name: "输入", ms: m.input, shade: 0.25 },
        Piece { name: "后台结果", ms: m.tasks, shade: 0.18 },
        Piece { name: "动画", ms: m.animate, shade: 0.45 },
        Piece { name: "布局", ms: m.layout, shade: 1.0 },
        Piece { name: "绘制", ms: m.paint, shade: 0.7 },
        Piece { name: "信号和副作用", ms: m.effects, shade: 0.35 },
        Piece { name: "交出去", ms: m.submit, shade: 0.18 },
    ]
}

fn render_pieces(frame: &FrameSample) -> Vec<Piece> {
    let Some(r) = frame.render else { return Vec::new() };
    let rest = (r.total - r.upload - r.composite - r.encode - r.present).max(0.0);
    vec![
        Piece { name: "上传", ms: r.upload, shade: 0.35 },
        Piece { name: "合成层的动画", ms: r.composite, shade: 0.5 },
        Piece { name: "编码和提交", ms: r.encode, shade: 0.75 },
        Piece { name: "呈现", ms: r.present, shade: 0.2 },
        Piece { name: "别的", ms: rest, shade: 0.12 },
    ]
}

/// 选中的帧
pub fn view(model: Model, n: u64) -> Element {
    let Some(frame) = untracked(|| model.frame(n)) else { return blank("这一帧已经滚出去了") };
    let budget = untracked(|| model.budget());
    let total = frame_total(&frame);
    let over = total > budget;
    let main = main_pieces(&frame);
    let biggest = main.iter().filter(|p| p.ms > 0.05).max_by(|a, b| a.ms.total_cmp(&b.ms)).map(|p| p.name);
    let mut summary = line().child(if over { chip(format!("超出预算 {:.1} ms", total - budget), true) } else { chip(format!("预算内，还剩 {:.1} ms", budget - total), false) });
    summary = summary.child(dot()).child(text(seconds(frame.time)));
    if let Some(name) = biggest {
        summary = summary.child(dot()).child(text(format!("主线程主要花在{name}")));
    }
    if frame.main.is_none() {
        summary = summary.child(dot()).child(text("只有渲染线程画了（主线程卡着，或者只有合成层在动）"));
    }
    summary = summary.child(dot()).child(match &frame.paint {
        Some(p) if p.is_inspector_only() => chip("开发工具画框", false),
        Some(p) if p.rebuilt => chip("整份重建", true),
        Some(p) => chip(format!("只补了 {} 处", p.causes.iter().filter(|c| c.patch).count().max(1)), false),
        None => chip("主线程没重画", false),
    });
    let actions = row()
        .gap(6)
        .child(theme::small_button("previous-over", "上一个超出的", move || model.step_over_budget(false)))
        .child(theme::small_button("next-over", "下一个", move || model.step_over_budget(true)));
    let counts = format!("图元 {} · 合成层 {} · 还在动的动画 {}{}", frame.quads, frame.layers, frame.animations, if frame.repainted { " · 重画了" } else { " · 没重画" });
    let slow = untracked(|| model.slow_causes(n));
    let mut view = column()
        .name("frame-view")
        .child(Header { path: None, title: Box::new(move || format!("第 {n} 帧")), rest: Box::new(move || format!("{total:.1} ms")), line: summary, actions }.view())
        .child(geometry::view(model, n, frame.geometry.clone()))
        .child(section("主线程", format!("竖线是 {budget:.1} ms 的预算"), phases(&main, frame.main.map(|m| m.total + m.input), budget, "这一帧主线程没出帧")))
        .child(section("渲染线程", "", phases(&render_pieces(&frame), frame.render.map(|r| r.total), budget, "画面没变，没交给渲染线程")))
        .child(section(repaint_title(&frame), "指着一行，应用里框出它", repaints(model, &frame)))
        .child(section("合成层", "此刻单独成层的元素：它们的变换、透明度在渲染线程上动，不用重画", layers(model, &frame)))
        .child(section("为什么布局", if frame.laid_out { "指着一行，应用里框出它" } else { "" }, causes(model, &frame).child(text(counts).font_size(12).color(ink3).margin_top(10))));
    if !slow.is_empty() {
        let rows = slow.into_iter().enumerate().map(|(i, cause)| {
            let worst = cause.worst;
            row().gap(8).align(Align::Center)
                .child(element_row(model, format!("slow-cause-{i}"), cause.node).grow(1).min_width(0)
                    .child(text(cause.label).min_width(0).max_lines(1).grow(1))
                    .child(text(format!("{} 帧", cause.frames)).color(ink3).shrink(0)))
                .child(theme::small_button(format!("slow-frame-{i}"), format!("最慢 {:.2} ms ↗", cause.ms),
                    move || model.select(crate::model::Selection::Frame(worst))))
        });
        view = view.child(section("慢帧中的共同原因", "选中帧及之前最多 120 帧 · 耗时为整帧", column().gap(4).children(rows)));
    }
    view
}

/// 一条分段的长条（长度按预算的比例，竖线是预算）和下面每段多久
fn phases(pieces: &[Piece], total: Option<f32>, budget: f32, missing: &'static str) -> Element {
    let Some(total) = total else { return theme::empty(missing) };
    let full = (budget * 1.3).max(total).max(0.001);
    let sum: f32 = pieces.iter().map(|p| p.ms).sum::<f32>().max(0.001);
    let scale = total / sum;
    let bar = row()
        .height(26)
        .radius(6)
        .clip(true)
        .background(theme::hover)
        .children(pieces.iter().filter(|p| p.ms > 0.0).map(|p| {
            let shade = p.shade;
            rect().width(pct(p.ms * scale / full * 100.0)).height(26).background(move || ink().with_alpha(shade)).tooltip(format!("{} {:.2} ms", p.name, p.ms))
        }))
        .child(rect().width(2).inset_top(0).inset_bottom(0).inset_left(pct(budget / full * 100.0)).background(theme::mark));
    let list = column().gap(4).max_width(360).children(pieces.iter().filter(|p| p.ms > 0.001).map(|p| {
        let shade = p.shade;
        row()
            .gap(8)
            .align(Align::Center)
            .font_size(12.5)
            .child(rect().size(10, 10).radius(2).shrink(0).background(move || ink().with_alpha(shade)))
            .child(text(p.name).grow(1))
            .child(text(format!("{:.1} ms", p.ms)).font_family(mono()).color(ink2))
    }));
    column().gap(8).child(bar).child(list)
}

fn repaint_title(frame: &FrameSample) -> &'static str {
    match &frame.paint {
        Some(p) if p.rebuilt && !p.is_inspector_only() => "为什么整份重建",
        Some(p) if !p.rebuilt => "补了谁",
        _ => "重画",
    }
}

/// 指着、点一行：应用里框出这个元素，点了选中它
fn element_row(model: Model, name: String, node: Option<u64>) -> Element {
    let hovered = signal(false);
    row()
        .name(name)
        .min_height(28)
        .padding_x(8)
        .margin_x(-8)
        .radius(6)
        .gap(10)
        .align(Align::Center)
        .font_size(13)
        .cursor(if node.is_some() { aureole::Cursor::Pointer } else { aureole::Cursor::Default })
        .background(move || if hovered.get() { theme::hover() } else { Color::TRANSPARENT })
        .on_hover(move |inside| {
            hovered.set(inside);
            if node.is_some() {
                model.point_at(if inside { node } else { None });
            }
        })
        .on_click(move || {
            if let Some(id) = node {
                model.point_at(None);
                model.select_element(id);
            }
        })
}

/// 为什么重画：整份重建时是引起它的（元素、哪个属性、为什么），只补了几块时是补了的元素和属性。
/// 开发工具自己画框引起的不列，只有它时说一句
fn repaints(model: Model, frame: &FrameSample) -> Element {
    let Some(paint) = &frame.paint else {
        let note = if frame.main.is_none() { "主线程没参与：只有合成层上的动画在渲染线程上走" } else { "显示列表没变：只有合成层上的动画、滚动在渲染线程上走，或者什么都没变" };
        return column().child(theme::empty(note));
    };
    if paint.is_inspector_only() {
        return column().child(theme::empty("只是开发工具在应用里画框、闪一下引起的（不是应用的）"));
    }
    let shown: Vec<&PaintCauseInfo> = paint.causes.iter().filter(|c| !c.inspector).collect();
    let mut list = column();
    if shown.is_empty() {
        list = list.child(theme::empty("没记下原因"));
    }
    for (i, cause) in shown.iter().enumerate() {
        let what = match &cause.property {
            Some(p) => format!(".{p}"),
            None => String::new(),
        };
        let label = if cause.node.is_none() && cause.label.is_empty() { "窗口".to_owned() } else { cause.label.clone() };
        let why = if cause.why == "重新布局了" {
            "重新布局了（原因见下面的为什么布局）".to_owned()
        } else if cause.patch && paint.rebuilt {
            "能补的改动，整份重建时顺带画了".to_owned()
        } else {
            cause.why.clone()
        };
        list = list.child(
            element_row(model, format!("repaint-{i}"), cause.node)
                .child(text(label).width(180).shrink(0).max_lines(1))
                .child(text(what).font_family(mono()).font_size(12).color(ink2).shrink(0))
                .child(text(why).color(ink2).grow(1).min_width(0).max_lines(1)),
        );
    }
    let hidden = (paint.total as usize).saturating_sub(paint.causes.len());
    if hidden > 0 {
        list = list.child(text(format!("还有 {hidden} 处")).font_size(12).color(ink3).margin_top(4));
    }
    if paint.rebuilt {
        list = list.child(
            text("文字、布局、补不了的属性变了只能整份重建。偶尔一次问题不大；要是每帧都在重建，把会变的部分换成能补的属性（颜色、圆角、边框、投影），或者做成合成层上的变换、透明度动画。")
                .font_size(12)
                .color(ink3)
                .margin_top(8),
        );
    }
    list
}

/// 此刻的合成层（元素树的快照里的）和这一帧分组的纹理重画了几个、用缓存几个
fn layers(model: Model, frame: &FrameSample) -> Element {
    const SHOWN: usize = 12;
    let all: Vec<(u64, String, String)> = untracked(|| {
        model.nodes.with(|nodes| nodes.iter().filter_map(|n| Some((n.id, crate::model::node_label(n), n.layer.clone()?))).collect())
    });
    let mut list = column();
    if all.is_empty() {
        list = list.child(theme::empty("没有合成层"));
    }
    for (i, (id, label, reason)) in all.iter().take(SHOWN).enumerate() {
        list = list.child(
            element_row(model, format!("layer-{i}"), Some(*id))
                .child(text(label.clone()).width(180).shrink(0).max_lines(1))
                .child(text(reason.clone()).font_size(12).color(theme::layer).grow(1).min_width(0).max_lines(1)),
        );
    }
    if all.len() > SHOWN {
        list = list.child(text(format!("还有 {} 个", all.len() - SHOWN)).font_size(12).color(ink3).margin_top(4));
    }
    if let Some(r) = frame.render.filter(|r| r.groups_drawn + r.cache_hits > 0) {
        list = list.child(text(format!("分组的纹理：重画了 {} 个 · 用缓存 {} 个", r.groups_drawn, r.cache_hits)).font_size(12).color(ink3).margin_top(8));
    }
    list
}

/// 为什么布局：哪个元素、什么变了；鼠标经过一行在应用里框出它
fn causes(model: Model, frame: &FrameSample) -> Element {
    let Some(layout) = &frame.layout else { return column().child(theme::empty("这一帧没有布局，只是动画和重画")) };
    let mut list = column();
    if layout.causes.is_empty() {
        list = list.child(theme::empty("没记下原因"));
    }
    for (i, cause) in layout.causes.iter().enumerate() {
        let node = cause.node;
        let hovered = signal(false);
        list = list.child(
            row()
                .name(format!("cause-{i}"))
                .min_height(28)
                .padding_x(8)
                .radius(6)
                .gap(10)
                .align(Align::Center)
                .font_size(13)
                .background(move || if hovered.get() { theme::hover() } else { Color::TRANSPARENT })
                .on_hover(move |inside| {
                    hovered.set(inside);
                })
                .on_click(move || {
                    if let Some(id) = node {
                        model.select_element(id);
                    }
                })
                .child(text(cause.label.clone()).width(200).shrink(0).max_lines(1))
                .child(text(cause.why.clone()).color(ink2).grow(1).min_width(0)),
        );
    }
    if layout.total as usize > layout.causes.len() {
        list = list.child(text(format!("还有 {} 处改动", layout.total as usize - layout.causes.len())).font_size(12).color(ink3).margin_top(4));
    }
    list.child(text(format!("重新量了 {} 个带内容的元素（没变的用缓存）", layout.measured)).font_size(12).color(ink3).margin_top(6))
}
