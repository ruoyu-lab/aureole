//! MPEG 层三、ADTS 帧头。只读固定字段，不分配包的数据。

use crate::{AudioTrackInfo, Codec};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Format {
    pub rate: u32,
    pub channels: u16,
    pub samples: u32,
    /// MP3 不需要解码配置；ADTS 转成和 MP4 一样的 AudioSpecificConfig。
    pub asc: Option<[u8; 2]>,
}

impl Format {
    pub fn track(self) -> AudioTrackInfo {
        match self.asc {
            Some(config) => AudioTrackInfo::new(Codec::Aac, config.into(), self.rate, self.channels),
            None => AudioTrackInfo::new(Codec::Mp3, [].into(), self.rate, self.channels),
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) struct Header {
    pub format: Format,
    pub bytes: usize,
    pub skip: usize,
}

pub(super) fn parse(b: &[u8]) -> Option<Header> {
    if b.len() < 4 || b[0] != 0xff || b[1] & 0xe0 != 0xe0 {
        return None;
    }
    match b[1] & 6 {
        2 => layer_three(b),
        0 if b[1] & 0xf0 == 0xf0 && b.len() >= 7 => adts(b),
        _ => None,
    }
}

fn layer_three(b: &[u8]) -> Option<Header> {
    const V1: [u32; 15] = [0, 32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320];
    const V2: [u32; 15] = [0, 8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160];
    let shift = match (b[1] >> 3) & 3 {
        3 => 0, // MPEG-1
        2 => 1, // MPEG-2
        0 => 2, // MPEG-2.5
        _ => return None,
    };
    let kbps = *(if shift == 0 { &V1 } else { &V2 }).get(usize::from(b[2] >> 4))?;
    if kbps == 0 || b[3] & 3 == 2 {
        return None;
    }
    let rate = [44100u32, 48000, 32000].get(usize::from((b[2] >> 2) & 3))? >> shift;
    let channels = if b[3] >> 6 == 3 { 1 } else { 2 };
    let samples = if shift == 0 { 1152 } else { 576 };
    let bytes = (samples / 8 * kbps * 1000 / rate + u32::from((b[2] >> 1) & 1)) as usize;
    Some(Header { format: Format { rate, channels, samples, asc: None }, bytes, skip: 0 })
}

fn adts(b: &[u8]) -> Option<Header> {
    let index = (b[2] >> 2) & 15;
    let rate = *crate::bitstream::AAC_RATES.get(usize::from(index))?;
    let object = (b[2] >> 6) + 1;
    let layout = (b[2] & 1) << 2 | b[3] >> 6;
    let skip = if b[1] & 1 == 0 { 9 } else { 7 };
    let bytes = (usize::from(b[3] & 3) << 11) | (usize::from(b[4]) << 3) | usize::from(b[5] >> 5);
    // 一个包对应一个 raw_data_block。声道布局写在 PCE 里的流不能靠 ADTS 头确定配置。
    if layout == 0 || b[6] & 3 != 0 || bytes <= skip {
        return None;
    }
    let channels = if layout == 7 { 8 } else { u16::from(layout) };
    let asc = Some(crate::bitstream::aac_config(object, index, layout));
    Some(Header { format: Format { rate, channels, samples: 1024, asc }, bytes, skip })
}

/// Xing / Info 是元数据帧。LAME 扩展中的编码延迟、尾部填充各占 12 位。
#[derive(Default)]
pub(super) struct Xing {
    pub count: Option<u32>,
    pub delay: u32,
    pub padding: u32,
}

pub(super) fn xing(frame: &[u8], format: Format) -> Option<Xing> {
    let side = match (format.samples == 1152, format.channels == 1) {
        (true, false) => 32,
        (false, true) => 9,
        _ => 17,
    };
    let b = frame.get(4 + side..)?;
    if !matches!(b.get(..4)?, b"Xing" | b"Info") {
        return None;
    }
    let flags = u32::from_be_bytes(b.get(4..8)?.try_into().ok()?);
    let mut tag = Xing::default();
    let mut offset = 8;
    for (flag, size) in [(1, 4), (2, 4), (4, 100), (8, 4)] {
        if flags & flag != 0 {
            if flag == 1 {
                tag.count = Some(u32::from_be_bytes(b.get(offset..offset + 4)?.try_into().ok()?)).filter(|n| *n > 0);
            }
            offset += size;
        }
    }
    if let Some(ext) = b.get(offset..offset + 24)
        && matches!(&ext[..4], b"LAME" | b"Lavc" | b"Lavf")
    {
        tag.delay = (u32::from(ext[21]) << 4) | u32::from(ext[22] >> 4);
        tag.padding = (u32::from(ext[22] & 15) << 8) | u32::from(ext[23]);
    }
    Some(tag)
}
