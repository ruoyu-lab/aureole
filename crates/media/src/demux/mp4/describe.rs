//! 样本描述（`stsd`）：编码是什么、解码器要的配置、画面的颜色和像素比、声音的采样率和声道

use std::sync::Arc;

use super::reader::{Reader, children, find};
use crate::error::MediaError;
use crate::info::{AudioTrackInfo, Codec, ColorInfo, FourCc, PcmFormat, VideoTrackInfo};

/// 画面样本描述里的东西（宽高之外，轨道头里的旋转、帧率由轨道补）
pub(super) fn video_entry(kind: FourCc, body: &[u8]) -> Result<VideoTrackInfo, MediaError> {
    let mut r = Reader::new(body);
    // 样本描述的公共部分 8 字节 + 画面描述：预留 16，宽、高，分辨率、预留、帧数、编码器名 32、深度、预留
    r.skip(8 + 16)?;
    let width = u32::from(r.u16()?);
    let height = u32::from(r.u16()?);
    r.skip(4 + 4 + 4 + 2 + 32 + 2 + 2)?;
    let boxes = r.rest();

    let (codec, config_box): (Codec, Option<&[u8; 4]>) = match &kind.0 {
        b"avc1" | b"avc3" => (Codec::H264, Some(b"avcC")),
        b"hvc1" | b"hev1" => (Codec::Hevc, Some(b"hvcC")),
        b"av01" => (Codec::Av1, Some(b"av1C")),
        b"vp09" => (Codec::Vp9, Some(b"vpcC")),
        b"encv" => return Err(MediaError::unsupported(Codec::Other(kind), "加密的画面（版权保护）不支持")),
        _ => (Codec::Other(kind), None),
    };
    let config: Arc<[u8]> = match config_box {
        Some(name) => find(boxes, name)?.ok_or_else(|| MediaError::invalid(format!("{kind} 缺少 {} 配置", FourCc(*name))))?.into(),
        None => Arc::from(&[][..]),
    };
    let nal_length_size = match codec {
        // avcC：第 5 个字节的低两位是"长度字段字节数 − 1"
        Codec::H264 => config.get(4).map_or(4, |b| (b & 3) + 1),
        // hvcC：第 22 个字节的低两位
        Codec::Hevc => config.get(21).map_or(4, |b| (b & 3) + 1),
        _ => 0,
    };
    let mut color = ColorInfo::default();
    let mut hdr = crate::HdrMetadata::default();
    let mut range_known = false;
    let mut pixel_aspect = [1, 1];
    for child in children(boxes) {
        let (k, b) = child?;
        match &k.0 {
            b"colr" => {
                if let Some(c) = colr(b)? {
                    color = c;
                    range_known = b.starts_with(b"nclx") && b.len() >= 11;
                }
            }
            b"mdcv" => hdr.mastering = crate::MasteringDisplay::parse(b),
            b"clli" => hdr.read_light(b),
            b"pasp" => {
                let mut r = Reader::new(b);
                let (h, v) = (r.u32()?, r.u32()?);
                if h > 0 && v > 0 {
                    pixel_aspect = [h, v];
                }
            }
            _ => {}
        }
    }
    color.hdr = hdr;
    crate::bitstream::video::supplement(&mut color, codec, &config, range_known);
    Ok(VideoTrackInfo { codec, config, width, height, pixel_aspect, rotation: 0, frame_rate: None, color, nal_length_size })
}

/// `colr` 盒子：`nclx`（ISO）、`nclc`（QuickTime，没有范围标志）；ICC 配置文件的不读
fn colr(body: &[u8]) -> Result<Option<ColorInfo>, MediaError> {
    let mut r = Reader::new(body);
    let kind = r.fourcc()?;
    if !matches!(&kind.0, b"nclx" | b"nclc") {
        return Ok(None);
    }
    let (p, t, m) = (r.u16()?, r.u16()?, r.u16()?);
    let full_range = kind.0 == *b"nclx" && r.u8().is_ok_and(|b| b & 0x80 != 0);
    Ok(Some(ColorInfo::from_codes(p, t, m, full_range)))
}

/// 声音样本描述
pub(super) fn audio_entry(kind: FourCc, body: &[u8]) -> Result<AudioTrackInfo, MediaError> {
    let mut r = Reader::new(body);
    r.skip(8)?;
    // QuickTime 的声音描述有三个版本：0 和 ISO 的一样；1 后面多 16 字节；2 的采样率、声道数换了地方
    let version = r.u16()?;
    r.skip(6)?;
    let mut channels = r.u16()?;
    let mut bits = r.u16()?;
    r.skip(4)?;
    let mut sample_rate = r.u32()? >> 16;
    let mut lpcm_flags = 0u32;
    match version {
        1 => r.skip(16)?,
        2 => {
            r.skip(4)?;
            sample_rate = r.f64()?.round().clamp(0.0, f64::from(u32::MAX)) as u32;
            channels = r.u32()?.min(u32::from(u16::MAX)) as u16;
            r.skip(4)?;
            bits = r.u32()?.min(u32::from(u16::MAX)) as u16;
            lpcm_flags = r.u32()?;
            r.skip(8)?;
        }
        _ => {}
    }
    let boxes = r.rest();
    let empty: Arc<[u8]> = Arc::from(&[][..]);
    let mut info = AudioTrackInfo::new(Codec::Other(kind), empty.clone(), sample_rate, channels);
    match &kind.0 {
        b"mp4a" => {
            // 有的文件把 esds 包在 QuickTime 的 wave 盒子里
            let esds = match find(boxes, b"esds")? {
                Some(e) => Some(e),
                None => find(boxes, b"wave")?.map(|w| find(w, b"esds")).transpose()?.flatten(),
            };
            let esds = esds.ok_or_else(|| MediaError::invalid("mp4a 缺少 esds"))?;
            let (object_type, specific) = es_descriptor(esds)?;
            match object_type {
                0x40 | 0x66..=0x68 => {
                    info.codec = Codec::Aac;
                    if let Some(asc) = specific {
                        if let Some((rate, ch)) = audio_specific_config(asc) {
                            info.sample_rate = rate;
                            if ch > 0 {
                                info.channels = ch;
                            }
                        }
                        info.config = asc.into();
                    }
                }
                0x69 | 0x6b => info.codec = Codec::Mp3,
                _ => {}
            }
        }
        b".mp3" => info.codec = Codec::Mp3,
        b"Opus" => {
            info.codec = Codec::Opus;
            info.config = find(boxes, b"dOps")?.ok_or_else(|| MediaError::invalid("Opus 缺少 dOps"))?.into();
            // Opus 一律按 48 kHz 解出来
            info.sample_rate = 48000;
        }
        b"fLaC" => {
            info.codec = Codec::Flac;
            let dfla = find(boxes, b"dfLa")?.ok_or_else(|| MediaError::invalid("FLAC 缺少 dfLa"))?;
            info.config = dfla.get(4..).unwrap_or_default().into();
        }
        b"alac" => {
            info.codec = Codec::Alac;
            if let Some(cfg) = find(boxes, b"alac")? {
                info.config = cfg.get(4..).unwrap_or_default().into();
            }
        }
        b"enca" => return Err(MediaError::unsupported(Codec::Other(kind), "加密的声音（版权保护）不支持")),
        code => {
            if let Some(format) = pcm_format(code, bits, lpcm_flags, boxes)? {
                info.codec = Codec::Pcm;
                info.pcm = Some(format);
            }
        }
    }
    Ok(info)
}

/// 不压缩的 PCM：QuickTime 的几种类型码，ISO 的 `ipcm` / `fpcm`
fn pcm_format(code: &[u8; 4], bits: u16, lpcm_flags: u32, boxes: &[u8]) -> Result<Option<PcmFormat>, MediaError> {
    // QuickTime 的 `enda` 盒子说是不是小端（in24、in32、fl32、fl64 默认大端）
    let little_from_enda = || -> Result<bool, MediaError> {
        let wave = find(boxes, b"wave")?;
        let enda = match wave {
            Some(w) => find(w, b"enda")?,
            None => find(boxes, b"enda")?,
        };
        Ok(enda.and_then(|e| e.get(..2)).is_some_and(|b| u16::from_be_bytes([b[0], b[1]]) != 0))
    };
    let format = match code {
        b"sowt" => PcmFormat { bits: bits.max(8), float: false, little_endian: true },
        b"twos" => PcmFormat { bits: bits.max(8), float: false, little_endian: false },
        b"raw " => PcmFormat { bits: 8, float: false, little_endian: false },
        b"in24" => PcmFormat { bits: 24, float: false, little_endian: little_from_enda()? },
        b"in32" => PcmFormat { bits: 32, float: false, little_endian: little_from_enda()? },
        b"fl32" => PcmFormat { bits: 32, float: true, little_endian: little_from_enda()? },
        b"fl64" => PcmFormat { bits: 64, float: true, little_endian: little_from_enda()? },
        // QuickTime 第 2 版：格式标志第 0 位是浮点，第 1 位是大端
        b"lpcm" => PcmFormat { bits, float: lpcm_flags & 1 != 0, little_endian: lpcm_flags & 2 == 0 },
        b"ipcm" | b"fpcm" => {
            let pcmc = find(boxes, b"pcmC")?.ok_or_else(|| MediaError::invalid("PCM 缺少 pcmC"))?;
            let mut r = Reader::new(pcmc);
            r.full_box()?;
            let flags = r.u8()?;
            let size = u16::from(r.u8()?);
            PcmFormat { bits: size, float: code == b"fpcm", little_endian: flags & 1 != 0 }
        }
        _ => return Ok(None),
    };
    let valid = if format.float { matches!(format.bits, 32 | 64) } else { matches!(format.bits, 8 | 16 | 24 | 32) };
    if !valid {
        return Err(MediaError::invalid(format!("PCM 的样本位数 {} 不支持", format.bits)));
    }
    Ok(Some(format))
}

/// `esds`：基本流描述里的对象类型和解码器的专用配置（AAC 的 AudioSpecificConfig）
pub(super) fn es_descriptor(esds: &[u8]) -> Result<(u8, Option<&[u8]>), MediaError> {
    let mut r = Reader::new(esds);
    r.full_box()?;
    let (tag, body) = descriptor(&mut r)?;
    if tag != 0x03 {
        return Err(MediaError::invalid("esds 里不是基本流描述"));
    }
    let mut es = Reader::new(body);
    es.skip(2)?;
    let flags = es.u8()?;
    if flags & 0x80 != 0 {
        es.skip(2)?;
    }
    if flags & 0x40 != 0 {
        let n = es.u8()?;
        es.skip(usize::from(n))?;
    }
    if flags & 0x20 != 0 {
        es.skip(2)?;
    }
    while es.remaining() > 0 {
        let (tag, body) = descriptor(&mut es)?;
        if tag != 0x04 {
            continue;
        }
        let mut dc = Reader::new(body);
        let object_type = dc.u8()?;
        dc.skip(1 + 3 + 4 + 4)?;
        while dc.remaining() > 0 {
            let (tag, body) = descriptor(&mut dc)?;
            if tag == 0x05 {
                return Ok((object_type, Some(body)));
            }
        }
        return Ok((object_type, None));
    }
    Err(MediaError::invalid("esds 里没有解码器配置描述"))
}

/// MPEG-4 的描述：一个字节的标签，长度最多四个字节、每字节高位是"后面还有"
fn descriptor<'a>(r: &mut Reader<'a>) -> Result<(u8, &'a [u8]), MediaError> {
    let tag = r.u8()?;
    let mut len = 0usize;
    for _ in 0..4 {
        let b = r.u8()?;
        len = (len << 7) | usize::from(b & 0x7f);
        if b & 0x80 == 0 {
            break;
        }
    }
    Ok((tag, r.bytes(len)?))
}

/// AAC 的 AudioSpecificConfig 里的采样率和声道数（带 SBR 的 HE-AAC 报加倍后的采样率）
pub(crate) fn audio_specific_config(asc: &[u8]) -> Option<(u32, u16)> {
    let mut bits = BitReader { data: asc, pos: 0 };
    let object_type = |b: &mut BitReader<'_>| -> Option<u32> {
        let t = b.read(5)?;
        if t == 31 { Some(32 + b.read(6)?) } else { Some(t) }
    };
    let rate = |b: &mut BitReader<'_>| -> Option<u32> {
        let i = b.read(4)?;
        if i == 15 { b.read(24) } else { crate::bitstream::AAC_RATES.get(i as usize).copied() }
    };
    let ot = object_type(&mut bits)?;
    let mut sample_rate = rate(&mut bits)?;
    let channels = bits.read(4)? as u16;
    // 显式带 SBR / PS 的：后面跟着扩展的采样率
    if ot == 5 || ot == 29 {
        sample_rate = rate(&mut bits)?;
    }
    Some((sample_rate, channels))
}

struct BitReader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl BitReader<'_> {
    fn read(&mut self, n: u32) -> Option<u32> {
        let mut v = 0u32;
        for _ in 0..n {
            let byte = *self.data.get(self.pos / 8)?;
            let bit = (byte >> (7 - self.pos % 8)) & 1;
            v = (v << 1) | u32::from(bit);
            self.pos += 1;
        }
        Some(v)
    }
}
