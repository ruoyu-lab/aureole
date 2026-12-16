//! 一帧画面的颜色怎么换成屏幕上的：YUV 的范围和矩阵、传递函数、色域。在 CPU 上算好交给着色器（纯计算，好测）。

use bytemuck::{Pod, Zeroable};

use crate::info::{ColorInfo, ColorPrimaries, TransferFunction};
use crate::yuv::YuvTransform;

/// 着色器里怎么取样
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Sampling {
    /// 一张 RGB 纹理；`srgb_texture` 为真时硬件取样已经换成线性
    Rgb { srgb_texture: bool },
    /// Y 一张、CbCr 交错一张
    BiPlanar,
    /// Y、Cb、Cr 各一张
    Planar,
}

/// 着色器的传递函数编号（和 `video.wgsl` 一致）
mod transfer {
    pub(super) const LINEAR: u32 = 0;
    pub(super) const SRGB: u32 = 1;
    pub(super) const PQ: u32 = 2;
    pub(super) const HLG: u32 = 3;
}

/// 交给着色器的参数（布局和 `video.wgsl` 的 `Params` 一致）
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Pod, Zeroable)]
pub(crate) struct Params {
    /// 画面在目标里的位置（裁剪空间：左、下、右、上）
    pub(crate) rect: [f32; 4],
    /// YUV 的范围、偏移和原色系数，RGB 采样时跳过。
    yuv: YuvTransform,
    /// 线性 RGB 换到 BT.709 色域（三行）
    pub(crate) gamut: [[f32; 4]; 3],
    /// 取样方式（0 RGB、1 两平面、2 三平面）、传递函数、顺时针转了几个 90 度、保留位
    pub(crate) mode: [u32; 4],
}

/// `bits`：样本的有效位数（8、10……）；`container_bits`：纹理里每个样本占几位（8 或 16，10 位数据放在 16 位的高位）
pub(crate) fn params(color: ColorInfo, height: u32, sampling: Sampling, bits: u32, container_bits: u32) -> Params {
    let color = color.resolved(height);
    let (mode, yuv) = match sampling {
        Sampling::Rgb { .. } => (0, YuvTransform::default()),
        Sampling::BiPlanar => (1, YuvTransform::new(color, bits, container_bits)),
        Sampling::Planar => (2, YuvTransform::new(color, bits, container_bits)),
    };
    let transfer = match (sampling, color.transfer) {
        (Sampling::Rgb { srgb_texture: true }, _) | (_, TransferFunction::Linear) => transfer::LINEAR,
        (_, TransferFunction::Pq) => transfer::PQ,
        (_, TransferFunction::Hlg) => transfer::HLG,
        _ => transfer::SRGB,
    };
    Params { rect: [-1.0, -1.0, 1.0, 1.0], yuv, gamut: gamut_to_709(color.primaries), mode: [mode, transfer, 0, 0] }
}

fn identity() -> [[f32; 4]; 3] {
    [[1.0, 0.0, 0.0, 0.0], [0.0, 1.0, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0]]
}

/// 线性 RGB 从源的色域换到 BT.709（屏幕按 sRGB 显示）；BT.601 和 BT.709 差得很少，不换
fn gamut_to_709(primaries: ColorPrimaries) -> [[f32; 4]; 3] {
    let matrix = match primaries {
        ColorPrimaries::Bt2020 => render::BT2020_TO_SRGB,
        ColorPrimaries::DisplayP3 => render::P3_TO_SRGB,
        _ => return identity(),
    };
    matrix.map(|[x, y, z]| [x, y, z, 0.0])
}
