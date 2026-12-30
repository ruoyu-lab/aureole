//! 检查器里的信号：名字和类型，建在哪一行、几处在读、写过（算过、跑过）几次；现在的值（能改的点了直接改，
//! 右上角复制）；关系：它读的 → 它 → 谁在读，中间连着线（属性绑定写成哪个元素的哪个属性，点了看那个元素，
//! 别的点了看那个信号）；写入：最近 30 秒每一次写一根竖线，下面是最近几次写在哪一行。
//! 一节一节之间只留空，不画线。

use aureole::prelude::*;
use aureole::{Key, NamedKey};
use devtools::protocol::{SignalKind, SignalLink};

use super::element::focused;
use super::inspector::activity;
use super::left::kind_glyph;
use super::theme::{self, SEMIBOLD, icon, ink, ink2, ink3, mono, pane};
use crate::model::{Model, Selection, short_type};

/// 关系图里一个的高、之间的空、列头的高、中间那个的高、连线那一段的宽
const PILL: f32 = 26.0;
const GAP: f32 = 6.0;
const HEAD: f32 = 18.0;
const ME: f32 = 30.0;
const LINK: f32 = 56.0;
/// 写入那一条看多少秒
const WINDOW: f64 = 30.0;

/// 选中的信号
pub fn view(model: Model, id: u64) -> Element {
    let detail = move || model.signal_detail.get().filter(|d| d.info.id == id);
    let info = move || detail().map(|d| d.info.clone()).or_else(|| model.signal(id));
    let is = move |kind: SignalKind| info().is_some_and(|i| i.kind == kind);
    let hint = move || {
        info().map_or_else(String::new, |i| match i.kind {
            _ if i.editable => "点值直接改，回车写回去".to_owned(),
            SignalKind::Memo => "派生值：跟着它读的变".to_owned(),
            _ => "这个类型没登记改值的写法".to_owned(),
        })
    };
    let name = move || info().map(|i| model.signal_title(&i)).unwrap_or_else(|| "信号".to_owned());
    column()
        .name("signal-view")
        .padding_x(24)
        .padding_top(20)
        .padding_bottom(28)
        .gap(26)
        .child(header(model, id))
        .child_when(move || !is(SignalKind::Effect), move || part("现在的值", hint, value(model, id)))
        .child(part("关系", move || format!("它读的 → {} → 谁在读", name()), graph(model, id)))
        .child_when(move || model.signal_detail.with(|s| s.as_ref().is_some_and(|g| g.info.id == id && (g.truncated || !g.edges.is_empty()))), move || indirect(model, id))
        .child_when(move || is(SignalKind::Signal), move || part("写入", "最近 30 秒，时间线“信号”那一道是全部", writes(model, id)))
}

/// 一节：小标题一行（右边淡色的说明），下面是内容
fn part(title: &'static str, note: impl IntoProp<String>, content: Element) -> Element {
    column()
        .gap(10)
        .child(
            row()
                .gap(12)
                .align(Align::Baseline)
                .child(text(title).font_size(12).font_weight(600.0).color(ink2).shrink(0))
                .child(rect().grow(1))
                .child(text(note).font_size(12).color(ink3).max_lines(1).shrink(1).min_width(0)),
        )
        .child(content)
}

/// 顶上：名字（粗）和类型（等宽、淡），下面一行建在哪、几处在读、写过几次
fn header(model: Model, id: u64) -> Element {
    let detail = move || model.signal_detail.get().filter(|d| d.info.id == id);
    let info = move || detail().map(|d| d.info.clone()).or_else(|| model.signal(id));
    let title = move || info().map(|i| model.signal_title(&i)).unwrap_or_else(|| "信号".to_owned());
    let rest = move || {
        let Some(i) = info() else { return String::new() };
        let kind = match i.kind {
            SignalKind::Signal => "Signal",
            SignalKind::Memo => "Memo",
            SignalKind::Effect => "Effect",
            SignalKind::Stored => "StoredValue",
        };
        match i.type_name {
            Some(ty) if model.signal_name(i.location.as_ref()).is_some() && i.kind != SignalKind::Effect => format!("{kind}<{}>", short_type(&ty)),
            _ => kind.to_owned(),
        }
    };
    let number = |n: Box<dyn Fn() -> String>, after: &'static str| row().gap(4).align(Align::Baseline).child(text(n).font_family(mono()).font_weight(600.0).color(ink)).child(text(after));
    let counted = move || info().map(|i| if i.kind == SignalKind::Signal { i.writes } else { i.runs }).unwrap_or_default();
    let verb = move || match info().map(|i| i.kind) {
        Some(SignalKind::Memo) => "算过",
        Some(SignalKind::Effect) => "跑过",
        _ => "写过",
    };
    column()
        .gap(6)
        .child(
            row()
                .gap(10)
                .align(Align::Baseline)
                .wrap(true)
                .child(text(title).font_size(21).font_weight(SEMIBOLD).max_lines(1))
                .child(text(rest).font_family(mono()).font_size(13).color(ink3).max_lines(1)),
        )
        .child(
            row()
                .gap(16)
                .align(Align::Center)
                .wrap(true)
                .font_size(12.5)
                .color(ink2)
                .child(row().child_keyed(move || info().and_then(|i| i.location), move |at| match at {
                    Some(at) => {
                        let short = at.short();
                        theme::link("signal-source", short, move || model.open_source(&at)).font_family(mono()).font_size(12).color(ink2)
                    }
                    None => text("不知道哪一行").color(ink3),
                }))
                .child(number(Box::new(move || info().map(|i| i.readers).unwrap_or_default().to_string()), "处在读"))
                .child(row().gap(4).align(Align::Baseline).child(text(verb)).child(text(move || counted().to_string()).font_family(mono()).font_weight(600.0).color(ink)).child(text("次"))),
        )
}

/// 现在的值：浅灰的一块，完整的值；能改的点了换成黑底白字的输入框，回车写回去，Esc 取消；右上角复制
fn value(model: Model, id: u64) -> Element {
    let info = move || model.signal_detail.get().filter(|d| d.info.id == id).map(|d| d.info.clone());
    let shown = move || match info() {
        Some(i) => i.value.unwrap_or_else(|| "（这个类型没登记显示的写法：用 aureole::devtools::show_value 登记）".to_owned()),
        None if model.signal_detail_at.get().is_some() => "这个信号已释放".to_owned(),
        None => "读取中…".to_owned(),
    };
    let editable = move || info().is_some_and(|i| i.editable);
    // 改的时候还是同一个框（同样的留白、同样的字），框的大小由一段看不见的同样的字撑着，输入框铺在上面：大小一点不变
    let value_text = |content: Element| content.font_family(mono()).font_size(12.8).line_height(1.65).max_lines(14);
    column().child_keyed(move || model.signal_editing.get(), move |editing| {
        if editing {
            let area = text_area(model.signal_draft)
                .name("signal-editor")
                .inset_left(0)
                .inset_top(0)
                .full_size(true)
                .min_height(0)
                .padding(0)
                .radius(0)
                .font_family(mono())
                .font_size(12.8)
                .line_height(1.65)
                .background(Color::TRANSPARENT)
                .border_width(0)
                .color(ink)
                .submit_key(SubmitKey::Enter)
                .select_on_focus(true)
                .on_submit(move |value: String| {
                    model.set_signal(id, &value);
                    model.signal_editing.set(false);
                })
                .on_key_down(move |e: &KeyEvent| {
                    if e.key == Key::Named(NamedKey::Escape) {
                        e.stop_propagation();
                        model.signal_editing.set(false);
                    }
                })
                .on_focus(move |on| {
                    if !on {
                        model.signal_editing.set(false);
                    }
                });
            let sizer = value_text(text(move || model.signal_draft.with(|d| if d.is_empty() { " ".to_owned() } else { d.clone() }))).color(Color::TRANSPARENT);
            return column()
                .name("signal-value-box")
                .padding_left(14)
                .padding_right(44)
                .padding_y(12)
                .radius(9)
                .background(theme::fill_focus)
                .child(column().child(sizer).child(focused(area)));
        }
        let hovered = signal(false);
        let copy = {
            let hovered = signal(false);
            rect()
                .name("copy-value")
                .inset_top(8)
                .inset_right(8)
                .size(24, 24)
                .radius(6)
                .align(Align::Center)
                .justify(Justify::Center)
                .cursor(aureole::Cursor::Pointer)
                .tooltip("复制值")
                .color(move || if hovered.get() { ink() } else { ink3() })
                .background(move || if hovered.get() { pane() } else { Color::TRANSPARENT })
                .on_hover(move |inside| hovered.set(inside))
                .on_click(move |e: &ClickEvent| {
                    e.stop_propagation();
                    if let Some(value) = model.signal_detail.with_untracked(|d| d.as_ref().and_then(|d| d.info.value.clone())) {
                        model.copy(value, "复制了值");
                    }
                })
                .child(icon(icon::COPY, 14.0))
        };
        column()
            .name("signal-value-box")
            .padding_left(14)
            .padding_right(44)
            .padding_y(12)
            .radius(9)
            .background(move || if editable() && hovered.get() { theme::fill() } else { theme::band1() })
            .cursor(move || if editable() { aureole::Cursor::Text } else { aureole::Cursor::Default })
            .on_hover(move |inside| hovered.set(inside))
            .on_click(move || {
                if editable() {
                    let value = untracked(info).and_then(|i| i.value).unwrap_or_default();
                    batch(|| {
                        model.signal_draft.set(value);
                        model.signal_editing.set(true);
                    });
                }
            })
            .child(
                value_text(text(shown))
                    .name("signal-value")
                    .selectable(move || !editable())
                    .color(move || if shown().starts_with('"') { theme::code_string() } else { ink() }),
            )
            .child(copy)
    })
}

/// 一列的高：列头、空、`n` 个（没有时是一行"没有"）
fn column_height(n: usize) -> f32 {
    let n = n.max(1) as f32;
    HEAD + GAP + n * PILL + (n - 1.0) * GAP
}

/// 关系：左边它读的（靠右），中间它，右边谁在读（靠左），中间两段画连线。三列竖着居中，
/// 每个的位置按固定的高算出来，连线画在两段空里
fn graph(model: Model, id: u64) -> Element {
    let sources = memo(move || model.signal_detail.with(|d| d.as_ref().filter(|d| d.info.id == id).map(|d| d.sources.clone()).unwrap_or_default()));
    let readers = memo(move || model.signal_detail.with(|d| d.as_ref().filter(|d| d.info.id == id).map(|d| d.readers.clone()).unwrap_or_default()));
    let counts = memo(move || (sources.with(Vec::len), readers.with(Vec::len)));
    let height = move || {
        let (s, r) = counts.get();
        column_height(s).max(column_height(r)).max(HEAD + GAP + ME)
    };
    let me = {
        let info = move || model.signal_detail.get().filter(|d| d.info.id == id).map(|d| d.info.clone()).or_else(|| model.signal(id));
        let kind = untracked(info).map_or(SignalKind::Signal, |i| i.kind);
        row()
            .name("signal-me")
            .height(ME)
            .padding_left(6)
            .padding_right(12)
            .gap(7)
            .radius(7)
            .align(Align::Center)
            .background(ink)
            .color(pane)
            .font_family(mono())
            .font_size(12.5)
            .child(kind_glyph(kind, 16.0, move || pane().with_alpha(0.18), pane))
            .child(text(move || info().map(|i| model.signal_title(&i)).unwrap_or_default()).max_lines(1))
    };
    let side = |title: &'static str, end: bool, list: Memo<Vec<SignalLink>>, none: &'static str| {
        column()
            .grow(1)
            .basis(0)
            .min_width(0)
            .gap(GAP)
            .align(if end { Align::End } else { Align::Start })
            .child(text(title).height(HEAD).font_size(11.5).color(ink3))
            .child(column().gap(GAP).align(if end { Align::End } else { Align::Start }).child_keyed(move || list.get(), move |links| {
                if links.is_empty() {
                    return column().child(text(none).height(PILL).font_size(12).color(ink3));
                }
                column().gap(GAP).align(if end { Align::End } else { Align::Start }).children(links.into_iter().map(move |link| pill(model, link)))
            }))
    };
    row()
        .name("signal-graph")
        .align(Align::Center)
        .child(side("它读的", true, sources, "不读别的"))
        .child(links(counts, height, true))
        .child(column().shrink(0).gap(GAP).child(rect().height(HEAD)).child(me))
        .child(links(counts, height, false))
        .child(side("谁在读", false, readers, "没有谁读它"))
}

/// 中间一段的连线：`left` 是它读的那边（每个连到中间），不然是中间连到每个读它的
fn links(counts: Memo<(usize, usize)>, height: impl Fn() -> f32 + Copy + 'static, left: bool) -> Element {
    canvas(move |cx| {
        let (sources, readers) = counts.get();
        let [w, h] = cx.size();
        let total = height();
        let center = |colh: f32| (total - colh) / 2.0;
        let me = center(HEAD + GAP + ME) + HEAD + GAP + ME / 2.0;
        let n = if left { sources } else { readers };
        let top = center(column_height(n)) + HEAD + GAP;
        let mut path = String::new();
        for i in 0..n {
            let y = top + i as f32 * (PILL + GAP) + PILL / 2.0;
            let (y0, y1) = if left { (y, me) } else { (me, y) };
            let mid = w / 2.0;
            path.push_str(&format!("M0 {y0} C{mid} {y0} {mid} {y1} {w} {y1} "));
        }
        if !path.is_empty() && h > 0.0 {
            cx.stroke_path(&VectorPath::svg(&path), Stroke::new(1.3), theme::line2());
        }
    })
    .width(LINK)
    .height(move || px(height()))
    .shrink(0)
}

/// 关系里的一个：信号是种类的字母和名字，点了看那个信号；属性绑定是哪个元素的哪个属性，点了看那个元素
fn pill(model: Model, link: SignalLink) -> Element {
    let hovered = signal(false);
    let base = row()
        .name(format!("reader-{}", link.id))
        .height(PILL)
        .padding_left(5)
        .padding_right(10)
        .gap(7)
        .radius(7)
        .align(Align::Center)
        .max_width(260)
        .font_family(mono())
        .font_size(12)
        .color(ink)
        .cursor(aureole::Cursor::Pointer)
        .background(move || if hovered.get() { theme::fill_focus() } else { theme::fill() })
        .on_hover(move |inside| hovered.set(inside));
    match link.binding {
        Some(binding) => {
            let element = binding.element;
            let label = if binding.label.is_empty() { model.element_label(element) } else { binding.label.clone() };
            base.on_click(move || model.select_element(element))
                .child(rect().size(16, 16).radius(4).shrink(0).align(Align::Center).justify(Justify::Center).background(pane).color(ink3).child(rect().size(8, 8).radius(1.5).background(ink3)))
                .child(text(label).max_lines(1).shrink(1).min_width(0))
                .child(text(format!(".{}", binding.what)).color(ink3).shrink(0))
        }
        None => {
            let target = link.id;
            let name = model.signal_name(link.location.as_ref()).unwrap_or_else(|| {
                let kind = match link.kind {
                    SignalKind::Memo => "派生值",
                    SignalKind::Effect => "副作用",
                    SignalKind::Stored => "存值",
                    SignalKind::Signal => "信号",
                };
                let at = link.location.as_ref().map_or_else(|| format!("#{target}"), |at| at.short());
                format!("{kind} · {at}")
            });
            base.on_click(move || model.select(Selection::Signal(target))).child(kind_glyph(link.kind, 16.0, pane, ink2)).child(text(name).max_lines(1).shrink(1).min_width(0))
        }
    }
}

/// 多久以前：一分钟以内按秒，再往前按分钟、小时
fn ago_words(ago: f64) -> String {
    match ago {
        a if a < 1.0 => "刚才".to_owned(),
        a if a < 60.0 => format!("{a:.0} 秒前"),
        a if a < 3600.0 => format!("{:.0} 分钟前", (a / 60.0).floor()),
        a => format!("{:.0} 小时前", (a / 3600.0).floor()),
    }
}

/// 写入：最近 30 秒的每一次写一根竖线（刚写的是强调色），下面是最近几次写在哪一行（点了在编辑器里打开）
fn writes(model: Model, id: u64) -> Element {
    let strip = canvas(move |cx| {
        model.tick.get();
        let [w, h] = cx.size();
        let Some(end) = model.timeline_end() else { return };
        model.writes.with(|all| {
            for write in all.iter().filter(|wr| wr.signal == id && wr.time >= end - WINDOW && wr.time <= end) {
                let x = (1.0 - ((end - write.time) / WINDOW) as f32) * (w - 2.0);
                let color = if end - write.time < 1.5 { theme::mark() } else { ink3() };
                cx.fill_round_rect(x, 7.0, 2.0, h - 14.0, 1.0, color);
            }
        });
    })
    .name("write-strip")
    .full_width(true)
    .height(30);
    let labels = row().margin_top(4).margin_bottom(6).font_family(mono()).font_size(10.5).color(ink3).child(text("30 秒前")).child(rect().grow(1)).child(text("现在"));
    // 应用每次发来的"几秒前"都不一样：列表只按写在哪几行重建，几秒前各行自己跟着变（不然每秒整个换一遍，指着的那一行一闪一闪）
    let places = memo(move || model.signal_detail.with(|d| d.as_ref().filter(|d| d.info.id == id).map(|d| d.recent_writes.iter().map(|w| w.location.clone()).collect::<Vec<_>>()).unwrap_or_default()));
    let list = column().child_keyed(
        move || places.get(),
        move |places| {
            if places.is_empty() {
                return column().child(theme::empty("还没写过。到应用里改一改。"));
            }
            column().children(places.into_iter().enumerate().map(move |(i, at)| {
                let ago = move || {
                    model.slow_tick.get();
                    let elapsed = model.signal_detail_at.get().map_or(0.0, |at| (aureole::host::clock::now() - at).max(0.0));
                    model.signal_detail.with(|d| d.as_ref().and_then(|d| d.recent_writes.get(i)).map(|w| ago_words(w.ago + elapsed)).unwrap_or_default())
                };
                let note = if at.framework { "控件写回的".to_owned() } else { String::new() };
                let short = at.short();
                activity(format!("write-{i}"), ago, short, note, move || model.open_source(&at)).font_family(mono())
            }))
        },
    );
    column().child(rect().radius(8).background(theme::band1).clip(true).child(strip)).child(labels).child(list)
}

/// 每条边都按数据流方向画，端点沿用直接关系的信号跳转和元素定位。
fn indirect(model: Model, id: u64) -> Element {
    let links = memo(move || model.signal_detail.with(|detail| {
        detail.as_ref().filter(|d| d.info.id == id).map(|d| (d.edges.clone(), d.truncated)).unwrap_or_default()
    }));
    let expanded = signal(false);
    column().child_keyed(move || links.get(), move |(edges, limited)| {
        if edges.is_empty() && !limited { return column(); }
        let count = edges.len();
        let mut body = column().gap(8);
        if limited {
            body = body.child(text("已限制到四层、每个方向 48 条边。点节点可继续查看。").color(ink3).font_size(12));
        }
        if count == 0 { return body; }
        body.child(theme::small_button("signal-path-toggle", move || {
            format!("{}间接依赖 · {count} 条", if expanded.get() { "收起" } else { "展开" })
        }, move || expanded.update(|open| *open = !*open)).width(aureole::max_content()))
        .child_when(expanded, move || {
            column().gap(GAP).children(edges.iter().cloned().enumerate().map(|(i, edge)| {
                row().name(format!("signal-edge-{i}")).align(Align::Center).gap(GAP)
                    .child(text(format!("{} · {} 层", if edge.downstream { "下游" } else { "上游" }, edge.depth)).font_size(12).color(ink3).shrink(0))
                    .child(pill(model, edge.source).min_width(0))
                    .child(text("→").color(ink3).shrink(0))
                    .child(pill(model, edge.reader).min_width(0))
            }))
        })
    })
}
