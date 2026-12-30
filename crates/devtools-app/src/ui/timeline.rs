//! 时间线：帧、输入、动画、信号的写、打印在同一条时间上（应用的宿主时间），右边是此刻。
//!
//! - 点一个记号就选中它（检查器看它）；指着一个记号时旁边写着它是什么
//! - 帧的柱子按主线程这一帧重画了什么上色：红的整份重建了显示列表，绿的只补了几块图元，灰的没重画（只有渲染线程在动、
//!   或者只是开发工具画框）；超出预算的顶上多一截深色
//! - 空格（或者左上角的按钮）暂停应用的动画，时间线停在那一刻；按住时间线左右拖，动画拨回那时的样子
//! - 滚轮或者右上角的减号、加号放大缩小（看最近 1.5 到 30 秒）
//!
//! 上面一条工具栏没有框线：暂停、此刻（实时，或者停在哪一刻）、动画的速度（点开选），右边一帧的预算和看多少秒

use aureole::prelude::*;
use aureole::{Overlay, Placement};
use devtools::protocol::{EventRecord, SignalWrite};

use super::console;
use super::theme::{self, hline, icon, ink, ink2, ink3, mono, pane, vline};
use crate::model::{Model, Selection, frame_total, short_file};
use crate::source;

/// 表头多高
const HEAD: f32 = 34.0;
/// 刻度那一道的高
const RULER: f32 = 18.0;
/// 各道：顶和高
const FRAMES: (f32, f32) = (18.0, 54.0);
const INPUT: (f32, f32) = (72.0, 28.0);
const ANIMATIONS: (f32, f32) = (100.0, 46.0);
const WRITES: (f32, f32) = (146.0, 24.0);
/// 打印：记号按级别上色，计时画成一段（控制台里筛掉的不画）
const PRINTS: (f32, f32) = (170.0, 24.0);
/// 各道加起来多高
const BODY: f32 = 196.0;
/// 左右留白
const PAD: f32 = 8.0;
/// 能看多少秒
const SPAN: (f64, f64) = (1.5, 30.0);

/// 时间线上的一个记号
#[derive(Clone, Debug, PartialEq)]
struct Mark {
    /// 点了选中什么
    selection: Selection,
    /// 命中的范围：x、y、宽、高
    rect: [f32; 4],
    /// 时刻
    time: f64,
    /// 指着时旁边写的
    tip: String,
}

/// 整条时间线：表头和各道
pub fn view(model: Model) -> Element {
    column()
        .name("timeline")
        .height(HEAD + BODY + 2.0)
        .shrink(0)
        .background(theme::pane)
        .child(hline())
        .child(head(model))
        .child(hline())
        .child(row().grow(1).min_height(0).child(lanes()).child(vline()).child(marks(model).grow(1).min_width(0)))
}

/// 能选的速度
const SPEEDS: [f64; 4] = [1.0, 0.5, 0.25, 0.1];

/// 工具栏：暂停、此刻的状态、速度；右边是一帧的预算、看多少秒。都是没有边的小按钮
fn head(model: Model) -> Element {
    let paused = move || model.frozen.get().is_some();
    let connected = move || model.connected.with(Option::is_some);
    row()
        .name("timeline-head")
        .height(HEAD)
        .shrink(0)
        .padding_left(8)
        .padding_right(10)
        .gap(6)
        .align(Align::Center)
        .font_size(12.5)
        .child(bar_button("pause", "暂停、继续应用的动画（空格）", move || model.toggle_pause(), row().child_keyed(paused, |on| icon(if on { icon::PLAY } else { icon::PAUSE }, 14.0))))
        .child(row().name("timeline-status").align(Align::Center).min_width(0).shrink(1).child_keyed(move || (connected(), paused()), move |(connected, paused)| match (connected, paused) {
            (false, _) => row().padding_x(6).child(text("没连上应用").color(ink3)),
            (true, false) => row()
                .padding_x(6)
                .gap(7)
                .align(Align::Center)
                .child(rect().size(7, 7).radius(3.5).background(theme::live))
                .child(text("实时").color(ink2))
                .child(text("· 点一个记号看它").font_size(12).color(ink3).max_lines(1).shrink(1).min_width(0)),
            (true, true) => row()
                .padding_x(6)
                .gap(7)
                .align(Align::Center)
                .min_width(0)
                .color(theme::mark)
                .child(rect().size(7, 7).radius(1.5).background(theme::mark))
                .child(text("已暂停"))
                .child(text(move || format!("{:.2}s", model.scrub.get().or(model.frozen.get()).unwrap_or_default())).font_family(mono()).font_size(12))
                .child(text("按住时间线左右拖，看任意一刻").font_size(12).color(ink3).max_lines(1).shrink(1).min_width(0).margin_left(4)),
        }))
        .child(bar_divider())
        .child(speed_button(model))
        .child(bar_button("export-recording", "导出最近 30 秒的脱敏诊断和可回放操作", move || crate::recording::export(model),
            icon("M12 3 V16 M6 10 L12 16 L18 10 M4 15 V21 H20 V15", 14.0)))
        .child(rect().grow(1))
        .child(
            row()
                .gap(5)
                .padding_x(6)
                .align(Align::Baseline)
                .shrink(0)
                .font_size(12)
                .color(ink3)
                .tooltip("一帧的预算（按屏幕的刷新率）")
                .child(text("预算"))
                .child(text(move || format!("{:.1} ms", model.budget())).font_family(mono()).color(ink2)),
        )
        .child(bar_divider())
        .child(
            row()
                .shrink(0)
                .align(Align::Center)
                .child(bar_button("zoom-out", "看更长一段（滚轮也行）", move || model.span.update(|s| *s = (*s * 1.5).min(SPAN.1)), icon(icon::MINUS, 13.0)))
                .child(
                    text(move || {
                        let span = model.span.get();
                        if span < 10.0 { format!("{span:.1} 秒") } else { format!("{span:.0} 秒") }
                    })
                    .name("timeline-span")
                    .min_width(44)
                    .text_align(TextAlign::Center)
                    .font_family(mono())
                    .font_size(12)
                    .color(ink2),
                )
                .child(bar_button("zoom-in", "看更短一段（滚轮也行）", move || model.span.update(|s| *s = (*s / 1.5).max(SPAN.0)), icon(icon::PLUS, 13.0))),
        )
}

/// 工具栏里没有边的小方块按钮：指着时浅灰的底
fn bar_button(name: &'static str, tip: &'static str, click: impl Fn() + 'static, content: Element) -> Element {
    let hovered = signal(false);
    rect()
        .name(name)
        .focusable(true)
        .accessibility_role(Role::Button)
        .accessibility_name(tip)
        .size(24, 24)
        .shrink(0)
        .radius(6)
        .align(Align::Center)
        .justify(Justify::Center)
        .cursor(aureole::Cursor::Pointer)
        .tooltip(tip)
        .background(move || if hovered.get() { theme::hover() } else { Color::TRANSPARENT })
        .color(move || if hovered.get() { ink() } else { ink2() })
        .on_hover(move |inside| hovered.set(inside))
        .on_click(click)
        .child(content)
}

/// 工具栏里分开几组的短竖线
fn bar_divider() -> Element {
    rect().width(1).height(14).shrink(0).margin_x(4).background(theme::line)
}

/// 速度：平时写"1×"，慢放时是强调色的"0.25× 慢放"；点开往上弹出一个菜单选
fn speed_button(model: Model) -> Element {
    let open = signal(false);
    let hovered = signal(false);
    let speed = move || model.clock.get().speed;
    let slow = move || (speed() - 1.0).abs() > 1e-6;
    row()
        .name("speed")
        .focusable(true)
        .accessibility_role(Role::Button)
        .accessibility_expanded(move || open.get())
        .accessibility_name("应用动画的速度")
        .height(24)
        .padding_left(8)
        .padding_right(5)
        .gap(3)
        .radius(6)
        .shrink(0)
        .align(Align::Center)
        .font_family(mono())
        .font_size(12)
        .cursor(aureole::Cursor::Pointer)
        .tooltip("应用动画的速度")
        .background(move || if slow() { theme::mark_soft() } else if hovered.get() || open.get() { theme::hover() } else { Color::TRANSPARENT })
        .color(move || if slow() { theme::mark() } else if hovered.get() { ink() } else { ink2() })
        .on_hover(move |inside| hovered.set(inside))
        .on_click(move || open.update(|o| *o = !*o))
        .child(text(move || if slow() { format!("{}× 慢放", speed()) } else { "1×".to_owned() }))
        .child(icon(icon::DOWN, 12.0))
        .overlay(open, Overlay::new(move || speed_menu(model, open)).placement(Placement::top().start()).offset(6).on_dismiss(move |_| open.set(false)))
}

/// 选速度的菜单：选着的打勾，右边写正常、慢放
fn speed_menu(model: Model, open: Signal<bool>) -> Element {
    let current = untracked(|| model.clock.get().speed);
    theme::menu_panel("speed-menu", 150.0)
        .font_family(mono())
        .children(SPEEDS.into_iter().map(move |value| {
            let hovered = signal(false);
            let chosen = (current - value).abs() < 1e-6;
            row()
                .name(format!("speed-{value}×"))
                .focusable(true)
                .accessibility_role(Role::MenuItemRadio)
                .accessibility_checked(chosen)
                .accessibility_name(format!("{value}×"))
                .height(26)
                .padding_x(8)
                .gap(8)
                .radius(6)
                .align(Align::Center)
                .cursor(aureole::Cursor::Pointer)
                .background(move || if hovered.get() { theme::hover() } else { Color::TRANSPARENT })
                .on_hover(move |inside| hovered.set(inside))
                .on_click(move || {
                    open.set(false);
                    model.set_speed(value);
                })
                .child(row().width(14).color(theme::mark).child_keyed(move || chosen, |on| if on { icon(icon::CHECK, 13.0) } else { rect() }))
                .child(text(format!("{value}×")))
                .child(rect().grow(1))
                .child(text(if value == 1.0 { "正常" } else { "慢放" }).font_size(11.5).color(ink3).margin_left(16))
        }))
}

/// 左边各道的名字
fn lanes() -> Element {
    let lane = |name: &'static str, height: f32| row().height(height).padding_left(12).align(Align::Center).child(text(name));
    column()
        .width(64)
        .shrink(0)
        .font_size(12)
        .color(ink2)
        .background(theme::chrome)
        .child(rect().height(RULER))
        .child(lane("帧", FRAMES.1))
        .child(lane("输入", INPUT.1))
        .child(lane("动画", ANIMATIONS.1))
        .child(lane("信号", WRITES.1))
        .child(lane("打印", PRINTS.1))
}

/// 各道里的记号
fn marks(model: Model) -> Element {
    let hits = CanvasHits::new();
    let drawn: StoredValue<Vec<Mark>> = stored_value(Vec::new());
    let width = stored_value(0.0_f32);
    let hovered: Signal<Option<usize>> = signal(None);
    let tip: Signal<Option<(String, [f32; 2])>> = signal(None);
    let time_at = move |x: f32| -> Option<f64> {
        let end = untracked(|| model.timeline_end())?;
        let span = model.span.get_untracked();
        let w = width.get().max(PAD * 2.0 + 1.0);
        Some(end - span + f64::from((x - PAD) / (w - PAD * 2.0)) * span)
    };
    let point = move |at: Option<usize>, window: [f32; 2]| {
        if hovered.get_untracked() != at {
            hovered.set(at);
        }
        let mark = at.and_then(|i| drawn.with(|d| d.get(i).cloned()));
        tip.set(mark.map(|m| (format!("{:.2}s  {}", m.time, m.tip), window)));
    };
    canvas(move |cx| {
        model.tick.get();
        let [w, h] = cx.size();
        width.set(w);
        let mut marks = Vec::new();
        draw(cx, model, w, h, hovered.get(), &mut marks);
        drawn.set(marks);
    })
    .name("timeline-marks")
    .canvas_hits(hits)
    .cursor(move || if model.frozen.get().is_some() && hovered.get().is_none() { aureole::Cursor::ResizeHorizontal } else if hovered.get().is_some() { aureole::Cursor::Pointer } else { aureole::Cursor::Default })
    .on_pointer_move(move |e: &PointerEvent| point(hits.at_untracked(e.position), e.window_position))
    .on_hover(move |inside| {
        if !inside {
            hovered.set(None);
            tip.set(None);
        }
    })
    .on_click(move |e: &ClickEvent| {
        match hits.at_untracked(e.position).and_then(|i| drawn.with(|d| d.get(i).cloned())) {
            Some(mark) if e.position[1] > RULER => match mark.selection {
                Selection::Console(seq) => model.reveal_console(seq),
                other => model.select(other),
            },
            _ => {
                // 点在空的地方：暂停，拨到那一刻
                if model.frozen.get_untracked().is_none() {
                    model.toggle_pause();
                }
                if let Some(t) = time_at(e.position[0]) {
                    model.scrub_to(t);
                }
            }
        }
    })
    .on_drag(move |e: &DragEvent| {
        if e.phase == GesturePhase::Start && model.frozen.get_untracked().is_none() {
            model.toggle_pause();
        }
        if matches!(e.phase, GesturePhase::Start | GesturePhase::Move)
            && let Some(t) = time_at(e.position[0])
        {
            tip.set(None);
            model.scrub_to(t);
        }
    })
    .on_wheel(move |e: &WheelEvent| {
        let dy = match e.delta {
            WheelDelta::Lines([_, y]) => y * 20.0,
            WheelDelta::Pixels([_, y]) => y,
        };
        if dy.abs() > 0.1 {
            let factor = 1.0 + f64::from(dy.abs().min(60.0)) / 200.0;
            model.span.update(|s| *s = if dy > 0.0 { *s * factor } else { *s / factor }.clamp(SPAN.0, SPAN.1));
        }
    })
    .overlay(
        move || tip.with(Option::is_some),
        Overlay::new(move || {
            text(move || tip.get().map(|t| t.0).unwrap_or_default()).name("timeline-tip").max_lines(1).max_width(420).padding_x(9).padding_y(6).radius(6).font_size(12).background(ink).color(pane)
        })
        .at(move || tip.get().map_or([0.0, 0.0], |t| t.1))
        .placement(Placement::top().start())
        .offset(14)
        .passthrough(true),
    )
}

/// 一个事件在输入那一道上画成什么
fn event_shape(event: &EventRecord) -> Shape {
    let kind = event.kind.as_str();
    if kind == "click" || kind == "submit" {
        Shape::Big
    } else if kind.starts_with("key") || kind == "text_insert" || kind == "change" || kind == "commit" {
        Shape::Square
    } else if kind == "hover" || kind == "focus" || kind.ends_with("enter") || kind.ends_with("leave") {
        Shape::Tick
    } else if kind == "pointer_move" || kind == "wheel" || kind.starts_with("drag") {
        Shape::Dot
    } else {
        Shape::Small
    }
}

#[derive(Clone, Copy)]
enum Shape {
    Big,
    Small,
    Dot,
    Square,
    Tick,
}

/// 画各道：刻度、帧、输入、动画、信号的写，暂停时的竖线，指着的那个的框
fn draw(cx: &mut Canvas, model: Model, w: f32, h: f32, hovered: Option<usize>, marks: &mut Vec<Mark>) {
    let (ink, ink2, ink3, line, warn, mark, pane) = (ink(), ink2(), ink3(), theme::line(), theme::warn(), theme::mark(), theme::pane());
    let live = theme::live();
    // 开始得早、停得晚的不画出边
    cx.clip_rect(0.0, 0.0, w, h);
    let Some(end) = model.timeline_end() else {
        let message = if model.connected.with(Option::is_some) { "应用还没动过：在应用里动一动，帧、输入、动画、信号的写都画在这里" } else { "连上应用以后，帧、输入、动画、信号的写都画在这里" };
        cx.text(PAD + 4.0, RULER + 30.0, message, &CanvasTextStyle::new(12.5).color(ink3));
        return;
    };
    let span = model.span.get();
    let left = end - span;
    let x_of = |t: f64| PAD + ((t - left) / span) as f32 * (w - PAD * 2.0);
    let selection = model.selection.get();
    let mut add = |cx: &mut Canvas, m: Mark| {
        let [x, y, mw, mh] = m.rect;
        cx.hit_rect(marks.len(), x, y, mw, mh);
        marks.push(m);
    };
    // 刻度和各道的分隔
    let step = if span <= 3.0 {
        0.5
    } else if span <= 8.0 {
        1.0
    } else if span <= 16.0 {
        2.0
    } else {
        5.0
    };
    let tick_style = CanvasTextStyle::new(10.5).color(ink3).tabular_numbers(true);
    let mut t = (left / step).ceil() * step;
    while t <= end {
        let x = x_of(t);
        cx.fill_rect(x, RULER, 1.0, h - RULER, line);
        cx.text(x + 3.0, 13.0, if step < 1.0 { format!("{t:.1}s") } else { format!("{t:.0}s") }, &tick_style);
        t += step;
    }
    for top in [FRAMES.0, INPUT.0, ANIMATIONS.0, WRITES.0, PRINTS.0] {
        cx.fill_rect(0.0, top, w, 1.0, line);
    }

    // 帧：柱子的高是多久，颜色是重画了什么，虚线是预算，超出的顶上多一截深色
    let budget = model.budget();
    let (fy, fh) = FRAMES;
    let base = fy + fh - 4.0;
    let scale = (fh - 10.0) / (budget * 1.6);
    cx.line([0.0, base - budget * scale + 0.5], [w, base - budget * scale + 0.5], Stroke::new(1.0).dash(3.0, 3.0), ink2.with_alpha(0.6));
    model.frames.with(|frames| {
        for (n, f) in frames.iter().filter(|(_, f)| f.time >= left - 0.05 && f.time <= end) {
            let x = x_of(f.time);
            let total = frame_total(f);
            let bar = (total * scale).clamp(2.0, fh - 6.0);
            let over = total > budget;
            let chosen = selection == Selection::Frame(*n);
            let width = if over || chosen { 3.0 } else { 2.0 };
            let (color, painted) = match &f.paint {
                Some(p) if p.is_inspector_only() => (ink3, " · 开发工具画框"),
                Some(p) if p.rebuilt => (warn, " · 整份重建"),
                Some(_) => (live, " · 只补了几块"),
                None => (ink3, ""),
            };
            cx.fill_rect(x - 1.0, base - bar, width, bar, color);
            if over {
                cx.fill_rect(x - 1.0, base - bar, width, 4.0_f32.min(bar), ink);
            }
            if chosen {
                cx.stroke_rect(x - 4.0, base - bar - 3.0, 9.0, bar + 6.0, 1.0, ink);
            }
            let tip = format!("第 {n} 帧 · {total:.1} ms{}{}{painted}", if over { " · 超出预算" } else { "" }, if f.laid_out { " · 布局了" } else { "" });
            add(cx, Mark { selection: Selection::Frame(*n), rect: [x - 3.0, fy, 7.0, fh], time: f.time, tip });
        }
    });

    // 输入：点击是大圆点，按键是方块，悬停、焦点是竖线，移动是小点
    let (iy, ih) = INPUT;
    let mid = iy + ih / 2.0;
    model.events.with(|events| {
        for e in events.iter().filter(|e| e.time >= left && e.time <= end) {
            let x = x_of(e.time);
            let chosen = selection == Selection::Event(e.seq);
            let color = if chosen { ink } else { ink2 };
            match event_shape(e) {
                Shape::Big => cx.fill_circle(x, mid, if chosen { 6.0 } else { 5.0 }, color),
                Shape::Small => cx.fill_circle(x, mid, 3.0, color),
                Shape::Dot => cx.fill_circle(x, mid, 2.0, if chosen { ink } else { ink3 }),
                Shape::Square => cx.fill_rect(x - 3.5, mid - 3.5, 7.0, 7.0, color),
                Shape::Tick => cx.fill_rect(x - 1.0, mid - 8.0, 2.0, 16.0, color),
            }
            if chosen {
                cx.stroke_circle(x, mid, 9.0, 1.5, ink);
            }
            let target = e.path.first();
            let repeats = if e.repeats > 1 { format!(" × {}", e.repeats) } else { String::new() };
            let tip = format!("{}{repeats} → {}", e.kind, target.map(|t| t.label.as_str()).unwrap_or("窗口"));
            add(cx, Mark { selection: Selection::Event(e.seq), rect: [x - 5.0, iy, 10.0, ih], time: e.time, tip });
        }
    });

    // 动画：每个元素的每个属性一行（最多三行轮着用），条的长短是从开始到停下
    let (ay, _) = ANIMATIONS;
    let label_style = CanvasTextStyle::new(9.5).color(pane);
    model.animations.with(|all| {
        // 被打断的停在同一个属性下一段开始的时候
        let mut next_start: Vec<Option<f64>> = vec![None; all.len()];
        let mut later: std::collections::HashMap<(u64, &str), f64> = std::collections::HashMap::new();
        for (i, a) in all.iter().enumerate().rev() {
            next_start[i] = later.insert((a.node, a.property.as_str()), a.host_start);
        }
        let mut rows: Vec<(u64, &str)> = Vec::new();
        for (i, a) in all.iter().enumerate() {
            let start = a.host_start;
            let mut stop = match a.host_end {
                Some(stop) if !a.running => stop,
                Some(stop) => stop.max(start),
                None if a.running => end,
                None => start + 0.3,
            };
            let cut = next_start[i].filter(|next| *next < stop);
            if let Some(next) = cut {
                stop = next;
            }
            if stop < left || start > end {
                continue;
            }
            let key = (a.node, a.property.as_str());
            let row = match rows.iter().position(|k| *k == key) {
                Some(i) => i,
                None => {
                    rows.push(key);
                    rows.len() - 1
                }
            } % 3;
            let y = ay + 4.0 + row as f32 * 14.0;
            let x0 = x_of(start);
            // 被下一段接上的留一点缝，看得出是两段
            let gap = if cut.is_some() { 1.5 } else { 0.0 };
            let x1 = (x_of(stop.min(end)) - gap).max(x0 + 3.0);
            let chosen = selection == Selection::Animation(a.seq);
            let color = if chosen {
                ink
            } else if a.running {
                ink2
            } else {
                ink3.with_alpha(0.55)
            };
            cx.fill_round_rect(x0, y, x1 - x0, 11.0, 3.0, color);
            // 名字写在看得见的那一头
            let shown = x0.max(0.0);
            if x1 - shown > 46.0 {
                let name = a.property.replace("translation_", "").replace("background", "bg");
                cx.text(shown + 4.0, y + 8.5, name, &label_style);
            }
            let state = if a.running {
                "正在动"
            } else if a.interrupted {
                "被打断"
            } else {
                "放完了"
            };
            let tip = format!("{} → {} · {state}", a.property, a.label);
            add(cx, Mark { selection: Selection::Animation(a.seq), rect: [x0, y, x1 - x0, 12.0], time: start, tip });
        }
    });

    // 信号的写：每次一根竖线，隔得开时写上是哪个信号
    let (sy, sh) = WRITES;
    let name_style = CanvasTextStyle::new(10.0).color(ink3);
    let cwd = model.connected.with(|c| c.as_ref().map(|c| c.cwd.clone())).unwrap_or_default();
    model.writes.with(|writes| {
        let mut last = f32::NEG_INFINITY;
        for wr in writes.iter().filter(|wr| wr.time >= left && wr.time <= end) {
            let x = x_of(wr.time);
            let chosen = selection == Selection::Write(wr.seq) || selection == Selection::Signal(wr.signal);
            cx.fill_rect(x - 1.0, sy + 4.0, 2.0, sh - 8.0, if chosen { ink } else { ink2 });
            let name = write_name(model, &cwd, wr);
            if x - last > 44.0 {
                cx.text(x + 4.0, sy + sh / 2.0 + 3.5, name.clone(), &name_style);
                last = x;
            }
            let tip = format!("{name} · 写在 {}", wr.location.short());
            add(cx, Mark { selection: Selection::Write(wr.seq), rect: [x - 3.0, sy, 7.0, sh], time: wr.time, tip });
        }
    });

    // 打印：一条一根短竖线，颜色是级别（错误长一点）；计时从开始到结束画成一段
    let (py, ph) = PRINTS;
    let levels = model.console_levels.get();
    model.console.with(|all| {
        for e in all.iter().filter(|e| e.time >= left - 60.0 && e.time <= end + 0.5) {
            if !levels[console::level_index(e.level)] {
                continue;
            }
            let chosen = selection == Selection::Console(e.seq);
            if let Some((name, ms)) = &e.stopwatch {
                let (x0, x1) = (x_of(e.time - ms / 1000.0), x_of(e.time));
                if x1 < 0.0 {
                    continue;
                }
                let width = (x1 - x0).max(3.0);
                cx.fill_round_rect(x0, py + 8.0, width, ph - 16.0, (ph - 16.0) / 2.0, mark.with_alpha(if chosen { 0.95 } else { 0.5 }));
                add(cx, Mark { selection: Selection::Console(e.seq), rect: [x0, py, width.max(7.0), ph], time: e.time, tip: format!("{name} 用了 {ms:.1} ms") });
                continue;
            }
            if e.time < left {
                continue;
            }
            let x = x_of(e.time);
            let (top, height) = if e.level == devtools::protocol::ConsoleLevel::Error { (py + 4.0, ph - 8.0) } else { (py + 7.0, ph - 14.0) };
            cx.fill_rect(x - 1.0, top, 2.0, height, if chosen { ink } else { console::level_color(e.level) });
            let what = crate::model::one_line(&crate::ansi::strip(&e.text), 60);
            add(cx, Mark { selection: Selection::Console(e.seq), rect: [x - 3.0, py, 7.0, ph], time: e.time, tip: if what.is_empty() { "打印".to_owned() } else { what } });
        }
    });

    // 暂停着：此刻（拖到的那一刻）的竖线
    if let Some(frozen) = model.frozen.get() {
        let t = model.scrub.get().unwrap_or(frozen);
        let x = x_of(t);
        cx.fill_rect(x - 1.0, 0.0, 2.0, h, mark);
        let label = format!("{t:.2}s");
        let style = CanvasTextStyle::new(10.5).color(Color::WHITE).tabular_numbers(true);
        let width = cx.text_metrics(&label, &style).map_or(40.0, |m| m.width) + 10.0;
        let tx = (x - width / 2.0).clamp(2.0, (w - width - 2.0).max(2.0));
        cx.fill_round_rect(tx, 2.0, width, 15.0, 4.0, mark);
        cx.text(tx + 5.0, 13.0, label, &style);
    }

    // 指着的那个：强调色的框
    if let Some(m) = hovered.and_then(|i| marks.get(i)) {
        let [x, y, mw, mh] = m.rect;
        cx.stroke_rect(x - 1.5, y + 1.5, mw + 3.0, mh - 3.0, 1.0, mark);
    }
}

/// 信号的名字：读创建它的那一行；读不到时看写它的那一行（`draft.set(..)`）
fn write_name(model: Model, cwd: &str, write: &SignalWrite) -> String {
    let created = model.signal(write.signal).and_then(|s| s.location);
    created
        .as_ref()
        .and_then(|at| source::name_at(cwd, at))
        .or_else(|| source::receiver_at(cwd, &write.location))
        .unwrap_or_else(|| short_file(&write.location.file))
}
