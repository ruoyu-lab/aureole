//! 字幕文件与内嵌包共用解析器。时间索引和显示引擎只处理规范化后的字幕。
mod ass;
mod bitmap;
mod decoder;
mod index;
mod layout;
mod markup;
mod model;

pub use bitmap::{SubtitlePixels, parse_vobsub};
pub(crate) use decoder::Decoder;
pub use index::SubtitleIndex;
pub use layout::{SubtitleLayer, SubtitleLayout};
pub use model::*;

use crate::{MediaError, MediaTime};
use std::path::Path;

/// 一条已经解析并建立索引的字幕轨。可以在后台线程创建后传给播放器。
#[derive(Clone, Debug)]
pub struct SubtitleDocument {
    /// 轨道信息。
    pub track: SubtitleTrack,
    /// 可直接按媒体时间查询。
    pub index: SubtitleIndex,
}

impl SubtitleDocument {
    /// 给自定义字幕建立索引。
    pub fn new(format: SubtitleFormat, cues: Vec<SubtitleCue>) -> Self {
        Self { track: SubtitleTrack { external: true, ..SubtitleTrack::new(format) }, index: SubtitleIndex::new(cues) }
    }
}

/// 读取一个字幕文件或同名的 DVD 字幕文件对。同步操作，可在工作线程使用。
pub fn read_subtitles(path: impl AsRef<Path>) -> Result<Vec<SubtitleDocument>, MediaError> {
    let path = path.as_ref();
    let ext = path.extension().and_then(|s| s.to_str()).unwrap_or("").to_ascii_lowercase();
    if matches!(ext.as_str(), "idx" | "sub") {
        let partner = |want: &str| {
            if ext == want {
                return path.to_owned();
            }
            let file = path.with_extension(want);
            if file.exists() { file } else { path.with_extension(want.to_ascii_uppercase()) }
        };
        return parse_vobsub(&std::fs::read_to_string(partner("idx"))?, &std::fs::read(partner("sub"))?);
    }
    let mut doc = parse_subtitles(std::fs::read(path)?)?;
    doc.track.name = path.file_stem().map(|s| s.to_string_lossy().into_owned());
    Ok(vec![doc])
}

/// 解析 SRT、WebVTT、ASS / SSA 文本或蓝光 SUP 二进制文件。DVD 的一对文件用 [`parse_vobsub`]。
pub fn parse_subtitles(bytes: impl AsRef<[u8]>) -> Result<SubtitleDocument, MediaError> {
    let bytes = bytes.as_ref();
    if bytes.starts_with(b"PG") {
        return bitmap::sup(bytes);
    }
    let text = decode_text(bytes)?;
    let text = text.trim_start_matches('\u{feff}').replace("\r\n", "\n").replace('\r', "\n");
    let (format, cues) = if text.trim_start().starts_with("WEBVTT") {
        (SubtitleFormat::WebVtt, markup::parse(&text, true))
    } else if text.lines().any(|line| line.trim().eq_ignore_ascii_case("[events]") || line.trim_start().starts_with("Dialogue:")) {
        (SubtitleFormat::Ass, ass::Script::new(&text).parse(&text))
    } else {
        (SubtitleFormat::Srt, markup::parse(&text, false))
    };
    if cues.is_empty() {
        return Err(MediaError::invalid("字幕文件没有有效的显示区间"));
    }
    Ok(SubtitleDocument::new(format, cues))
}

/// UTF-8 直接借用，带字节序标记的 UTF-16 在建立索引前转码一次。
fn decode_text(bytes: &[u8]) -> Result<std::borrow::Cow<'_, str>, MediaError> {
    use std::borrow::Cow;
    let invalid = || MediaError::invalid("字幕需要 UTF-8 或带字节序标记的 UTF-16");
    let read = match bytes {
        [0xff, 0xfe, ..] => u16::from_le_bytes,
        [0xfe, 0xff, ..] => u16::from_be_bytes,
        _ => return std::str::from_utf8(bytes).map(Cow::Borrowed).map_err(|_| invalid()),
    };
    let (pairs, tail) = bytes[2..].as_chunks::<2>();
    if !tail.is_empty() {
        return Err(invalid());
    }
    char::decode_utf16(pairs.iter().copied().map(read)).collect::<Result<String, _>>().map(Cow::Owned).map_err(|_| invalid())
}

/// 读取字幕时间的小时、分钟、秒及小数部分，避免在不可信文件上做溢出的整数运算。
fn time(s: &str) -> Option<MediaTime> {
    let (clock, fraction) = s.trim().split_once(['.', ',']).unwrap_or((s.trim(), "0"));
    let mut fields = clock.rsplit(':');
    let sec = fields.next()?.parse::<u64>().ok()?;
    let min = fields.next()?.parse::<u64>().ok()?;
    let hour = fields.next().unwrap_or("0").parse::<u64>().ok()?;
    if fields.next().is_some() || min >= 60 || sec >= 60 || fraction.is_empty() || !fraction.bytes().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let digits = fraction.get(..fraction.len().min(9))?;
    let ns = digits.parse::<u64>().ok()? * 10u64.pow(9 - digits.len() as u32);
    let t = hour.checked_mul(3600)?.checked_add(min * 60 + sec)?.checked_mul(1_000_000_000)?.checked_add(ns)?;
    Some(MediaTime::from_nanos(t.try_into().ok()?))
}

fn number(s: &str) -> Option<f32> {
    s.trim().parse::<f32>().ok().filter(|v| v.is_finite() && v.abs() <= 1e7)
}

fn interval(start: &str, end: &str) -> Option<(MediaTime, MediaTime)> {
    let (a, b) = (time(start)?, time(end)?);
    (b > a).then_some((a, b))
}
