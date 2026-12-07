//! 检查器里的动画：按复制下来的轨道算出来的曲线（和屏幕上的一样），竖线是此刻；参数能改，回车用新参数从头放；
//! 复制成 `.transition(..)`；这个元素上别的动画。

use aureole::prelude::*;
use devtools::protocol::{AnimationInfo, CurveEdit, CurveInfo};

use super::inspector::{Header, activity, blank, dot, line, seconds};
use super::theme::{self, chip, ink, ink2, ink3, section};
use crate::code;
use crate::model::{Model, Selection};

/// 选中的动画
pub fn view(model: Model, seq: u64) -> Element {
    let Some(first) = untracked(|| model.animation(seq)) else { return blank("这段动画的记录已经没了") };
    let animation = memo(move || model.animation(seq).unwrap_or_else(|| first.clone()));
    let node = untracked(|| animation.get().node);
    let summary = line()
        .child(text(move || curve_name(&animation.get().curve)))
        .child(dot())
        .child(text(move || {
            let a = animation.get();
            format!("从 {} 到 {}", a.from, a.to)
        }))
        .child(row().child_keyed(move || state_word(&animation.get()), |word| if word.is_empty() { rect() } else { chip(word, false) }));
    let actions = row()
        .gap(6)
        .child(theme::small_button("replay", "从头再放", move || model.replay(seq, None)))
        .child(theme::small_button("copy-curve", "复制写法", move || model.copy(code::curve_code(&animation.get_untracked()), "复制了过渡的写法")))
        .child(theme::small_button("show-element", "看元素", move || model.select_element(node)));
    column()
        .name("animation-view")
        .child(
            Header {
                path: None,
                title: Box::new(move || animation.get().property),
                rest: Box::new(move || format!("→ {}", model.element_label(animation.get().node))),
                line: summary,
                actions,
            }
            .view(),
        )
        .child(section("曲线", "按曲线算出来的值，竖线是此刻；暂停后拖时间线看任意一刻", curve_canvas(model, seq)))
        .child(section("参数", "回车用新参数从头放", params(model, seq, animation)))
        .child(section("这个元素上别的动画", "", others(model, seq, node)))
}

fn state_word(a: &AnimationInfo) -> String {
    if a.running {
        "正在动".to_owned()
    } else if a.interrupted {
        "被打断".to_owned()
    } else {
        String::new()
    }
}

/// 曲线写成一句话
pub fn curve_name(curve: &CurveInfo) -> String {
    match curve {
        CurveInfo::Spring { response_ms, damping_ratio } => format!("弹簧 · 响应 {} ms · 阻尼比 {damping_ratio}", response_ms.round()),
        CurveInfo::Tween { duration_ms, repeat, .. } => {
            let repeat = match repeat.as_str() {
                "forever" => " · 一直循环",
                "alternate" => " · 来回",
                _ => "",
            };
            format!("补间 {} ms{repeat}", duration_ms.round())
        }
    }
}

/// 曲线：横轴是时间（从开始到停下），竖轴是值；竖线和圆点是此刻
fn curve_canvas(model: Model, seq: u64) -> Element {
    canvas(move |cx| {
        model.tick.get();
        let [w, h] = cx.size();
        let Some(track) = model.curve.get().filter(|t| t.animation.seq == seq) else {
            cx.text(0.0, 16.0, "读取中…", &CanvasTextStyle::new(12.0).color(ink3()));
            return;
        };
        let points = &track.points;
        let (Some(&(t0, v0)), Some(&(t1, v1))) = (points.first(), points.last()) else { return };
        let duration = (t1 - t0).max(1e-3);
        let (lo, hi) = (track.range[0].min(v0.min(v1)), track.range[1].max(v0.max(v1)));
        let span = (hi - lo).max(1e-6);
        let (left, right, top, bottom) = (40.0, w - 8.0, 12.0, h - 22.0);
        let x_of = |t: f64| left + ((t - t0) / duration) as f32 * (right - left);
        let y_of = |v: f32| bottom - (v - lo) / span * (bottom - top);
        let small = CanvasTextStyle::new(11.0).color(ink3()).tabular_numbers(true);
        // 起点、终点两条横线
        cx.line([left, y_of(v0)], [right, y_of(v0)], Stroke::new(1.0), theme::line());
        cx.line([left, y_of(v1)], [right, y_of(v1)], Stroke::new(1.0).dash(4.0, 4.0), theme::line());
        cx.text(0.0, y_of(v0) + 4.0, track.animation.from.clone(), &small);
        cx.text(0.0, y_of(v1) + 4.0, track.animation.to.clone(), &small);
        cx.text(right, h - 4.0, format!("{} ms", (duration * 1000.0).round()), &small.clone().align(Align::End, Align::Baseline));
        let line: Vec<[f32; 2]> = points.iter().map(|&(t, v)| [x_of(t), y_of(v)]).collect();
        cx.polyline(&line, Stroke::new(2.0).round(), ink());
        // 此刻：动画时钟的读数（跟着此刻走时按收到以后过了多久往后推）
        let clock = model.clock.get();
        let mut now = clock.time;
        if !clock.paused
            && let Some(app) = model.app_clock.get()
        {
            now += app.elapsed() * clock.speed;
        }
        let t = if t0.is_finite() && t1.is_finite() && now.is_finite() { now.clamp(t0, t1.max(t0)) } else { t0 };
        let x = x_of(t);
        let value = sample(points, t);
        cx.line([x, top - 6.0], [x, bottom + 6.0], Stroke::new(1.0).dash(3.0, 3.0), theme::mark());
        cx.fill_circle(x, y_of(value), 4.5, theme::mark());
        cx.text((x + 7.0).min(right - 50.0), top + 4.0, format!("{} ms", ((t - t0) * 1000.0).round()), &CanvasTextStyle::new(11.0).color(ink2()).tabular_numbers(true));
    })
    .name("curve")
    .height(160)
}

/// 曲线在 `t` 的值（相邻两点插值）
fn sample(points: &[(f64, f32)], t: f64) -> f32 {
    let Some(i) = points.iter().position(|&(pt, _)| pt >= t) else { return points.last().map_or(0.0, |p| p.1) };
    if i == 0 {
        return points[0].1;
    }
    let ((a, va), (b, vb)) = (points[i - 1], points[i]);
    let k = if b > a { ((t - a) / (b - a)) as f32 } else { 1.0 };
    va + (vb - va) * k
}

/// 参数：弹簧的响应时间、阻尼比，补间的时长；停下来要多久、冲过头多少
fn params(model: Model, seq: u64, animation: Memo<AnimationInfo>) -> Element {
    let curve = untracked(|| animation.get().curve);
    let row_of = |label: &'static str, input: Element, unit: &'static str| {
        row().gap(10).align(Align::Center).font_size(13).child(text(label).width(84).shrink(0)).child(input).child(text(unit).font_size(12).color(ink3))
    };
    let number_field = |name: &'static str, value: Signal<String>, submit: Box<dyn Fn()>| {
        theme::input(name, value).width(88).on_submit(move |_| submit())
    };
    let mut out = column().gap(8);
    match curve {
        CurveInfo::Spring { response_ms, damping_ratio } => {
            let response = signal(format!("{}", response_ms.round()));
            let damping = signal(format!("{damping_ratio}"));
            let replay = move || {
                let edit = CurveEdit { response_ms: response.get_untracked().trim().parse().ok(), damping_ratio: damping.get_untracked().trim().parse().ok(), duration_ms: None };
                model.replay(seq, Some(edit));
                model.notice.set(Some("用新参数从头放了一遍".to_owned()));
            };
            out = out
                .child(row_of("响应时间", number_field("param-response", response, Box::new(replay)), "ms"))
                .child(row_of("阻尼比", number_field("param-damping", damping, Box::new(replay)), "1 不回弹，越小越弹"));
        }
        CurveInfo::Tween { duration_ms, .. } => {
            let duration = signal(format!("{}", duration_ms.round()));
            let replay = move || {
                let edit = CurveEdit { response_ms: None, damping_ratio: None, duration_ms: duration.get_untracked().trim().parse().ok() };
                model.replay(seq, Some(edit));
                model.notice.set(Some("用新参数从头放了一遍".to_owned()));
            };
            out = out.child(row_of("时长", number_field("param-duration", duration, Box::new(replay)), "ms"));
        }
    }
    let facts = move || {
        let a = animation.get();
        let mut parts = Vec::new();
        if let Some(end) = a.end {
            parts.push(format!("停下来约 {} ms", ((end - a.start) * 1000.0).round()));
        } else {
            parts.push("一直在动".to_owned());
        }
        if let Some(track) = model.curve.get().filter(|t| t.animation.seq == a.seq)
            && let (Some(first), Some(last)) = (track.points.first(), track.points.last())
        {
            let travel = last.1 - first.1;
            if travel.abs() > 1e-6 {
                let beyond = if travel > 0.0 { track.range[1] - last.1 } else { last.1 - track.range[0] };
                let overshoot = (beyond / travel.abs()).max(0.0) * 100.0;
                if overshoot > 0.05 {
                    parts.push(format!("冲过头 {overshoot:.1}%"));
                }
            }
        }
        if a.compositor {
            parts.push("合成层上，渲染线程推进".to_owned());
        }
        parts.join(" · ")
    };
    out.child(text(facts).font_size(12.5).color(ink2).margin_top(4))
}

/// 这个元素上别的动画，新的在上面
fn others(model: Model, seq: u64, node: u64) -> Element {
    column().child_keyed(
        move || model.animations.with(|all| all.iter().rev().filter(|a| a.node == node && a.seq != seq).take(5).map(|a| (a.seq, a.host_start, a.property.clone(), state_word(a))).collect::<Vec<_>>()),
        move |list| {
            if list.is_empty() {
                return column().child(theme::empty("没有"));
            }
            column().children(list.into_iter().map(move |(other, start, property, state)| {
                let note = if state.is_empty() { "放完了".to_owned() } else { state };
                activity(format!("other-animation-{other}"), seconds(start), property, note, move || model.select(Selection::Animation(other)))
            }))
        },
    )
}
