//! Tracks 里的每条轨道：编号、种类、编码（CodecID 换成 [`Codec`]，CodecPrivate 换成解码器要的配置）、画面大小和颜色、声音的采样率和声道。

use std::sync::Arc;

use super::ebml::{children, float, string, uint};
use crate::info::{AudioTrackInfo, Codec, ColorInfo, FourCc, PcmFormat, VideoTrackInfo};
use crate::subtitle::{SubtitleFormat, SubtitleTrack};

/// 轨道的种类（TrackType）
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    Video,
    Audio,
    Subtitle,
    Other,
}

/// 一条轨道
#[derive(Clone, Debug)]
pub(crate) struct Track {
    pub(crate) number: u64,
    pub(crate) kind: Kind,
    pub(crate) codec_id: String,
    pub(crate) private: Arc<[u8]>,
    pub(crate) enabled: bool,
    pub(crate) default: bool,
    /// 每帧的时长（纳秒）；0 是没写
    pub(crate) default_duration: u64,
    pub(crate) language: Option<String>,
    pub(crate) name: Option<String>,
    // 画面
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) display: Option<(u32, u32)>,
    pub(crate) color: ColorInfo,
    range_known: bool,
    channel_bits: u8,
    // 声音
    pub(crate) sample_rate: f64,
    pub(crate) channels: u16,
    pub(crate) bit_depth: u16,
    /// 内容被压缩、加密过（ContentEncodings）：不支持
    pub(crate) encoded: bool,
}

/// 解析 Tracks 的内容
pub(crate) fn parse(tracks: &[u8]) -> Vec<Track> {
    children(tracks).filter(|(id, _)| *id == 0xAE).map(|(_, entry)| parse_entry(entry)).collect()
}

fn parse_entry(entry: &[u8]) -> Track {
    let mut t = Track {
        number: 0,
        kind: Kind::Other,
        codec_id: String::new(),
        private: Arc::from(&[][..]),
        enabled: true,
        default: true,
        default_duration: 0,
        language: None,
        name: None,
        width: 0,
        height: 0,
        display: None,
        color: ColorInfo::default(),
        range_known: false,
        channel_bits: 0,
        sample_rate: 8000.0,
        channels: 1,
        bit_depth: 0,
        encoded: false,
    };
    let mut display = (0, 0);
    for (id, body) in children(entry) {
        match id {
            0xD7 => t.number = uint(body),
            0x83 => {
                t.kind = match uint(body) {
                    1 => Kind::Video,
                    2 => Kind::Audio,
                    0x11 => Kind::Subtitle,
                    _ => Kind::Other,
                }
            }
            0x86 => t.codec_id = string(body),
            0x63A2 => t.private = body.into(),
            0xB9 => t.enabled = uint(body) != 0,
            0x88 => t.default = uint(body) != 0,
            0x23E383 => t.default_duration = uint(body),
            0x22B59C => t.language = Some(string(body)),
            0x536E => t.name = Some(string(body)),
            0x6D80 => t.encoded = true,
            0xE0 => {
                for (id, v) in children(body) {
                    match id {
                        0xB0 => t.width = uint(v) as u32,
                        0xBA => t.height = uint(v) as u32,
                        0x54B0 => display.0 = uint(v) as u32,
                        0x54BA => display.1 = uint(v) as u32,
                        0x55B0 => (t.color, t.range_known, t.channel_bits) = colour(v),
                        _ => {}
                    }
                }
            }
            0xE1 => {
                for (id, v) in children(body) {
                    match id {
                        0xB5 => t.sample_rate = float(v),
                        // HE-AAC 这种：输出的采样率
                        0x78B5 => t.sample_rate = float(v),
                        0x9F => t.channels = uint(v) as u16,
                        0x6264 => t.bit_depth = uint(v) as u16,
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }
    if display.0 > 0 && display.1 > 0 {
        t.display = Some(display);
    }
    t
}

/// Colour：颜色的编号（ISO/IEC 23091-2）和范围（1 有限，2 全范围）
fn colour(b: &[u8]) -> (ColorInfo, bool, u8) {
    let mut bits = 0;
    let mut hdr = crate::HdrMetadata::default();
    let (mut matrix, mut transfer, mut primaries, mut range) = (2, 2, 2, 0);
    for (id, v) in children(b) {
        match id {
            0x55B1 => matrix = uint(v) as u16,
            0x55B2 => bits = u8::try_from(uint(v)).unwrap_or_default(),
            0x55B9 => range = uint(v),
            0x55BA => transfer = uint(v) as u16,
            0x55BB => primaries = uint(v) as u16,
            0x55BC => hdr.max_cll = crate::HdrMetadata::light(uint(v)),
            0x55BD => hdr.max_fall = crate::HdrMetadata::light(uint(v)),
            0x55D0 => hdr.mastering = mastering(v),
            _ => {}
        }
    }
    (ColorInfo { hdr, ..ColorInfo::from_codes(primaries, transfer, matrix, range == 2) }, matches!(range, 1 | 2), bits)
}

fn mastering(b: &[u8]) -> Option<crate::MasteringDisplay> {
    let mut display = crate::MasteringDisplay::default();
    for (id, v) in children(b) {
        if !(0x55D1..=0x55DA).contains(&id) { continue; }
        if !matches!(v.len(), 4 | 8) { return None; }
        let value = float(v);
        if !value.is_finite() || value < 0.0 { return None; }
        match id {
            0x55D9 => display.max_luminance = (value * 10_000.0).round() as u32,
            0x55DA => display.min_luminance = (value * 10_000.0).round() as u32,
            _ => {
                let i = (id - 0x55D1) as usize;
                let xy = if i < 6 { &mut display.primaries[i / 2] } else { &mut display.white_point };
                xy[i % 2] = (value * 50_000.0).round() as u16;
            }
        }
    }
    display.validated()
}

impl Track {
    /// 画面轨道的描述；编码不认识时是 `None`
    pub(crate) fn video_info(&self) -> Option<VideoTrackInfo> {
        let (codec, config, nal_length_size) = match self.codec_id.as_str() {
            "V_MPEG4/ISO/AVC" => (Codec::H264, self.private.clone(), self.private.get(4).map_or(4, |b| (b & 3) + 1)),
            "V_MPEGH/ISO/HEVC" => (Codec::Hevc, self.private.clone(), self.private.get(21).map_or(4, |b| (b & 3) + 1)),
            "V_AV1" => (Codec::Av1, self.private.clone(), 4),
            // VP9 的 CodecPrivate 是可选的、也不是 vpcC：按颜色现做一个（系统的解码器要）
            "V_VP9" => (Codec::Vp9, vpcc(&self.color, self.channel_bits).into(), 4),
            other => (Codec::Other(four_cc(other)), self.private.clone(), 4),
        };
        let frame_rate = (self.default_duration > 0).then(|| 1e9 / self.default_duration as f64);
        // 显示大小和像素大小不一样：像素不是正方形
        let pixel_aspect = match self.display {
            Some((dw, dh)) if self.width > 0 && self.height > 0 => reduce(u64::from(dw) * u64::from(self.height), u64::from(dh) * u64::from(self.width)),
            _ => [1, 1],
        };
        let mut color = self.color;
        if codec != Codec::Vp9 {
            crate::bitstream::video::supplement(&mut color, codec, &config, self.range_known);
        }
        Some(VideoTrackInfo { codec, config, width: self.width, height: self.height, pixel_aspect, rotation: 0, frame_rate, color, nal_length_size })
    }

    /// 文字和位图字幕共用轨道描述，保留样式表或调色板。
    pub(crate) fn subtitle_info(&self) -> Option<SubtitleTrack> {
        let format = match self.codec_id.as_str() {
            "S_TEXT/UTF8" | "S_TEXT/ASCII" => SubtitleFormat::Srt,
            "S_TEXT/WEBVTT" | "D_WEBVTT/SUBTITLES" | "D_WEBVTT/CAPTIONS" => SubtitleFormat::WebVtt,
            "S_HDMV/PGS" => SubtitleFormat::Pgs,
            "S_VOBSUB" => SubtitleFormat::Dvd,
            "S_TEXT/ASS" | "S_TEXT/SSA" | "S_ASS" | "S_SSA" => SubtitleFormat::Ass,
            _ => return None,
        };
        Some(SubtitleTrack { format, language: self.language.clone(), name: self.name.clone(), config: self.private.clone(), external: false })
    }

    /// 声音轨道的描述
    pub(crate) fn audio_info(&self) -> Option<AudioTrackInfo> {
        let sample_rate = self.sample_rate.round() as u32;
        let channels = self.channels.max(1);
        let bits = if self.bit_depth > 0 { self.bit_depth } else { 16 };
        let (codec, config, pcm) = match self.codec_id.as_str() {
            "A_AAC" => (Codec::Aac, self.private.clone(), None),
            // 老写法：没有 CodecPrivate，按档次、采样率、声道现做 AudioSpecificConfig
            id if id.starts_with("A_AAC/") => {
                let object = if id.contains("/SBR") { 5 } else if id.ends_with("/MAIN") { 1 } else { 2 };
                (Codec::Aac, Arc::from(&asc(object, sample_rate, channels)[..]), None)
            }
            "A_OPUS" => (Codec::Opus, self.private.clone(), None),
            "A_FLAC" => (Codec::Flac, self.private.clone(), None),
            "A_ALAC" => (Codec::Alac, self.private.clone(), None),
            "A_MPEG/L3" => (Codec::Mp3, self.private.clone(), None),
            "A_PCM/INT/LIT" => (Codec::Pcm, self.private.clone(), Some(PcmFormat { bits, float: false, little_endian: true })),
            "A_PCM/INT/BIG" => (Codec::Pcm, self.private.clone(), Some(PcmFormat { bits, float: false, little_endian: false })),
            "A_PCM/FLOAT/IEEE" => (Codec::Pcm, self.private.clone(), Some(PcmFormat { bits: if self.bit_depth == 64 { 64 } else { 32 }, float: true, little_endian: true })),
            other => (Codec::Other(four_cc(other)), self.private.clone(), None),
        };
        // 8 位整数 PCM 在 Matroska 里是无符号的，和框架的 PCM 解码约定一样
        let (language, name) = (self.language.clone().filter(|l| !l.is_empty() && l != "und"), self.name.clone().filter(|n| !n.is_empty()));
        Some(AudioTrackInfo { codec, config, sample_rate, channels, pcm, language, name })
    }
}

/// 编码名的前四个有意义的字符当类型码（报"不支持"时看得出是什么）
fn four_cc(codec_id: &str) -> FourCc {
    let tail = codec_id.split('_').nth(1).unwrap_or(codec_id).replace('/', "");
    let b = tail.as_bytes();
    FourCc(std::array::from_fn(|i| *b.get(i).unwrap_or(&b' ')))
}

/// 约分
fn reduce(a: u64, b: u64) -> [u32; 2] {
    let g = gcd(a, b).max(1);
    [(a / g).min(u64::from(u32::MAX)) as u32, (b / g).min(u64::from(u32::MAX)) as u32]
}

fn gcd(a: u64, b: u64) -> u64 {
    if b == 0 { a } else { gcd(b, a % b) }
}

/// AAC 的 AudioSpecificConfig：对象类型 5 位、采样率编号 4 位、声道 4 位
fn asc(object: u8, rate: u32, channels: u16) -> [u8; 2] {
    // HE-AAC 的配置按核心的采样率（一半）写
    let core = if object == 5 { rate / 2 } else { rate };
    let index = crate::bitstream::AAC_RATES.iter().position(|r| *r == core).unwrap_or(4) as u8;
    crate::bitstream::aac_config(object.min(31), index, channels.min(15) as u8)
}

/// VP9 的 vpcC（完整盒子的内容）：4:2:0，位深和颜色按轨道的
fn vpcc(color: &ColorInfo, bits: u8) -> Vec<u8> {
    use crate::info::{ColorPrimaries, MatrixCoefficients, TransferFunction};
    let (primaries, transfer, matrix): (u8, u8, u8) = (
        match color.primaries {
            ColorPrimaries::Bt601 => 6,
            ColorPrimaries::Bt2020 => 9,
            ColorPrimaries::DisplayP3 => 12,
            _ => 1,
        },
        match color.transfer {
            TransferFunction::Pq => 16,
            TransferFunction::Hlg => 18,
            TransferFunction::Srgb => 13,
            _ => 1,
        },
        match color.matrix {
            MatrixCoefficients::Bt601 => 6,
            MatrixCoefficients::Bt2020 => 9,
            MatrixCoefficients::Identity => 0,
            _ => 1,
        },
    );
    let depth = match bits {
        8 | 10 | 12 => bits,
        _ if color.is_hdr() => 10,
        _ => 8,
    };
    let profile = if depth > 8 { 2 } else { 0 };
    let depth_chroma_range = depth << 4 | 1 << 1 | u8::from(color.full_range);
    vec![1, 0, 0, 0, profile, 10, depth_chroma_range, primaries, transfer, matrix, 0, 0]
}
