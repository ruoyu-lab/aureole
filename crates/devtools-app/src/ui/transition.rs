//! 样式页里的过渡用的：曲线怎么算（补间按缓动、弹簧按响应时间和阻尼比，和框架算的一样）、曲线的小图，
//! 和改曲线的浮层（决策见开发工具的参考）：
//!
//! - 标题写属性，旁边跟现成的都对不上时写"自定"，下面一行是写进代码会是的样子
//! - 曲线图按曲线实际走到的范围缩放（冲过头的弹簧也在框里），补间的两个控制点一直在图上，拖就是自定；下面写多久走完、冲过头多少
//! - 八条现成的曲线一格一格摆着（补间五种、弹簧三种，补间和弹簧不分开），每格带小图，选哪个下面就出哪个的参数
//! - 参数一根滑条加一个数字框：数字框随便打，打的时候不改它的字；打对了（在范围里）马上用上，打错了框变红、字划掉、
//!   曲线不动，下面写范围，也不偷偷改掉；上下键一步一步调（Shift 十倍）
//! - ▶ 在应用里放一遍。改了应用里马上用上；回车、点外面定下，Esc 回到打开时的样子

use aureole::prelude::*;
use aureole::{Builtin, Easing, Key, NamedKey, Slider};
use devtools::protocol::CurveInfo;

use super::theme::{self, float_shadow, ink, ink2, ink3, mono};
use crate::model::Model;

/// 缓动现成的几种：名字和三次贝塞尔的两个控制点
pub const EASINGS: [(&str, [f32; 4]); 4] =
    [("ease", [0.25, 0.1, 0.25, 1.0]), ("ease_in", [0.42, 0.0, 1.0, 1.0]), ("ease_out", [0.0, 0.0, 0.58, 1.0]), ("ease_in_out", [0.42, 0.0, 0.58, 1.0])];
/// 弹簧现成的几种：名字、响应时间（毫秒）、阻尼比
pub const SPRINGS: [(&str, f64, f32); 3] = [("smooth", 450.0, 1.0), ("snappy", 300.0, 0.86), ("bouncy", 500.0, 0.6)];

/// 加过渡时先给的曲线
pub fn default_curve() -> CurveInfo {
    CurveInfo::Tween { duration_ms: 200.0, easing: bezier_text(EASINGS[2].1), repeat: "once".to_owned() }
}

/// 缓动的写法读成两个控制点（`linear` 是 `None`）
pub fn bezier_of(easing: &str) -> Option<[f32; 4]> {
    let inside = easing.trim().strip_prefix("cubic_bezier(")?.strip_suffix(')')?;
    let n: Vec<f32> = inside.split(',').map(|v| v.trim().parse().ok()).collect::<Option<_>>()?;
    n.try_into().ok()
}

/// 两个控制点写成缓动的写法
pub fn bezier_text(b: [f32; 4]) -> String {
    let n = |v: f32| {
        let r = (v * 1000.0).round() / 1000.0;
        format!("{r}")
    };
    format!("cubic_bezier({}, {}, {}, {})", n(b[0]), n(b[1]), n(b[2]), n(b[3]))
}

/// 缓动是现成的哪一种（`linear`、`ease_out`……），都不是时是 `custom`
pub fn easing_name(easing: &str) -> &'static str {
    if easing.trim() == "linear" {
        return "linear";
    }
    let Some(b) = bezier_of(easing) else { return "custom" };
    EASINGS.iter().find(|(_, p)| p.iter().zip(b).all(|(a, b)| (a - b).abs() < 1e-3)).map_or("custom", |(name, _)| name)
}

fn easing_of(easing: &str) -> Easing {
    match bezier_of(easing) {
        Some([a, b, c, d]) => Easing::CubicBezier(a, b, c, d),
        None => Easing::Linear,
    }
}

/// 弹簧从 0 到 1：`t` 毫秒时走到哪（响应时间是没有阻尼时振一个周期）
fn spring_at(response_ms: f64, damping: f32, t_ms: f64) -> f32 {
    let w = std::f64::consts::TAU / (response_ms / 1000.0).max(1e-4);
    let (z, t) = (f64::from(damping), t_ms / 1000.0);
    let x = if z < 1.0 {
        let wd = w * (1.0 - z * z).sqrt();
        1.0 - (-z * w * t).exp() * ((wd * t).cos() + (z * w / wd) * (wd * t).sin())
    } else if (z - 1.0).abs() < 1e-6 {
        1.0 - (-w * t).exp() * (1.0 + w * t)
    } else {
        let s = (z * z - 1.0).sqrt();
        let (r1, r2) = (-w * (z - s), -w * (z + s));
        1.0 - (r2 * (r1 * t).exp() - r1 * (r2 * t).exp()) / (r2 - r1)
    };
    x as f32
}

/// 走完要多久（毫秒）：补间是时长，弹簧是离终点一直在千分之二以内的那一刻
pub fn settle_ms(curve: &CurveInfo) -> f64 {
    match curve {
        CurveInfo::Tween { duration_ms, .. } => duration_ms.max(1.0),
        CurveInfo::Spring { response_ms, damping_ratio } => {
            let mut t = 0.0;
            while t < 5000.0 {
                if (0..25).all(|i| (1.0 - spring_at(*response_ms, *damping_ratio, t + f64::from(i) * 8.0)).abs() < 0.002) {
                    return t.max(60.0);
                }
                t += 4.0;
            }
            5000.0
        }
    }
}

/// `t` 毫秒时走到哪（0 是起点、1 是终点，弹簧会冲过头）
pub fn value_at(curve: &CurveInfo, t_ms: f64) -> f32 {
    match curve {
        CurveInfo::Tween { duration_ms, easing, .. } => easing_of(easing).apply((t_ms / duration_ms.max(1.0)).clamp(0.0, 1.0) as f32),
        CurveInfo::Spring { response_ms, damping_ratio } => spring_at(*response_ms, *damping_ratio, t_ms),
    }
}

/// 曲线的小图：走一遍的样子（过渡那一行、有过渡的属性后面）
pub fn spark(curve: impl Fn() -> Option<CurveInfo> + 'static, width: f32, height: f32) -> Element {
    canvas(move |cx| {
        let Some(c) = curve() else { return };
        let [w, h] = cx.size();
        let total = settle_ms(&c);
        let points: Vec<[f32; 2]> = (0..=24).map(|i| {
            let k = i as f32 / 24.0;
            [k * w, h - 2.0 - value_at(&c, f64::from(k) * total) * (h - 4.0)]
        }).collect();
        cx.polyline(&points, Stroke::new(1.3).round(), ink2());
    })
    .size(width, height)
    .shrink(0)
}

/// 改曲线的浮层里按 Esc 时怎么回去
#[derive(Clone)]
pub enum Back {
    /// 打开时没改过、是刚加的：撤掉改动（回到代码里写的，加的撤掉）
    Restore,
    /// 打开时已经改过：写回那时的曲线
    Curve(CurveInfo),
}

impl Back {
    /// 回去，关上浮层
    pub fn apply(&self, model: Model, node: u64, name: &str) {
        match self {
            Back::Restore => model.restore_transition(node, name),
            Back::Curve(curve) => model.set_transition(node, name, curve.clone()),
        }
        model.curve_editing.set(None);
    }
}

/// 八条现成的曲线：补间五种（时长用此刻的，此刻不是补间时 250ms）、弹簧三种
fn presets(current: &CurveInfo) -> Vec<(&'static str, CurveInfo)> {
    let ms = match current {
        CurveInfo::Tween { duration_ms, .. } => *duration_ms,
        CurveInfo::Spring { .. } => 250.0,
    };
    let tween = |easing: String| CurveInfo::Tween { duration_ms: ms, easing, repeat: "once".to_owned() };
    let mut out: Vec<(&'static str, CurveInfo)> = EASINGS.iter().map(|(n, b)| (*n, tween(bezier_text(*b)))).collect();
    out.push(("linear", tween("linear".to_owned())));
    out.extend(SPRINGS.iter().map(|(n, r, d)| (*n, CurveInfo::Spring { response_ms: *r, damping_ratio: *d })));
    out
}

/// 此刻是哪一条现成的（补间只看缓动，不看时长）；都不是时是 `None`（自定）
pub fn preset_of(curve: &CurveInfo) -> Option<&'static str> {
    match curve {
        CurveInfo::Tween { easing, .. } => Some(easing_name(easing)).filter(|n| *n != "custom"),
        CurveInfo::Spring { response_ms, damping_ratio } => crate::ui::spring_preset(*response_ms, *damping_ratio),
    }
}

/// 一个能改的参数：数字框的范围、滑条的范围和一步多大、怎么读、怎么写
#[derive(Clone, Copy)]
struct Param {
    key: &'static str,
    label: &'static str,
    unit: &'static str,
    /// 数字框接受的范围
    range: [f64; 2],
    /// 滑条的范围（比数字框的窄，常用的那一段）
    slider: [f64; 2],
    step: f64,
    read: fn(&CurveInfo) -> Option<f64>,
    write: fn(&mut CurveInfo, f64),
}

const DURATION: Param = Param {
    key: "duration",
    label: "时长",
    unit: "ms",
    range: [0.0, 60_000.0],
    slider: [0.0, 2000.0],
    step: 10.0,
    read: |c| if let CurveInfo::Tween { duration_ms, .. } = c { Some(*duration_ms) } else { None },
    write: |c, v| {
        if let CurveInfo::Tween { duration_ms, .. } = c {
            *duration_ms = v;
        }
    },
};
const RESPONSE: Param = Param {
    key: "response",
    label: "响应时间",
    unit: "ms",
    range: [10.0, 10_000.0],
    slider: [50.0, 2000.0],
    step: 10.0,
    read: |c| if let CurveInfo::Spring { response_ms, .. } = c { Some(*response_ms) } else { None },
    write: |c, v| {
        if let CurveInfo::Spring { response_ms, .. } = c {
            *response_ms = v;
        }
    },
};
const DAMPING: Param = Param {
    key: "damping",
    label: "阻尼比",
    unit: "",
    range: [0.05, 2.0],
    slider: [0.05, 2.0],
    step: 0.05,
    read: |c| if let CurveInfo::Spring { damping_ratio, .. } = c { Some(f64::from(*damping_ratio)) } else { None },
    write: |c, v| {
        if let CurveInfo::Spring { damping_ratio, .. } = c {
            *damping_ratio = v as f32;
        }
    },
};

/// 补间的四个控制点（x 在 0 到 1，y 能冲出去）；linear 读成一样的 `(0, 0, 1, 1)`，改了就是三次贝塞尔
fn bezier_param(i: usize) -> Param {
    fn points(c: &CurveInfo) -> Option<[f32; 4]> {
        match c {
            CurveInfo::Tween { easing, .. } => Some(bezier_of(easing).unwrap_or([0.0, 0.0, 1.0, 1.0])),
            CurveInfo::Spring { .. } => None,
        }
    }
    fn put(c: &mut CurveInfo, i: usize, v: f64) {
        if let Some(mut b) = points(c)
            && let CurveInfo::Tween { easing, .. } = c
        {
            b[i] = v as f32;
            *easing = bezier_text(b);
        }
    }
    const READ: [fn(&CurveInfo) -> Option<f64>; 4] = [
        |c| points(c).map(|b| f64::from(b[0])),
        |c| points(c).map(|b| f64::from(b[1])),
        |c| points(c).map(|b| f64::from(b[2])),
        |c| points(c).map(|b| f64::from(b[3])),
    ];
    const WRITE: [fn(&mut CurveInfo, f64); 4] = [|c, v| put(c, 0, v), |c, v| put(c, 1, v), |c, v| put(c, 2, v), |c, v| put(c, 3, v)];
    let x = i.is_multiple_of(2);
    Param {
        key: ["x1", "y1", "x2", "y2"][i],
        label: "",
        unit: "",
        range: if x { [0.0, 1.0] } else { [-1.0, 2.0] },
        slider: [0.0, 1.0],
        step: 0.05,
        read: READ[i],
        write: WRITE[i],
    }
}

/// 数写成框里的字：最多三位小数，去掉多余的零
fn shown(v: f64) -> String {
    let r = (v * 1000.0).round() / 1000.0;
    format!("{r}")
}

/// 框里的字是不是一个在范围里的数
fn accepted(text: &str, p: Param) -> Option<f64> {
    let v: f64 = text.trim().parse().ok()?;
    (v.is_finite() && v >= p.range[0] && v <= p.range[1]).then_some(v)
}

/// 改曲线的浮层：`start` 是打开时的曲线，改了马上发给应用。回车、点外面定下；Esc 由浮层的关闭回调按 [`Back`] 回去
pub fn editor(model: Model, node: u64, name: String, start: CurveInfo) -> Element {
    let draft = signal(start);
    // 改了就发（打开时那一次不发）
    {
        let (name, first) = (name.clone(), stored_value(true));
        Effect::new(move || {
            let curve = draft.get();
            if first.get() {
                first.set(false);
                return;
            }
            model.set_transition(node, &name, curve);
        });
    }
    let close = move || model.curve_editing.set(None);
    let custom = move || draft.with(|c| preset_of(c).is_none());
    let head = row()
        .align(Align::Center)
        .gap(8)
        .child(text(format!("{} 的过渡", crate::code::camel(&name))).font_family(mono()).font_size(13.5).font_weight(600.0))
        .child(row().child_keyed(custom, |custom| {
            if !custom {
                return rect();
            }
            text("自定").name("curve-custom-tag").font_size(11).padding_x(6).padding_y(1).radius(5).color(theme::mark).background(theme::mark_soft)
        }));
    let code = text(move || draft.with(crate::code::curve_value)).name("curve-code").margin_top(3).max_lines(1).font_family(mono()).font_size(11.5).color(ink2);
    let facts = text(move || draft.with(facts_of)).name("curve-facts").margin_top(6).font_family(mono()).font_size(11).color(ink3);
    let kind = move || matches!(draft.get(), CurveInfo::Tween { .. });
    let params = column().margin_top(10).gap(9).child_keyed(kind, move |tween| {
        if tween {
            column().gap(9).child(param_row(DURATION, draft, close)).child(bezier_row(draft, close))
        } else {
            column().gap(9).child(param_row(RESPONSE, draft, close)).child(param_row(DAMPING, draft, close))
        }
    });
    let play = {
        let name = name.clone();
        theme::small_button("play-transition-now", "▶ 放一遍", move || model.play_transition(node, &name))
    };
    let foot = row().margin_top(12).gap(10).align(Align::Center).child(play).child(rect().grow(1)).child(text("回车定下 · Esc 撤回").font_size(11).color(ink3));
    column()
        .name("curve-editor")
        .width(380)
        .padding_x(14)
        .padding_y(12)
        .radius(12)
        .background(theme::float)
        .shadow(float_shadow)
        .font_size(12.5)
        .color(ink)
        .on_key_down(move |e: &KeyEvent| {
            if e.key == Key::Named(NamedKey::Enter) {
                e.stop_propagation();
                close();
            }
        })
        .child(head)
        .child(code)
        .child(graph(draft))
        .child(facts)
        .child(preset_grid(draft))
        .child(params)
        .child(foot)
}

/// 图下面的一行：补间多久走完；弹簧约多久停下、冲过头多少
fn facts_of(curve: &CurveInfo) -> String {
    let total = settle_ms(curve);
    match curve {
        CurveInfo::Tween { duration_ms, .. } => format!("{} ms 走完", shown(*duration_ms)),
        CurveInfo::Spring { .. } => {
            let peak = (0..=400).map(|i| value_at(curve, total * f64::from(i) / 400.0)).fold(0.0_f32, f32::max);
            let over = if peak > 1.001 { format!("冲过头 {}%", ((peak - 1.0) * 100.0).round()) } else { "不冲过头".to_owned() };
            format!("约 {} ms 停下 · {over}", total.round())
        }
    }
}

/// 八格现成的曲线：每格一张小图和名字，选着的是强调色的浅底；点了换成它
fn preset_grid(draft: Signal<CurveInfo>) -> Element {
    let cells: Vec<Element> = (0..8)
        .map(|i| {
            let hovered = signal(false);
            let entry = move || untracked(|| draft.with(presets))[i].clone();
            let name = untracked(entry).0;
            let on = move || draft.with(|c| preset_of(c) == Some(name));
            let curve = move || Some(draft.with(presets)[i].1.clone());
            column()
                .name(format!("preset-{name}"))
                .grow(1)
                .basis(0)
                .padding_y(5)
                .gap(3)
                .radius(8)
                .align(Align::Center)
                .cursor(aureole::Cursor::Pointer)
                .background(move || if on() { theme::mark_soft() } else if hovered.get() { theme::hover() } else { Color::TRANSPARENT })
                .on_hover(move |inside| hovered.set(inside))
                .on_click(move || draft.set(entry().1))
                .child(curve_picture(curve, 46.0, 24.0, move || if on() { theme::mark() } else if hovered.get() { ink2() } else { ink3() }))
                .child(text(name).font_family(mono()).font_size(10.5).color(move || if on() { theme::mark() } else { ink2() }))
        })
        .collect();
    let mut cells = cells.into_iter();
    let line = |cells: &mut dyn Iterator<Item = Element>| row().gap(4).children(cells.take(4).collect::<Vec<_>>());
    column().name("curve-presets").margin_top(12).gap(4).child(line(&mut cells)).child(line(&mut cells))
}

/// 曲线的小图（颜色能变）：走一遍的样子，纵向按走到的范围放
fn curve_picture(curve: impl Fn() -> Option<CurveInfo> + 'static, width: f32, height: f32, color: impl Fn() -> Color + 'static) -> Element {
    canvas(move |cx| {
        let Some(c) = curve() else { return };
        let [w, h] = cx.size();
        let total = settle_ms(&c);
        let values: Vec<f32> = (0..=40).map(|i| value_at(&c, total * f64::from(i) / 40.0)).collect();
        let (lo, hi) = values.iter().fold((0.0_f32, 1.0_f32), |(lo, hi), v| (lo.min(*v), hi.max(*v)));
        let points: Vec<[f32; 2]> = values.iter().enumerate().map(|(i, v)| [i as f32 / 40.0 * w, h - 3.0 - (v - lo) / (hi - lo) * (h - 6.0)]).collect();
        cx.polyline(&points, Stroke::new(1.4).round(), color());
    })
    .size(width, height)
    .shrink(0)
}

/// 曲线图的留白：左（写起点、终点）、右、上、下（写多久）
const GRAPH: [f32; 4] = [30.0, 12.0, 14.0, 18.0];
const GRAPH_HEIGHT: f32 = 136.0;

/// 曲线图的纵向范围：曲线走到的最低、最高（至少 0 到 1），补间的控制点也算上，上下各留一点
fn value_range(c: &CurveInfo) -> (f32, f32) {
    let total = settle_ms(c);
    let (mut lo, mut hi) = (0.0_f32, 1.0_f32);
    for i in 0..=200 {
        let v = value_at(c, total * f64::from(i) / 200.0);
        lo = lo.min(v);
        hi = hi.max(v);
    }
    if let CurveInfo::Tween { easing, .. } = c
        && let Some(b) = bezier_of(easing)
    {
        lo = lo.min(b[1]).min(b[3]);
        hi = hi.max(b[1]).max(b[3]);
    }
    let pad = (hi - lo) * 0.06;
    (lo - pad, hi + pad)
}

/// 曲线图：起点、终点两条横线，曲线，右下角写多久；纵向按曲线实际走到的范围放。补间的两个控制点一直在图上，按住拖
fn graph(draft: Signal<CurveInfo>) -> Element {
    let dragging = stored_value(None::<usize>);
    let width = stored_value(352.0_f32);
    let [left, right, top, bottom] = GRAPH;
    let to_x = move |w: f32, k: f32| left + k * (w - left - right);
    let to_y = move |(lo, hi): (f32, f32), v: f32| top + (hi - v) / (hi - lo) * (GRAPH_HEIGHT - top - bottom);
    let points = move || match draft.get_untracked() {
        CurveInfo::Tween { easing, .. } => Some(bezier_of(&easing).unwrap_or([0.0, 0.0, 1.0, 1.0])),
        CurveInfo::Spring { .. } => None,
    };
    canvas(move |cx| {
        let c = draft.get();
        let [w, _] = cx.size();
        width.set(w);
        let range = value_range(&c);
        let total = settle_ms(&c);
        let label = CanvasTextStyle::new(10.0).color(ink3());
        cx.line([left, to_y(range, 0.0)], [w - right, to_y(range, 0.0)], Stroke::new(1.0), theme::line());
        cx.line([left, to_y(range, 1.0)], [w - right, to_y(range, 1.0)], Stroke::new(1.0).dash(3.0, 3.0), theme::line());
        cx.text(4.0, to_y(range, 1.0) - 6.0, "终点", &label);
        cx.text(4.0, to_y(range, 0.0) - 6.0, "起点", &label);
        cx.text(w - right, GRAPH_HEIGHT - 14.0, format!("{} ms", total.round()), &label.clone().align(Align::End, Align::Start));
        let line: Vec<[f32; 2]> = (0..=160).map(|i| {
            let k = i as f32 / 160.0;
            [to_x(w, k), to_y(range, value_at(&c, f64::from(k) * total))]
        }).collect();
        cx.polyline(&line, Stroke::new(1.8).round(), ink());
        if let CurveInfo::Tween { easing, .. } = &c {
            let [x1, y1, x2, y2] = bezier_of(easing).unwrap_or([0.0, 0.0, 1.0, 1.0]);
            for ((fx, fy), (x, y)) in [((0.0, 0.0), (x1, y1)), ((1.0, 1.0), (x2, y2))] {
                cx.line([to_x(w, fx), to_y(range, fy)], [to_x(w, x), to_y(range, y)], Stroke::new(1.0), theme::mark());
                cx.fill_circle(to_x(w, x), to_y(range, y), 5.5, theme::float());
                cx.stroke_circle(to_x(w, x), to_y(range, y), 5.5, 2.0, theme::mark());
            }
        }
    })
    .name("curve-graph")
    .full_width(true)
    .height(GRAPH_HEIGHT)
    .margin_top(10)
    .radius(9)
    .clip(true)
    .background(theme::band1)
    .on_drag(move |e: &DragEvent| {
        let Some(mut b) = points() else { return };
        let w = width.get();
        let range = untracked(|| draft.with(value_range));
        let [x, y] = e.position;
        match e.phase {
            GesturePhase::Start => {
                let near = |i: usize| ((to_x(w, b[i * 2]) - x).powi(2) + (to_y(range, b[i * 2 + 1]) - y).powi(2)).sqrt();
                dragging.set([0, 1].into_iter().filter(|&i| near(i) < 16.0).min_by(|a, c| near(*a).total_cmp(&near(*c))));
            }
            GesturePhase::Move => {
                let Some(i) = dragging.get() else { return };
                let (lo, hi) = range;
                let kx = ((x - left) / (w - left - right)).clamp(0.0, 1.0);
                let ky = (hi - (y - top) / (GRAPH_HEIGHT - top - bottom) * (hi - lo)).clamp(-1.0, 2.0);
                b[i * 2] = (kx * 100.0).round() / 100.0;
                b[i * 2 + 1] = (ky * 100.0).round() / 100.0;
                draft.update(|c| {
                    if let CurveInfo::Tween { easing, .. } = c {
                        *easing = bezier_text(b);
                    }
                });
            }
            _ => dragging.set(None),
        }
    })
}

/// 一行参数：名字、滑条、数字框；数字框打错了下面一行写范围
fn param_row(p: Param, draft: Signal<CurveInfo>, close: impl Fn() + Copy + 'static) -> Element {
    let (field, bad) = number_field(p, draft, close);
    let value = signal(untracked(|| draft.with(|c| (p.read)(c))).unwrap_or(p.slider[0]) as f32);
    // 曲线从别处变了（数字框、选了现成的）：滑条跟着
    Effect::new(move || {
        if let Some(now) = draft.with(|c| (p.read)(c))
            && (f64::from(value.get_untracked()) - now).abs() > 1e-6
        {
            value.set(now as f32);
        }
    });
    // 颜色跟着外观变（浮层开着时换深色浅色也对）
    let track = Style::new().height(4).radius(2).background(theme::band2);
    let fill = Style::new().background(theme::mark);
    let thumb = Style::new().size(14, 14).radius(7).background(theme::float).shadow(float_shadow);
    let bar = Slider::new(value)
        .range(p.slider[0] as f32, p.slider[1] as f32)
        .step(p.step as f32)
        .track_style(&track)
        .fill_style(&fill)
        .thumb_style(&thumb)
        .on_change(move |v: f32| draft.update(|c| (p.write)(c, f64::from(v))))
        .into_element()
        .name(format!("slider-{}", p.key))
        .width(auto())
        .grow(1)
        .min_width(0)
        .height(20);
    column()
        .child(row().gap(10).align(Align::Center).child(text(p.label).width(58).shrink(0).color(ink2)).child(bar).child(field.width(76).shrink(0)))
        .child(hint(p.key, move || format!("{} 到 {} 之间，曲线先不动", shown(p.range[0]), shown(p.range[1])), bad))
}

/// 补间的控制点：四个数字框一排，哪个打错了下面写范围
fn bezier_row(draft: Signal<CurveInfo>, close: impl Fn() + Copy + 'static) -> Element {
    let fields: Vec<(Element, Memo<bool>)> = (0..4).map(|i| number_field(bezier_param(i), draft, close)).collect();
    let flags: Vec<Memo<bool>> = fields.iter().map(|(_, bad)| *bad).collect();
    let any = memo(move || flags.iter().any(|bad| bad.get()));
    let inputs = row().gap(4).grow(1).min_width(0).children(fields.into_iter().map(|(field, _)| field.width(auto()).grow(1).basis(0).min_width(0)));
    column()
        .child(row().gap(10).align(Align::Center).child(text("控制点").width(58).shrink(0).color(ink2)).child(inputs))
        .child(hint("bezier", || "x 在 0 到 1，y 在 -1 到 2 之间，曲线先不动".to_owned(), any))
}

/// 数字框打错时下面的一行：范围，曲线先不动
fn hint(key: &'static str, words: impl Fn() -> String + 'static, bad: Memo<bool>) -> Element {
    row().name(format!("param-hint-{key}")).child_keyed(move || bad.get(), move |bad| {
        if !bad {
            return rect();
        }
        text(words()).margin_left(68).margin_top(4).font_size(11).color(theme::warn)
    })
}

/// 数字框：随便打，打的时候不改它的字；打对了（在范围里）马上改曲线，打错了框变红、字划掉、曲线不动（不偷偷改掉）。
/// 没在打的时候曲线从别处变了（滑条、选了现成的、拖了控制点）换上新的字；离开时打对的换成规整的写法。
/// 上下键加减一步（Shift 十倍），回车定下（关上浮层）。返回框和"打错了"
fn number_field(p: Param, draft: Signal<CurveInfo>, close: impl Fn() + Copy + 'static) -> (Element, Memo<bool>) {
    let typed = signal(untracked(|| draft.with(|c| (p.read)(c))).map(shown).unwrap_or_default());
    let focused = signal(false);
    let bad = memo(move || typed.with(|t| accepted(t, p).is_none()));
    // 打对了：改曲线（和此刻的一样就不动）
    Effect::new(move || {
        let Some(v) = typed.with(|t| accepted(t, p)) else { return };
        if untracked(|| draft.with(|c| (p.read)(c).is_some_and(|now| (now - v).abs() < 1e-9))) {
            return;
        }
        draft.update(|c| (p.write)(c, v));
    });
    // 没在打：曲线从别处变了，换上新的字
    Effect::new(move || {
        let Some(now) = draft.with(|c| (p.read)(c)) else { return };
        if untracked(|| !focused.get() && typed.with(|t| accepted(t, p).is_none_or(|v| (v - now).abs() > 1e-9))) {
            typed.set(shown(now));
        }
    });
    let field = text_field(typed)
        .name(format!("param-{}", p.key))
        .height(26)
        .padding_x(7)
        .radius(6)
        .font_family(mono())
        .font_size(12.5)
        .border_width(0)
        .placeholder(p.unit)
        .background(move || if bad.get() { theme::warn_soft() } else if focused.get() { theme::fill_focus() } else { theme::fill() })
        .color(move || if bad.get() { theme::warn() } else { ink() })
        .strikethrough(move || bad.get())
        .selection_color(move || theme::mark().with_alpha(0.25))
        .on_focus(move |on| {
            // 浮层关上时也会失去焦点，那时这些信号已经跟着浮层释放了
            if focused.try_get().is_none() {
                return;
            }
            focused.set(on);
            // 离开时：打对的换成规整的写法，打错的照样留着
            if !on && let Some(v) = typed.with_untracked(|t| accepted(t, p)) {
                typed.set(shown(v));
            }
        })
        .on_submit(move |_| close())
        .on_key_down(move |e: &KeyEvent| {
            let up = match &e.key {
                Key::Named(NamedKey::ArrowUp) => true,
                Key::Named(NamedKey::ArrowDown) => false,
                _ => return,
            };
            e.stop_propagation();
            e.prevent_builtin(Builtin::ARROWS);
            let base = typed.with_untracked(|t| t.trim().parse::<f64>().ok()).filter(|v| v.is_finite()).unwrap_or(p.range[0]);
            let step = p.step * if e.modifiers.contains(aureole::Modifiers::SHIFT) { 10.0 } else { 1.0 };
            let next = ((base + if up { step } else { -step }) * 1000.0).round() / 1000.0;
            typed.set(shown(next.clamp(p.range[0], p.range[1])));
        });
    (field, bad)
}
