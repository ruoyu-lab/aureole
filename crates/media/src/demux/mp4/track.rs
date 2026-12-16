//! 一条轨道（`trak`）：轨道头（编号、启用、旋转）、媒体头（时间单位）、类型、样本描述、编辑表、样本表

use super::describe::{audio_entry, video_entry};
use super::reader::{Reader, children, find};
use super::samples::{Sample, expand_stbl};
use crate::error::MediaError;
use std::time::Duration;

use crate::info::{AudioTrackInfo, Chapter, VideoTrackInfo};
use crate::subtitle::{SubtitleFormat, SubtitleTrack};

/// 轨道里放的是什么
#[derive(Clone, Debug)]
pub(super) enum TrackMedia {
    Video(VideoTrackInfo),
    Audio(AudioTrackInfo),
    /// 文字字幕（tx3g、QuickTime 文字或 WebVTT）
    Subtitle(SubtitleTrack),
    /// 时间码、别的：不放
    Other,
}

pub(super) struct Track {
    pub(super) id: u32,
    pub(super) enabled: bool,
    /// 轨道引用里的章节轨（`tref` 的 `chap`：放章名的文字轨道的编号）
    pub(super) chapter_refs: Vec<u32>,
    pub(super) timescale: u32,
    pub(super) media: TrackMedia,
    /// 显示时间要加的偏移（轨道的时间单位）：编辑表把开头裁掉一段时是负的，开头空一段时是正的
    pub(super) shift: i64,
    pub(super) samples: Vec<Sample>,
}

impl Track {
    /// 第 `i` 个样本的显示时间（轨道的时间单位）
    pub(super) fn pts(&self, i: usize) -> i64 {
        let s = &self.samples[i];
        s.dts.saturating_add(i64::from(s.cts)).saturating_add(self.shift)
    }

    /// 第 `i` 个样本的解码时间，按显示时间同样的偏移挪过（和显示时间在同一条时间线上比先后）
    pub(super) fn dts(&self, i: usize) -> i64 {
        self.samples[i].dts.saturating_add(self.shift)
    }
}

/// 读一条轨道。`movie_timescale` 是影片头的时间单位（编辑表里的时长按它算）
pub(super) fn parse_trak(trak: &[u8], movie_timescale: u32) -> Result<Track, MediaError> {
    let tkhd = find(trak, b"tkhd")?.ok_or_else(|| MediaError::invalid("trak 缺少 tkhd"))?;
    let (id, enabled, rotation) = parse_tkhd(tkhd)?;
    let mdia = find(trak, b"mdia")?.ok_or_else(|| MediaError::invalid("trak 缺少 mdia"))?;
    let mdhd = find(mdia, b"mdhd")?.ok_or_else(|| MediaError::invalid("mdia 缺少 mdhd"))?;
    let mut r = Reader::new(mdhd);
    let (version, _) = r.full_box()?;
    // 创建、修改时间跳过；时长不用（按样本算）
    r.u32_or_u64(version)?;
    r.u32_or_u64(version)?;
    let timescale = r.u32()?;
    if timescale == 0 {
        return Err(MediaError::invalid("轨道的时间单位是零"));
    }
    r.u32_or_u64(version)?;
    let language = r.u16().ok().and_then(language_code);

    let hdlr = find(mdia, b"hdlr")?.ok_or_else(|| MediaError::invalid("mdia 缺少 hdlr"))?;
    let mut r = Reader::new(hdlr);
    r.full_box()?;
    r.skip(4)?;
    let handler = r.fourcc()?;
    // 处理器里的名字（工具写的通用名字去掉了）
    let name = r.skip(12).ok().and_then(|()| handler_name(r.rest()));
    let chapter_refs = chapter_refs(trak)?;

    let stbl = find(mdia, b"minf")?.map(|minf| find(minf, b"stbl")).transpose()?.flatten();
    let Some(stbl) = stbl else {
        return Ok(Track { id, enabled, chapter_refs, timescale, media: TrackMedia::Other, shift: 0, samples: Vec::new() });
    };
    let media = match &handler.0 {
        b"vide" | b"soun" => {
            let stsd = find(stbl, b"stsd")?.ok_or_else(|| MediaError::invalid("stbl 缺少 stsd"))?;
            let mut r = Reader::new(stsd);
            r.full_box()?;
            r.u32()?;
            // 只看第一个样本描述（中途换描述的文件很少）
            let first = children(r.rest()).next().transpose()?;
            match (first, &handler.0) {
                (Some((kind, body)), b"vide") => {
                    let mut v = video_entry(kind, body)?;
                    v.rotation = rotation;
                    TrackMedia::Video(v)
                }
                (Some((kind, body)), _) => TrackMedia::Audio(AudioTrackInfo { language: language.clone(), name: name.clone(), ..audio_entry(kind, body)? }),
                (None, _) => TrackMedia::Other,
            }
        }
        b"text" | b"sbtl" | b"subt" => {
            let stsd = find(stbl, b"stsd")?.ok_or_else(|| MediaError::invalid("stbl 缺少 stsd"))?;
            let mut r = Reader::new(stsd);
            r.full_box()?;
            r.u32()?;
            match children(r.rest()).next().transpose()? {
                // 读出来先换成纯文字（见 `tx3g_text`），按 SRT 的写法交出去；老的 `text` 样本也是两字节长度加文字（章节轨常用它）
                Some((kind, _)) if matches!(&kind.0, b"tx3g" | b"text") => {
                    TrackMedia::Subtitle(SubtitleTrack { language: language.clone(), name: name.clone(), ..SubtitleTrack::new(SubtitleFormat::Srt) })
                }
                Some((kind, body)) if kind.0 == *b"wvtt" => {
                    let config = find(body.get(8..).unwrap_or_default(), b"vttC")?.unwrap_or_default();
                    TrackMedia::Subtitle(SubtitleTrack { language: language.clone(), name: name.clone(), config: config.into(), ..SubtitleTrack::new(SubtitleFormat::WebVtt) })
                }
                _ => TrackMedia::Other,
            }
        }
        _ => TrackMedia::Other,
    };
    let samples = if matches!(media, TrackMedia::Other) { Vec::new() } else { expand_stbl(stbl)? };
    let shift = match find(trak, b"edts")?.map(|edts| find(edts, b"elst")).transpose()?.flatten() {
        Some(elst) => edit_shift(elst, movie_timescale, timescale)?,
        None => 0,
    };
    Ok(Track { id, enabled, chapter_refs, timescale, media, shift, samples })
}

/// 处理器里的名字：C 字符串（老的 QuickTime 文件是前面一个字节长度的写法）。工具自己写的通用名字（`SoundHandler`、
/// `Core Media Audio` 这些）不算名字
fn handler_name(raw: &[u8]) -> Option<String> {
    let raw = match raw.first() {
        Some(&n) if usize::from(n) + 1 == raw.len() && n > 0 => &raw[1..],
        _ => raw,
    };
    let end = raw.iter().position(|&b| b == 0).unwrap_or(raw.len());
    let name = String::from_utf8_lossy(&raw[..end]).trim().to_string();
    let lower = name.to_ascii_lowercase();
    let generic = ["handler", "core media", "media handler", "mainconcept", "gpac", "l-smash", "bento4", "isomedia", "apple "];
    (!name.is_empty() && !generic.iter().any(|g| lower.contains(g))).then_some(name)
}

/// `tref` 里 `chap` 引用的轨道编号
fn chapter_refs(trak: &[u8]) -> Result<Vec<u32>, MediaError> {
    let Some(tref) = find(trak, b"tref")? else { return Ok(Vec::new()) };
    let Some(chap) = find(tref, b"chap")? else { return Ok(Vec::new()) };
    Ok(chap.as_chunks::<4>().0.iter().map(|b| u32::from_be_bytes(*b)).collect())
}

/// Nero 的章节表（`udta` 里的 `chpl`）：版本、标志，版本 1 多四个字节，然后章数和每章的开始（100 纳秒为单位）、名字
pub(super) fn chpl(body: &[u8]) -> Result<Vec<Chapter>, MediaError> {
    let mut r = Reader::new(body);
    let (version, _) = r.full_box()?;
    if version > 0 {
        r.skip(4)?;
    }
    let count = r.u8()?;
    let mut out = Vec::with_capacity(usize::from(count));
    for _ in 0..count {
        let start = r.u64()?;
        let len = usize::from(r.u8()?);
        let title = String::from_utf8_lossy(r.bytes(len)?).trim().to_string();
        out.push(Chapter { start: Duration::from_nanos(start.saturating_mul(100)), title });
    }
    Ok(out)
}

/// 媒体头里的语言：三个 5 位的字母（加 0x60），`und` 当没写
fn language_code(packed: u16) -> Option<String> {
    let code: String = [10u16, 5, 0].iter().map(|shift| char::from(((packed >> shift) & 0x1f) as u8 + 0x60)).collect();
    (code.chars().all(|c| c.is_ascii_lowercase()) && code != "und").then_some(code)
}

/// `tx3g` 样本里的文字：两字节长度，后面是 UTF-8（或者带字节序标记的 UTF-16）；样式盒子不管。空的（两句之间的空档）返回 `None`
pub(super) fn tx3g_text(sample: &[u8]) -> Option<String> {
    let len = usize::from(u16::from_be_bytes([*sample.first()?, *sample.get(1)?]));
    let text = sample.get(2..2 + len)?;
    let text = if let Some(utf16) = text.strip_prefix(&[0xfe, 0xff]) {
        String::from_utf16_lossy(&utf16.as_chunks::<2>().0.iter().map(|b| u16::from_be_bytes(*b)).collect::<Vec<_>>())
    } else {
        String::from_utf8_lossy(text).into_owned()
    };
    let text = text.replace("\r\n", "\n");
    (!text.trim().is_empty()).then_some(text)
}

/// 轨道头：编号、启用、旋转（从变换矩阵的前两项算出 0、90、180、270）
fn parse_tkhd(tkhd: &[u8]) -> Result<(u32, bool, u16), MediaError> {
    let mut r = Reader::new(tkhd);
    let (version, flags) = r.full_box()?;
    r.u32_or_u64(version)?;
    r.u32_or_u64(version)?;
    let id = r.u32()?;
    r.skip(4)?;
    r.u32_or_u64(version)?;
    r.skip(8 + 2 + 2 + 2 + 2)?;
    // 矩阵 [a b u; c d v; x y w]，a、b、c、d 是 16.16 定点数
    let a = r.i32()? as f64;
    let b = r.i32()? as f64;
    let rotation = if a == 0.0 && b == 0.0 { 0 } else { ((b.atan2(a).to_degrees().round() as i32).rem_euclid(360) + 45) / 90 * 90 % 360 };
    Ok((id, flags & 1 != 0 || flags == 0, rotation as u16))
}

/// 编辑表换成显示时间的偏移：开头的空编辑是延迟，第一个正常编辑的媒体时间是要裁掉的开头。
/// 别的编辑（中间跳一段、变速）很少见，不按它们剪
fn edit_shift(elst: &[u8], movie_timescale: u32, timescale: u32) -> Result<i64, MediaError> {
    let mut r = Reader::new(elst);
    let (version, _) = r.full_box()?;
    let n = r.u32()?;
    let mut delay = 0i64;
    for _ in 0..n {
        let (segment, media_time) = if version == 1 {
            (r.u64()?, r.i64()?)
        } else {
            (u64::from(r.u32()?), i64::from(r.i32()?))
        };
        r.skip(4)?;
        if media_time == -1 {
            // 空编辑：按影片的时间单位算的延迟，换成轨道的
            if movie_timescale > 0 {
                let d = i128::from(segment) * i128::from(timescale) / i128::from(movie_timescale);
                delay = delay.saturating_add(d.clamp(0, i128::from(i64::MAX)) as i64);
            }
            continue;
        }
        return Ok(delay.saturating_sub(media_time));
    }
    Ok(delay)
}
