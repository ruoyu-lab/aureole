//! SRT 与 WebVTT 共用标签栈。保留说话者、语言、注音与行内时间标记。
use super::*;
use aureole_core::Color;
use std::sync::Arc;

#[derive(Default)]
pub(crate) struct Sheet {
    regions: Vec<Arc<SubtitleRegion>>,
    rules: Vec<(String, SubtitleStyle)>,
}

fn percent(v: &str) -> Option<f32> {
    number(v.strip_suffix('%')?).map(|n| (n / 100.0).clamp(0.0, 1.0))
}
fn pair(v: &str) -> Option<[f32; 2]> {
    let (x, y) = v.split_once(',')?;
    Some([percent(x)?, percent(y)?])
}
fn align(value: &str) -> Option<f32> {
    match value {
        "start" | "left" | "line-left" => Some(0.0),
        "end" | "right" | "line-right" => Some(1.0),
        "center" | "middle" => Some(0.5),
        _ => None,
    }
}

fn color(value: &str) -> Option<Color> {
    let name = value.trim().to_ascii_lowercase();
    Some(match name.as_str() {
        "white" => Color::WHITE,
        "black" => Color::BLACK,
        "transparent" => Color::TRANSPARENT,
        "red" => Color::hex(0xff0000),
        "green" => Color::hex(0x008000),
        "lime" => Color::hex(0x00ff00),
        "yellow" => Color::hex(0xffff00),
        "cyan" | "aqua" => Color::hex(0x00ffff),
        "magenta" | "fuchsia" => Color::hex(0xff00ff),
        "blue" => Color::hex(0x0000ff),
        _ => Color::parse_hex(&name)?,
    })
}

impl Sheet {
    pub(super) fn new(header: &str) -> Self {
        let mut sheet = Sheet::default();
        for block in header.split("\n\n").map(str::trim) {
            if let Some(fields) = block.strip_prefix("REGION") {
                sheet.region(fields);
            } else if let Some(rules) = block.strip_prefix("STYLE") {
                for rule in rules.split('}') {
                    let Some((selector, attrs)) = rule.split_once('{') else { continue };
                    let Some(key) = selector.trim().strip_prefix("::cue") else { continue };
                    let mut s = SubtitleStyle::default();
                    for field in attrs.split(';') {
                        let Some((k, v)) = field.split_once(':') else { continue };
                        let v = v.trim().trim_matches(['\'', '"']);
                        match k.trim() {
                            "color" => s.color = color(v),
                            "background" | "background-color" => s.background = color(v),
                            "font-family" => s.family = Some(v.into()),
                            "font-size" => s.size = v.strip_suffix("px").and_then(number),
                            "font-style" => s.italic = Some(v == "italic"),
                            "font-weight" => s.weight = if v == "bold" { Some(700.0) } else { number(v) },
                            "text-decoration" => {
                                s.underline = Some(v.contains("underline"));
                                s.strike = Some(v.contains("line-through"));
                            }
                            _ => {}
                        }
                    }
                    if sheet.rules.len() < 256 {
                        sheet.rules.push((key.trim_matches(['(', ')']).to_string(), s));
                    }
                }
            } else {
                for line in block.lines().filter_map(|l| l.strip_prefix("Region:")) {
                    sheet.region(line);
                }
            }
        }
        sheet
    }

    fn region(&mut self, fields: &str) {
        let mut region =
            SubtitleRegion { id: String::new(), width: 1.0, lines: 3, anchor: [0.0, 1.0], viewport: [0.0, 1.0], scroll: false };
        for field in fields.split_whitespace() {
            let Some((name, value)) = field.split_once([':', '=']) else { continue };
            match name {
                "id" => region.id = value.to_string(),
                "width" => region.width = percent(value).unwrap_or(1.0),
                "lines" => region.lines = value.parse::<u16>().unwrap_or(3).clamp(1, 255),
                "regionanchor" => region.anchor = pair(value).unwrap_or(region.anchor),
                "viewportanchor" => region.viewport = pair(value).unwrap_or(region.viewport),
                "scroll" => region.scroll = value == "up",
                _ => {}
            }
        }
        if !region.id.is_empty() && self.regions.len() < 256 {
            self.regions.push(Arc::new(region));
        }
    }

    fn settings(&self, settings: &str) -> SubtitlePlacement {
        let mut p = SubtitlePlacement::default();
        let mut x_anchor = None;
        for field in settings.split_whitespace() {
            let Some((key, value)) = field.split_once(':') else { continue };
            let (v, a) = value.split_once(',').unwrap_or((value, ""));
            match key {
                "position" => {
                    p.position[0] = percent(v);
                    x_anchor = align(a);
                }
                "line" => {
                    p.line = v.parse().ok();
                    p.position[1] = percent(v);
                    if p.line.is_some() || p.position[1].is_some() {
                        p.anchor[1] = align(a).unwrap_or(if p.line.is_some_and(|l| l < 0) { 1.0 } else { 0.0 });
                    }
                }
                "size" => p.width = percent(v).unwrap_or(p.width),
                "align" => p.align = align(v).unwrap_or(p.align),
                "region" => p.region = self.regions.iter().find(|r| r.id == v).cloned(),
                "vertical" if matches!(v, "rl" | "lr") => p.vertical = Some(v == "rl"),
                _ => {}
            }
        }
        p.anchor[0] = x_anchor.unwrap_or(p.align);
        p
    }

    pub(super) fn cue(&self, start: MediaTime, end: MediaTime, settings: &str, body: &str) -> Option<SubtitleCue> {
        let mut t = SubtitleText { placement: self.settings(settings), ..Default::default() };
        let mut current = SubtitleRun::default();
        for (_, s) in self.rules.iter().filter(|(key, _)| key.is_empty()) {
            current.style.apply(s);
        }
        let mut stack = Vec::new();
        let mut remaining = body.trim();
        let mut rt = false;
        while !remaining.is_empty() {
            if let Some(rest) = remaining.strip_prefix("{\\")
                && let Some((tag, tail)) = rest.split_once('}')
            {
                if let Some(n) = tag.strip_prefix("an").and_then(|v| v.parse().ok()) {
                    ass::anchor(&mut t.placement, n);
                }
                remaining = tail;
                continue;
            }
            if let Some(rest) = remaining.strip_prefix('<')
                && let Some((tag, tail)) = rest.split_once('>')
            {
                remaining = tail;
                if let Some(close) = tag.strip_prefix('/') {
                    if close == "rt" {
                        rt = false;
                        continue;
                    }
                    if let Some(idx) = stack.iter().rposition(|(name, _)| *name == close) {
                        let timing = current.karaoke;
                        current = stack.remove(idx).1;
                        current.karaoke = timing;
                        stack.truncate(idx);
                    }
                    continue;
                }
                if let Some(at) = time(tag) {
                    if at >= start && at < end {
                        current.karaoke = Some(Karaoke { start: at - start, end: end - start, mode: KaraokeMode::Step });
                    }
                    continue;
                }
                let (name, args) = tag.split_once(' ').unwrap_or((tag, ""));
                let mut classes = name.split('.');
                let kind = classes.next()?;
                if kind == "rt" {
                    rt = true;
                    continue;
                }
                if matches!(kind, "br" | "br/") {
                    t.runs.push(SubtitleRun { text: "\n".into(), ..current.clone() });
                    continue;
                }
                if stack.len() >= 32 {
                    continue;
                }
                stack.push((kind, current.clone()));
                let s = &mut current.style;
                match kind {
                    "b" => s.weight = Some(700.0),
                    "i" => s.italic = Some(true),
                    "u" => s.underline = Some(true),
                    "s" => s.strike = Some(true),
                    "v" => current.voice = Some(args.trim().into()),
                    "lang" => current.language = Some(args.trim().into()),
                    "font" => {
                        for attr in args.split_whitespace() {
                            let Some((k, v)) = attr.split_once('=') else { continue };
                            let value = v.trim_matches(['\'', '"']);
                            match k {
                                "face" => s.family = Some(value.into()),
                                "size" => s.size = number(value),
                                "color" => s.color = color(value),
                                _ => {}
                            }
                        }
                    }
                    _ => {}
                }
                for class in classes {
                    if let Some(bg) = class.strip_prefix("bg_") {
                        s.background = color(bg).or(s.background);
                    } else {
                        s.color = color(class).or(s.color);
                    }
                }
                for (selector, rule) in &self.rules {
                    let voice = selector.strip_prefix("v[voice=").and_then(|v| v.strip_suffix(']')).map(|v| v.trim_matches(['\'', '"']));
                    if selector == name
                        || selector == kind
                        || (kind == "v" && voice == Some(args.trim()))
                        || selector.strip_prefix('.').is_some_and(|class| name.split('.').skip(1).any(|v| v == class))
                    {
                        s.apply(rule);
                    }
                }
                continue;
            }
            let skip = remaining.chars().next()?.len_utf8();
            let n = remaining[skip..].find(['<', '{']).map_or(remaining.len(), |i| i + skip);
            let content = remaining[..n]
                .replace("&lt;", "<")
                .replace("&gt;", ">")
                .replace("&nbsp;", "\u{a0}")
                .replace("&lrm;", "\u{200e}")
                .replace("&rlm;", "\u{200f}")
                .replace("&quot;", "\"")
                .replace("&amp;", "&");
            remaining = &remaining[n..];
            if rt {
                if let Some(last) = t.runs.last_mut() {
                    last.ruby = Some(content.into());
                }
            } else {
                t.runs.push(SubtitleRun { text: content.into(), ..current.clone() });
            }
        }
        (!t.runs.is_empty()).then(|| SubtitleCue::styled(start, end, t))
    }
}

pub(super) fn parse(text: &str, vtt: bool) -> Vec<SubtitleCue> {
    let sheet = if vtt { Sheet::new(text) } else { Sheet::default() };
    let mut cues = Vec::new();
    let mut lines = text.lines().peekable();
    while let Some(first) = lines.next() {
        if first.trim().is_empty() {
            continue;
        }
        let mut block = vec![first];
        while lines.peek().is_some_and(|l| !l.trim().is_empty()) {
            if let Some(line) = lines.next() {
                block.push(line);
            }
        }
        if first.starts_with("NOTE") || first == "STYLE" || first == "REGION" {
            continue;
        }
        let Some(i) = block.iter().position(|line| line.contains("-->")) else { continue };
        let Some((a, b)) = block[i].split_once("-->") else { continue };
        let (end, settings) = b.trim().split_once(char::is_whitespace).unwrap_or((b.trim(), ""));
        if let Some((start, end)) = interval(a, end)
            && let Some(cue) = sheet.cue(start, end, settings, &block[i + 1..].join("\n"))
        {
            cues.push(cue);
        }
    }
    cues
}
