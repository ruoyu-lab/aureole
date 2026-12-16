//! BC1 / BC2 / BC3 / BC4 / BC5 块压缩格式纯 Rust CPU 解码器与 IEEE 754 半精度浮点转换工具。

/// 按像素网格将 4×4 块解码回调的结果写入 RGBA8 输出缓冲（自动裁剪非 4 倍数边缘）
pub(crate) fn decode_4x4_blocks_rgba8(
    width: u32,
    height: u32,
    block_bytes: usize,
    src: &[u8],
    mut decode_block: impl FnMut(&[u8], &mut [[u8; 4]; 16]),
) -> Result<Vec<u8>, String> {
    let w = width as usize;
    let h = height as usize;
    let bx_count = w.div_ceil(4);
    let by_count = h.div_ceil(4);
    let expected = bx_count
        .checked_mul(by_count)
        .and_then(|n| n.checked_mul(block_bytes))
        .ok_or_else(|| "压缩纹理尺寸溢出".to_owned())?;
    if src.len() < expected {
        return Err(format!("压缩纹理块数据不足：需要至少 {expected} 字节，实际 {} 字节", src.len()));
    }
    let out_len = w
        .checked_mul(h)
        .and_then(|n| n.checked_mul(4))
        .ok_or_else(|| "解码后 RGBA8 缓冲尺寸溢出".to_owned())?;
    let mut out = vec![0u8; out_len];
    let mut pixels = [[0u8; 4]; 16];
    let mut off = 0usize;
    for by in 0..by_count {
        for bx in 0..bx_count {
            decode_block(&src[off..off + block_bytes], &mut pixels);
            off += block_bytes;
            for py in 0..4 {
                let y = by * 4 + py;
                if y >= h {
                    break;
                }
                for px in 0..4 {
                    let x = bx * 4 + px;
                    if x >= w {
                        break;
                    }
                    let dst = (y * w + x) * 4;
                    out[dst..dst + 4].copy_from_slice(&pixels[py * 4 + px]);
                }
            }
        }
    }
    Ok(out)
}

#[inline]
fn rgb565_to_rgba8(v: u16) -> [u8; 4] {
    let r5 = ((v >> 11) & 0x1F) as u8;
    let g6 = ((v >> 5) & 0x3F) as u8;
    let b5 = (v & 0x1F) as u8;
    [(r5 << 3) | (r5 >> 2), (g6 << 2) | (g6 >> 4), (b5 << 3) | (b5 >> 2), 255]
}

#[inline]
fn lerp_u8_third(a: u8, b: u8) -> u8 {
    ((2 * u16::from(a) + u16::from(b) + 1) / 3) as u8
}

#[inline]
fn decode_color_block(block: &[u8], allow_punchthrough: bool, out: &mut [[u8; 4]; 16]) {
    let c0_raw = u16::from_le_bytes([block[0], block[1]]);
    let c1_raw = u16::from_le_bytes([block[2], block[3]]);
    let indices = u32::from_le_bytes([block[4], block[5], block[6], block[7]]);

    let c0 = rgb565_to_rgba8(c0_raw);
    let c1 = rgb565_to_rgba8(c1_raw);
    let palette = if !allow_punchthrough || c0_raw > c1_raw {
        let c2 = [lerp_u8_third(c0[0], c1[0]), lerp_u8_third(c0[1], c1[1]), lerp_u8_third(c0[2], c1[2]), 255];
        let c3 = [lerp_u8_third(c1[0], c0[0]), lerp_u8_third(c1[1], c0[1]), lerp_u8_third(c1[2], c0[2]), 255];
        [c0, c1, c2, c3]
    } else {
        let c2 = [
            ((u16::from(c0[0]) + u16::from(c1[0])) / 2) as u8,
            ((u16::from(c0[1]) + u16::from(c1[1])) / 2) as u8,
            ((u16::from(c0[2]) + u16::from(c1[2])) / 2) as u8,
            255,
        ];
        [c0, c1, c2, [0, 0, 0, 0]]
    };

    for (i, px) in out.iter_mut().enumerate() {
        let code = ((indices >> (i * 2)) & 0x3) as usize;
        *px = palette[code];
    }
}

/// 解码单个 8 字节 BC1 块
pub(crate) fn decode_bc1_block(block: &[u8], out: &mut [[u8; 4]; 16]) {
    decode_color_block(block, true, out);
}

/// 解码单个 16 字节 BC2 块（前 8 字节 4-bit 显式透明 + 后 8 字节 BC1 颜色）
pub(crate) fn decode_bc2_block(block: &[u8], out: &mut [[u8; 4]; 16]) {
    decode_color_block(&block[8..16], false, out);
    let alpha_bits = u64::from_le_bytes([
        block[0], block[1], block[2], block[3], block[4], block[5], block[6], block[7],
    ]);
    for (i, px) in out.iter_mut().enumerate() {
        let a4 = ((alpha_bits >> (i * 4)) & 0xF) as u8;
        px[3] = (a4 << 4) | a4;
    }
}

#[inline]
fn decode_bc4_unorm_channel(block: &[u8]) -> [u8; 16] {
    let a0 = block[0];
    let a1 = block[1];
    let mut table = [0u8; 8];
    table[0] = a0;
    table[1] = a1;
    if a0 > a1 {
        for i in 1..=6u16 {
            table[(i + 1) as usize] = (((7 - i) * u16::from(a0) + i * u16::from(a1) + 3) / 7) as u8;
        }
    } else {
        for i in 1..=4u16 {
            table[(i + 1) as usize] = (((5 - i) * u16::from(a0) + i * u16::from(a1) + 2) / 5) as u8;
        }
        table[6] = 0;
        table[7] = 255;
    }
    let mut bits = 0u64;
    for i in 0..6 {
        bits |= u64::from(block[2 + i]) << (i * 8);
    }
    let mut out = [0u8; 16];
    for (i, dst) in out.iter_mut().enumerate() {
        let idx = ((bits >> (i * 3)) & 0x7) as usize;
        *dst = table[idx];
    }
    out
}

#[inline]
fn decode_bc4_snorm_channel(block: &[u8]) -> [u8; 16] {
    let raw0 = block[0] as i8;
    let raw1 = block[1] as i8;
    let a0 = i32::from(raw0).max(-127);
    let a1 = i32::from(raw1).max(-127);
    let mut table = [0i32; 8];
    table[0] = a0;
    table[1] = a1;
    if a0 > a1 {
        for i in 1..=6 {
            table[(i + 1) as usize] = ((7 - i) * a0 + i * a1) / 7;
        }
    } else {
        for i in 1..=4 {
            table[(i + 1) as usize] = ((5 - i) * a0 + i * a1) / 5;
        }
        table[6] = -127;
        table[7] = 127;
    }
    let mut bits = 0u64;
    for i in 0..6 {
        bits |= u64::from(block[2 + i]) << (i * 8);
    }
    let mut out = [0u8; 16];
    for (i, dst) in out.iter_mut().enumerate() {
        let idx = ((bits >> (i * 3)) & 0x7) as usize;
        // 将有符号 [-127, 127] 线性映射到 [0, 255]
        let f = (table[idx] as f32 / 127.0).clamp(-1.0, 1.0);
        *dst = ((f * 0.5 + 0.5) * 255.0).round() as u8;
    }
    out
}

/// 解码单个 16 字节 BC3 块（前 8 字节插值透明 + 后 8 字节 BC1 颜色）
pub(crate) fn decode_bc3_block(block: &[u8], out: &mut [[u8; 4]; 16]) {
    decode_color_block(&block[8..16], false, out);
    let alphas = decode_bc4_unorm_channel(&block[0..8]);
    for i in 0..16 {
        out[i][3] = alphas[i];
    }
}

/// 解码单个 8 字节 BC4 块（单通道 R）
pub(crate) fn decode_bc4_block(block: &[u8], signed: bool, out: &mut [[u8; 4]; 16]) {
    let ch = if signed { decode_bc4_snorm_channel(block) } else { decode_bc4_unorm_channel(block) };
    for i in 0..16 {
        out[i] = [ch[i], 0, 0, 255];
    }
}

/// 解码单个 16 字节 BC5 块（双通道 RG）
pub(crate) fn decode_bc5_block(block: &[u8], signed: bool, out: &mut [[u8; 4]; 16]) {
    let r = if signed { decode_bc4_snorm_channel(&block[0..8]) } else { decode_bc4_unorm_channel(&block[0..8]) };
    let g = if signed { decode_bc4_snorm_channel(&block[8..16]) } else { decode_bc4_unorm_channel(&block[8..16]) };
    for i in 0..16 {
        out[i] = [r[i], g[i], 0, 255];
    }
}

/// 将 IEEE 754 binary16 位模式转换为 `f32`
#[inline]
pub(crate) fn f16_bits_to_f32(bits: u16) -> f32 {
    let sign = u32::from((bits >> 15) & 1) << 31;
    let exp = u32::from((bits >> 10) & 0x1F);
    let mant = u32::from(bits & 0x03FF);
    let f32_bits = if exp == 0 {
        if mant == 0 {
            sign
        } else {
            let mut m = mant;
            let mut e = 127i32 - 14;
            while (m & 0x0400) == 0 {
                m <<= 1;
                e -= 1;
            }
            m &= 0x03FF;
            sign | ((e as u32) << 23) | (m << 13)
        }
    } else if exp == 31 {
        // 无穷大 / NaN 钳位为有限最大值，避免渲染着色产生 NaN 斑点
        sign | (0x7F7F_FFFF & 0x7FFF_FFFF)
    } else {
        sign | ((exp + (127 - 15)) << 23) | (mant << 13)
    };
    f32::from_bits(f32_bits)
}
