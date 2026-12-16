use super::shape::Fragment;
use super::timeline::{highlight, opacity};
use super::*;

pub(super) fn paint(cx: &mut Canvas, entry: &Entry, position: &Position, elapsed: MediaTime) {
    let text = &entry.text;
    let plan = &entry.plan;
    let [x, y] = position.top_left;
    let [w, h] = plan.size;
    cx.save();
    if let Some([l, t, r, b]) = position.clip {
        cx.clip_rect(l, t, r - l, b - t);
    }
    if !entry.plain {
        cx.opacity(opacity(&text.opacity, elapsed));
    }
    let background = |s: &SubtitleStyle| s.background.unwrap_or(Color::rgba(0, 0, 0, 0.72));
    let first = &entry.styles[0];
    let shared_background = entry.styles.iter().all(|s| background(s) == background(first) && s.rotation == first.rotation);
    if shared_background && !background(first).is_transparent() {
        cx.save();
        rotate(cx, position.origin, first);
        cx.fill_round_rect(x - 8.0, y - 4.0, w + 16.0, h + 8.0, 5.0, background(first));
        cx.restore();
    }
    for part in &plan.parts {
        let i = part.run;
        let s = &entry.styles[i];
        let run = &text.runs[i];
        let font = &entry.fonts[i];
        let [px, py] = part.at;
        cx.save();
        rotate(cx, position.origin, s);
        cx.translate(x + px, y + py);
        cx.scale(font.scale[0], font.scale[1]);
        if !shared_background && !background(s).is_transparent() {
            cx.fill_rect(0.0, 0.0, part.size[0], part.size[1], background(s));
        }
        let karaoke = run.karaoke.filter(|_| !entry.plain);
        let outline = !karaoke.is_some_and(|k| k.mode == KaraokeMode::Outline && elapsed < k.start);
        let fraction = karaoke.map_or(1.0, |k| highlight(k, elapsed));
        let ratio = ((fraction - part.span[0]) / part.span[1].max(0.000001)).clamp(0.0, 1.0);
        ink(cx, part, s, font.size, outline, ratio, entry.placement.vertical.is_some());
        if let (Some((style, width)), Some(ruby)) = (&part.ruby, &run.ruby) {
            cx.text((part.size[0] - width) / 2.0, -font.size * 0.1, ruby.as_ref(), &style.clone().color(s.color.unwrap_or(Color::WHITE)));
        }
        cx.restore();
    }
    cx.restore();
}

fn rotate(cx: &mut Canvas, [x, y]: [f32; 2], style: &SubtitleStyle) {
    if let Some(angle) = style.rotation
        && angle != 0.0
    {
        cx.translate(x, y);
        cx.rotate(deg(angle));
        cx.translate(-x, -y);
    }
}

fn ink(cx: &mut Canvas, part: &Fragment, s: &SubtitleStyle, size: f32, outline: bool, ratio: f32, vertical: bool) {
    let [w, h] = part.size;
    let y = part.baseline;
    let draw = |cx: &mut Canvas, x: f32, dy: f32, color: Color| {
        if !color.is_transparent() {
            cx.text(x, y + dy, &part.text, &part.style.clone().color(color));
        }
    };
    if let Some([dx, dy]) = s.shadow_offset
        && (dx != 0.0 || dy != 0.0)
    {
        draw(cx, dx, dy, s.shadow.unwrap_or(Color::BLACK));
    }
    if outline
        && let Some(width) = s.outline_width
        && width > 0.0
    {
        let radius = width.min(size);
        let d = radius * std::f32::consts::FRAC_1_SQRT_2;
        for (x, dy) in [(radius, 0.0), (-radius, 0.0), (0.0, radius), (0.0, -radius), (d, d), (-d, d), (d, -d), (-d, -d)] {
            draw(cx, x, dy, s.outline.unwrap_or(Color::BLACK));
        }
    }
    let color = s.color.unwrap_or(Color::WHITE);
    if ratio < 1.0 {
        draw(cx, 0.0, 0.0, s.secondary.unwrap_or(Color::hex(0xffff00)));
    }
    if ratio > 0.0 {
        cx.save();
        if ratio < 1.0 {
            if vertical {
                cx.clip_rect(-size, 0.0, w + 2.0 * size, h * ratio);
            } else {
                cx.clip_rect(0.0, -size, w * ratio, h + 2.0 * size);
            }
        }
        draw(cx, 0.0, 0.0, color);
        cx.restore();
    }
    let stroke = (size / 16.0).max(cx.pixel());
    if s.underline == Some(true) {
        cx.fill_rect(0.0, y + stroke, w, stroke, color);
    }
    if s.strike == Some(true) {
        cx.fill_rect(0.0, y - size * 0.3, w, stroke, color);
    }
}
