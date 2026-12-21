//! 8 位纹理的解码和最终颜色编码。表项来自原来的 f32 传递函数。
use super::Pixel;
use scene::Color;
use std::sync::OnceLock;

pub(super) fn decode_table() -> &'static [f32; 256] {
    static TABLE: OnceLock<[f32; 256]> = OnceLock::new();
    TABLE.get_or_init(|| std::array::from_fn(|i| Color::rgb(i as u8, 0, 0).to_linear()[0]))
}

// 不对线性光颜色做预量化。仅当区间两端映射到同一个字节时才取表值，
// 横跨舍入边界的区间走原来的转换。用 2 的幂分箱，乘法不引入舍入误差。
const BINS: usize = 8192;
pub(super) struct Encoder([u8; BINS + 1]);
impl Encoder {
    pub(super) fn get() -> &'static Self {
        static TABLE: OnceLock<Encoder> = OnceLock::new();
        TABLE.get_or_init(|| {
            Self(std::array::from_fn(|i| {
                Self::channel(i as f32 / BINS as f32)
            }))
        })
    }
    fn channel(x: f32) -> u8 {
        Color::from_linear([x, 0., 0., 1.]).0[0]
    }
    fn encode(&self, x: f32) -> u8 {
        if x >= 1. {
            return 255;
        }
        let i = (x * BINS as f32) as usize;
        let a = self.0[i];
        if a == self.0[i + 1] {
            a
        } else {
            Self::channel(x)
        }
    }
    pub(super) fn color(&self, [r, g, b, a]: Pixel) -> Color {
        if a == 1. {
            Color([self.encode(r), self.encode(g), self.encode(b), 255])
        } else {
            super::encode([r, g, b, a])
        }
    }
}

// 重用整层时编码可能占据大部分耗时。分段的第一行独立编码，其余行照常复用。
pub(super) fn group(
    _workers: usize,
    pixels: &[Pixel],
    width: usize,
    out: &mut [[u8; 4]],
    pitch: usize,
    compose: impl Fn(&Pixel) -> Pixel + Sync,
) {
    #[cfg(not(target_arch = "wasm32"))]
    if _workers != 1 && width == pitch && pixels.len() == out.len() && pixels.len() >= 1024 * 1024 {
        let n = if _workers == 0 { 8 } else { _workers }
            .min(std::thread::available_parallelism().map_or(1, usize::from))
            .min(pixels.len() / (256 * 1024))
            .min(pixels.len() / width / 32);
        if n > 1 {
            let chunk = (pixels.len() / width).div_ceil(n) * width;
            let result: Result<(), std::convert::Infallible> =
                super::parallel::split(out, chunk, |index, dest| {
                    let start = index * chunk;
                    write(
                        &pixels[start..start + dest.len()],
                        width,
                        dest,
                        pitch,
                        &compose,
                    );
                    Ok(())
                });
            return result.unwrap();
        }
    }
    write(pixels, width, out, pitch, compose)
}

// 同一行连续纯色和相邻行中不变的渐变列可共用最终编码，包括分组透明度。
pub(super) fn write(
    pixels: &[Pixel],
    width: usize,
    out: &mut [[u8; 4]],
    pitch: usize,
    compose: impl Fn(&Pixel) -> Pixel,
) {
    let encoder = Encoder::get();
    let mut last = None;
    let mut encoded = [0; 4];
    for (y, row) in pixels.chunks_exact(width).enumerate() {
        let (above, tail) = out.split_at_mut(y * pitch);
        let dest = &mut tail[..width];
        let prev = if y > 0 {
            Some((
                &pixels[(y - 1) * width..y * width],
                &above[(y - 1) * pitch..][..width],
            ))
        } else {
            None
        };
        // 连续四个源像素与上一行完全相同时，只需搬一个 RGBA8 向量。
        // 不相同的块和行尾仍逐点比较、编码。仅在启用 SIMD128 时走此分支。
        let mut i = 0;
        while i < width {
            if let Some((prior, colors)) = prev {
                #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
                if i + 4 <= width && same_four(&prior[i..i + 4], &row[i..i + 4]) {
                    dest[i..i + 4].copy_from_slice(&colors[i..i + 4]);
                    i += 4;
                    continue;
                }
                if same(&prior[i], &row[i]) {
                    dest[i] = colors[i];
                    i += 1;
                    continue;
                }
            }
            let src = &row[i];
            if last != Some(*src) {
                last = Some(*src);
                encoded = encoder.color(compose(src)).0;
            }
            dest[i] = encoded;
            i += 1;
        }
    }
}

#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline]
fn same_four(a: &[Pixel], b: &[Pixel]) -> bool {
    use core::arch::wasm32::*;
    let a = a.first_chunk::<4>().unwrap();
    let b = b.first_chunk::<4>().unwrap();
    // SAFETY: 两个数组都有四个 16 字节像素，v128_load 可非对齐读取。
    unsafe {
        let diff = |i: usize| {
            v128_xor(
                v128_load(a[i].as_ptr().cast()),
                v128_load(b[i].as_ptr().cast()),
            )
        };
        !v128_any_true(v128_or(
            v128_or(diff(0), diff(1)),
            v128_or(diff(2), diff(3)),
        ))
    }
}

#[inline]
fn same(a: &Pixel, b: &Pixel) -> bool {
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        use core::arch::wasm32::*;
        // SAFETY: 两个像素都恰有 16 字节，允许非对齐加载。
        unsafe {
            !v128_any_true(v128_xor(
                v128_load(a.as_ptr().cast()),
                v128_load(b.as_ptr().cast()),
            ))
        }
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    {
        a == b
    }
}
