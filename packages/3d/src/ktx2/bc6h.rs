//! BC6H 浮点块压缩格式纯 Rust CPU 解码器（完整支持无符号 UF16 与有符号 SF16 全部 14 种有效模式）。

use super::bc::f16_bits_to_f32;
use super::bc7::{ANCHOR_2, PARTITION_TABLE_2, WEIGHTS_3, WEIGHTS_4};

/// 从 128 位小端块中按位区间 `[lo..=hi]` 提取无符号整数，并左移 `dst_shift` 位合入目标
#[inline]
fn bits(raw: u128, lo: u32, hi: u32) -> i32 {
    let width = hi - lo + 1;
    let mask = (1u128 << width) - 1;
    ((raw >> lo) & mask) as i32
}

/// 读取反转顺序的一段位（`hi` 放最低位，`lo` 放最高位）
#[inline]
fn bits_rev(raw: u128, lo: u32, hi: u32) -> i32 {
    let mut out = 0i32;
    let len = hi - lo + 1;
    for i in 0..len {
        let bit = ((raw >> (hi - i)) & 1) as i32;
        out |= bit << i;
    }
    out
}

#[inline]
fn sign_extend(val: i32, bit_count: u32) -> i32 {
    let shift = 32 - bit_count;
    (val << shift) >> shift
}

#[inline]
fn unquantize_bc6h(val: i32, bits: u32, signed: bool) -> i32 {
    if !signed {
        if bits >= 15 {
            val
        } else if val == 0 {
            0
        } else if val == (1 << bits) - 1 {
            0xFFFF
        } else {
            ((val << 16) + 0x8000) >> bits
        }
    } else if bits >= 16 {
        val
    } else {
        let mut s = false;
        let mut v = val;
        if v < 0 {
            s = true;
            v = -v;
        }
        let unq = if v == 0 {
            0
        } else if v >= (1 << (bits - 1)) - 1 {
            0x7FFF
        } else {
            ((v << 15) + 0x4000) >> (bits - 1)
        };
        if s { -unq } else { unq }
    }
}

#[inline]
fn finish_unquantize_bc6h(comp: i32, signed: bool) -> u16 {
    if !signed {
        ((comp * 31) >> 6) as u16
    } else {
        let mut c = if comp < 0 { -(((-comp) * 31) >> 5) } else { (comp * 31) >> 5 };
        let mut s = 0u16;
        if c < 0 {
            s = 0x8000;
            c = -c;
        }
        s | (c as u16)
    }
}

/// 解码单个 16 字节 BC6H 块为 16 个线性浮点 RGBA 像素（`alpha = 1.0`）
pub(crate) fn decode_bc6h_block(block: &[u8], signed: bool, out: &mut [[f32; 4]; 16]) {
    let raw = u128::from_le_bytes(block[..16].try_into().unwrap());
    let mode2 = (raw & 0x3) as u8;
    let mode5 = (raw & 0x1F) as u8;

    // 14 种有效模式参数：(num_subsets, transformed, ep_bits, delta_bits[3])
    let mut r = [0i32; 4];
    let mut g = [0i32; 4];
    let mut b = [0i32; 4];
    let num_subsets: usize;
    let transformed: bool;
    let ep_bits: u32;
    let d_bits: [u32; 3];
    let partition: usize;
    let idx_bit_start: u32;

    match (mode2, mode5) {
        // Mode 1 (0b00): 2 分区, transformed, ep=10, d=(5,5,5)
        (0b00, _) => {
            num_subsets = 2;
            transformed = true;
            ep_bits = 10;
            d_bits = [5, 5, 5];
            r[0] = bits(raw, 5, 14);
            g[0] = bits(raw, 15, 24);
            b[0] = bits(raw, 25, 34);
            r[1] = bits(raw, 35, 39);
            g[1] = bits(raw, 45, 49);
            b[1] = bits(raw, 55, 59);
            r[2] = bits(raw, 65, 69);
            g[2] = bits(raw, 41, 44) | (bits(raw, 2, 2) << 4);
            b[2] = bits(raw, 61, 64) | (bits(raw, 3, 3) << 4);
            r[3] = bits(raw, 71, 75);
            g[3] = bits(raw, 51, 54) | (bits(raw, 40, 40) << 4);
            b[3] = bits(raw, 50, 50)
                | (bits(raw, 60, 60) << 1)
                | (bits(raw, 70, 70) << 2)
                | (bits(raw, 76, 76) << 3)
                | (bits(raw, 4, 4) << 4);
            partition = bits(raw, 77, 81) as usize;
            idx_bit_start = 82;
        }
        // Mode 2 (0b01): 2 分区, transformed, ep=7, d=(6,6,6)
        (0b01, _) => {
            num_subsets = 2;
            transformed = true;
            ep_bits = 7;
            d_bits = [6, 6, 6];
            r[0] = bits(raw, 5, 11);
            g[0] = bits(raw, 15, 21);
            b[0] = bits(raw, 25, 31);
            r[1] = bits(raw, 35, 40);
            g[1] = bits(raw, 45, 50);
            b[1] = bits(raw, 55, 60);
            r[2] = bits(raw, 65, 70);
            g[2] = bits(raw, 41, 44) | (bits(raw, 24, 24) << 4) | (bits(raw, 2, 2) << 5);
            b[2] = bits(raw, 61, 64) | (bits(raw, 14, 14) << 4) | (bits(raw, 22, 22) << 5);
            r[3] = bits(raw, 71, 76);
            g[3] = bits(raw, 51, 54) | (bits(raw, 3, 4) << 4);
            b[3] = bits(raw, 12, 13)
                | (bits(raw, 23, 23) << 2)
                | (bits(raw, 32, 32) << 3)
                | (bits(raw, 34, 34) << 4)
                | (bits(raw, 33, 33) << 5);
            partition = bits(raw, 77, 81) as usize;
            idx_bit_start = 82;
        }
        // Mode 3 (0b00010): 2 分区, transformed, ep=11, d=(5,4,4)
        (_, 0b00010) => {
            num_subsets = 2;
            transformed = true;
            ep_bits = 11;
            d_bits = [5, 4, 4];
            r[0] = bits(raw, 5, 14) | (bits(raw, 40, 40) << 10);
            g[0] = bits(raw, 15, 24) | (bits(raw, 49, 49) << 10);
            b[0] = bits(raw, 25, 34) | (bits(raw, 59, 59) << 10);
            r[1] = bits(raw, 35, 39);
            g[1] = bits(raw, 45, 48);
            b[1] = bits(raw, 55, 58);
            r[2] = bits(raw, 65, 69);
            g[2] = bits(raw, 41, 44);
            b[2] = bits(raw, 61, 64);
            r[3] = bits(raw, 71, 75);
            g[3] = bits(raw, 51, 54);
            b[3] = bits(raw, 50, 50) | (bits(raw, 60, 60) << 1) | (bits(raw, 70, 70) << 2) | (bits(raw, 76, 76) << 3);
            partition = bits(raw, 77, 81) as usize;
            idx_bit_start = 82;
        }
        // Mode 4 (0b00110): 2 分区, transformed, ep=11, d=(4,5,4)
        (_, 0b00110) => {
            num_subsets = 2;
            transformed = true;
            ep_bits = 11;
            d_bits = [4, 5, 4];
            r[0] = bits(raw, 5, 14) | (bits(raw, 39, 39) << 10);
            g[0] = bits(raw, 15, 24) | (bits(raw, 50, 50) << 10);
            b[0] = bits(raw, 25, 34) | (bits(raw, 59, 59) << 10);
            r[1] = bits(raw, 35, 38);
            g[1] = bits(raw, 45, 49);
            b[1] = bits(raw, 55, 58);
            r[2] = bits(raw, 65, 68);
            g[2] = bits(raw, 41, 44) | (bits(raw, 75, 75) << 4);
            b[2] = bits(raw, 61, 64);
            r[3] = bits(raw, 71, 74);
            g[3] = bits(raw, 51, 54) | (bits(raw, 40, 40) << 4);
            b[3] = bits(raw, 69, 69) | (bits(raw, 60, 60) << 1) | (bits(raw, 70, 70) << 2) | (bits(raw, 76, 76) << 3);
            partition = bits(raw, 77, 81) as usize;
            idx_bit_start = 82;
        }
        // Mode 5 (0b01010): 2 分区, transformed, ep=11, d=(4,4,5)
        (_, 0b01010) => {
            num_subsets = 2;
            transformed = true;
            ep_bits = 11;
            d_bits = [4, 4, 5];
            r[0] = bits(raw, 5, 14) | (bits(raw, 39, 39) << 10);
            g[0] = bits(raw, 15, 24) | (bits(raw, 49, 49) << 10);
            b[0] = bits(raw, 25, 34) | (bits(raw, 60, 60) << 10);
            r[1] = bits(raw, 35, 38);
            g[1] = bits(raw, 45, 48);
            b[1] = bits(raw, 55, 59);
            r[2] = bits(raw, 65, 68);
            g[2] = bits(raw, 41, 44);
            b[2] = bits(raw, 61, 64) | (bits(raw, 40, 40) << 4);
            r[3] = bits(raw, 71, 74);
            g[3] = bits(raw, 51, 54);
            b[3] = bits(raw, 50, 50)
                | (bits(raw, 69, 69) << 1)
                | (bits(raw, 70, 70) << 2)
                | (bits(raw, 76, 76) << 3)
                | (bits(raw, 75, 75) << 4);
            partition = bits(raw, 77, 81) as usize;
            idx_bit_start = 82;
        }
        // Mode 6 (0b01110): 2 分区, transformed, ep=9, d=(5,5,5)
        (_, 0b01110) => {
            num_subsets = 2;
            transformed = true;
            ep_bits = 9;
            d_bits = [5, 5, 5];
            r[0] = bits(raw, 5, 13);
            g[0] = bits(raw, 15, 23);
            b[0] = bits(raw, 25, 33);
            r[1] = bits(raw, 35, 39);
            g[1] = bits(raw, 45, 49);
            b[1] = bits(raw, 55, 59);
            r[2] = bits(raw, 65, 69);
            g[2] = bits(raw, 41, 44) | (bits(raw, 24, 24) << 4);
            b[2] = bits(raw, 61, 64) | (bits(raw, 14, 14) << 4);
            r[3] = bits(raw, 71, 75);
            g[3] = bits(raw, 51, 54) | (bits(raw, 40, 40) << 4);
            b[3] = bits(raw, 50, 50)
                | (bits(raw, 60, 60) << 1)
                | (bits(raw, 70, 70) << 2)
                | (bits(raw, 76, 76) << 3)
                | (bits(raw, 34, 34) << 4);
            partition = bits(raw, 77, 81) as usize;
            idx_bit_start = 82;
        }
        // Mode 7 (0b10010): 2 分区, transformed, ep=8, d=(6,5,5)
        (_, 0b10010) => {
            num_subsets = 2;
            transformed = true;
            ep_bits = 8;
            d_bits = [6, 5, 5];
            r[0] = bits(raw, 5, 12);
            g[0] = bits(raw, 15, 22);
            b[0] = bits(raw, 25, 32);
            r[1] = bits(raw, 35, 40);
            g[1] = bits(raw, 45, 49);
            b[1] = bits(raw, 55, 59);
            r[2] = bits(raw, 65, 70);
            g[2] = bits(raw, 41, 44) | (bits(raw, 24, 24) << 4);
            b[2] = bits(raw, 61, 64) | (bits(raw, 14, 14) << 4);
            r[3] = bits(raw, 71, 76);
            g[3] = bits(raw, 51, 54) | (bits(raw, 13, 13) << 4);
            b[3] = bits(raw, 50, 50)
                | (bits(raw, 60, 60) << 1)
                | (bits(raw, 23, 23) << 2)
                | (bits(raw, 33, 33) << 3)
                | (bits(raw, 34, 34) << 4);
            partition = bits(raw, 77, 81) as usize;
            idx_bit_start = 82;
        }
        // Mode 8 (0b10110): 2 分区, transformed, ep=8, d=(5,6,5)
        (_, 0b10110) => {
            num_subsets = 2;
            transformed = true;
            ep_bits = 8;
            d_bits = [5, 6, 5];
            r[0] = bits(raw, 5, 12);
            g[0] = bits(raw, 15, 22);
            b[0] = bits(raw, 25, 32);
            r[1] = bits(raw, 35, 39);
            g[1] = bits(raw, 45, 50);
            b[1] = bits(raw, 55, 59);
            r[2] = bits(raw, 65, 69);
            g[2] = bits(raw, 41, 44) | (bits(raw, 24, 24) << 4) | (bits(raw, 23, 23) << 5);
            b[2] = bits(raw, 61, 64) | (bits(raw, 14, 14) << 4);
            r[3] = bits(raw, 71, 75);
            g[3] = bits(raw, 51, 54) | (bits(raw, 40, 40) << 4) | (bits(raw, 33, 33) << 5);
            b[3] = bits(raw, 13, 13)
                | (bits(raw, 60, 60) << 1)
                | (bits(raw, 70, 70) << 2)
                | (bits(raw, 76, 76) << 3)
                | (bits(raw, 34, 34) << 4);
            partition = bits(raw, 77, 81) as usize;
            idx_bit_start = 82;
        }
        // Mode 9 (0b11010): 2 分区, transformed, ep=8, d=(5,5,6)
        (_, 0b11010) => {
            num_subsets = 2;
            transformed = true;
            ep_bits = 8;
            d_bits = [5, 5, 6];
            r[0] = bits(raw, 5, 12);
            g[0] = bits(raw, 15, 22);
            b[0] = bits(raw, 25, 32);
            r[1] = bits(raw, 35, 39);
            g[1] = bits(raw, 45, 49);
            b[1] = bits(raw, 55, 60);
            r[2] = bits(raw, 65, 69);
            g[2] = bits(raw, 41, 44) | (bits(raw, 24, 24) << 4);
            b[2] = bits(raw, 61, 64) | (bits(raw, 14, 14) << 4) | (bits(raw, 23, 23) << 5);
            r[3] = bits(raw, 71, 75);
            g[3] = bits(raw, 51, 54) | (bits(raw, 40, 40) << 4);
            b[3] = bits(raw, 50, 50)
                | (bits(raw, 13, 13) << 1)
                | (bits(raw, 70, 70) << 2)
                | (bits(raw, 76, 76) << 3)
                | (bits(raw, 34, 34) << 4)
                | (bits(raw, 33, 33) << 5);
            partition = bits(raw, 77, 81) as usize;
            idx_bit_start = 82;
        }
        // Mode 10 (0b11110): 2 分区, untransformed, ep=6
        (_, 0b11110) => {
            num_subsets = 2;
            transformed = false;
            ep_bits = 6;
            d_bits = [6, 6, 6];
            r[0] = bits(raw, 5, 10);
            g[0] = bits(raw, 15, 20);
            b[0] = bits(raw, 25, 30);
            r[1] = bits(raw, 35, 40);
            g[1] = bits(raw, 45, 50);
            b[1] = bits(raw, 55, 60);
            r[2] = bits(raw, 65, 70);
            g[2] = bits(raw, 41, 44) | (bits(raw, 24, 24) << 4) | (bits(raw, 21, 21) << 5);
            b[2] = bits(raw, 61, 64) | (bits(raw, 14, 14) << 4) | (bits(raw, 22, 22) << 5);
            r[3] = bits(raw, 71, 76);
            g[3] = bits(raw, 51, 54) | (bits(raw, 11, 11) << 4) | (bits(raw, 31, 31) << 5);
            b[3] = bits(raw, 12, 13)
                | (bits(raw, 23, 23) << 2)
                | (bits(raw, 32, 32) << 3)
                | (bits(raw, 34, 34) << 4)
                | (bits(raw, 33, 33) << 5);
            partition = bits(raw, 77, 81) as usize;
            idx_bit_start = 82;
        }
        // Mode 11 (0b00011): 1 分区, untransformed, ep=10
        (_, 0b00011) => {
            num_subsets = 1;
            transformed = false;
            ep_bits = 10;
            d_bits = [10, 10, 10];
            r[0] = bits(raw, 5, 14);
            g[0] = bits(raw, 15, 24);
            b[0] = bits(raw, 25, 34);
            r[1] = bits(raw, 35, 44);
            g[1] = bits(raw, 45, 54);
            b[1] = bits(raw, 55, 64);
            partition = 0;
            idx_bit_start = 65;
        }
        // Mode 12 (0b00111): 1 分区, transformed, ep=11, d=(9,9,9)
        (_, 0b00111) => {
            num_subsets = 1;
            transformed = true;
            ep_bits = 11;
            d_bits = [9, 9, 9];
            r[0] = bits(raw, 5, 14) | (bits(raw, 44, 44) << 10);
            g[0] = bits(raw, 15, 24) | (bits(raw, 54, 54) << 10);
            b[0] = bits(raw, 25, 34) | (bits(raw, 64, 64) << 10);
            r[1] = bits(raw, 35, 43);
            g[1] = bits(raw, 45, 53);
            b[1] = bits(raw, 55, 63);
            partition = 0;
            idx_bit_start = 65;
        }
        // Mode 13 (0b01011): 1 分区, transformed, ep=12, d=(8,8,8)
        (_, 0b01011) => {
            num_subsets = 1;
            transformed = true;
            ep_bits = 12;
            d_bits = [8, 8, 8];
            r[0] = bits(raw, 5, 14) | (bits_rev(raw, 43, 44) << 10);
            g[0] = bits(raw, 15, 24) | (bits_rev(raw, 53, 54) << 10);
            b[0] = bits(raw, 25, 34) | (bits_rev(raw, 63, 64) << 10);
            r[1] = bits(raw, 35, 42);
            g[1] = bits(raw, 45, 52);
            b[1] = bits(raw, 55, 62);
            partition = 0;
            idx_bit_start = 65;
        }
        // Mode 14 (0b01111): 1 分区, transformed, ep=16, d=(4,4,4)
        (_, 0b01111) => {
            num_subsets = 1;
            transformed = true;
            ep_bits = 16;
            d_bits = [4, 4, 4];
            r[0] = bits(raw, 5, 14) | (bits_rev(raw, 39, 44) << 10);
            g[0] = bits(raw, 15, 24) | (bits_rev(raw, 49, 54) << 10);
            b[0] = bits(raw, 25, 34) | (bits_rev(raw, 59, 64) << 10);
            r[1] = bits(raw, 35, 38);
            g[1] = bits(raw, 45, 48);
            b[1] = bits(raw, 55, 58);
            partition = 0;
            idx_bit_start = 65;
        }
        // 保留/非法模式按规范输出 0
        _ => {
            *out = [[0.0, 0.0, 0.0, 1.0]; 16];
            return;
        }
    }

    let ep_count = num_subsets * 2;
    if signed {
        r[0] = sign_extend(r[0], ep_bits);
        g[0] = sign_extend(g[0], ep_bits);
        b[0] = sign_extend(b[0], ep_bits);
    }

    let mask = (1i32 << ep_bits) - 1;
    if transformed {
        for i in 1..ep_count {
            r[i] = (r[0] + sign_extend(r[i], d_bits[0])) & mask;
            g[i] = (g[0] + sign_extend(g[i], d_bits[1])) & mask;
            b[i] = (b[0] + sign_extend(b[i], d_bits[2])) & mask;
            if signed {
                r[i] = sign_extend(r[i], ep_bits);
                g[i] = sign_extend(g[i], ep_bits);
                b[i] = sign_extend(b[i], ep_bits);
            }
        }
    } else if signed {
        for i in 1..ep_count {
            r[i] = sign_extend(r[i], ep_bits);
            g[i] = sign_extend(g[i], ep_bits);
            b[i] = sign_extend(b[i], ep_bits);
        }
    }

    for i in 0..ep_count {
        r[i] = unquantize_bc6h(r[i], ep_bits, signed);
        g[i] = unquantize_bc6h(g[i], ep_bits, signed);
        b[i] = unquantize_bc6h(b[i], ep_bits, signed);
    }

    let idx_bits = if num_subsets == 1 { 4u32 } else { 3u32 };
    let anchor2 = if num_subsets == 2 { ANCHOR_2[partition] as usize } else { usize::MAX };
    let mut bit_cursor = idx_bit_start;

    for (i, px) in out.iter_mut().enumerate() {
        let is_anchor = i == 0 || i == anchor2;
        let nbits = if is_anchor { idx_bits - 1 } else { idx_bits };
        let idx = bits(raw, bit_cursor, bit_cursor + nbits - 1) as usize;
        bit_cursor += nbits;

        let subset = if num_subsets == 1 { 0 } else { usize::from(PARTITION_TABLE_2[partition][i]) };
        let e0 = subset * 2;
        let e1 = e0 + 1;
        let w = i32::from(if idx_bits == 4 { WEIGHTS_4[idx] } else { WEIGHTS_3[idx] });

        let cr = ((64 - w) * r[e0] + w * r[e1] + 32) >> 6;
        let cg = ((64 - w) * g[e0] + w * g[e1] + 32) >> 6;
        let cb = ((64 - w) * b[e0] + w * b[e1] + 32) >> 6;

        *px = [
            f16_bits_to_f32(finish_unquantize_bc6h(cr, signed)),
            f16_bits_to_f32(finish_unquantize_bc6h(cg, signed)),
            f16_bits_to_f32(finish_unquantize_bc6h(cb, signed)),
            1.0,
        ];
    }
}

/// 解码整张 BC6H 压缩贴图为浮点 RGBA `[f32; 4]` 数组
pub(crate) fn decode_bc6h_rgba_f32(width: u32, height: u32, signed: bool, src: &[u8]) -> Result<Vec<[f32; 4]>, String> {
    let w = width as usize;
    let h = height as usize;
    let bx_count = w.div_ceil(4);
    let by_count = h.div_ceil(4);
    let expected = bx_count
        .checked_mul(by_count)
        .and_then(|n| n.checked_mul(16))
        .ok_or_else(|| "BC6H 压缩纹理尺寸溢出".to_owned())?;
    if src.len() < expected {
        return Err(format!("BC6H 块数据不足：需要至少 {expected} 字节，实际 {} 字节", src.len()));
    }
    let out_len = w.checked_mul(h).ok_or_else(|| "BC6H 解码缓冲尺寸溢出".to_owned())?;
    let mut out = vec![[0.0_f32, 0.0, 0.0, 1.0]; out_len];
    let mut pixels = [[0.0_f32; 4]; 16];
    let mut off = 0usize;
    for by in 0..by_count {
        for bx in 0..bx_count {
            decode_bc6h_block(&src[off..off + 16], signed, &mut pixels);
            off += 16;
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
                    out[y * w + x] = pixels[py * 4 + px];
                }
            }
        }
    }
    Ok(out)
}
