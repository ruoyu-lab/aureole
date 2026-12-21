//! 分组的线性预乘合成。每个向量恰好包含一个 RGBA 像素，不越过行尾。
//! 分开乘、加，保持与标量路径相同的舍入顺序。
use super::Pixel;

pub(super) fn row(dst: &mut [Pixel], src: &[Pixel], alpha: f32) {
    for (d, s) in dst.iter_mut().zip(src) {
        apply(d, s, alpha);
    }
}

#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline]
fn pixel(dst: &mut Pixel, src: &Pixel, alpha: f32) {
    use core::arch::wasm32::*;
    // SAFETY: 两个切片都是完整的四个 f32，v128_load/store 允许非对齐地址。
    unsafe {
        let s = f32x4_mul(v128_load(src.as_ptr().cast()), f32x4_splat(alpha));
        let d = v128_load(dst.as_ptr().cast());
        let weight = f32x4_splat(1. - f32x4_extract_lane::<3>(s));
        v128_store(dst.as_mut_ptr().cast(), f32x4_add(s, f32x4_mul(d, weight)));
    }
}

#[cfg(all(target_arch = "aarch64", target_feature = "neon"))]
#[inline]
fn pixel(dst: &mut Pixel, src: &Pixel, alpha: f32) {
    use core::arch::aarch64::*;
    // SAFETY: NEON 已在编译目标启用，两处地址各覆盖一个完整 RGBA 向量。
    unsafe {
        let s = vmulq_n_f32(vld1q_f32(src.as_ptr()), alpha);
        let d = vld1q_f32(dst.as_ptr());
        vst1q_f32(
            dst.as_mut_ptr(),
            vaddq_f32(s, vmulq_n_f32(d, 1. - vgetq_lane_f32::<3>(s))),
        );
    }
}

#[cfg(all(target_arch = "x86_64", target_feature = "sse2"))]
#[inline]
fn pixel(dst: &mut Pixel, src: &Pixel, alpha: f32) {
    use core::arch::x86_64::*;
    // SAFETY: SSE2 已启用，loadu/storeu 只访问各自的四个 f32。
    unsafe {
        let s = _mm_mul_ps(_mm_loadu_ps(src.as_ptr()), _mm_set1_ps(alpha));
        let d = _mm_loadu_ps(dst.as_ptr());
        let weight = _mm_sub_ps(_mm_set1_ps(1.), _mm_shuffle_ps::<255>(s, s));
        _mm_storeu_ps(dst.as_mut_ptr(), _mm_add_ps(s, _mm_mul_ps(d, weight)));
    }
}

#[cfg(not(any(
    all(target_arch = "wasm32", target_feature = "simd128"),
    all(target_arch = "x86_64", target_feature = "sse2"),
    all(target_arch = "aarch64", target_feature = "neon")
)))]
#[inline]
fn pixel(dst: &mut Pixel, src: &Pixel, alpha: f32) {
    super::over(dst, super::mul(*src, alpha));
}

#[inline]
pub(super) fn apply(dst: &mut Pixel, src: &Pixel, alpha: f32) {
    if src[3] > 0. {
        pixel(dst, src, alpha);
    }
}
