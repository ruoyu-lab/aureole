//! 视频采样和位图字幕调色板使用同一套 Y′CbCr 参数。只在换帧或换调色板时计算系数。
use bytemuck::{Pod, Zeroable};

use crate::info::{ColorInfo, MatrixCoefficients};

/// 布局与 video.wgsl 中的 YuvTransform 一致，矩阵每行补到 16 字节。
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Pod, Zeroable)]
pub(crate) struct YuvTransform {
    range: [f32; 4],
    matrix: [[f32; 4]; 3],
}

impl YuvTransform {
    pub(crate) fn new(color: ColorInfo, bits: u32, container_bits: u32) -> Self {
        Self { range: range(color.full_range, bits, container_bits), matrix: yuv_matrix(color.matrix) }
    }

    /// 与视频纹理一样，输入三个分量都先按各自容器的满量程归一化。
    pub(crate) fn rgb(&self, [y, cb, cr]: [f32; 3]) -> [f32; 3] {
        let [black, gain, mid, chroma] = self.range;
        let (y, cb, cr) = ((y - black) * gain, (cb - mid) * chroma, (cr - mid) * chroma);
        self.matrix.map(|row| (row[0] * y + row[1] * cb + row[2] * cr).clamp(0.0, 1.0))
    }
}

/// 有限范围（8 位的 16–235 / 16–240）或全范围换成 0–1；按位深放大，再按纹理里的归一化方式缩回来
fn range(full: bool, bits: u32, container_bits: u32) -> [f32; 4] {
    let bits = bits.clamp(8, 16);
    // 纹理里一个码值是多少（8 位纹理 1/255；10 位放在 16 位的高位时，码值 v 存成 v << 6，归一化除以 65535）
    let unit = if container_bits > 8 { f64::from(1u32 << (16 - bits)) / 65535.0 } else { 1.0 / 255.0 };
    let shift = f64::from(1u32 << (bits - 8));
    let (y_lo, y_span, c_mid, c_span) = if full {
        let max = f64::from((1u32 << bits) - 1);
        (0.0, max, f64::from(1u32 << (bits - 1)), max)
    } else {
        (16.0 * shift, 219.0 * shift, 128.0 * shift, 224.0 * shift)
    };
    [(y_lo * unit) as f32, (1.0 / (y_span * unit)) as f32, (c_mid * unit) as f32, (1.0 / (c_span * unit)) as f32]
}

/// 按 Kr、Kb 推出 YCbCr（Y 0–1，CbCr −0.5–0.5）到 R'G'B' 的矩阵
fn yuv_matrix(matrix: MatrixCoefficients) -> [[f32; 4]; 3] {
    let (kr, kb) = match matrix {
        MatrixCoefficients::Bt601 => (0.299, 0.114),
        MatrixCoefficients::Bt2020 => (0.2627, 0.0593),
        MatrixCoefficients::Identity => return [[0.0, 0.0, 1.0, 0.0], [1.0, 0.0, 0.0, 0.0], [0.0, 1.0, 0.0, 0.0]],
        _ => (0.2126, 0.0722),
    };
    let kg = 1.0 - kr - kb;
    [
        [1.0, 0.0, 2.0 * (1.0 - kr), 0.0],
        [1.0, -2.0 * kb * (1.0 - kb) / kg, -2.0 * kr * (1.0 - kr) / kg, 0.0],
        [1.0, 2.0 * (1.0 - kb), 0.0, 0.0],
    ]
}
