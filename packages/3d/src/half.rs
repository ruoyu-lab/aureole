//! 线性 HDR 上传使用有限的半精度，按最近偶数舍入。包含构建期生成的积分表。

pub(crate) fn f32_to_f16_bits(value: f32) -> u16 {
    if value.is_nan() {
        return 0;
    }
    let bits = value.to_bits();
    let sign = ((bits >> 16) & 0x8000) as u16;
    let exp = ((bits >> 23) & 255) as i32 - 112;
    let mantissa = bits & 0x7f_ffff;
    if exp >= 31 {
        return sign | 0x7bff;
    }
    if exp < -10 {
        return sign;
    }
    let (mantissa, shift, base) = if exp <= 0 {
        (mantissa | 0x80_0000, 14 - exp, 0)
    } else {
        (mantissa, 13, (exp as u32) << 10)
    };
    let rounded = (mantissa + (1 << (shift - 1)) - 1 + ((mantissa >> shift) & 1)) >> shift;
    sign | (base + rounded).min(0x7bff) as u16
}
