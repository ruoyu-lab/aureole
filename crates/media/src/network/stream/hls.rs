//! HLS 主清单只保留地址。起播、切档和直播刷新都只取所选媒体清单。
//! 同一清单刷新用重叠分段定位，不把不同清单的序号当成同一时间。

use std::collections::HashMap;
use std::ops::Range;
use std::sync::Arc;
use std::time::Duration;
use reqwest::Url;

use super::fetch::Client;
use super::manifest::{Catalog, Encryption, Init, MAX_SEGMENTS, MAX_TRACKS, Resource, Segment, Track, bad, resolve, seconds, timestamp};
use super::Result;
use crate::Variant;

type Attrs<'a> = HashMap<&'a str, &'a str>;

fn attrs(mut line: &str) -> Result<Attrs<'_>> {
    let mut out = HashMap::new();
    while !line.is_empty() {
        let (name, tail) = line.split_once('=').ok_or_else(|| bad("HLS 属性缺少值"))?;
        let (value, next) = if let Some(tail) = tail.strip_prefix('"') {
            let (v, rest) = tail.split_once('"').ok_or_else(|| bad("HLS 引号未闭合"))?;
            (v, rest.trim_start().strip_prefix(',').unwrap_or(rest))
        } else { tail.split_once(',').unwrap_or((tail, "")) };
        if out.len() >= 128 || out.insert(name.trim(), value.trim()).is_some() { return Err(bad("HLS 属性过多或重复")); }
        line = next.trim_start();
    }
    Ok(out)
}

fn number(s: &str) -> Result<u64> { s.parse().map_err(|_| bad("HLS 数值不正确")) }

fn byte_range(text: &str, prev: Option<&Resource>, url: &Url) -> Result<Range<u64>> {
    let (length, start) = match text.split_once('@') {
        Some((len, offset)) => (number(len)?, number(offset)?),
        None => (number(text)?, prev.filter(|p| p.url == *url).and_then(|p| p.range.as_ref())
            .ok_or_else(|| bad("隐式范围没有前一段"))?.end),
    };
    let end = start.checked_add(length).filter(|&e| e > start).ok_or_else(|| bad("HLS 字节范围越界"))?;
    Ok(start..end)
}

fn lines(bytes: &[u8]) -> Result<impl Iterator<Item = &str>> {
    let mut lines = std::str::from_utf8(bytes).map_err(|_| bad("清单不是 UTF-8"))?.trim_start_matches('\u{feff}')
        .lines().map(str::trim).filter(|s| !s.is_empty());
    if lines.next() != Some("#EXTM3U") { return Err(bad("缺少 EXTM3U")); }
    Ok(lines)
}

pub(super) fn parse(base: &Url, bytes: &[u8]) -> Result<Catalog> {
    let mut cat = Catalog::default();
    let mut pending = None;
    for line in lines(bytes)? {
        if let Some(text) = line.strip_prefix("#EXT-X-STREAM-INF:") {
            let a = attrs(text)?;
            let bitrate = number(a.get("BANDWIDTH").ok_or_else(|| bad("主清单没有 BANDWIDTH"))?)?;
            let resolution = a.get("RESOLUTION").and_then(|s| s.split_once('x')).and_then(|(x,y)| Some([x.parse().ok()?, y.parse().ok()?]));
            let description = Variant { bitrate, resolution, codecs: a.get("CODECS").map(|s| s.to_string()) };
            pending = Some(Track { description, group: a.get("AUDIO").map(|s| s.to_string()), ..Track::default() });
        } else if let Some(text) = line.strip_prefix("#EXT-X-MEDIA:") {
            let a = attrs(text)?;
            if a.get("TYPE") == Some(&"AUDIO") && let Some(uri) = a.get("URI") {
                let track = Track {
                    id: a.get("NAME").copied().unwrap_or("音轨").to_string(),
                    group: a.get("GROUP-ID").map(|v| v.to_string()),
                    language: a.get("LANGUAGE").map(|v| v.to_string()),
                    playlist: Some(resolve(base, uri)?), ..Track::default()
                };
                if a.get("DEFAULT") == Some(&"YES") { cat.audio.insert(0, track); } else { cat.audio.push(track); }
            }
        } else if !line.starts_with('#') && let Some(mut track) = pending.take() {
            track.playlist = Some(resolve(base, line)?);
            cat.main.push(track);
        }
        if cat.main.len() + cat.audio.len() > MAX_TRACKS { return Err(bad("HLS 轨道过多")); }
    }
    if pending.is_some() { return Err(bad("缺少子清单地址")); }
    if cat.main.is_empty() {
        let list = media(base, bytes)?;
        cat.refresh = list.refresh;
        cat.delay = list.delay;
        cat.main.push(Track { playlist: Some(base.clone()), segments: list.segments, ..Track::default() });
    }
    cat.validate()?;
    Ok(cat)
}

struct List {
    segments: Vec<Segment>,
    refresh: Option<Duration>,
    delay: Duration,
}

fn media(base: &Url, bytes: &[u8]) -> Result<List> {
    let mut segments: Vec<Segment> = Vec::new();
    let mut sequence = 0u64;
    let mut budget = 32usize << 20;
    let mut start = Duration::ZERO;
    let mut duration = None;
    let mut target = None;
    let mut hold_back = None;
    let mut wall = None;
    let mut range = None;
    let mut init: Option<Arc<Init>> = None;
    let mut key: Option<(Url, Option<[u8; 16]>)> = None;
    let (mut ended, mut discontinuity, mut gap) = (false, false, false);
    for line in lines(bytes)? {
        let (tag, value) = line.split_once(':').unwrap_or((line, ""));
        match tag {
            "#EXTINF" => duration = Some(seconds(value.split(',').next().unwrap_or_default())?),
            "#EXT-X-TARGETDURATION" => target = Some(seconds(value)?),
            "#EXT-X-MEDIA-SEQUENCE" => sequence = number(value)?,
            "#EXT-X-PROGRAM-DATE-TIME" => wall = Some(timestamp(value)?),
            "#EXT-X-BYTERANGE" => range = Some(value),
            "#EXT-X-DISCONTINUITY" => discontinuity = true,
            "#EXT-X-GAP" => gap = true,
            "#EXT-X-ENDLIST" => ended = true,
            "#EXT-X-SERVER-CONTROL" => hold_back = attrs(value)?.get("HOLD-BACK").map(|s| seconds(s)).transpose()?,
            "#EXT-X-KEY" => {
                let a = attrs(value)?;
                key = match a.get("METHOD").copied() {
                    Some("NONE") => None,
                    Some("AES-128") if a.get("KEYFORMAT").is_none_or(|f| *f == "identity") => {
                        let url = resolve(base, a.get("URI").ok_or_else(|| bad("缺少密钥地址"))?)?;
                        let iv = a.get("IV").map(|s| {
                            let s = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")).ok_or_else(|| bad("IV 缺少十六进制前缀"))?;
                            u128::from_str_radix(s, 16).map(u128::to_be_bytes).map_err(|_| bad("无效的 IV"))
                        }).transpose()?;
                        Some((url, iv))
                    }
                    _ => return Err(bad("不支持 SAMPLE-AES 或 DRM 加密")),
                };
            }
            "#EXT-X-MAP" => {
                let a = attrs(value)?;
                let url = resolve(base, a.get("URI").ok_or_else(|| bad("MAP 缺少地址"))?)?;
                let range = a.get("BYTERANGE").map(|s| byte_range(s, init.as_ref().map(|i| &i.resource), &url)).transpose()?;
                let encryption = match &key {
                    Some((url, iv)) => Some(Encryption { key: url.clone(), iv: iv.ok_or_else(|| bad("加密的初始化段需要 IV"))? }),
                    None => None,
                };
                init = Some(Arc::new(Init { resource: Resource { url, range }, encryption }));
            }
            _ if line.starts_with('#') => {}
            _ => {
                if segments.len() >= MAX_SEGMENTS { return Err(bad("HLS 分段过多")); }
                let duration = duration.take().ok_or_else(|| bad("分段缺少 EXTINF"))?;
                let number = sequence.checked_add(segments.len() as u64).ok_or_else(|| bad("分段序号越界"))?;
                let url = resolve(base, line)?;
                let size = url.as_str().len() + key.as_ref().map_or(0, |(k, _)| k.as_str().len());
                budget = budget.checked_sub(size).ok_or_else(|| bad("展开后的分段地址过多"))?;
                let range = range.take().map(|s| byte_range(s, segments.last().map(|p| &p.resource), &url)).transpose()?;
                let encryption = key.as_ref().map(|(url, iv)| Encryption {
                    key: url.clone(), iv: iv.unwrap_or_else(|| u128::from(number).to_be_bytes()),
                });
                segments.push(Segment {
                    resource: Resource { url, range }, init: init.clone(), encryption,
                    number, start, duration, wall_time: wall, discontinuity, gap,
                });
                start = start.saturating_add(duration);
                if let Some(t) = &mut wall { *t += duration.as_nanos() as i128; }
                discontinuity = false;
                gap = false;
            }
        }
    }
    let target = target.unwrap_or_else(|| segments.iter().map(|s| s.duration).max().unwrap_or(Duration::from_secs(1)));
    let refresh = (!ended).then(|| (target / 2).clamp(Duration::from_millis(200), Duration::from_secs(30)));
    Ok(List { segments, refresh, delay: hold_back.unwrap_or_else(|| target.saturating_mul(3)) })
}

fn align(next: &mut [Segment], old: &[Segment], same: bool, live: bool) -> Result<()> {
    let (Some(first), Some(last)) = (next.first(), old.last()) else { return Ok(()) };
    let shift = if let Some((new, prev)) = first.wall_time.zip(last.wall_time) {
        last.start.as_nanos() as i128 + new - prev
    } else if same {
        if first.number < old[0].number { return Err(bad("HLS 直播序号倒退")); }
        if let Some(prev) = old.iter().find(|s| s.number == first.number) {
            prev.start.as_nanos() as i128
        } else {
            let skipped = first.number.saturating_sub(last.number).saturating_sub(1);
            let skip = i128::from(skipped).checked_mul(last.duration.as_nanos() as i128).ok_or_else(|| bad("直播序号跳跃过大"))?;
            skip.checked_add(last.end().as_nanos() as i128).ok_or_else(|| bad("直播时间越界"))?
        }
    } else if live {
        last.end().as_nanos() as i128 - next.last().unwrap().end().as_nanos() as i128
    } else { 0 };
    let delta = Duration::from_nanos(u64::try_from(shift.max(0)).map_err(|_| bad("直播时间越界"))?);
    for segment in next { segment.start = segment.start.saturating_add(delta); }
    Ok(())
}

async fn reload(client: &Client, track: &Track, force: bool) -> Result<Option<List>> {
    if !force && !track.segments.is_empty() { return Ok(None); }
    let url = track.playlist.as_ref().ok_or_else(|| bad("没有子清单"))?;
    let (base, body) = client.manifest(url).await?;
    Ok(Some(media(&base, &body)?))
}

pub(super) async fn load(client: &Client, cat: &mut Catalog, previous: usize, index: usize, audio: Option<usize>, force: bool) -> Result<()> {
    let video_list = reload(client, &cat.main[index], force);
    let audio_list = async {
        match audio {
            Some(a) => reload(client, &cat.audio[a], force).await,
            None => Ok(None),
        }
    };
    let (main, sound) = tokio::try_join!(video_list, audio_list)?;
    if let Some(mut list) = main {
        let same = previous == index;
        align(&mut list.segments, &cat.main[previous].segments, same, list.refresh.is_some())?;
        cat.main[index].segments = list.segments;
        cat.main[index].check()?;
        cat.refresh = list.refresh;
        cat.delay = list.delay;
    }
    if let (Some(a), Some(mut list)) = (audio, sound) {
        let prev = &cat.audio[a].segments;
        let other = prev.is_empty();
        align(&mut list.segments, if other { &cat.main[index].segments } else { prev }, !other, cat.refresh.is_some())?;
        cat.audio[a].segments = list.segments;
        cat.audio[a].check()?;
    }
    Ok(())
}
