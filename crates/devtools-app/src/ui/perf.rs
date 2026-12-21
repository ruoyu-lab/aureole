//! 性能：应用的帧率、CPU、内存、GPU、显存，五条曲线共用一根时间轴，右边是此刻。
//!
//! 顶上一行：左边的开关（左边放模拟慢的机器，默认开着）、暂停（应用照常在跑，读数照收）、看最近多久（30 秒、1 分钟、5 分钟），
//! 右边是渲染用的 GPU 和显示器的刷新率。
//! 每一条左边一列写着此刻的数（指着曲线时是那一刻的），右边是曲线：
//! - 帧率：画面静止时不出帧，写"静止"；跟不上时写卡在主线程、渲染线程还是 GPU，每帧多久。掉的帧在底下标红
//! - CPU：按主线程、渲染线程、后台线程池、别的线程叠起来，100% 是一个核占满（主线程只能用一个核）
//! - 内存：物理内存占用，写着看的这一段里涨了多少
//! - GPU：我们画图让它忙了多少；虚线是整块 GPU（所有应用）
//! - 显存：渲染器自己记的，按图集、图片、离屏、缓存、缓冲区叠起来；写着系统看到的一共多少
//!
//! CPU、显存前面的三角展开看分开的数。模拟着时曲线后面铺一层淡橙色，写着开了什么；多等出来的那部分画成斜线（线程在等，
//! 没真的占 CPU）。指着曲线看那一刻，点一下钉住，钉住的那一刻能跳到时间线上看。

use std::rc::Rc;

use aureole::prelude::*;
use devtools::protocol::{PerfSample, Simulation};

use super::theme::{self, float_shadow, icon, ink, ink2, ink3, mono};
use aureole::{Overlay, Placement};
use crate::model::Model;

/// 左边写数的那一列多宽
const LABEL: f32 = 190.0;
/// 左边模拟的那一栏多宽
const SIDEBAR: f32 = 252.0;
/// 两次读数隔得比这还久（秒），曲线断开（中间没在看这一页）
const GAP: f64 = 1.6;
/// 曲线上面留给刻度、模拟的字的地方
const TOP: f32 = 18.0;
const BOTTOM: f32 = 3.0;
/// 看最近多久
const RANGES: [(f64, &str); 3] = [(30.0, "30 秒"), (60.0, "1 分钟"), (300.0, "5 分钟")];

/// 画的那一段：看的读数（含左边界外的一个，曲线从边上进来）和这一段的起止时刻
#[derive(Clone, Debug, Default, PartialEq)]
struct Span {
    samples: Rc<Vec<PerfSample>>,
    start: f64,
    end: f64,
}

impl Span {
    fn x(&self, w: f32, t: f64) -> f32 {
        ((t - self.start) / (self.end - self.start).max(1e-6)) as f32 * w
    }

    /// 连着的几段（中间隔太久的断开）
    fn runs(&self) -> Vec<&[PerfSample]> {
        let s = &self.samples[..];
        let mut out = Vec::new();
        let mut from = 0;
        for i in 1..=s.len() {
            if i == s.len() || s[i].time - s[i - 1].time > GAP {
                if i > from {
                    out.push(&s[from..i]);
                }
                from = i;
            }
        }
        out
    }
}

/// 第几种颜色：主线程 / 图集是强调色，别的按顺序
fn series(i: usize) -> Color {
    let dark = aureole::system_appearance().is_dark();
    match i {
        0 => theme::mark(),
        1 => Color::hex(if dark { 0xa78bfa } else { 0x8b5cf6 }),
        2 => Color::hex(if dark { 0x2dc5b8 } else { 0x14a3a3 }),
        3 => Color::hex(if dark { 0xf0b44a } else { 0xe0a030 }),
        _ => Color::hex(if dark { 0x5c5c66 } else { 0xb9b9c0 }),
    }
}

/// 铺在下面的一层浅色的透明度：颜色在线性空间里混，暗底上同样的透明度显得重得多，深色时淡一些
fn soft(alpha: f32) -> f32 {
    if aureole::system_appearance().is_dark() { alpha * 0.3 } else { alpha }
}

fn mb(bytes: u64) -> f32 {
    bytes as f32 / 1_048_576.0
}

fn fps(s: &PerfSample) -> Option<f32> {
    (s.frames > 0).then(|| s.frames as f32 / s.span.max(1e-3) as f32)
}

/// 跟不上时卡在哪：主线程、渲染线程、GPU 里每帧（按模拟的倍数）最久的那个
fn stuck(s: &PerfSample) -> Option<(&'static str, f32)> {
    let rate = fps(s)?;
    if s.frames < 3 || s.dropped == 0 || rate >= s.max_fps * 0.9 {
        return None;
    }
    let k = s.simulation;
    [("主线程", s.main_ms * k.cpu), ("渲染线程", s.render_ms * k.cpu), (" GPU", s.gpu_ms.unwrap_or(0.0) * k.gpu)].into_iter().max_by(|a, b| a.1.total_cmp(&b.1))
}

// ---- 顶上一行 ----

/// 顶上一行：左边的开关、暂停、看最近多久，右边是 GPU 和刷新率
pub fn header(model: Model) -> Element {
    let frozen = move || model.perf_frozen.with(Option::is_some);
    let info = move || {
        let adapter = model.perf.with(|all| all.back().map(|s| s.adapter.clone()).unwrap_or_default());
        let window = model.window.get();
        let refresh = model.windows.with(|w| w.iter().find(|w| Some(w.id) == window).and_then(|w| w.refresh_hz));
        [Some(adapter).filter(|a| !a.is_empty()), refresh.map(|r| format!("显示器 {} Hz", r.round()))].into_iter().flatten().collect::<Vec<_>>().join(" · ")
    };
    row()
        .name("perf-toolbar")
        .gap(4)
        .align(Align::Center)
        .child(super::console::tool_button("perf-sidebar", icon::SIDEBAR, "左边：模拟慢的机器", move || model.perf_sidebar.get(), move || model.perf_sidebar.update(|s| *s = !*s)))
        .child(row().child_keyed(frozen, move |paused| {
            let (glyph, tip) = if paused { (icon::PLAY, "接着看") } else { (icon::PAUSE, "暂停（应用照常在跑，读数照收）") };
            super::console::tool_button("perf-pause", glyph, tip, move || paused, move || model.toggle_perf_pause())
        }))
        .child(range_button(model))
        .child_when(frozen, || text("已暂停，应用照常在跑").font_size(12).color(ink3).margin_left(6).shrink(0))
        .child(rect().grow(1))
        .child(text(info).name("perf-adapter").font_size(12).color(ink3).max_lines(1).shrink(1).min_width(0))
}

/// 看最近多久：按钮上写着，点开三个
fn range_button(model: Model) -> Element {
    let open = signal(false);
    let hovered = signal(false);
    let label = move || {
        let range = model.perf_range.get();
        format!("最近 {}", RANGES.iter().find(|(r, _)| *r == range).map_or("1 分钟", |(_, l)| l))
    };
    row()
        .name("perf-range")
        .focusable(true)
        .accessibility_role(Role::Button)
        .accessibility_expanded(move || open.get())
        .accessibility_name("时间范围")
        .height(30)
        .padding_x(10)
        .gap(4)
        .radius(8)
        .shrink(0)
        .align(Align::Center)
        .font_size(12.5)
        .cursor(aureole::Cursor::Pointer)
        .background(move || if hovered.get() || open.get() { theme::fill_focus() } else { theme::fill() })
        .color(ink)
        .on_hover(move |inside| hovered.set(inside))
        .on_click(move || open.update(|o| *o = !*o))
        .child(text(label).max_lines(1))
        .child(rect().color(ink3).child(icon(icon::DOWN, 12.0)))
        .overlay(move || open.get(), Overlay::new(move || range_menu(model, open)).placement(Placement::bottom().start()).offset(4).on_dismiss(move |_| open.set(false)))
}

fn range_menu(model: Model, open: Signal<bool>) -> Element {
    theme::menu_panel("perf-range-menu", 150.0).children(RANGES.into_iter().map(move |(range, label)| {
        let hovered = signal(false);
        row()
            .name(format!("perf-range-{range}"))
            .focusable(true)
            .accessibility_role(Role::MenuItemRadio)
            .accessibility_checked(move || model.perf_range.get() == range)
            .accessibility_name(format!("最近 {label}"))
            .height(28)
            .padding_x(8)
            .gap(8)
            .radius(6)
            .align(Align::Center)
            .cursor(aureole::Cursor::Pointer)
            .background(move || if hovered.get() { theme::hover() } else { Color::TRANSPARENT })
            .on_hover(move |inside| hovered.set(inside))
            .on_click(move || {
                model.perf_range.set(range);
                open.set(false);
            })
            .child(rect().size(14, 14).color(theme::mark).child_when(move || model.perf_range.get() == range, || icon(icon::CHECK, 14.0)))
            .child(text(format!("最近 {label}")).color(ink))
    }))
}

// ---- 这一页 ----

/// 这一页：开着左边时左边是模拟慢的机器，右边五条曲线
pub fn body(model: Model) -> Element {
    row()
        .min_height(0)
        .child_when(move || model.perf_sidebar.get(), move || row().shrink(0).child(simulation(model)).child(theme::vline()))
        .child(lanes(model).grow(1).min_width(0).min_height(0))
}

/// 五条曲线和底下的时间轴
fn lanes(model: Model) -> Element {
    let span = memo(move || {
        let range = model.perf_range.get();
        let frozen = model.perf_frozen.get();
        model.perf.with(|all| {
            let end = frozen.or_else(|| all.back().map(|s| s.time)).unwrap_or(0.0);
            let start = end - range;
            let first = all.iter().position(|s| s.time >= start).unwrap_or(all.len()).saturating_sub(1);
            let samples: Vec<PerfSample> = all.iter().skip(first).take_while(|s| s.time <= end + 1e-9).cloned().collect();
            Span { samples: Rc::new(samples), start, end }
        })
    });
    // 指着的地方（曲线宽的几分之几）、曲线有多宽
    let hover: Signal<Option<f32>> = signal(None);
    let width = signal(0.0_f32);
    // 指着的那一次读数，没指着时是最新的
    let focus = memo(move || {
        span.with(|s| {
            let at = hover.get().map(|f| s.start + f64::from(f) * (s.end - s.start));
            match at {
                Some(t) => s.samples.iter().filter(|x| x.time >= s.start - 0.5).min_by(|a, b| (a.time - t).abs().total_cmp(&(b.time - t).abs())).cloned(),
                None => s.samples.last().cloned(),
            }
        })
    });
    let hovering = memo(move || hover.get().and_then(|_| focus.with(|f| f.as_ref().map(|f| f.time))));
    let lane = move |id: &'static str, title: &'static str, height: f32, open: Option<usize>| {
        lane(model, span, focus, hovering, hover, width, id, title, height, open)
    };
    let content = column()
        .name("perf-lanes")
        .child(lane("fps", "帧率", 80.0, Some(2)))
        .child(lane("cpu", "CPU", 104.0, Some(0)))
        .child(lane("memory", "内存", 80.0, None))
        .child(lane("gpu", "GPU", 88.0, None))
        .child(lane("vram", "显存", 88.0, Some(1)))
        .child(axis(model, span, hovering, width));
    column()
        .min_height(0)
        .child(theme::hline())
        .child(scroll_y(content).grow(1).min_height(0).scrollbar_color(theme::line2))
        .child_when(move || model.perf.with(|all| all.is_empty()), || {
            text("等第一次读数…（每 0.5 秒一次）").name("perf-waiting").font_size(12.5).color(ink3).inset_top(60).inset_left(LABEL + 20.0)
        })
}

fn lane(
    model: Model,
    span: Memo<Span>,
    focus: Memo<Option<PerfSample>>,
    hovering: Memo<Option<f64>>,
    hover: Signal<Option<f32>>,
    width: Signal<f32>,
    id: &'static str,
    title: &'static str,
    height: f32,
    open: Option<usize>,
) -> Element {
    let opened = move || open.is_some_and(|i| model.perf_open.with(|o| o[i]));
    let value = memo(move || focus.with(|f| f.as_ref().map(|s| span.with(|sp| reading(id, s, sp)))));
    let plot = canvas(move |cx| {
        let [w, h] = cx.size();
        if id == "fps" && (width.get_untracked() - w).abs() > 0.5 {
            width.set(w);
        }
        let pin = model.perf_pin.get();
        span.with(|s| draw(cx, id, s, w, h, hovering.get(), pin));
    })
    .name(format!("perf-plot-{id}"))
    .height(height)
    .grow(1)
    .min_width(0)
    .margin_right(12)
    .cursor(aureole::Cursor::Crosshair)
    .on_pointer_move(move |e: &PointerEvent| {
        let w = width.get_untracked().max(1.0);
        hover.set(Some((e.position[0] / w).clamp(0.0, 1.0)));
    })
    .on_hover(move |inside| {
        if !inside {
            hover.set(None);
        }
    })
    .on_click(move || {
        let Some(t) = hovering.get_untracked() else { return };
        model.perf_pin.update(|pin| *pin = if *pin == Some(t) { None } else { Some(t) });
    });
    let label = column()
        .width(LABEL)
        .shrink(0)
        .padding_left(28)
        .padding_right(12)
        .padding_y(9)
        .gap(1)
        .child({
            // 能展开的：三角和名字一起点
            let hovered = signal(false);
            let head = row()
                .name(format!("perf-title-{id}"))
                .height(18)
                .align(Align::Center)
                .font_size(12)
                .color(move || if hovered.get() { ink() } else { ink2() })
                .children(open.map(|_| disclosure(format!("perf-open-{id}"), opened, hovered)))
                .child(text(title));
            match open {
                Some(i) => head.cursor(aureole::Cursor::Pointer).on_hover(move |inside| hovered.set(inside)).on_click(move || model.perf_open.update(|o| o[i] = !o[i])),
                None => head,
            }
        })
        .child(
            row()
                .name(format!("perf-value-{id}"))
                .height(26)
                .gap(3)
                .align(Align::Baseline)
                .child(
                    text(move || value.with(|v| v.as_ref().map_or_else(|| "—".to_owned(), |v| v.value.clone())))
                        .name(format!("perf-number-{id}"))
                        .font_size(20)
                        .font_weight(move || if value.with(|v| v.as_ref().is_none_or(|v| v.quiet)) { 500.0 } else { theme::SEMIBOLD })
                        .color(move || if value.with(|v| v.as_ref().is_none_or(|v| v.quiet)) { ink3() } else { ink() })
                        .max_lines(1),
                )
                .child(text(move || value.with(|v| v.as_ref().map(|v| v.unit).unwrap_or_default())).font_size(12).color(ink3)),
        )
        .child(
            text(move || value.with(|v| v.as_ref().map(|v| v.note.clone()).unwrap_or_default()))
                .name(format!("perf-note-{id}"))
                .font_size(11.5)
                .max_lines(1)
                .color(move || match value.with(|v| v.as_ref().map(|v| v.tone)) {
                    Some(Tone::Bad) => theme::warn(),
                    Some(Tone::Warn) => theme::layer(),
                    _ => ink3(),
                }),
        );
    column()
        .name(format!("perf-{id}"))
        .child(row().child(label).child(plot))
        .child_when(opened, move || breakdown(id, focus))
        .child(theme::hline())
}

/// ▶ 展开、收起（点的是它所在的那一行）
fn disclosure(name: String, open: impl Fn() -> bool + Copy + 'static, hovered: Signal<bool>) -> Element {
    let closed = VectorPath::svg("M2 1.5 L6.5 5 L2 8.5 Z");
    let opened = VectorPath::svg("M1 3.5 L8 3.5 L4.5 8 Z");
    canvas(move |cx| cx.fill_path(if open() { &opened } else { &closed }, if hovered.get() { ink() } else { ink3() })).name(name).size(14, 10).shrink(0).margin_left(-16).margin_right(2)
}

/// 一条左边写的：大的数、单位、下面一行小字
#[derive(Clone, Debug, PartialEq)]
struct Reading {
    value: String,
    unit: &'static str,
    /// 没有数（静止、读不到）：数写浅一点
    quiet: bool,
    note: String,
    tone: Tone,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Tone {
    Plain,
    Warn,
    Bad,
}

fn reading(id: &str, s: &PerfSample, span: &Span) -> Reading {
    let plain = |value: String, unit: &'static str, note: String| Reading { value, unit, quiet: false, note, tone: Tone::Plain };
    match id {
        "fps" => match (fps(s), stuck(s)) {
            (None, _) => Reading { value: "静止".to_owned(), unit: "", quiet: true, note: "画面没变，不出帧".to_owned(), tone: Tone::Plain },
            (Some(f), Some((at, ms))) => Reading { value: format!("{}", f.round()), unit: "帧/秒", quiet: false, note: format!("卡在{at}，每帧 {ms:.1} ms"), tone: Tone::Bad },
            (Some(f), None) => plain(format!("{}", f.round()), "帧/秒", format!("上限 {}", s.max_fps.round())),
        },
        "cpu" => {
            let main = s.cpu.main + s.cpu.simulated[0];
            let note = if main >= 95.0 { "主线程满了".to_owned() } else { format!("主线程 {}%", main.round()) };
            Reading { value: format!("{}%", s.cpu.total().round()), unit: "", quiet: false, note, tone: if main >= 95.0 { Tone::Bad } else { Tone::Plain } }
        }
        "memory" => {
            let Some(bytes) = s.memory else { return Reading { value: "读不到".to_owned(), unit: "", quiet: true, note: String::new(), tone: Tone::Plain } };
            let first = span.samples.iter().find(|x| x.time >= span.start).and_then(|x| x.memory);
            let last = span.samples.last().and_then(|x| x.memory);
            let grown = match (first, last) {
                (Some(a), Some(b)) => mb(b) - mb(a),
                _ => 0.0,
            };
            let range = RANGES.iter().find(|(r, _)| (*r - (span.end - span.start)).abs() < 1.0).map_or("这一段", |(_, l)| l);
            let note = format!("{range}里 {}{} MB", if grown >= 0.0 { "+" } else { "−" }, grown.abs().round());
            Reading { value: format!("{}", mb(bytes).round()), unit: "MB", quiet: false, note, tone: if grown > 30.0 { Tone::Warn } else { Tone::Plain } }
        }
        "gpu" => {
            let all = s.gpu_all.map(|a| format!("整块 {}%", a.round()));
            match (s.frames, s.gpu, s.gpu_ms) {
                (0, ..) => Reading { value: "0%".to_owned(), unit: "", quiet: true, note: ["没活".to_owned()].into_iter().chain(all).collect::<Vec<_>>().join(" · "), tone: Tone::Plain },
                (_, Some(g), Some(ms)) => plain(format!("{}%", (g + s.gpu_simulated).round()), "", [format!("每帧 {:.1} ms", ms * s.simulation.gpu)].into_iter().chain(all).collect::<Vec<_>>().join(" · ")),
                _ => Reading { value: "量不到".to_owned(), unit: "", quiet: true, note: all.unwrap_or_else(|| "设备不支持时间戳".to_owned()), tone: Tone::Plain },
            }
        }
        _ => {
            let note = s.vram.system.map_or_else(|| "渲染器自己记的".to_owned(), |b| format!("系统看到的 {} MB", mb(b).round()));
            plain(format!("{}", mb(s.vram.total()).round()), "MB", note)
        }
    }
}

/// CPU、显存展开的一行行：固定行骨架，悬停切换样本时仅细粒度更新文字，不重建整棵 breakdown 子树
fn breakdown(id: &'static str, focus: Memo<Option<PerfSample>>) -> Element {
    fn row_of(
        row_name: String,
        color: Option<usize>,
        label: impl IntoProp<String>,
        value_name: String,
        value: impl IntoProp<String>,
        extra: Option<Box<dyn Fn() -> String>>,
    ) -> Element {
        let mut r = row()
            .name(row_name)
            .gap(8)
            .align(Align::Center)
            .child(rect().size(10, 10).radius(2).shrink(0).background(move || color.map_or(Color::TRANSPARENT, series)))
            .child(text(label).color(ink).width(220).max_lines(1))
            .child(text(value).name(value_name).font_family(mono()).font_size(11.5).color(ink).width(70).text_align(TextAlign::End));
        if let Some(extra) = extra {
            r = r.child(text(extra).font_size(11.5).color(theme::layer));
        }
        r
    }
    fn fine(t: impl IntoProp<String>) -> Element {
        text(t).font_size(11.5).color(ink3).margin_left(18)
    }
    let has_sample = memo(move || focus.with(Option::is_some));
    column().name(format!("perf-breakdown-{id}")).padding_left(28).padding_right(16).padding_bottom(10).gap(4).font_size(12).child_when(move || has_sample.get(), move || {
        if id == "fps" {
            let mut rows = column().gap(4).child(fine(move || focus.with(|f| {
                f.as_ref().map_or_else(String::new, |s| format!(
                    "帧预算 {:.2} ms · 估计漏掉 {} 帧 · 各阶段实测，不含模拟等待",
                    1000.0 / s.max_fps.max(1.0), s.dropped
                ))
            })));
            for (i, label) in ["主线程", "渲染线程", "GPU"].into_iter().enumerate() {
                rows = rows.child(row_of(
                    format!("perf-stage-{i}"), Some(i), format!("{label}   P95"),
                    format!("perf-stage-{i}-p95"),
                    move || focus.with(|f| {
                        let stage = f.as_ref()?.stages[i];
                        (stage.count > 0).then(|| format!("{:.2} ms", stage.p95_ms))
                    }).unwrap_or_else(|| "—".to_owned()),
                    Some(Box::new(move || focus.with(|f| {
                        let stage = f.as_ref()?.stages[i];
                        (stage.count > 0).then(|| format!("峰值 {:.2} ms   超预算 {}/{}",
                            stage.peak_ms, stage.over_budget, stage.count))
                    }).unwrap_or_default())),
                ));
            }
            rows
        } else if id == "cpu" {
            let sim_text = |idx: usize| -> Box<dyn Fn() -> String> {
                Box::new(move || {
                    focus.with(|f| {
                        let x = f.as_ref().map_or(0.0, |s| s.cpu.simulated[idx]);
                        if x > 0.5 { format!("其中模拟 {}%", x.round()) } else { String::new() }
                    })
                })
            };
            column()
                .gap(4)
                .child(row_of(
                    "perf-breakdown-cpu-main".into(),
                    Some(0),
                    "主线程",
                    "perf-breakdown-cpu-main-value".into(),
                    move || focus.with(|f| f.as_ref().map_or_else(String::new, |s| format!("{}%", (s.cpu.main + s.cpu.simulated[0]).round()))),
                    Some(sim_text(0)),
                ))
                .child(row_of(
                    "perf-breakdown-cpu-render".into(),
                    Some(1),
                    "渲染线程",
                    "perf-breakdown-cpu-render-value".into(),
                    move || focus.with(|f| f.as_ref().map_or_else(String::new, |s| format!("{}%", (s.cpu.render + s.cpu.simulated[1]).round()))),
                    Some(sim_text(1)),
                ))
                .child(row_of(
                    "perf-breakdown-cpu-workers".into(),
                    Some(2),
                    move || focus.with(|f| format!("后台（{} 个线程）", f.as_ref().map_or(0, |s| s.cpu.worker_threads))),
                    "perf-breakdown-cpu-workers-value".into(),
                    move || focus.with(|f| f.as_ref().map_or_else(String::new, |s| format!("{}%", (s.cpu.workers + s.cpu.simulated[2]).round()))),
                    Some(sim_text(2)),
                ))
                .child(row_of(
                    "perf-breakdown-cpu-other".into(),
                    Some(4),
                    "别的线程（系统、字体、开发工具）",
                    "perf-breakdown-cpu-other-value".into(),
                    move || focus.with(|f| f.as_ref().map_or_else(String::new, |s| format!("{}%", s.cpu.other.round()))),
                    None,
                ))
                .child(fine(move || {
                    let any = focus.with(|f| f.as_ref().is_some_and(|s| s.cpu.simulated.iter().any(|&x| x > 0.5)));
                    format!("{}100% 是一个核占满，主线程只能用一个核", if any { "斜线是模拟多出来的：线程在等，没真的占 CPU。" } else { "" })
                }))
        } else {
            let names = ["图集（字、路径、小图）", "图片（放不进图集的大图）", "离屏（分组、模糊）", "缓存（内容没变的分组）", "缓冲区（图元、裁剪、渐变）"];
            let colors = [0, 2, 1, 3, 4];
            let has_system = memo(move || focus.with(|f| f.as_ref().and_then(|s| s.vram.system).is_some()));
            let has_budget = memo(move || focus.with(|f| f.as_ref().and_then(|s| s.vram.budget).is_some()));
            let is_apple = memo(move || focus.with(|f| f.as_ref().is_some_and(|s| s.adapter.starts_with("Apple"))));
            column()
                .gap(4)
                .children(names.into_iter().enumerate().map(move |(i, label)| {
                    row_of(
                        format!("perf-breakdown-vram-{i}"),
                        Some(colors[i]),
                        label,
                        format!("perf-breakdown-vram-{i}-value"),
                        move || focus.with(|f| f.as_ref().map_or_else(String::new, |s| format!("{:.1} MB", mb(s.vram.parts[i])))),
                        None,
                    )
                }))
                .child_when(move || has_system.get(), move || {
                    row_of(
                        "perf-breakdown-vram-system".into(),
                        None,
                        "交换链、驱动（系统那边多出来的）",
                        "perf-breakdown-vram-system-value".into(),
                        move || {
                            focus.with(|f| {
                                let extra = f.as_ref().and_then(|s| s.vram.system.map(|sys| sys.saturating_sub(s.vram.total()))).unwrap_or(0);
                                format!("{:.1} MB", mb(extra))
                            })
                        },
                        None,
                    )
                })
                .child_when(move || has_budget.get(), move || {
                    fine(move || {
                        let budget = focus.with(|f| f.as_ref().and_then(|s| s.vram.budget)).unwrap_or(0);
                        format!("系统给的上限 {:.1} GB", budget as f32 / 1_073_741_824.0)
                    })
                })
                .child_when(move || is_apple.get(), || fine("Apple 芯片上显存和内存是同一块，这些也算在内存里"))
        }
    })
}

// ---- 画曲线 ----

fn draw(cx: &mut Canvas, id: &str, s: &Span, w: f32, h: f32, hovering: Option<f64>, pin: Option<f64>) {
    bands(cx, s, w, h, id == "fps");
    let scale = |lo: f32, hi: f32| move |v: f32| h - BOTTOM - (v - lo) / (hi - lo).max(1e-6) * (h - TOP - BOTTOM);
    match id {
        "fps" => {
            let hi = s.samples.iter().map(|x| x.max_fps).fold(60.0_f32, f32::max).max(60.0);
            let y = scale(0.0, hi);
            for run in s.runs() {
                let cap: Vec<[f32; 2]> = run.iter().map(|x| [s.x(w, x.time), y(x.max_fps)]).collect();
                cx.polyline(&cap, Stroke::new(1.0).dash(3.0, 3.0), theme::line2());
                // 出帧的那几段：线和下面一层浅的；静止时不画
                let mut i = 0;
                while i < run.len() {
                    if fps(&run[i]).is_none() {
                        i += 1;
                        continue;
                    }
                    let mut j = i;
                    while j + 1 < run.len() && fps(&run[j + 1]).is_some() {
                        j += 1;
                    }
                    let points: Vec<[f32; 2]> = run[i..=j].iter().map(|x| [s.x(w, x.time), y(fps(x).unwrap_or(0.0))]).collect();
                    if points.len() > 1 {
                        area(cx, &points, y(0.0), series(0).with_alpha(soft(0.16)));
                        cx.polyline(&points, Stroke::new(1.6).round(), series(0));
                    } else {
                        cx.fill_rect(points[0][0] - 1.0, points[0][1], 2.0, y(0.0) - points[0][1], series(0));
                    }
                    i = j + 1;
                }
                for x in run.iter().filter(|x| x.dropped > 0) {
                    let bar = (4.0 + x.dropped as f32 / 3.0).min(16.0);
                    cx.fill_rect(s.x(w, x.time) - 1.0, h - BOTTOM - bar, 2.0, bar, theme::warn());
                }
            }
            corner(cx, w, &format!("{}", hi.round()));
        }
        "cpu" => {
            let max = s.samples.iter().map(|x| x.cpu.total()).fold(0.0, f32::max);
            let hi = (max / 100.0).ceil().max(1.0) * 100.0;
            let y = scale(0.0, hi);
            stack(cx, s, w, &y, &[
                (&|x: &PerfSample| x.cpu.main, series(0), false),
                (&|x: &PerfSample| x.cpu.simulated[0], series(0), true),
                (&|x: &PerfSample| x.cpu.render, series(1), false),
                (&|x: &PerfSample| x.cpu.simulated[1], series(1), true),
                (&|x: &PerfSample| x.cpu.workers, series(2), false),
                (&|x: &PerfSample| x.cpu.simulated[2], series(2), true),
                (&|x: &PerfSample| x.cpu.other, series(4), false),
            ]);
            cx.line([0.0, y(100.0)], [w, y(100.0)], Stroke::new(1.0).dash(3.0, 3.0), theme::line2());
            if hi > 100.0 {
                label(cx, w - 4.0, y(100.0) - 3.0, "一个核 100%");
                corner(cx, w, &format!("{hi}%"));
            } else {
                corner(cx, w, "一个核 100%");
            }
        }
        "memory" => {
            let values: Vec<f32> = s.samples.iter().filter_map(|x| x.memory.map(mb)).collect();
            if values.is_empty() {
                return;
            }
            let lo = ((values.iter().copied().fold(f32::MAX, f32::min) - 10.0) / 50.0).floor().max(0.0) * 50.0;
            let hi = ((values.iter().copied().fold(0.0, f32::max) + 10.0) / 50.0).ceil() * 50.0;
            let y = scale(lo, hi);
            for run in s.runs() {
                let points: Vec<[f32; 2]> = run.iter().filter_map(|x| Some([s.x(w, x.time), y(mb(x.memory?))])).collect();
                if points.len() > 1 {
                    area(cx, &points, y(lo), series(2).with_alpha(soft(0.14)));
                    cx.polyline(&points, Stroke::new(1.6).round(), series(2));
                }
            }
            corner(cx, w, &format!("{hi} MB"));
            label(cx, w - 4.0, h - BOTTOM - 13.0, &format!("{lo}"));
        }
        "gpu" => {
            let y = scale(0.0, 100.0);
            stack(cx, s, w, &y, &[(&|x: &PerfSample| x.gpu.unwrap_or(0.0), series(0), false), (&|x: &PerfSample| x.gpu_simulated, series(0), true)]);
            for run in s.runs() {
                let points: Vec<[f32; 2]> = run.iter().filter_map(|x| Some([s.x(w, x.time), y(x.gpu_all?)])).collect();
                if points.len() > 1 {
                    cx.polyline(&points, Stroke::new(1.0).dash(2.0, 3.0), ink3());
                }
            }
            corner(cx, w, "100%");
        }
        _ => {
            let max = s.samples.iter().map(|x| mb(x.vram.total())).fold(0.0, f32::max);
            let hi = (max / 50.0).ceil().max(1.0) * 50.0;
            let y = scale(0.0, hi);
            let part = |i: usize| move |x: &PerfSample| mb(x.vram.parts[i]);
            let (p0, p1, p2, p3, p4) = (part(0), part(1), part(2), part(3), part(4));
            stack(cx, s, w, &y, &[(&p0, series(0), false), (&p1, series(2), false), (&p2, series(1), false), (&p3, series(3), false), (&p4, series(4), false)]);
            corner(cx, w, &format!("{hi} MB"));
        }
    }
    // 钉住的那一刻滑出这一段以后不画：画布不裁剪超出自己范围的东西，负的位置会画到左边写数的那一列上
    // （底下钉住的卡片也是这时藏起来）
    let inside = |t: &f64| *t >= s.start && *t <= s.end;
    if let Some(t) = pin.filter(inside) {
        let x = s.x(w, t);
        cx.fill_rect(x - 0.75, 0.0, 1.5, h, theme::mark());
    }
    if let Some(t) = hovering.filter(inside) {
        let x = s.x(w, t);
        cx.fill_rect(x - 0.5, 0.0, 1.0, h, ink2().with_alpha(0.6));
    }
}

/// 右上角的刻度
fn corner(cx: &mut Canvas, w: f32, text: &str) {
    label(cx, w - 4.0, 3.0, text);
}

/// 右对齐在 `x` 的一小行字，底下垫一块底色：压在曲线上也读得清
fn label(cx: &mut Canvas, x: f32, y: f32, text: &str) {
    let style = CanvasTextStyle::new(10.5).color(ink3()).align(Align::End, Align::Start).tabular_numbers(true);
    if let Some(m) = cx.text_metrics(text, &style) {
        cx.fill_round_rect(x - m.width - 3.0, y - 1.0, m.width + 6.0, m.height + 2.0, 3.0, theme::pane().with_alpha(0.85));
    }
    cx.text(x, y, text, &style);
}

/// 折线下面到 `base` 的一片
fn area(cx: &mut Canvas, points: &[[f32; 2]], base: f32, color: Color) {
    let (Some(first), Some(last)) = (points.first(), points.last()) else { return };
    let mut path = VectorPath::builder().move_to(first[0], base);
    for p in points {
        path = path.line_to(p[0], p[1]);
    }
    cx.fill_path(&path.line_to(last[0], base).close().build(), color);
}

/// 一层层叠起来：`hatched` 的那一层（模拟多等的）画成斜线
type Layer<'a> = (&'a dyn Fn(&PerfSample) -> f32, Color, bool);

fn stack(cx: &mut Canvas, s: &Span, w: f32, y: &dyn Fn(f32) -> f32, layers: &[Layer<'_>]) {
    for run in s.runs() {
        if run.len() < 2 {
            continue;
        }
        let xs: Vec<f32> = run.iter().map(|x| s.x(w, x.time)).collect();
        let mut base = vec![0.0_f32; run.len()];
        for (value, color, hatched) in layers {
            let top: Vec<f32> = run.iter().zip(&base).map(|(x, b)| b + value(x).max(0.0)).collect();
            if top.iter().zip(&base).all(|(t, b)| t - b < 0.05) {
                base = top;
                continue;
            }
            let mut path = VectorPath::builder().move_to(xs[0], y(top[0]));
            for i in 1..run.len() {
                path = path.line_to(xs[i], y(top[i]));
            }
            for i in (0..run.len()).rev() {
                path = path.line_to(xs[i], y(base[i]));
            }
            let path = path.close().build();
            if *hatched {
                cx.fill_path(&path, color.with_alpha(soft(0.14)));
                hatch(cx, &xs, &top, &base, y, *color);
            } else {
                cx.fill_path(&path, color.with_alpha(0.85));
            }
            base = top;
        }
    }
}

/// 斜线：每两次读数之间一格，只画在那一格上下边都在里面的地方（不出界）
fn hatch(cx: &mut Canvas, xs: &[f32], top: &[f32], base: &[f32], y: &dyn Fn(f32) -> f32, color: Color) {
    const STEP: f32 = 5.0;
    for i in 0..xs.len().saturating_sub(1) {
        let (x0, x1) = (xs[i], xs[i + 1]);
        let upper = y(top[i]).max(y(top[i + 1]));
        let lower = y(base[i]).min(y(base[i + 1]));
        if lower - upper < 1.0 || x1 - x0 < 0.5 {
            continue;
        }
        cx.save();
        cx.clip_rect(x0, upper, x1 - x0, lower - upper);
        // x + y 是 STEP 的整数倍的一条条斜线：各格对得上
        let mut c = ((x0 + upper) / STEP).floor() * STEP;
        while c <= x1 + lower {
            cx.line([c - lower, lower], [c - upper, upper], Stroke::new(1.2), color);
            c += STEP;
        }
        cx.restore();
    }
}

/// 模拟着的那几段：后面铺一层淡橙色；帧率那一条顶上一道橙线，写着开了什么
fn bands(cx: &mut Canvas, s: &Span, w: f32, h: f32, labelled: bool) {
    let samples = &s.samples[..];
    let mut i = 0;
    while i < samples.len() {
        if samples[i].simulation.is_off() {
            i += 1;
            continue;
        }
        let mut j = i;
        while j + 1 < samples.len() && samples[j + 1].simulation == samples[i].simulation && samples[j + 1].time - samples[j].time <= GAP {
            j += 1;
        }
        let x0 = s.x(w, samples[i].time - samples[i].span).max(0.0);
        let x1 = s.x(w, samples[j].time).min(w);
        if x1 > x0 {
            let alpha = if aureole::system_appearance().is_dark() { 0.012 } else { 0.09 };
            cx.fill_rect(x0, 0.0, x1 - x0, h, theme::layer().with_alpha(alpha));
            if labelled {
                cx.fill_rect(x0, 0.0, x1 - x0, 2.0, theme::layer());
                // 字不压到右上角的刻度上
                let room = x1.min(w - 34.0) - x0;
                if room > 36.0 {
                    cx.save();
                    cx.clip_rect(x0, 0.0, room, h);
                    cx.text(x0 + 5.0, 4.0, samples[i].simulation.summary(), &CanvasTextStyle::new(11.0).color(theme::layer()).align(Align::Start, Align::Start));
                    cx.restore();
                }
            }
        }
        i = j + 1;
    }
}

/// 底下的时间轴：刻度、指着的那一刻；钉住的那一刻写着多久以前，能跳到时间线上看
fn axis(model: Model, span: Memo<Span>, hovering: Memo<Option<f64>>, width: Signal<f32>) -> Element {
    let ticks = canvas(move |cx| {
        let [w, _] = cx.size();
        span.with(|s| {
            let range = s.end - s.start;
            let step = if range > 120.0 { 60.0 } else if range > 45.0 { 15.0 } else { 10.0 };
            let mut k = 0.0;
            while k <= range + 1e-6 {
                let t = s.end - k;
                let x = s.x(w, t);
                let text = if k == 0.0 { "现在".to_owned() } else if range > 120.0 { format!("−{} 分", (k / 60.0).round()) } else { format!("−{k} 秒") };
                let align = if k == 0.0 { Align::End } else if k >= range - 1e-6 { Align::Start } else { Align::Center };
                cx.text(x, 5.0, text, &CanvasTextStyle::new(10.5).color(ink3()).align(align, Align::Start).tabular_numbers(true));
                k += step;
            }
            // 钉住的那一刻有自己的卡片，指着它时不再写一遍
            if let Some(t) = hovering.get().filter(|t| model.perf_pin.get() != Some(*t)) {
                let x = s.x(w, t);
                let text = ago(s, t);
                let style = CanvasTextStyle::new(10.5).color(theme::pane()).align(Align::Center, Align::Center).tabular_numbers(true);
                let tw = cx.text_metrics(&text, &style).map_or(40.0, |m| m.width) + 10.0;
                let left = (x - tw / 2.0).clamp(0.0, (w - tw).max(0.0));
                cx.fill_round_rect(left, 3.0, tw, 17.0, 4.0, ink());
                cx.text(left + tw / 2.0, 11.5, text, &style);
            }
        });
    })
    .name("perf-axis")
    .height(24)
    .grow(1)
    .min_width(0)
    .margin_right(12);
    let pinned = memo(move || model.perf_pin.get().filter(|t| span.with(|s| *t >= s.start && *t <= s.end)));
    row()
        .name("perf-axis-row")
        .child(rect().width(LABEL).shrink(0))
        .child(row().grow(1).min_width(0).child(ticks).child_when(move || pinned.get().is_some(), move || pin_card(model, span, pinned, width)))
}

/// 钉住的那一刻：多久以前、跳到时间线上看、取消
fn pin_card(model: Model, span: Memo<Span>, pinned: Memo<Option<f64>>, width: Signal<f32>) -> Element {
    let left = move || {
        let (Some(t), w) = (pinned.get(), width.get()) else { return px(0.0) };
        let x = span.with(|s| s.x(w, t));
        // 放在线的右边，放不下时放左边
        px(if x + 230.0 > w { (x - 236.0).max(0.0) } else { x + 6.0 })
    };
    row()
        .name("perf-pin")
        .inset_left(left)
        .inset_top(-1)
        .height(24)
        .padding_left(9)
        .padding_right(3)
        .gap(8)
        .radius(6)
        .align(Align::Center)
        .background(theme::float)
        .shadow(float_shadow)
        .font_size(12)
        .child(text(move || pinned.get().map(|t| span.with(|s| ago(s, t))).unwrap_or_default()).font_family(mono()).font_size(11.5).color(ink))
        .child(theme::link("perf-pin-timeline", "在时间线上看这一刻", move || {
            let Some(t) = pinned.get_untracked() else { return };
            model.timeline_shown.set(true);
            if model.frozen.get_untracked().is_none() {
                model.toggle_pause();
            }
            model.scrub_to(t);
        }))
        .child(
            rect()
                .name("perf-pin-close")
                .size(18, 18)
                .radius(3)
                .align(Align::Center)
                .justify(Justify::Center)
                .color(ink3)
                .cursor(aureole::Cursor::Pointer)
                .focusable(true)
                .accessibility_role(Role::Button)
                .accessibility_name("取消钉住")
                .tooltip("取消钉住")
                .on_click(move || model.perf_pin.set(None))
                .child(icon(icon::CLOSE, 12.0)),
        )
}

/// 离这一段的右边多久："−12.5 秒"，右边就是"现在"
fn ago(s: &Span, t: f64) -> String {
    let d = (s.end - t).max(0.0);
    if d < 0.05 {
        "现在".to_owned()
    } else if d >= 60.0 {
        format!("−{} 分 {} 秒", (d / 60.0).floor(), (d % 60.0).round())
    } else {
        format!("−{d:.1} 秒")
    }
}

// ---- 模拟慢的机器 ----

/// 左边：模拟慢的机器。开着的值是橙色的，标题栏和应用的窗口里写着"模拟中"
fn simulation(model: Model) -> Element {
    let sim = move || model.simulation.get();
    let set = move |change: &dyn Fn(&mut Simulation)| {
        let mut s = model.simulation.get_untracked();
        change(&mut s);
        model.set_simulation(s);
    };
    let hint = |t: &'static str| text(t).font_size(11.5).color(ink3).line_height(1.55).margin_top(6);
    column()
        .name("perf-simulate")
        .width(SIDEBAR)
        .shrink(0)
        .padding_x(16)
        .padding_y(12)
        .child(
            row()
                .height(28)
                .align(Align::Center)
                .child(text("模拟慢的机器").font_size(12.5).font_weight(theme::SEMIBOLD))
                .child(rect().grow(1))
                .child_when(move || !sim().is_off(), move || theme::link("perf-reset", "全部还原", move || model.set_simulation(Simulation::default()))),
        )
        .child(choice("CPU", segmented("perf-cpu", vec![("1×", 1.0), ("2×", 2.0), ("4×", 4.0), ("6×", 6.0)], move || sim().cpu, move |k| set(&|s| s.cpu = k))).child(hint("主线程、渲染线程、后台任务每干完一段活，按它用的时间多等几倍")))
        .child(choice("GPU", segmented("perf-gpu", vec![("1×", 1.0), ("2×", 2.0), ("4×", 4.0)], move || sim().gpu, move |k| set(&|s| s.gpu = k))).child(hint("按量到的 GPU 时间，渲染线程多等几倍再交下一帧")))
        .child(choice("刷新率", segmented("perf-fps", vec![("跟显示器", None), ("60", Some(60.0)), ("30", Some(30.0))], move || sim().max_fps, move |f| set(&|s| s.max_fps = f))))
        .child(choice("显存", segmented("perf-vram", vec![("够用", false), ("紧", true)], move || sim().tight_vram, move |t| set(&|s| s.tight_vram = t))).child(hint("关掉分组缓存：看缓存不住时要多画多少")))
        .child(theme::hline().margin_y(8))
        .child(check("perf-low-power", "低电量模式", "帧时钟最多出 60 帧，应用读到开着", move || sim().low_power, move || set(&|s| s.low_power = !s.low_power)))
        .child(check("perf-reduced-motion", "减少动态效果", "应用读到系统打开了它", move || sim().reduced_motion, move || set(&|s| s.reduced_motion = !s.reduced_motion)))
        .child(theme::hline().margin_y(8))
        .child(hint("要真的慢：Windows、Linux 上用 AUREOLE_GPU=software 启动应用（软件渲染）；macOS 没有软件渲染"))
        .child(text("工具断开时全部还原").font_size(11.5).color(ink3).margin_top(14))
}

fn choice(name: &'static str, control: Element) -> Element {
    column().padding_y(8).child(text(name).font_size(12).color(ink2).margin_bottom(6)).child(control)
}

/// 几个挨着的按钮选一个：选中的浮起来；不是第一个（不模拟）时字是橙色
fn segmented<T: PartialEq + Copy + 'static>(name: &'static str, options: Vec<(&'static str, T)>, current: impl Fn() -> T + Copy + 'static, pick: impl Fn(T) + Copy + 'static) -> Element {
    let default = options[0].1;
    row().name(name).padding(2).gap(2).radius(7).background(theme::fill).children(options.into_iter().enumerate().map(move |(i, (label, value))| {
        let on = move || current() == value;
        let hovered = signal(false);
        text(label)
            .name(format!("{name}-{i}"))
            .focusable(true)
            .accessibility_role(Role::RadioButton)
            .accessibility_checked(on)
            .accessibility_name(label)
            .grow(1)
            .height(24)
            .radius(5)
            .text_align(TextAlign::Center)
            .line_height(24.0 / 12.0)
            .font_size(12)
            .font_weight(move || if on() && value != default { theme::SEMIBOLD } else { 400.0 })
            .cursor(aureole::Cursor::Pointer)
            .background(move || if on() { theme::pane() } else { Color::TRANSPARENT })
            .shadow(move || if on() { Shadows::new([Shadow::new(0.0, 1.0, 2.0, Color::BLACK.with_alpha(0.14))]) } else { Shadows::default() })
            .color(move || if on() && value != default { theme::layer() } else if on() || hovered.get() { ink() } else { ink2() })
            .on_hover(move |inside| hovered.set(inside))
            .on_click(move || pick(value))
    }))
}

/// 能勾的一行：勾的框、名字、下面一行小字
fn check(name: &'static str, label: &'static str, note: &'static str, on: impl Fn() -> bool + Copy + 'static, toggle: impl Fn() + 'static) -> Element {
    let hovered = signal(false);
    row()
        .name(name)
        .focusable(true)
        .accessibility_role(Role::CheckBox)
        .accessibility_checked(on)
        .accessibility_name(label)
        .gap(8)
        .padding_y(5)
        .align(Align::Start)
        .cursor(aureole::Cursor::Pointer)
        .on_hover(move |inside| hovered.set(inside))
        .on_click(toggle)
        .child(
            rect()
                .size(16, 16)
                .shrink(0)
                .margin_top(1)
                .radius(4)
                .align(Align::Center)
                .justify(Justify::Center)
                .background(move || if on() { theme::layer() } else if hovered.get() { theme::line2() } else { theme::fill() })
                .color(theme::pane)
                .child_when(on, || icon(icon::CHECK, 14.0)),
        )
        .child(column().gap(2).child(text(label).font_size(12.5).color(ink)).child(text(note).font_size(11.5).color(ink3)))
}

/// 标题栏上的"模拟中"：在模拟时每一页都看得到，点了回到性能页、打开左边
pub fn simulating_chip(model: Model) -> Element {
    let summary = move || {
        let s = model.simulation.get();
        let parts: Vec<String> = s.summary().split(" · ").map(str::to_owned).collect();
        let short = if parts.len() > 2 { format!("{} 等 {} 项", parts[..2].join(" · "), parts.len()) } else { parts.join(" · ") };
        format!("模拟中 · {short}")
    };
    // 外层被标题栏拉满整行高，里面的提示条要在这一层居中，不然贴在顶上
    row().align(Align::Center).child_when(move || !model.simulation.with(Simulation::is_off), move || {
        row()
            .name("simulating")
            .height(22)
            .padding_x(9)
            .gap(6)
            .radius(11)
            .align(Align::Center)
            .margin_right(6)
            .cursor(aureole::Cursor::Pointer)
            .background(move || theme::layer().with_alpha(0.14))
            .color(theme::layer)
            .font_size(12)
            .tooltip("应用像在慢的机器上跑：点了回到性能页")
            .on_click(move || {
                model.perf_sidebar.set(true);
                model.show_page(crate::model::Left::Performance);
            })
            .child(rect().size(6, 6).radius(3).background(theme::layer))
            .child(text(summary).max_lines(1))
    })
}
