//! 文件里有什么：编码、画面和声音轨道的参数、颜色怎么解释

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

/// 四个字节的类型码（MP4 的盒子类型、样本描述的编码名）
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct FourCc(pub [u8; 4]);

impl FourCc {
    /// 由四个字节构造
    pub const fn new(code: &[u8; 4]) -> Self {
        Self(*code)
    }
}

impl fmt::Debug for FourCc {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}

impl fmt::Display for FourCc {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for &b in &self.0 {
            if b.is_ascii_graphic() || b == b' ' {
                write!(f, "{}", b as char)?;
            } else {
                write!(f, "\\x{b:02x}")?;
            }
        }
        Ok(())
    }
}

/// 编码
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Codec {
    /// H.264 / AVC
    H264,
    /// H.265 / HEVC
    Hevc,
    /// AV1
    Av1,
    /// VP9
    Vp9,
    /// AAC（含 HE-AAC）
    Aac,
    /// MP3
    Mp3,
    /// Opus
    Opus,
    /// FLAC
    Flac,
    /// Apple Lossless
    Alac,
    /// 不压缩的 PCM（格式见 [`AudioTrackInfo::pcm`]）
    Pcm,
    /// 别的：文件里写的类型码
    Other(FourCc),
}

impl Codec {
    /// 是不是画面的编码
    pub fn is_video(self) -> bool {
        matches!(self, Self::H264 | Self::Hevc | Self::Av1 | Self::Vp9)
    }
}

impl fmt::Display for Codec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::H264 => f.write_str("H.264"),
            Self::Hevc => f.write_str("HEVC"),
            Self::Av1 => f.write_str("AV1"),
            Self::Vp9 => f.write_str("VP9"),
            Self::Aac => f.write_str("AAC"),
            Self::Mp3 => f.write_str("MP3"),
            Self::Opus => f.write_str("Opus"),
            Self::Flac => f.write_str("FLAC"),
            Self::Alac => f.write_str("ALAC"),
            Self::Pcm => f.write_str("PCM"),
            Self::Other(code) => write!(f, "{code}"),
        }
    }
}

/// 三原色（色域）
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum ColorPrimaries {
    /// 文件没说：按画面大小猜（标清 BT.601，其余 BT.709）
    #[default]
    Unspecified,
    /// BT.709（高清、sRGB 同一套）
    Bt709,
    /// BT.601（标清，525 行 / 625 行的差别忽略）
    Bt601,
    /// BT.2020（超高清、HDR）
    Bt2020,
    /// Display P3
    DisplayP3,
}

/// 传递函数（编码值和光强怎么换）
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum TransferFunction {
    /// 文件没说：按 BT.709
    #[default]
    Unspecified,
    /// BT.709 / BT.601 / BT.2020 的标准动态范围曲线
    Bt709,
    /// sRGB
    Srgb,
    /// HDR：PQ（SMPTE ST 2084）
    Pq,
    /// HDR：HLG（混合对数伽马）
    Hlg,
    /// 线性
    Linear,
}

/// YUV 和 RGB 怎么换（矩阵）
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum MatrixCoefficients {
    /// 文件没说：按画面大小猜（标清 BT.601，其余 BT.709）
    #[default]
    Unspecified,
    /// BT.709
    Bt709,
    /// BT.601
    Bt601,
    /// BT.2020 非恒定亮度
    Bt2020,
    /// 本来就是 RGB，不用换
    Identity,
}

/// 画面的颜色怎么解释
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct ColorInfo {
    /// 三原色
    pub primaries: ColorPrimaries,
    /// 传递函数
    pub transfer: TransferFunction,
    /// YUV 到 RGB 的矩阵
    pub matrix: MatrixCoefficients,
    /// 全范围（0–255）还是有限范围（16–235）。文件没说时是有限范围
    pub full_range: bool,
    /// 母版显示器、最大内容亮度和最大帧平均亮度。
    pub hdr: crate::HdrMetadata,
}

impl ColorInfo {
    /// 缺失的色域和矩阵优先按 HDR / BT.2020 补齐，SDR 按画面高度区分标清和高清。
    pub fn resolved(self, height: u32) -> Self {
        let sd = height < 720;
        let bt2020 = self.is_hdr() || self.primaries == ColorPrimaries::Bt2020 || self.matrix == MatrixCoefficients::Bt2020;
        Self {
            primaries: match self.primaries {
                ColorPrimaries::Unspecified if bt2020 => ColorPrimaries::Bt2020,
                ColorPrimaries::Unspecified if sd => ColorPrimaries::Bt601,
                ColorPrimaries::Unspecified => ColorPrimaries::Bt709,
                other => other,
            },
            transfer: match self.transfer {
                TransferFunction::Unspecified => TransferFunction::Bt709,
                other => other,
            },
            matrix: match self.matrix {
                MatrixCoefficients::Unspecified if bt2020 => MatrixCoefficients::Bt2020,
                MatrixCoefficients::Unspecified if sd => MatrixCoefficients::Bt601,
                MatrixCoefficients::Unspecified => MatrixCoefficients::Bt709,
                other => other,
            },
            ..self
        }
    }

    /// 按 ISO/IEC 23091-2 的编号（MP4 的 `colr`、Matroska 的 Colour、AV1、VP9 都用这一套）；不认识的编号当没说
    pub(crate) fn from_codes(primaries: u16, transfer: u16, matrix: u16, full_range: bool) -> Self {
        Self {
            primaries: match primaries {
                1 => ColorPrimaries::Bt709,
                5..=7 => ColorPrimaries::Bt601,
                9 => ColorPrimaries::Bt2020,
                11 | 12 => ColorPrimaries::DisplayP3,
                _ => ColorPrimaries::Unspecified,
            },
            transfer: match transfer {
                1 | 6 | 14 | 15 => TransferFunction::Bt709,
                13 => TransferFunction::Srgb,
                16 => TransferFunction::Pq,
                18 => TransferFunction::Hlg,
                8 => TransferFunction::Linear,
                _ => TransferFunction::Unspecified,
            },
            matrix: match matrix {
                0 => MatrixCoefficients::Identity,
                1 => MatrixCoefficients::Bt709,
                5 | 6 => MatrixCoefficients::Bt601,
                9 => MatrixCoefficients::Bt2020,
                _ => MatrixCoefficients::Unspecified,
            },
            full_range,
            hdr: crate::HdrMetadata::default(),
        }
    }

    /// 是不是 HDR（PQ 或 HLG）
    pub fn is_hdr(&self) -> bool {
        matches!(self.transfer, TransferFunction::Pq | TransferFunction::Hlg)
    }
}

/// 画面轨道
#[derive(Clone, Debug, PartialEq)]
pub struct VideoTrackInfo {
    /// 编码
    pub codec: Codec,
    /// 解码器要的配置（MP4 里 `avcC`、`hvcC`、`av1C`、`vpcC` 盒子的内容，不含盒子头）
    pub config: Arc<[u8]>,
    /// 编码的宽高（像素）
    pub width: u32,
    /// 编码的高
    pub height: u32,
    /// 像素的宽高比（`[横, 竖]`，方像素是 `[1, 1]`）
    pub pixel_aspect: [u32; 2],
    /// 显示时顺时针转多少度（0、90、180、270，手机竖着拍的视频常见 90）
    pub rotation: u16,
    /// 平均帧率（帧每秒）；算不出来时没有
    pub frame_rate: Option<f64>,
    /// 颜色怎么解释
    pub color: ColorInfo,
    /// 每个样本前面长度字段的字节数（H.264、HEVC 的样本是"长度 + NAL 单元"一串；从配置里读出来）
    pub nal_length_size: u8,
}

impl VideoTrackInfo {
    /// 源的亮度位深：从解码器配置里读（读不出按 8 位）。系统的解码器要按它选 8 位还是 10 位的输出
    pub fn bit_depth(&self) -> u8 {
        let c = &self.config;
        let depth = match self.codec {
            // hvcC：第 17 个字节的低三位是 bitDepthLumaMinus8
            Codec::Hevc => c.get(17).map(|b| (b & 7) + 8),
            // av1C：第 2 个字节的 high_bitdepth、twelve_bit
            Codec::Av1 => c.get(2).map(|b| if b & 0x20 != 0 { 12 } else if b & 0x40 != 0 { 10 } else { 8 }),
            // vpcC（完整盒子，前四个字节是版本和标志）：第 6 个字节的高四位
            Codec::Vp9 => c.get(6).map(|b| b >> 4),
            Codec::H264 => avc_bit_depth(c),
            _ => None,
        };
        depth.filter(|d| (8..=16).contains(d)).unwrap_or(8)
    }

    /// 显示的宽高：按像素宽高比和旋转换算过
    pub fn display_size(&self) -> [u32; 2] {
        let [h, v] = self.pixel_aspect;
        let w = if h > 0 && v > 0 && h != v { (u64::from(self.width) * u64::from(h) / u64::from(v)) as u32 } else { self.width };
        if self.rotation % 180 == 90 { [self.height, w] } else { [w, self.height] }
    }
}

/// 不压缩的 PCM 声音的样本格式
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct PcmFormat {
    /// 每个样本多少位（8、16、24、32、64）
    pub bits: u16,
    /// 浮点（否则是有符号整数；8 位的是无符号）
    pub float: bool,
    /// 小端
    pub little_endian: bool,
}

/// 声音轨道
#[derive(Clone, Debug, PartialEq)]
pub struct AudioTrackInfo {
    /// 编码
    pub codec: Codec,
    /// 解码器要的配置（AAC 是 AudioSpecificConfig，Opus 是 `dOps`，FLAC 是 `dfLa` 的内容……）
    pub config: Arc<[u8]>,
    /// 采样率（赫兹）
    pub sample_rate: u32,
    /// 声道数
    pub channels: u16,
    /// 不压缩的 PCM 的样本格式（别的编码没有）
    pub pcm: Option<PcmFormat>,
    /// 语言（文件里写的，常见是 `chi`、`zh`、`eng` 这类代码；没写或者 `und` 时没有）
    pub language: Option<String>,
    /// 名字（文件里写的，比如"导演评论"）
    pub name: Option<String>,
}

impl AudioTrackInfo {
    /// 编码、采样率、声道，语言和名字没有
    pub fn new(codec: Codec, config: Arc<[u8]>, sample_rate: u32, channels: u16) -> Self {
        Self { codec, config, sample_rate, channels, pcm: None, language: None, name: None }
    }

    /// 给人选的那部分：语言、名字、声道数
    pub fn track(&self) -> crate::source::AudioTrack {
        crate::source::AudioTrack { language: self.language.clone(), name: self.name.clone(), channels: self.channels }
    }
}

/// 一章：从哪开始、叫什么（到下一章开始、或者结尾为止）
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Chapter {
    /// 开始的时间
    pub start: Duration,
    /// 章名（文件里没写时是空的，见 [`Chapter::label`]）
    pub title: String,
}

impl Chapter {
    /// 给人看的名字：章名，没有时"第 n 章"（`index` 从 0 数）
    pub fn label(&self, index: usize) -> String {
        if self.title.trim().is_empty() { format!("第 {} 章", index + 1) } else { self.title.clone() }
    }
}

/// 语言代码换成给人看的名字：常见的几种换成中文，别的原样（`und`、空的当没写）
pub(crate) fn language_name(code: &str) -> Option<String> {
    let code = code.trim();
    let name = match code.to_ascii_lowercase().split(['-', '_']).next().unwrap_or("") {
        "" | "und" | "mul" | "zxx" => return None,
        "chi" | "zho" | "zh" => "中文",
        "eng" | "en" => "英语",
        "jpn" | "ja" => "日语",
        "kor" | "ko" => "韩语",
        "fre" | "fra" | "fr" => "法语",
        "ger" | "deu" | "de" => "德语",
        "spa" | "es" => "西班牙语",
        "ita" | "it" => "意大利语",
        "rus" | "ru" => "俄语",
        "por" | "pt" => "葡萄牙语",
        "yue" => "粤语",
        _ => return Some(code.to_string()),
    };
    Some(name.to_string())
}

/// avcC：高档次（High 10 这些）在参数集后面多四个字节，第二个字节的低三位是 bit_depth_luma_minus8
fn avc_bit_depth(c: &[u8]) -> Option<u8> {
    if !matches!(c.get(1)?, 100 | 110 | 122 | 244) {
        return Some(8);
    }
    // 跳过 `count` 个参数集（每个前面两个字节的长度），返回后面的位置
    let skip = |mut at: usize, count: u8| -> Option<usize> {
        for _ in 0..count {
            at += 2 + usize::from(u16::from_be_bytes([*c.get(at)?, *c.get(at + 1)?]));
        }
        Some(at)
    };
    let after_sps = skip(6, c.get(5)? & 0x1f)?;
    let after_pps = skip(after_sps + 1, *c.get(after_sps)?)?;
    Some(c.get(after_pps + 1).map_or(8, |b| (b & 7) + 8))
}

/// 文件里有什么
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MediaInfo {
    /// 分段清单的档位信息。
    pub stream: Option<crate::StreamInfo>,
    /// 直播与未知时长的点播分开标记。
    pub is_live: bool,
    /// 总时长；直播、算不出来时没有
    pub duration: Option<Duration>,
    /// 要放的画面轨道（第一条启用的）
    pub video: Option<VideoTrackInfo>,
    /// 所有声音轨道（多语言、带评论音轨的文件有好几条）
    pub audio_tracks: Vec<AudioTrackInfo>,
    /// 文件选中的声音轨序号。实际播放时可因解码能力而改选，见 [`crate::can_play`]。
    pub audio_track: Option<usize>,
    /// 文件里内嵌的字幕轨
    pub subtitles: Vec<crate::subtitle::SubtitleTrack>,
    /// 章节（按开始时间排好）
    pub chapters: Vec<Chapter>,
}

impl MediaInfo {
    /// 文件选中的声音轨。与 [`Self::audio_track`] 指向的轨道始终一致。
    pub fn audio(&self) -> Option<&AudioTrackInfo> {
        self.audio_tracks.get(self.audio_track?)
    }

    pub(crate) fn single_audio(audio: AudioTrackInfo, duration: Option<Duration>) -> Self {
        Self { duration, audio_tracks: vec![audio], audio_track: Some(0), ..Self::default() }
    }

    pub(crate) fn select_audio(&mut self, index: usize) -> Result<(), crate::MediaError> {
        if index >= self.audio_tracks.len() {
            return Err(crate::MediaError::invalid(format!("没有第 {index} 条声音轨")));
        }
        self.audio_track = Some(index);
        Ok(())
    }
}
