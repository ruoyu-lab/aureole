//! ASS 与 SSA 的样式表和事件。样式表按轨解析一次，覆盖标签在生成文字段时求值。
use super::*;
use aureole_core::Color;
use std::collections::HashMap;
use std::sync::Arc;

#[derive(Clone)]
struct Style {
    ink: SubtitleStyle,
    placement: SubtitlePlacement,
}

pub(crate) struct Script {
    base: Style,
    styles: HashMap<String, Style>,
    events: Vec<String>,
    embedded: Vec<String>,
}

fn names(fields: &str) -> Vec<String> {
    fields.split(',').map(|v| v.trim().to_ascii_lowercase()).collect()
}
fn fields<'a>(keys: &'a [String], line: &'a str) -> HashMap<&'a str, &'a str> {
    keys.iter().map(String::as_str).zip(line.splitn(keys.len(), ',').map(str::trim)).collect()
}

pub(super) fn anchor(p: &mut SubtitlePlacement, n: u8) {
    if (1..=9).contains(&n) {
        p.anchor = [f32::from((n - 1) % 3) * 0.5, 1.0 - f32::from((n - 1) / 3) * 0.5];
        p.align = p.anchor[0];
    }
}

fn legacy(n: u8) -> u8 {
    match n {
        5..=7 => n + 2,
        9..=11 => n - 5,
        _ => n,
    }
}

fn value(s: &str) -> Option<u32> {
    let s = s.trim().trim_matches('&');
    if let Some(v) = s.strip_prefix(['H', 'h']) { u32::from_str_radix(v, 16).ok() } else { s.parse::<i64>().ok().map(|v| v as u32) }
}

fn color(s: &str) -> Option<Color> {
    let [r, g, b, a] = value(s)?.to_le_bytes();
    Some(Color([r, g, b, 255 - a]))
}

fn style(base: &Style, values: &HashMap<&str, &str>, ssa: bool) -> Style {
    let get = |key: &str| values.get(key).copied().unwrap_or("");
    let num = |key: &str| number(get(key));
    let mut style = base.clone();
    let s = &mut style.ink;
    if !get("fontname").is_empty() {
        s.family = Some(get("fontname").trim_start_matches('@').into());
    }
    s.size = num("fontsize").or(s.size);
    s.weight = Some(if num("bold").unwrap_or(0.0) != 0.0 { 700.0 } else { 400.0 });
    s.italic = num("italic").map(|v| v != 0.0);
    s.underline = num("underline").map(|v| v != 0.0);
    s.strike = num("strikeout").map(|v| v != 0.0);
    s.spacing = num("spacing");
    s.scale = Some([num("scalex").unwrap_or(100.0) / 100.0, num("scaley").unwrap_or(100.0) / 100.0]);
    s.rotation = num("angle").map(|a| -a);
    s.color = color(get("primarycolour")).or(s.color);
    s.secondary = color(get("secondarycolour")).or(s.secondary);
    s.outline = color(get("outlinecolour")).or_else(|| color(get("tertiarycolour"))).or(s.outline);
    s.shadow = color(get("backcolour")).or(s.shadow);
    s.shadow_offset = num("shadow").map(|v| [v; 2]);
    if get("borderstyle") == "3" {
        s.background = s.outline;
        s.outline_width = Some(0.0);
    } else {
        s.outline_width = num("outline").or(s.outline_width);
    }
    if let Ok(n) = get("alignment").parse() {
        anchor(&mut style.placement, if ssa { legacy(n) } else { n });
    }
    for (i, key) in ["marginl", "marginr", "marginv"].iter().enumerate() {
        if let Some(v) = num(key) {
            style.placement.margins[i] = v;
        }
    }
    style
}

impl Script {
    pub(super) fn new(header: &str) -> Self {
        let (mut x, mut y) = (None, None);
        let mut wrap = true;
        for line in header.lines() {
            let Some((key, v)) = line.split_once(':') else { continue };
            match key.trim().to_ascii_lowercase().as_str() {
                "playresx" => x = number(v).filter(|n| *n > 0.0),
                "playresy" => y = number(v).filter(|n| *n > 0.0),
                "wrapstyle" => wrap = v.trim() != "2",
                _ => {}
            }
        }
        let canvas = match (x, y) {
            (Some(w), Some(h)) => [w, h],
            (Some(w), None) => [w, w * 0.75],
            (None, Some(h)) => [h * 4.0 / 3.0, h],
            _ => [384.0, 288.0],
        };
        let base = Style {
            placement: SubtitlePlacement { canvas: Some(canvas), margins: [10.0; 3], width: 1.0, wrap, ..Default::default() },
            ink: SubtitleStyle {
                color: Some(Color::WHITE),
                size: Some(20.0),
                background: Some(Color::TRANSPARENT),
                secondary: Some(Color::hex(0xffff00)),
                outline: Some(Color::BLACK),
                outline_width: Some(1.0),
                ..Default::default()
            },
        };
        let mut script = Self {
            base,
            styles: HashMap::new(),
            events: names("layer,start,end,style,name,marginl,marginr,marginv,effect,text"),
            embedded: names("order,layer,style,name,marginl,marginr,marginv,effect,text"),
        };
        let mut keys = Vec::new();
        let mut section = String::new();
        for line in header.lines().map(str::trim) {
            if line.starts_with('[') {
                section = line.to_ascii_lowercase();
                keys = match section.as_str() {
                    "[v4 styles]" => names(
                        "name,fontname,fontsize,primarycolour,secondarycolour,tertiarycolour,backcolour,bold,italic,borderstyle,outline,shadow,alignment,marginl,marginr,marginv,alphalevel,encoding",
                    ),
                    "[v4+ styles]" => names(
                        "name,fontname,fontsize,primarycolour,secondarycolour,outlinecolour,backcolour,bold,italic,underline,strikeout,scalex,scaley,spacing,angle,borderstyle,outline,shadow,alignment,marginl,marginr,marginv,encoding",
                    ),
                    _ => Vec::new(),
                };
                continue;
            }
            let Some((key, v)) = line.split_once(':') else { continue };
            if section == "[events]" && key.eq_ignore_ascii_case("format") {
                script.events = names(v);
            }
            if !matches!(section.as_str(), "[v4 styles]" | "[v4+ styles]" | "[v4++ styles]") {
                continue;
            }
            if key.eq_ignore_ascii_case("format") {
                keys = names(v);
            }
            if key.eq_ignore_ascii_case("style") {
                let data = fields(&keys, v);
                if let Some(name) = data.get("name") {
                    script.styles.insert(name.to_ascii_lowercase(), style(&script.base, &data, section == "[v4 styles]"));
                }
            }
        }
        script
    }

    fn lookup(&self, name: &str) -> &Style {
        self.styles.get(&name.trim_start_matches('*').to_ascii_lowercase()).or_else(|| self.styles.get("default")).unwrap_or(&self.base)
    }

    pub(super) fn parse(&self, text: &str) -> Vec<SubtitleCue> {
        text.lines()
            .filter_map(|line| {
                let (key, line) = line.trim().split_once(':')?;
                if !key.eq_ignore_ascii_case("dialogue") {
                    return None;
                }
                let data = fields(&self.events, line);
                let (start, end) = interval(data.get("start")?, data.get("end")?)?;
                self.event(start, end, &data)
            })
            .collect()
    }

    pub(super) fn embedded(&self, start: MediaTime, end: MediaTime, line: &str) -> Option<SubtitleCue> {
        self.event(start, end, &fields(&self.embedded, line))
    }

    fn event(&self, start: MediaTime, end: MediaTime, data: &HashMap<&str, &str>) -> Option<SubtitleCue> {
        let base = self.lookup(data.get("style").copied().unwrap_or("default"));
        let mut out = SubtitleText {
            layer: data.get("layer").and_then(|s| s.parse().ok()).unwrap_or_default(),
            placement: base.placement.clone(),
            ..Default::default()
        };
        for (i, k) in ["marginl", "marginr", "marginv"].iter().enumerate() {
            if let Some(v) = data.get(k).and_then(|s| number(s))
                && v > 0.0
            {
                out.placement.margins[i] = v;
            }
        }
        let mut state = State { run: SubtitleRun { style: base.ink.clone(), ..Default::default() }, ..Default::default() };
        let mut body = *data.get("text")?;
        while !body.is_empty() {
            if let Some(rest) = body.strip_prefix('{')
                && let Some((tags, tail)) = rest.split_once('}')
            {
                for cmd in commands(tags) {
                    if let Some(name) = cmd.strip_prefix('r') {
                        state.run.style = if name.is_empty() { &base.ink } else { &self.lookup(name).ink }.clone();
                        state.run.transforms = Arc::default();
                    } else {
                        state.command(cmd, &mut out, end - start);
                    }
                }
                body = tail;
                continue;
            }
            let n = body.find('{').filter(|i| *i != 0).unwrap_or(body.len());
            if !state.drawing {
                let text =
                    body[..n].replace("\\N", "\n").replace("\\n", if out.placement.wrap { " " } else { "\n" }).replace("\\h", "\u{a0}");
                out.runs.push(SubtitleRun { text: text.into(), ..state.run.clone() });
            }
            body = &body[n..];
        }
        (!out.runs.is_empty()).then(|| SubtitleCue::styled(start, end, out))
    }
}

/// 括号里的反斜杠属于变换的目标，不切开。
fn commands(tags: &str) -> impl Iterator<Item = &str> {
    let mut depth = 0usize;
    tags.split(move |c| {
        if c == '(' {
            depth += 1;
        }
        if c == ')' {
            depth = depth.saturating_sub(1);
        }
        c == '\\' && depth == 0
    })
    .skip(1)
    .map(str::trim)
}

fn ms(t: f32) -> MediaTime {
    MediaTime::from_secs_f64(f64::from(t) / 1000.0)
}
fn alpha(a: f32) -> f32 {
    1.0 - a.clamp(0.0, 255.0) / 255.0
}

#[derive(Default)]
struct State {
    run: SubtitleRun,
    beat: MediaTime,
    drawing: bool,
}

impl State {
    fn command(&mut self, cmd: &str, out: &mut SubtitleText, duration: MediaTime) {
        let p = &mut out.placement;
        if let Some((key, params)) = cmd.strip_suffix(')').and_then(|c| c.split_once('(')) {
            let (args, target) = params.split_at(params.find('\\').unwrap_or(params.len()));
            let Some(values) =
                args.trim_end_matches(',').split(',').filter(|v| !v.is_empty()).take(9).map(number).collect::<Option<Vec<_>>>()
            else {
                return;
            };
            match (key, values.as_slice()) {
                ("pos", &[x, y]) => p.position = [Some(x), Some(y)],
                ("org", &[x, y]) => p.origin = Some([x, y]),
                ("clip", &[x, y, r, b]) => p.clip = Some([x, y, r, b]),
                ("move", &[x, y, tx, ty, ref rest @ ..]) => {
                    let (start, end) = if let &[a, b] = rest { (ms(a), ms(b)) } else { (MediaTime::ZERO, duration) };
                    p.position = [Some(x), Some(y)];
                    out.motion = Some(SubtitleMotion { start, end, to: [tx, ty] });
                }
                ("fad", &[a, b]) => out.opacity = vec![(MediaTime::ZERO, 0.0), (ms(a), 1.0), (duration - ms(b), 1.0), (duration, 0.0)],
                ("fade", &[a, b, c, t1, t2, t3, t4]) => {
                    out.opacity = vec![(ms(t1), alpha(a)), (ms(t2), alpha(b)), (ms(t3), alpha(b)), (ms(t4), alpha(c))]
                }
                ("t", _) if self.run.transforms.len() < 64 => {
                    let (start, end, acceleration) = match *values.as_slice() {
                        [a, b, k] => (ms(a), ms(b), k),
                        [a, b] => (ms(a), ms(b), 1.0),
                        [k] => (MediaTime::ZERO, duration, k),
                        _ => (MediaTime::ZERO, duration, 1.0),
                    };
                    let mut style = SubtitleStyle::default();
                    for tag in commands(target) {
                        override_ink(&mut style, tag, &self.run.style);
                    }
                    let mut list = self.run.transforms.to_vec();
                    list.push(SubtitleTransform { start, end, acceleration: acceleration.clamp(0.01, 100.0), target: style });
                    self.run.transforms = list.into();
                }
                _ => {}
            }
        } else if let Some(n) = cmd.strip_prefix("an").and_then(|s| s.parse().ok()) {
            anchor(p, n);
        } else if let Some(n) = cmd.strip_prefix('a').and_then(|s| s.parse().ok()) {
            anchor(p, legacy(n));
        } else if let Some(v) = cmd.strip_prefix('p').and_then(number) {
            self.drawing = v > 0.0;
        } else if let Some(v) = cmd.strip_prefix('q').and_then(number) {
            p.wrap = v != 2.0;
        } else if cmd.starts_with(['K', 'k']) {
            let n = cmd.trim_start_matches(|c: char| c.is_ascii_alphabetic());
            if let Some(t) = number(n) {
                let len = ms(t.max(0.0) * 10.0);
                if cmd.starts_with("kt") {
                    self.beat = len;
                    return;
                }
                let mode = if cmd.starts_with("kf") || cmd.starts_with('K') {
                    KaraokeMode::Sweep
                } else if cmd.starts_with("ko") {
                    KaraokeMode::Outline
                } else {
                    KaraokeMode::Step
                };
                self.run.karaoke = Some(Karaoke { start: self.beat, end: self.beat + len, mode });
                self.beat += len;
            }
        } else {
            override_ink(&mut self.run.style, cmd, &SubtitleStyle::default());
        }
    }
}

// 变换只改透明度、单轴缩放或单轴阴影时，保留脚本原来的其余分量。
fn override_ink(s: &mut SubtitleStyle, cmd: &str, base: &SubtitleStyle) {
    if let Some(name) = cmd.strip_prefix("fn") {
        s.family = Some(name.trim().into());
        return;
    }
    if let Some((k, v)) = cmd.split_once('&') {
        let apply = |slot: &mut Option<Color>, base: Color| {
            let mut c = slot.unwrap_or(base);
            if k.ends_with('a') {
                if let Some(a) = value(v) {
                    c.0[3] = 255 - a as u8;
                }
            } else if let Some(new) = color(v) {
                c.0[..3].copy_from_slice(&new.0[..3]);
            }
            *slot = Some(c);
        };
        if matches!(k, "c" | "1c" | "alpha" | "1a") {
            apply(&mut s.color, base.color.unwrap_or(Color::WHITE));
        }
        if matches!(k, "2c" | "alpha" | "2a") {
            apply(&mut s.secondary, base.secondary.unwrap_or(Color::hex(0xffff00)));
        }
        if matches!(k, "3c" | "alpha" | "3a") {
            apply(&mut s.outline, base.outline.unwrap_or(Color::BLACK));
        }
        if matches!(k, "4c" | "alpha" | "4a") {
            apply(&mut s.shadow, base.shadow.unwrap_or(Color::BLACK));
        }
        return;
    }
    let n = cmd.trim_start_matches(|c: char| c.is_ascii_alphabetic());
    let Some(v) = number(n) else { return };
    match &cmd[..cmd.len() - n.len()] {
        "b" => {
            s.weight = Some(if v == 0.0 {
                400.0
            } else if v <= 1.0 {
                700.0
            } else {
                v
            })
        }
        "i" => s.italic = Some(v != 0.0),
        "u" => s.underline = Some(v != 0.0),
        "s" => s.strike = Some(v != 0.0),
        "fs" => s.size = Some(if n.starts_with(['+', '-']) { s.size.or(base.size).unwrap_or(20.0) + v } else { v }),
        "fsp" => s.spacing = Some(v),
        "fscx" => s.scale.get_or_insert(base.scale.unwrap_or([1.0; 2]))[0] = v / 100.0,
        "fscy" => s.scale.get_or_insert(base.scale.unwrap_or([1.0; 2]))[1] = v / 100.0,
        "bord" => s.outline_width = Some(v),
        "shad" => s.shadow_offset = Some([v; 2]),
        "xshad" => s.shadow_offset.get_or_insert(base.shadow_offset.unwrap_or([0.0; 2]))[0] = v,
        "yshad" => s.shadow_offset.get_or_insert(base.shadow_offset.unwrap_or([0.0; 2]))[1] = v,
        "fr" | "frz" => s.rotation = Some(-v),
        _ => {}
    }
}
