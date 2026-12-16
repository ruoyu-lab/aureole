//! DASH MPD。逐级继承 BaseURL 和分段属性，Period 在公共的播放时间轴上拼接。
mod timeline;

use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use reqwest::Url;

use super::fetch::Client;
use super::manifest::{Catalog, Init, SegmentIndex, MAX_SEGMENTS, MAX_TRACKS, Resource, Segment, Track, bad, resolve, seconds, timestamp};
use super::Result;
use crate::Variant;
use timeline::{Point, Timing};

type Node<'a> = roxmltree::Node<'a, 'a>;

fn children<'a>(node: Node<'a>, tag: &'static str) -> impl Iterator<Item = Node<'a>> {
    node.children().filter(move |n| n.is_element() && n.tag_name().name() == tag)
}

fn attr_num(node: Node<'_>, key: &str) -> Result<Option<u64>> {
    node.attribute(key).map(|s| s.parse().map_err(|_| bad("MPD 整数属性不合法"))).transpose()
}

fn duration(text: &str) -> Result<Duration> {
    let mut rest = text.strip_prefix('P').ok_or_else(|| bad("无效的 ISO 8601 时长"))?;
    let mut time = false;
    let mut total = Duration::ZERO;
    while !rest.is_empty() {
        if let Some(tail) = rest.strip_prefix('T') { time = true; rest = tail; continue; }
        let i = rest.find(|ch: char| ch.is_ascii_alphabetic()).ok_or_else(|| bad("时长缺少单位"))?;
        let scale = match (&rest[i..i + 1], time) {
            ("D", false) => 86400, ("H", true) => 3600, ("M", true) => 60, ("S", true) => 1,
            _ => return Err(bad("不支持的时长单位")),
        };
        total = total.saturating_add(seconds(&rest[..i])?.saturating_mul(scale));
        rest = &rest[i + 1..];
    }
    Ok(total)
}

fn span(node: Node<'_>, key: &str) -> Result<Option<Duration>> {
    node.attribute(key).map(duration).transpose()
}

fn template(text: &str, id: &str, bandwidth: u64, p: &Point) -> Result<String> {
    let mut output = String::new();
    let mut rest = text;
    while let Some((head, tail)) = rest.split_once('$') {
        output.push_str(head);
        let (field, after) = tail.split_once('$').ok_or_else(|| bad("URL 模板没有闭合"))?;
        rest = after;
        match field {
            "" => output.push('$'),
            "RepresentationID" => output.push_str(id),
            _ => {
                let (name, format) = field.split_once('%').unwrap_or((field, "d"));
                let value = match name {
                    "Number" => p.number, "Time" => p.tick, "Bandwidth" => bandwidth,
                    _ => return Err(bad("未知的 MPD 模板字段")),
                };
                let width = format.strip_suffix('d').ok_or_else(|| bad("无效的模板格式"))?;
                let width = if width.is_empty() { 0 } else { width.parse::<usize>().ok().filter(|n| *n <= 24).ok_or_else(|| bad("模板宽度越界"))? };
                output.push_str(&format!("{value:0width$}"));
            }
        }
        if output.len() > 8192 { return Err(bad("分段地址过长")); }
    }
    output.push_str(rest);
    Ok(output)
}

fn resource(base: &Url, path: &str, range: Option<&str>) -> Result<Resource> {
    let url = resolve(base, path)?;
    let range = range.map(|s| -> Result<_> {
        let (a, b) = s.split_once('-').ok_or_else(|| bad("无效的 mediaRange"))?;
        let start = a.parse::<u64>().map_err(|_| bad("范围起点错误"))?;
        let end = b.parse::<u64>().ok().and_then(|n| n.checked_add(1)).filter(|e| *e > start).ok_or_else(|| bad("范围终点错误"))?;
        Ok(start..end)
    }).transpose()?;
    Ok(Resource { url, range })
}

fn inherited<'a>(nodes: &[Node<'a>], attr: &str) -> Option<&'a str> {
    nodes.iter().rev().find_map(|n| n.attribute(attr))
}

fn number(nodes: &[Node<'_>], key: &str) -> Result<Option<u64>> {
    inherited(nodes, key).map(|s| s.parse().map_err(|_| bad("分段属性不是整数"))).transpose()
}

fn segments(base: &Url, nodes: &[Node<'_>], id: &str, bitrate: u64, mut timing: Timing) -> Result<(Vec<Segment>, Vec<SegmentIndex>)> {
    let mut base = base.clone();
    let mut attrs = Vec::new();
    for &node in nodes {
        if let Some(s) = children(node, "BaseURL").find_map(|n| n.text()) { base = resolve(&base, s)?; }
        if let Some(s) = children(node, "SegmentTemplate").next().or_else(|| children(node, "SegmentList").next()).or_else(|| children(node, "SegmentBase").next()) {
            attrs.push(s);
        }
    }
    let Some(&last) = attrs.last() else { return Err(bad("MPD 需要 SegmentTemplate、SegmentList 或 SegmentBase")); };
    timing.scale = number(&attrs, "timescale")?.unwrap_or(1);
    timing.offset = number(&attrs, "presentationTimeOffset")?.unwrap_or(0);
    timing.number = number(&attrs, "startNumber")?.unwrap_or(1);
    if last.tag_name().name() == "SegmentBase" {
        if timing.scale == 0 || timing.scale > u32::MAX as u64 { return Err(bad("无效的索引时间尺度")); }
        let range = inherited(&attrs, "indexRange").ok_or_else(|| bad("SegmentBase 缺少 indexRange"))?;
        let index = resource(&base, "", Some(range))?;
        let init = attrs.iter().rev().find_map(|&n| children(n, "Initialization").next())
            .map(|n| resource(&base, n.attribute("sourceURL").unwrap_or(""), n.attribute("range"))).transpose()?
            .map(|resource| Arc::new(Init { resource, encryption: None }));
        let offset = crate::MediaTime::from_rational(timing.offset.min(i64::MAX as u64) as i64, timing.scale as u32).to_duration();
        return Ok((Vec::new(), vec![SegmentIndex { resource: index, init, period: timing.period, offset }]));
    }
    let timeline = attrs.iter().rev().find_map(|&n| children(n, "SegmentTimeline").next());
    let urls: Vec<_> = children(last, "SegmentURL").collect();
    let count = (!urls.is_empty()).then_some(urls.len() as u64);
    let points = timing.expand(timeline, number(&attrs, "duration")?, count)?;
    let Some(first) = points.first() else { return Ok((Vec::new(), Vec::new())); };
    let init = if let Some(text) = inherited(&attrs, "initialization") {
        Some(resource(&base, &template(text, id, bitrate, first)?, None)?)
    } else if let Some(init) = attrs.iter().rev().find_map(|&n| children(n, "Initialization").next()) {
        Some(resource(&base, init.attribute("sourceURL").unwrap_or(""), init.attribute("range"))?)
    } else { None };
    let init = init.map(|resource| Arc::new(Init { resource, encryption: None }));
    let media = inherited(&attrs, "media");
    let mut list = Vec::new();
    let mut budget = 32usize << 20;
    for p in points {
        let resource = if let Some(text) = media {
            resource(&base, &template(text, id, bitrate, &p)?, None)?
        } else {
            let url = urls.get((p.number - timing.number) as usize).ok_or_else(|| bad("SegmentList 和时间线不匹配"))?;
            resource(&base, url.attribute("media").unwrap_or(""), url.attribute("mediaRange"))?
        };
        budget = budget.checked_sub(resource.url.as_str().len()).ok_or_else(|| bad("展开后的分段地址过多"))?;
        list.push(Segment {
            resource, init: init.clone(), encryption: None, number: p.number, start: p.start, duration: p.duration,
            wall_time: None, discontinuity: false, gap: false,
        });
    }
    Ok((list, Vec::new()))
}

/// 只请求当前档位的 sidx。切档时才为目标档位展开索引。
pub(super) async fn load(client: &Client, track: &mut Track) -> Result<()> {
    if track.indexes.is_empty() { return Ok(()); }
    let mut segments = Vec::new();
    for index in &track.indexes {
        let bytes = client.index(&index.resource).await?;
        let at = index.resource.range.as_ref().ok_or_else(|| bad("缺少索引位置"))?.start;
        for (i, item) in crate::demux::mp4::sidx::references(&bytes, at)?.into_iter().enumerate() {
            if segments.len() >= MAX_SEGMENTS { return Err(bad("索引分段过多")); }
            let resource = Resource { url: index.resource.url.clone(), range: Some(item.bytes) };
            let start = index.period.saturating_add(item.start.saturating_sub(index.offset));
            segments.push(Segment {
                resource, init: index.init.clone(), start, duration: item.duration, number: segments.len() as u64,
                discontinuity: i == 0, encryption: None, gap: false, wall_time: None,
            });
        }
    }
    track.segments.extend(segments);
    track.segments.sort_by_key(|s| s.start);
    track.indexes.clear();
    track.check()
}

pub(super) fn parse(base: &Url, bytes: &[u8], now: SystemTime) -> Result<Catalog> {
    let text = std::str::from_utf8(bytes).map_err(|_| bad("MPD 不是 UTF-8"))?;
    let options = roxmltree::ParsingOptions { nodes_limit: 250_000, allow_dtd: false, ..Default::default() };
    let doc = roxmltree::Document::parse_with_options(text, options).map_err(|_| bad("MPD XML 不合法"))?;
    let root = doc.root_element();
    if root.tag_name().name() != "MPD" { return Err(bad("根元素不是 MPD")); }
    let live = root.attribute("type") == Some("dynamic");
    let total = span(root, "mediaPresentationDuration")?;
    let depth = span(root, "timeShiftBufferDepth")?;
    let elapsed = if live && let Some(start) = root.attribute("availabilityStartTime") {
        let ns = now.duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos() as i128 - timestamp(start)?;
        Some(Duration::from_nanos(ns.clamp(0, u64::MAX as i128) as u64))
    } else { None };
    let mut cat = Catalog { duration: total, ..Catalog::default() };
    if live {
        cat.refresh = Some(span(root, "minimumUpdatePeriod")?.unwrap_or(Duration::from_secs(2)).clamp(Duration::from_millis(200), Duration::from_secs(30)));
        cat.delay = span(root, "suggestedPresentationDelay")?.unwrap_or(Duration::from_secs(6));
    }
    let mut periods = children(root, "Period").peekable();
    let mut cursor = Duration::ZERO;
    let mut size = 0usize;
    while let Some(period) = periods.next() {
        let start = span(period, "start")?.unwrap_or(cursor);
        let end = periods.peek().map(|p| span(*p, "start")).transpose()?.flatten().or(total);
        let length = span(period, "duration")?.or_else(|| end.map(|t| t.saturating_sub(start)));
        cursor = start.saturating_add(length.unwrap_or_default());
        if elapsed.is_some_and(|now| now < start || depth.is_some_and(|d| length.is_some() && cursor <= now.saturating_sub(d))) { continue; }
        let timing = Timing { scale: 1, offset: 0, number: 1, period: start, length, available: elapsed.map(|t| t.saturating_sub(start)), depth };
        for set in children(period, "AdaptationSet") {
            for rep in children(set, "Representation") {
                let nodes = [root, period, set, rep];
                let kind = inherited(&nodes, "contentType").or_else(|| inherited(&nodes, "mimeType")).unwrap_or("video");
                if !kind.starts_with("audio") && !kind.starts_with("video") && kind != "application/mp4" { continue; }
                if nodes.iter().any(|&n| children(n, "ContentProtection").next().is_some()) { return Err(bad("不支持受保护的 DASH 轨道")); }
                let id = rep.attribute("id").unwrap_or("");
                let bitrate = attr_num(rep, "bandwidth")?.unwrap_or_default();
                let (mut list, indexes) = segments(base, &nodes, id, bitrate, timing)?;
                if list.is_empty() && indexes.is_empty() { continue; }
                size += list.len();
                if size > MAX_SEGMENTS || cat.main.len() + cat.audio.len() >= MAX_TRACKS { return Err(bad("MPD 展开过大")); }
                let tracks = if kind.starts_with("audio") { &mut cat.audio } else { &mut cat.main };
                let name = if id.is_empty() { bitrate.to_string() } else { id.to_string() };
                if let Some(track) = tracks.iter_mut().find(|t| t.id == name && (t.segments.last().is_some_and(|s| s.start < start) || t.indexes.last().is_some_and(|s| s.period < start))) {
                    if let Some(first) = list.first_mut() { first.discontinuity = true; }
                    track.indexes.extend(indexes);
                    track.segments.extend(list);
                    continue;
                }
                let resolution = number(&nodes, "width")?.zip(number(&nodes, "height")?)
                    .and_then(|(w,h)| Some([u32::try_from(w).ok()?, u32::try_from(h).ok()?]));
                let description = Variant { bitrate, resolution, codecs: inherited(&nodes, "codecs").map(str::to_owned) };
                tracks.push(Track { id: name, indexes, description, language: inherited(&nodes, "lang").map(str::to_owned), segments: list, ..Track::default() });
            }
        }
    }
    // 明确列出的动态时间线也可能只提供相对时刻。以最后发布的一段为窗口末端。
    if live && elapsed.is_none() && let Some(depth) = depth {
        for track in cat.main.iter_mut().chain(&mut cat.audio) {
            if let Some(last) = track.segments.last() {
                let expired = track.index(last.end().saturating_sub(depth));
                track.segments.drain(..expired);
            }
        }
    }
    if cat.main.is_empty() { cat.main = std::mem::take(&mut cat.audio); }
    cat.validate()?;
    Ok(cat)
}
