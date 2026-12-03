//! 颜色选择器：代码行里颜色值前面的小色块点了，在它下面弹出来。
//!
//! 上面一行写属性和写进代码会是的样子；色板（横着是饱和度、竖着是明暗）、色相、透明度三处拖；下面一条左半是打开时的颜色、
//! 右半是现在的（点左半回到打开时的）；HEX / RGB / RGBA 切这一行的写法（每一行各记各的，检查器里这一行按它写）；数字框随便打，
//! 打对了马上用上，打错了标红、划掉、不偷改（和改曲线的数字框一样）；最下面是应用里用到的颜色，点一个直接用。
//! 改了应用里马上变（和改值一样是现场改，能还原）；回车、点外面定下，Esc 回到打开时的样子。

use std::rc::Rc;

use aureole::prelude::*;
use aureole::{Builtin, Key, NamedKey, Overlay, Placement};

use super::theme::{self, float_shadow, ink, ink2, ink3, mono};
use super::value_editor::{Target, Write, undo, write_value};
use crate::color::{ColorFormat, Rgba, hue_color};
use crate::model::Model;

/// 色板、滑条四边让出的地方（拖到边上时圆点整个看得见）
const PAD: f32 = 7.0;
/// 圆点的半径
const KNOB: f32 = 7.0;
const SQUARE_HEIGHT: f32 = 128.0;
const BAR_HEIGHT: f32 = 12.0;
/// 选择器多宽、里面左右留多少：色板、滑条比里面宽出两边的 `PAD`（圆点拖到边上也整个看得见）
const WIDTH: f32 = 268.0;
const INSET: f32 = 12.0;
const WIDE: f32 = WIDTH - INSET * 2.0 + PAD * 2.0;

/// 改一个颜色：往哪写、怎么撤、写进代码是什么样子。整个属性是颜色时由 [`Target`] 来（[`swatch`]）；
/// 嵌套的值里的一项颜色（焦点环的 `color`）写的时候拼回整个值（`ui/nested.rs`）
#[derive(Clone)]
pub struct ColorEdit {
    /// 元素
    pub node: u64,
    /// 写法按哪一行记
    pub line: String,
    /// 标题：属性名（`background`、`悬停时 background`、`focus_ring.color`）
    pub label: String,
    /// 这个颜色写进代码是什么样子
    pub code: Rc<dyn Fn(&str) -> String>,
    /// 打开时的颜色
    pub original: String,
    /// 打开时这个属性已经是开发工具改过的（点"打开时"写回去，不然撤掉改动）
    pub was_edited: bool,
    /// 写一个颜色
    pub write: Rc<dyn Fn(&str)>,
    /// 回到打开时的样子
    pub revert: Rc<dyn Fn()>,
}

impl ColorEdit {
    /// 整个属性是颜色
    fn of(model: Model, target: Target, line: String) -> Self {
        let label = match &target.write {
            Write::Style(state) | Write::OwnState(state) if !state.is_empty() => format!("{} {}", super::element::state_words(state), target.prop),
            _ => target.prop.clone(),
        };
        let prop = target.prop.clone();
        let (write, revert) = (target.clone(), target.clone());
        ColorEdit {
            node: target.node,
            line,
            label,
            code: Rc::new(move |c| format!(".{prop}({c})")),
            original: target.original.clone(),
            was_edited: target.was_edited,
            write: Rc::new(move |c| write_value(model, &write, c)),
            revert: Rc::new(move || undo(model, &revert)),
        }
    }
}

/// 代码行里颜色值前面的小色块：`value` 是这一行此刻的值（是纯色时才有色块），`target` 给得出要改的（能改）时点了弹出选择器，
/// `key` 认是哪一行。色块不跟着值重建（拖着改颜色时弹出来的选择器一直开着），颜色按值实时画
pub fn swatch(model: Model, key: String, value: impl Fn() -> Option<String> + 'static, target: impl Fn() -> Option<Target> + 'static) -> Element {
    let line = key.clone();
    swatch_with(model, key, value, move || target().map(|t| ColorEdit::of(model, t, line.clone())))
}

/// 同 [`swatch`]，改的是什么、怎么写由 `edit` 给（嵌套的值里的一项颜色）
pub fn swatch_with(model: Model, key: String, value: impl Fn() -> Option<String> + 'static, edit: impl Fn() -> Option<ColorEdit> + 'static) -> Element {
    let color = memo(move || value().and_then(|v| Rgba::parse(&v)));
    let is_color = memo(move || color.with(Option::is_some));
    let edit = Rc::new(edit);
    let editable = untracked(|| edit().is_some());
    row().child_when(move || is_color.get(), move || chip(model, key.clone(), color, editable, edit.clone()))
}

fn chip(model: Model, key: String, color: Memo<Option<Rgba>>, editable: bool, edit: Rc<dyn Fn() -> Option<ColorEdit>>) -> Element {
    let open = {
        let key = key.clone();
        memo(move || model.color_editing.with(|k| k.as_deref() == Some(key.as_str())))
    };
    let hovered = signal(false);
    // 改过没有（Esc 时才撤）、打开时改的是哪个
    let touched = stored_value(false);
    let opened: StoredValue<Option<ColorEdit>> = stored_value(None);
    let chip = canvas(move |cx| {
        let [w, h] = cx.size();
        let fill = color.get().map_or(Color::TRANSPARENT, Rgba::color);
        cx.save();
        cx.clip_round_rect(0.0, 0.0, w, h, 3.0);
        checkerboard(cx, [0.0, 0.0, w, h], 3.5);
        cx.fill_rect(0.0, 0.0, w, h, fill);
        cx.restore();
        let (line, edge) = if open.get() { (1.5, theme::mark()) } else if hovered.get() && editable { (1.5, theme::mark().with_alpha(0.5)) } else { (0.5, ink().with_alpha(0.3)) };
        cx.stroke_round_rect(line / 2.0, line / 2.0, w - line, h - line, 3.0, line, edge);
    })
    .name(format!("swatch-{key}"))
    .size(13, 13)
    .shrink(0)
    .margin_right(5);
    if !editable {
        return chip;
    }
    chip.cursor(aureole::Cursor::Pointer)
        .tooltip("点了改颜色")
        .on_hover(move |inside| hovered.set(inside))
        .on_click(move |e: &ClickEvent| {
            e.stop_propagation();
            model.toggle_color(&key);
        })
        .overlay(
            move || open.get(),
            Overlay::new(move || {
                let Some(e) = untracked(|| edit()) else { return column() };
                touched.set(false);
                opened.set(Some(e.clone()));
                picker(model, e, touched)
            })
            .placement(Placement::bottom().start())
            .offset(6)
            .on_dismiss(move |reason| {
                if matches!(reason, aureole::Dismiss::Escape)
                    && touched.get()
                    && let Some(e) = opened.get()
                {
                    (e.revert)();
                }
                model.color_editing.set(None);
            }),
        )
}

/// 选择器本体
fn picker(model: Model, edit: ColorEdit, touched: StoredValue<bool>) -> Element {
    let node = edit.node;
    let line = edit.line.clone();
    let format = {
        let line = line.clone();
        memo(move || model.color_format(node, &line))
    };
    let start = Rgba::parse(&edit.original).unwrap_or(Rgba::opaque([0, 0, 0]));
    let color = signal(start);
    // 色相、饱和度、明度单独留着：拖到灰色（饱和度 0）、黑色（明度 0）时色相不丢
    let hsv = signal(start.hsv());
    // 下一次变化不发（点了"打开时"撤掉改动以后，颜色回到打开时的那一次）
    let quiet = stored_value(true);
    {
        let write = edit.write.clone();
        Effect::new(move || {
            let c = color.get();
            if quiet.get() {
                quiet.set(false);
                return;
            }
            write(&c.write(format.get_untracked()));
            touched.set(true);
        });
    }
    // 从别处换了颜色（数字框、用到的颜色）：色相、饱和度、明度跟上（灰色、黑色时色相留着）
    let set_rgb = move |c: Rgba| {
        let [h, s, v] = c.hsv();
        let old = hsv.get_untracked();
        hsv.set([if s == 0.0 || v == 0.0 { old[0] } else { h }, if v == 0.0 { old[1] } else { s }, v]);
        color.set(c);
    };
    let from_hsv = move || color.set(Rgba::from_hsv(hsv.get_untracked(), color.get_untracked().alpha));
    let close = move || model.color_editing.set(None);
    let back = {
        let (revert, was_edited) = (edit.revert.clone(), edit.was_edited);
        move || {
            if was_edited {
                set_rgb(start);
            } else {
                // 打开前没改过：撤掉改动，颜色回到打开时的（这一次不发）
                revert();
                touched.set(false);
                quiet.set(true);
                set_rgb(start);
            }
        }
    };
    let head = row()
        .align(Align::Baseline)
        .gap(8)
        .child(text(edit.label.clone()).font_family(mono()).font_size(13).font_weight(600.0))
        .child(rect().grow(1))
        .child(text("改了应用里马上用上").font_size(11).color(ink3));
    let code_of = edit.code.clone();
    let code = text(move || code_of(&color.get().write(format.get())))
        .name("color-code")
        .margin_top(3)
        .max_lines(1)
        .font_family(mono())
        .font_size(11.5)
        .color(ink2);
    let content = column()
        .padding(INSET)
        .child(head)
        .child(code)
        .child(square(color, hsv, from_hsv).margin_top(6))
        .child(hue_bar(hsv, from_hsv).margin_top(4))
        .child(alpha_bar(color))
        .child(compare(start, color, back).margin_top(6))
        .child(formats(model, node, line, format).margin_top(10))
        .child(column().child_keyed(move || format.get(), move |format| fields(format, color, set_rgb, close)))
        .child(used(model, set_rgb).margin_top(10))
        .child(text("回车、点外面定下 · Esc 回到打开时的样子").margin_top(10).font_size(11).color(ink3));
    // 窗口矮、放不下时里面上下滚
    column()
        .name("color-picker")
        .width(WIDTH)
        .min_height(0)
        .radius(12)
        .clip(true)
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
        .child(scroll_y_fit(content).min_height(0).scrollbar_color(theme::line2))
}

/// 色板：横着是饱和度、竖着是明暗，底色是此刻的色相；拖到哪就是哪
fn square(color: Signal<Rgba>, hsv: Signal<[f32; 3]>, changed: impl Fn() + Copy + 'static) -> Element {
    let size = stored_value([268.0_f32, SQUARE_HEIGHT]);
    canvas(move |cx| {
        let [w, h] = cx.size();
        size.set([w, h]);
        let [hue, s, v] = hsv.get();
        let (x, y, iw, ih) = (PAD, PAD, w - PAD * 2.0, h - PAD * 2.0);
        cx.fill_round_rect(x, y, iw, ih, 8.0, hue_color(hue));
        let white = Gradient::linear(deg(90.0), [(0.0, Color::WHITE), (1.0, Color::WHITE.with_alpha(0.0))]).color_space(ColorSpace::Srgb);
        cx.fill_round_rect(x, y, iw, ih, 8.0, white);
        let black = Gradient::linear(deg(180.0), [(0.0, Color::BLACK.with_alpha(0.0)), (1.0, Color::BLACK)]).color_space(ColorSpace::Srgb);
        cx.fill_round_rect(x, y, iw, ih, 8.0, black);
        knob(cx, x + s * iw, y + (1.0 - v) * ih, Rgba { alpha: 1.0, ..color.get() }.color());
    })
    .name("color-square")
    .width(WIDE)
    .height(SQUARE_HEIGHT + PAD * 2.0)
    .margin_x(-PAD)
    .margin_y(-PAD)
    .cursor(aureole::Cursor::Crosshair)
    .on_drag(move |e: &DragEvent| {
        if matches!(e.phase, GesturePhase::Start | GesturePhase::Move) {
            let [w, h] = size.get();
            let s = ((e.position[0] - PAD) / (w - PAD * 2.0)).clamp(0.0, 1.0);
            let v = 1.0 - ((e.position[1] - PAD) / (h - PAD * 2.0)).clamp(0.0, 1.0);
            hsv.update(|c| *c = [c[0], s, v]);
            changed();
        }
    })
}

/// 滑条上的圆点：白边、外面一圈淡的影子，里面是 `fill`
fn knob(cx: &mut Canvas, x: f32, y: f32, fill: Color) {
    cx.fill_circle(x, y, KNOB + 1.0, Color::BLACK.with_alpha(0.25));
    cx.fill_circle(x, y, KNOB, Color::WHITE);
    cx.fill_circle(x, y, KNOB - 2.0, fill);
}

/// 一根横着的滑条：画 `draw`（左右让出 `PAD`），拖到哪 `pick` 收到 0 到 1
fn bar(name: &'static str, draw: impl Fn(&mut Canvas, [f32; 4]) + 'static, pick: impl Fn(f32) + 'static) -> Element {
    let width = stored_value(268.0_f32);
    canvas(move |cx| {
        let [w, h] = cx.size();
        width.set(w);
        draw(cx, [PAD, (h - BAR_HEIGHT) / 2.0, w - PAD * 2.0, BAR_HEIGHT]);
    })
    .name(name)
    .width(WIDE)
    .height(BAR_HEIGHT + PAD * 2.0)
    .margin_x(-PAD)
    .cursor(aureole::Cursor::Pointer)
    .on_drag(move |e: &DragEvent| {
        if matches!(e.phase, GesturePhase::Start | GesturePhase::Move) {
            pick(((e.position[0] - PAD) / (width.get() - PAD * 2.0)).clamp(0.0, 1.0));
        }
    })
}

/// 色相：红黄绿青蓝紫回到红
fn hue_bar(hsv: Signal<[f32; 3]>, changed: impl Fn() + Copy + 'static) -> Element {
    bar(
        "color-hue",
        move |cx, [x, y, w, h]| {
            let stops = (0..=6).map(|i| (i as f32 / 6.0, hue_color(i as f32 * 60.0)));
            cx.fill_round_rect(x, y, w, h, h / 2.0, Gradient::linear(deg(90.0), stops).color_space(ColorSpace::Srgb));
            let hue = hsv.get()[0];
            knob(cx, x + hue / 360.0 * w, y + h / 2.0, hue_color(hue));
        },
        move |k| {
            hsv.update(|c| c[0] = k * 360.0);
            changed();
        },
    )
}

/// 棋盘格：透明的颜色画在它上面看得出透明
fn checkerboard(cx: &mut Canvas, [x, y, w, h]: [f32; 4], cell: f32) {
    cx.fill_rect(x, y, w, h, Color::WHITE);
    let (cols, rows) = ((w / cell).ceil() as usize, (h / cell).ceil() as usize);
    for r in 0..rows {
        for c in (r % 2..cols).step_by(2) {
            let (cx0, cy0) = (x + c as f32 * cell, y + r as f32 * cell);
            cx.fill_rect(cx0, cy0, cell.min(x + w - cx0), cell.min(y + h - cy0), Color::hex(0xcccccc));
        }
    }
}

/// 透明度：棋盘格上从透明到这个颜色
fn alpha_bar(color: Signal<Rgba>) -> Element {
    bar(
        "color-alpha",
        move |cx, [x, y, w, h]| {
            let c = color.get();
            cx.save();
            cx.clip_round_rect(x, y, w, h, h / 2.0);
            checkerboard(cx, [x, y, w, h], 4.0);
            let solid = Rgba { alpha: 1.0, ..c }.color();
            cx.fill_rect(x, y, w, h, Gradient::linear(deg(90.0), [(0.0, solid.with_alpha(0.0)), (1.0, solid)]).color_space(ColorSpace::Srgb));
            cx.restore();
            knob(cx, x + c.alpha * w, y + h / 2.0, c.color());
        },
        move |k| color.update(|c| c.alpha = (k * 100.0).round() / 100.0),
    )
}

/// 打开时的（点了回到它）和现在的，左右各半
fn compare(start: Rgba, color: Signal<Rgba>, back: impl Fn() + 'static) -> Element {
    // 棋盘格上铺这个颜色，左边写着是哪个（字带一圈暗边，什么颜色上都看得清）
    let half = |name: &'static str, words: &'static str, fill: Rc<dyn Fn() -> Color>| {
        canvas(move |cx| {
            let [w, h] = cx.size();
            checkerboard(cx, [0.0, 0.0, w, h], 4.0);
            cx.fill_rect(0.0, 0.0, w, h, fill());
            // 字竖着居中
            let style = CanvasTextStyle::new(11.0).align(Align::Start, Align::Center);
            let y = h / 2.0;
            for (dx, dy) in [(-0.6, 0.0), (0.6, 0.0), (0.0, -0.6), (0.0, 0.6)] {
                cx.text(8.0 + dx, y + dy, words, &style.clone().color(Color::BLACK.with_alpha(0.35)));
            }
            cx.text(8.0, y, words, &style.color(Color::WHITE));
        })
        .name(name)
        .grow(1)
        .basis(0)
        .height(26)
    };
    let hovered = signal(false);
    row()
        .radius(7)
        .clip(true)
        .child(
            half("color-old", "打开时", Rc::new(move || start.color()))
                .cursor(aureole::Cursor::Pointer)
                .tooltip("回到打开时的颜色")
                .opacity(move || if hovered.get() { 0.85 } else { 1.0 })
                .on_hover(move |inside| hovered.set(inside))
                .on_click(back),
        )
        .child(half("color-now", "现在", Rc::new(move || color.get().color())))
}

/// HEX / RGB / RGBA：换这一行的写法（检查器里这一行跟着换，别的行不动）
fn formats(model: Model, node: u64, line: String, current: Memo<ColorFormat>) -> Element {
    let item = move |name: &'static str, label: &'static str, format: ColorFormat| {
        let on = move || current.get() == format;
        let line = line.clone();
        let hovered = signal(false);
        text(label)
            .name(name)
            .grow(1)
            .basis(0)
            .height(24)
            .text_align(TextAlign::Center)
            .padding_top(4)
            .radius(5)
            .font_size(11.5)
            .cursor(aureole::Cursor::Pointer)
            .background(move || if on() { theme::pane() } else if hovered.get() { theme::line2() } else { Color::TRANSPARENT })
            .color(move || if on() { ink() } else { ink2() })
            .on_hover(move |inside| hovered.set(inside))
            .on_click(move || model.set_color_format(node, &line, format))
    };
    row()
        .gap(2)
        .padding(2)
        .radius(7)
        .background(theme::fill_focus)
        .child(item("color-format-hex", "HEX", ColorFormat::Hex))
        .child(item("color-format-rgb", "RGB", ColorFormat::Rgb))
        .child(item("color-format-rgba", "RGBA", ColorFormat::Rgba))
}

/// 一个数字框怎么读、怎么写回颜色、打错时说什么
#[derive(Clone, Copy)]
struct Field {
    key: &'static str,
    label: &'static str,
    read: fn(Rgba) -> String,
    parse: fn(&str, Rgba) -> Option<Rgba>,
    wrong: &'static str,
    wide: bool,
}

fn channel(i: usize) -> Field {
    const KEYS: [&str; 3] = ["r", "g", "b"];
    const LABELS: [&str; 3] = ["R", "G", "B"];
    const WRONG: [&str; 3] = ["R 是 0 到 255 的整数", "G 是 0 到 255 的整数", "B 是 0 到 255 的整数"];
    fn read<const I: usize>(c: Rgba) -> String {
        c.rgb[I].to_string()
    }
    fn parse<const I: usize>(t: &str, mut c: Rgba) -> Option<Rgba> {
        c.rgb[I] = t.trim().parse::<u8>().ok()?;
        Some(c)
    }
    type Read = fn(Rgba) -> String;
    type Parse = fn(&str, Rgba) -> Option<Rgba>;
    let (read, parse): (Read, Parse) = match i {
        0 => (read::<0>, parse::<0>),
        1 => (read::<1>, parse::<1>),
        _ => (read::<2>, parse::<2>),
    };
    Field { key: KEYS[i], label: LABELS[i], read, parse, wrong: WRONG[i], wide: false }
}

const HEX: Field = Field {
    key: "hex",
    label: "HEX",
    read: |c| Rgba { alpha: 1.0, ..c }.write(ColorFormat::Hex),
    parse: |t, c| {
        let t = t.trim();
        let hex = t.strip_prefix('#').unwrap_or(t);
        (hex.len() == 3 || hex.len() == 6).then_some(())?;
        Some(Rgba { alpha: c.alpha, ..Rgba::parse(&format!("#{hex}"))? })
    },
    wrong: "十六进制写 #2563eb 或者 #26e",
    wide: true,
};

const PERCENT: Field = Field {
    key: "opacity",
    label: "不透明度",
    read: |c| format!("{}%", (c.alpha * 100.0).round()),
    parse: |t, c| {
        let v = t.trim().trim_end_matches('%').trim().parse::<f32>().ok()?;
        (0.0..=100.0).contains(&v).then_some(Rgba { alpha: v / 100.0, ..c })
    },
    wrong: "不透明度 0% 到 100%",
    wide: false,
};

const ALPHA: Field = Field {
    key: "a",
    label: "A",
    read: |c| c.write(ColorFormat::Rgba).rsplit(", ").next().unwrap_or("1)").trim_end_matches(')').to_owned(),
    parse: |t, c| {
        let v = t.trim().parse::<f32>().ok()?;
        (0.0..=1.0).contains(&v).then_some(Rgba { alpha: v, ..c })
    },
    wrong: "透明度 0 到 1",
    wide: false,
};

/// 这个写法的数字框一排，哪个打错了下面写怎么写
fn fields(format: ColorFormat, color: Signal<Rgba>, set_rgb: impl Fn(Rgba) + Copy + 'static, close: impl Fn() + Copy + 'static) -> Element {
    let list: Vec<Field> = match format {
        ColorFormat::Hex => vec![HEX, PERCENT],
        ColorFormat::Rgb => vec![channel(0), channel(1), channel(2)],
        ColorFormat::Rgba => vec![channel(0), channel(1), channel(2), ALPHA],
    };
    let built: Vec<(Element, Memo<bool>, &'static str)> = list.into_iter().map(|f| {
        let (field, bad) = number_field(f, color, set_rgb, close);
        (column().gap(3).grow(if f.wide { 2.4 } else { 1.0 }).basis(0).min_width(0).child(field).child(text(f.label).text_align(TextAlign::Center).font_size(10.5).color(ink3)), bad, f.wrong)
    }).collect();
    let flags: Vec<(Memo<bool>, &'static str)> = built.iter().map(|(_, bad, wrong)| (*bad, *wrong)).collect();
    let wrong = memo(move || flags.iter().find(|(bad, _)| bad.get()).map(|(_, w)| *w));
    column()
        .margin_top(8)
        .child(row().gap(6).children(built.into_iter().map(|(e, _, _)| e)))
        .child(row().name("color-hint").child_keyed(move || wrong.get(), |wrong| match wrong {
            Some(words) => text(words).margin_top(5).font_size(11).color(theme::warn),
            None => rect(),
        }))
}

/// 数字框：随便打，打的时候不改它的字；打对了马上换颜色，打错了框变红、字划掉、颜色不动。没在打时颜色从别处变了换上新的字。
/// 回车定下（关上选择器）。返回框和"打错了"
fn number_field(f: Field, color: Signal<Rgba>, set_rgb: impl Fn(Rgba) + Copy + 'static, close: impl Fn() + Copy + 'static) -> (Element, Memo<bool>) {
    let typed = signal(untracked(|| (f.read)(color.get())));
    let focused = signal(false);
    let bad = memo(move || typed.with(|t| (f.parse)(t, color.get_untracked()).is_none()));
    Effect::new(move || {
        let Some(c) = typed.with(|t| (f.parse)(t, color.get_untracked())) else { return };
        if untracked(|| color.get() != c) {
            set_rgb(c);
        }
    });
    Effect::new(move || {
        let now = (f.read)(color.get());
        if untracked(|| !focused.get() && typed.with(|t| *t != now)) {
            typed.set(now);
        }
    });
    let field = text_field(typed)
        .name(format!("color-field-{}", f.key))
        .full_width(true)
        .min_width(0)
        .height(26)
        .padding_x(7)
        .radius(6)
        .font_family(mono())
        .font_size(12)
        .border_width(0)
        // 浮起来的底上：比它深一档（深色时 `fill` 和浮层的底分不开）
        .background(move || if bad.get() { theme::warn_soft() } else if focused.get() { theme::line2() } else { theme::fill_focus() })
        .color(move || if bad.get() { theme::warn() } else { ink() })
        .strikethrough(move || bad.get())
        .selection_color(move || theme::mark().with_alpha(0.25))
        .on_focus(move |on| {
            // 选择器关上时也会失去焦点，那时这些信号已经跟着释放了
            if focused.try_get().is_none() {
                return;
            }
            focused.set(on);
            if !on && !bad.get_untracked() {
                typed.set((f.read)(color.get_untracked()));
            }
        })
        .on_submit(move |_| close())
        .on_key_down(move |e: &KeyEvent| {
            // 上下键：分量加减一（Shift 十），透明度加减 0.01（Shift 0.1）
            let up = match &e.key {
                Key::Named(NamedKey::ArrowUp) => true,
                Key::Named(NamedKey::ArrowDown) => false,
                _ => return,
            };
            e.stop_propagation();
            e.prevent_builtin(Builtin::ARROWS);
            let big = e.modifiers.contains(aureole::Modifiers::SHIFT);
            let mut c = color.get_untracked();
            match f.key {
                "r" | "g" | "b" => {
                    let i = ["r", "g", "b"].iter().position(|k| *k == f.key).unwrap_or(0);
                    let step = if big { 10 } else { 1 };
                    c.rgb[i] = if up { c.rgb[i].saturating_add(step) } else { c.rgb[i].saturating_sub(step) };
                }
                "a" | "opacity" => {
                    let step = if big { 0.1 } else { 0.01 };
                    c.alpha = ((c.alpha + if up { step } else { -step }) * 100.0).round().clamp(0.0, 100.0) / 100.0;
                }
                _ => return,
            }
            typed.set((f.read)(c));
        });
    (field, bad)
}

/// 应用里用到的颜色：点一个直接用
fn used(model: Model, set_rgb: impl Fn(Rgba) + Copy + 'static) -> Element {
    column()
        .gap(6)
        .child(text("应用里用到的颜色").font_size(11).color(ink3))
        .child(row().gap(6).wrap(true).child_keyed(move || model.used_colors.get(), move |colors| {
            if colors.is_empty() {
                return row().child(text("读取中…").font_size(11).color(ink3));
            }
            row().gap(6).wrap(true).children(colors.into_iter().enumerate().filter_map(move |(i, hex)| {
                let c = Rgba::parse(&hex)?;
                let hovered = signal(false);
                Some(
                    rect()
                        .name(format!("used-color-{i}"))
                        .size(20, 20)
                        .radius(5)
                        .cursor(aureole::Cursor::Pointer)
                        .background(c.color())
                        .border_width(move || if hovered.get() { 2.0 } else { 0.5 })
                        .border_color(move || if hovered.get() { theme::mark().with_alpha(0.5) } else { ink().with_alpha(0.25) })
                        .tooltip(hex)
                        .on_hover(move |inside| hovered.set(inside))
                        .on_click(move || set_rgb(Rgba { alpha: c.alpha, ..c })),
                )
            }))
        }))
}
