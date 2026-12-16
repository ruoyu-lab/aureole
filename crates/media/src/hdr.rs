//! 不同容器、解码器和外部帧共享同一份静态 HDR 元数据。保留 ST 2086 的整数精度，
//! 色度以 1/50000、亮度以 1/10000 尼特计。仅在计算输出峰值时换成浮点数。

use crate::{ColorInfo, ColorPrimaries, TransferFunction};

/// 母版显示器的色度和亮度（SMPTE ST 2086）。色度坐标均为 CIE 1931 xy 乘以 50000。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct MasteringDisplay {
    /// 红、绿、蓝三个原色的 xy，始终按 RGB 顺序。
    pub primaries: [[u16; 2]; 3],
    /// 白点的 xy。
    pub white_point: [u16; 2],
    /// 最暗亮度，单位为 0.0001 尼特。
    pub min_luminance: u32,
    /// 最亮亮度，单位为 0.0001 尼特。
    pub max_luminance: u32,
}

impl MasteringDisplay {
    /// 母版显示器的峰值亮度，单位为尼特。
    pub fn peak_nits(self) -> f32 { self.max_luminance as f32 / 10_000.0 }

    pub(crate) fn validated(self) -> Option<Self> {
        let valid = |[x, y]: [u16; 2]| u32::from(x) + u32::from(y) <= 50_001;
        (self.max_luminance > self.min_luminance && self.max_luminance <= 100_000_000
            && self.primaries.into_iter().all(valid) && valid(self.white_point)).then_some(self)
    }

    // mdcv 和 HEVC SEI 都按绿、蓝、红排列。
    pub(crate) fn parse(data: &[u8]) -> Option<Self> {
        let b: &[u8; 24] = data.try_into().ok()?;
        let xy = |i| [u16::from_be_bytes([b[i], b[i + 1]]), u16::from_be_bytes([b[i + 2], b[i + 3]])];
        Self {
            primaries: [xy(8), xy(0), xy(4)],
            white_point: xy(12),
            max_luminance: u32::from_be_bytes(b[16..20].try_into().ok()?),
            min_luminance: u32::from_be_bytes(b[20..].try_into().ok()?),
        }.validated()
    }

    #[cfg(target_vendor = "apple")]
    pub(crate) fn bytes(self) -> [u8; 24] {
        let [r, g, b] = self.primaries;
        let mut data = [0; 24];
        for (chunk, value) in data.as_chunks_mut::<2>().0.iter_mut().zip([g, b, r, self.white_point].into_iter().flatten()) {
            *chunk = value.to_be_bytes();
        }
        data[16..20].copy_from_slice(&self.max_luminance.to_be_bytes());
        data[20..].copy_from_slice(&self.min_luminance.to_be_bytes());
        data
    }
}

/// 片源报告的亮度信息。数值缺失或为零时表示未知，不能据此单独判断传递函数。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct HdrMetadata {
    /// 母版显示器信息。
    pub mastering: Option<MasteringDisplay>,
    /// 最大内容亮度（MaxCLL），单位为尼特。
    pub max_cll: Option<u16>,
    /// 最大帧平均亮度（MaxFALL），单位为尼特。
    pub max_fall: Option<u16>,
}

impl HdrMetadata {
    pub(crate) fn light(n: u64) -> Option<u16> { (1..=10_000).contains(&n).then_some(n as u16) }

    pub(crate) fn supplement(&mut self, other: Self) {
        self.mastering = self.mastering.or(other.mastering);
        self.max_cll = self.max_cll.or(other.max_cll);
        self.max_fall = self.max_fall.or(other.max_fall);
    }

    pub(crate) fn read_light(&mut self, data: &[u8]) {
        if let &[a, b, c, d] = data {
            self.max_cll = Self::light(u16::from_be_bytes([a, b]).into());
            self.max_fall = Self::light(u16::from_be_bytes([c, d]).into());
        }
    }

    #[cfg(target_vendor = "apple")]
    pub(crate) fn light_bytes(self) -> [u8; 4] {
        let [a, b] = self.max_cll.unwrap_or(0).to_be_bytes();
        let [c, d] = self.max_fall.unwrap_or(0).to_be_bytes();
        [a, b, c, d]
    }
}

impl ColorInfo {
    /// HDR 参考白的亮度（ITU-R BT.2408）。线性 RGB 工作空间的 1.0 对应此值。
    pub const REFERENCE_WHITE_NITS: f32 = render::REFERENCE_WHITE_NITS;

    /// 比标准 sRGB 更宽的色域。
    pub fn is_wide_gamut(&self) -> bool {
        matches!(self.primaries, ColorPrimaries::DisplayP3 | ColorPrimaries::Bt2020)
    }

    /// 合成用的参考峰值，单位为尼特。PQ 优先采用 MaxCLL，其次用母版峰值。
    /// HLG 为相对信号，按 1000 尼特的参考显示器还原。线性帧可用 MaxCLL 声明扩展范围。
    pub fn peak_nits(&self) -> f32 {
        match self.transfer {
            TransferFunction::Pq | TransferFunction::Linear => {
                let fallback = if self.transfer == TransferFunction::Pq { 1000.0 } else { Self::REFERENCE_WHITE_NITS };
                self.hdr.max_cll.filter(|n| (1..=10_000).contains(n)).map(f32::from)
                    .or_else(|| self.hdr.mastering?.validated().map(MasteringDisplay::peak_nits))
                    .unwrap_or(fallback).max(Self::REFERENCE_WHITE_NITS)
            }
            TransferFunction::Hlg => render::HLG_PEAK_NITS,
            _ => Self::REFERENCE_WHITE_NITS,
        }
    }

    /// 供自动选择 GPU 目标格式使用。线性颜色空间以 1.0 表示参考白。
    pub fn needs_extended_range(&self) -> bool {
        self.is_hdr() || self.is_wide_gamut() || self.peak_nits() > Self::REFERENCE_WHITE_NITS
    }
}
