//! 所有插值都用相对于条目起点的媒体时间。拖动和变速无须逐帧重放。
use super::*;

pub(super) fn progress(time: MediaTime, start: MediaTime, end: MediaTime) -> f32 {
    if time < start {
        return 0.0;
    }
    if time >= end {
        return 1.0;
    }
    ((time - start).as_secs_f64() / (end - start).as_secs_f64()) as f32
}

fn mix(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

pub(super) fn point(a: [f32; 2], b: [f32; 2], t: f32) -> [f32; 2] {
    [mix(a[0], b[0], t), mix(a[1], b[1], t)]
}

fn color(a: Color, b: Color, t: f32) -> Color {
    Color(std::array::from_fn(|i| mix(a.0[i] as f32, b.0[i] as f32, t).round() as u8))
}

pub(super) fn opacity(keys: &[(MediaTime, f32)], time: MediaTime) -> f32 {
    let Some(&(mut start, mut value)) = keys.first() else { return 1.0 };
    for &(end, next) in &keys[1..] {
        if time < end {
            return mix(value, next, progress(time, start, end));
        }
        (start, value) = (end, next);
    }
    value
}

fn transform(s: &mut SubtitleStyle, k: &SubtitleTransform, time: MediaTime) {
    if time < k.start {
        return;
    }
    let t = progress(time, k.start, k.end).powf(k.acceleration);
    macro_rules! blend {
        ($f:ident, $($key:ident = $default:expr),+) => {
            $(if let Some(v) = k.target.$key { s.$key = Some($f(s.$key.unwrap_or($default), v, t)); })+
        };
    }
    blend!(mix, rotation = 0.0, size = 20.0, weight = 400.0, spacing = 0.0, outline_width = 0.0);
    blend!(point, shadow_offset = [0.0; 2], scale = [1.0; 2]);
    blend!(
        color,
        color = Color::WHITE,
        secondary = Color::WHITE,
        outline = Color::BLACK,
        shadow = Color::BLACK,
        background = Color::TRANSPARENT
    );
}

pub(super) fn style(run: &SubtitleRun, time: MediaTime, unit: f32, prefs: &SubtitlePreferences) -> SubtitleStyle {
    let mut s = SubtitleStyle::default();
    if !prefs.plain {
        s.clone_from(&run.style);
        for key in run.transforms.iter() {
            transform(&mut s, key, time);
        }
        s.size = s.size.map(|v| v * unit);
        s.spacing = s.spacing.map(|v| v * unit);
        s.outline_width = s.outline_width.map(|v| v * unit);
        s.shadow_offset = s.shadow_offset.map(|v| v.map(|n| n * unit));
    }
    s.apply(&prefs.style);
    s
}

pub(super) fn highlight(k: Karaoke, time: MediaTime) -> f32 {
    if k.mode == KaraokeMode::Sweep {
        progress(time, k.start, k.end)
    } else if time < k.start {
        0.0
    } else {
        1.0
    }
}
