//! 每轨各自保留样式表和位图状态，跳转时只清空有时间依赖的解码状态。
use super::*;
use crate::{Packet, packet::SubtitleFraming};

pub(crate) enum Decoder {
    Markup(markup::Sheet),
    Ass(ass::Script),
    Pgs(bitmap::Pgs),
    Dvd(bitmap::Dvd),
}

impl Decoder {
    pub(crate) fn new(track: &SubtitleTrack) -> Self {
        let header = String::from_utf8_lossy(&track.config);
        match track.format {
            SubtitleFormat::Ass => Self::Ass(ass::Script::new(&header)),
            SubtitleFormat::WebVtt | SubtitleFormat::Srt => Self::Markup(markup::Sheet::new(&header)),
            SubtitleFormat::Pgs => Self::Pgs(bitmap::Pgs::default()),
            SubtitleFormat::Dvd => Self::Dvd(bitmap::Dvd::new(&header)),
        }
    }

    pub(crate) fn reset(&mut self) {
        if let Self::Pgs(pgs) = self {
            *pgs = Default::default();
        }
    }

    pub(crate) fn decode(&mut self, packet: &Packet, framing: SubtitleFraming, mut emit: impl FnMut(SubtitleCue)) {
        let start = packet.pts;
        let end = start + packet.duration;
        let bytes = packet.data.as_ref();
        let result = match self {
            Self::Pgs(pgs) => {
                let mut cues = Vec::new();
                if pgs.packet(bytes, start, packet.duration, &mut cues).is_none() {
                    self.reset();
                }
                for cue in cues {
                    emit(cue);
                }
                return;
            }
            Self::Dvd(dvd) => dvd.packet(bytes, start, packet.duration),
            Self::Ass(script) => script.embedded(start, end, &String::from_utf8_lossy(bytes)),
            Self::Markup(sheet) => {
                if framing == SubtitleFraming::Mp4Vtt {
                    for (kind, data) in boxes(bytes) {
                        if kind != b"vttc" {
                            continue;
                        }
                        let (mut settings, mut body) = ("", "");
                        for (tag, value) in boxes(data) {
                            let Ok(s) = std::str::from_utf8(value) else { continue };
                            match tag {
                                b"payl" => body = s,
                                b"sttg" => settings = s,
                                _ => {}
                            }
                        }
                        if let Some(cue) = sheet.cue(start, end, settings, body) {
                            emit(cue);
                        }
                    }
                    return;
                }
                let text = String::from_utf8_lossy(bytes);
                let (settings, body) = match framing {
                    SubtitleFraming::MatroskaVtt => text.split_once('\n').unwrap_or(("", &text)),
                    SubtitleFraming::WebmVtt => text.split_once('\n').and_then(|(_, rest)| rest.split_once('\n')).unwrap_or(("", &text)),
                    _ => ("", text.as_ref()),
                };
                if framing == SubtitleFraming::MatroskaVtt {
                    // Matroska 行内时间相对该包，文件和 MP4 中则是绝对时间。
                    let mut cue = sheet.cue(MediaTime::ZERO, packet.duration, settings, body);
                    if let Some(c) = &mut cue {
                        (c.start, c.end) = (start, end);
                    }
                    cue
                } else {
                    sheet.cue(start, end, settings, body)
                }
            }
        };
        if let Some(cue) = result {
            emit(cue);
        }
    }
}

fn boxes(mut bytes: &[u8]) -> impl Iterator<Item = (&[u8], &[u8])> {
    std::iter::from_fn(move || {
        let size = u32::from_be_bytes(bytes.get(..4)?.try_into().ok()?) as usize;
        let (block, next) = bytes.split_at_checked(size)?;
        bytes = next;
        Some((block.get(4..8)?, block.get(8..)?))
    })
}
