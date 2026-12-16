//! 界面和材质直接用 f32。图片缩放在整数上查表，建表用 f64 避免在半整数附近二次舍入。
use std::sync::OnceLock;

macro_rules! srgb_curve {
    ($ty:ty, $decode:ident, $encode:ident) => {
        /// sRGB 编码值转线性光。0..=1 之外按原点对称延伸，保留广色域负分量和超白。
        #[inline]
        pub fn $decode(c: $ty) -> $ty {
            let a = c.abs();
            let linear = if a <= 0.04045 { a / 12.92 } else { ((a + 0.055) / 1.055).powf(2.4) };
            linear.copysign(c)
        }

        /// 线性光转 sRGB 编码值，沿用扩展范围。写入定点格式时由调用者截断。
        #[inline]
        pub fn $encode(c: $ty) -> $ty {
            let a = c.abs();
            let encoded = if a <= 0.003_130_8 { a * 12.92 } else { 1.055 * a.powf(1.0 / 2.4) - 0.055 };
            encoded.copysign(c)
        }
    };
}

srgb_curve!(f32, decode_srgb, encode_srgb);
srgb_curve!(f64, decode_f64, encode_f64);

/// 8 位 sRGB 到 16 位线性光。首次使用时建表。
pub fn srgb8_to_linear16_table() -> &'static [u16; 256] {
    static TABLE: OnceLock<[u16; 256]> = OnceLock::new();
    TABLE.get_or_init(|| std::array::from_fn(|i| (decode_f64(i as f64 / 255.0) * 65535.0).round() as u16))
}

/// 16 位线性光到 8 位 sRGB。首次使用时建表，不在逐像素循环中计算幂。
pub fn linear16_to_srgb8_table() -> &'static [u8] {
    static TABLE: OnceLock<Box<[u8]>> = OnceLock::new();
    TABLE.get_or_init(|| (0..=u16::MAX).map(|i| (encode_f64(f64::from(i) / 65535.0) * 255.0).round() as u8).collect())
}
