//! 框架自己的 FLAC 解码：一个包是一帧。
//! 帧头、常量 / 原样 / 固定预测 / 线性预测四种子帧、Rice 残差、左右 / 中侧声道去相关、多余的低位，都按格式规定做；
//! 帧尾的 CRC-16 校验，坏帧报错。帧头的解析和两种 CRC 也给 `.flac` 文件的解封装用（找帧的边界）。

use super::AudioDecoder;
use crate::error::MediaError;
use crate::frame::AudioBuffer;
use crate::info::{AudioTrackInfo, Codec};
use crate::packet::Packet;

/// 流信息（STREAMINFO）里要的
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct StreamInfo {
    pub(crate) min_block: u16,
    pub(crate) max_block: u16,
    pub(crate) sample_rate: u32,
    pub(crate) channels: u16,
    pub(crate) bits: u16,
    /// 总样本数（每声道）；0 是不知道
    pub(crate) total: u64,
}

/// 解析 34 字节的 STREAMINFO
pub(crate) fn parse_stream_info(b: &[u8]) -> Option<StreamInfo> {
    if b.len() < 18 {
        return None;
    }
    let packed = u64::from_be_bytes(b[10..18].try_into().ok()?);
    let info = StreamInfo {
        min_block: u16::from_be_bytes([b[0], b[1]]),
        max_block: u16::from_be_bytes([b[2], b[3]]),
        sample_rate: (packed >> 44) as u32,
        channels: ((packed >> 41) & 7) as u16 + 1,
        bits: ((packed >> 36) & 31) as u16 + 1,
        total: packed & 0xF_FFFF_FFFF,
    };
    (info.sample_rate > 0 && info.bits >= 4).then_some(info)
}

/// 解码器配置里找 STREAMINFO：可以是它本身（34 字节），也可以是带块头的元数据块（MP4 的 `dfLa`），
/// 前面还可以有 `fLaC`（Matroska 的 CodecPrivate）
pub(crate) fn stream_info_from_config(config: &[u8]) -> Option<StreamInfo> {
    let blocks = config.strip_prefix(b"fLaC").unwrap_or(config);
    if blocks.len() == 34 {
        return parse_stream_info(blocks);
    }
    let mut at = 0;
    while at + 4 <= blocks.len() {
        let (kind, len) = (blocks[at] & 0x7f, u32::from_be_bytes([0, blocks[at + 1], blocks[at + 2], blocks[at + 3]]) as usize);
        if kind == 0 {
            return parse_stream_info(blocks.get(at + 4..at + 4 + len)?);
        }
        if blocks[at] & 0x80 != 0 {
            break;
        }
        at += 4 + len;
    }
    None
}

pub(super) fn decoder(track: &AudioTrackInfo) -> Result<Box<dyn AudioDecoder>, MediaError> {
    if track.codec != Codec::Flac {
        return Err(MediaError::unsupported(track.codec, "不是 FLAC"));
    }
    let info = stream_info_from_config(&track.config).ok_or_else(|| MediaError::invalid("FLAC 缺少流信息（STREAMINFO）"))?;
    Ok(Box::new(FlacDecoder { info, channels: Vec::new() }))
}

struct FlacDecoder {
    info: StreamInfo,
    /// 每个声道的样本（复用，不每帧分配）
    channels: Vec<Vec<i64>>,
}

impl AudioDecoder for FlacDecoder {
    fn info(&self) -> crate::DecoderInfo {
        crate::DecoderInfo { name: "FLAC", hardware_accelerated: Some(false) }
    }

    fn decode(&mut self, packet: &Packet, out: &mut dyn FnMut(AudioBuffer)) -> Result<(), MediaError> {
        if packet.data.is_empty() {
            return Ok(());
        }
        let frame = decode_frame(&packet.data, &self.info, &mut self.channels)?;
        let scale = 1.0 / (1u64 << (frame.bits - 1)) as f32;
        let mut samples = Vec::with_capacity(frame.block * self.channels.len());
        for i in 0..frame.block {
            for ch in &self.channels {
                samples.push(ch[i] as f32 * scale);
            }
        }
        out(AudioBuffer::new(packet.pts, frame.sample_rate, self.channels.len() as u16, samples)?);
        Ok(())
    }

    fn drain(&mut self, _: &mut dyn FnMut(AudioBuffer)) -> Result<(), MediaError> {
        Ok(())
    }

    fn reset(&mut self) {}
}

// ---------- 帧头 ----------

/// 声道怎么放
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Layout {
    /// 各自独立，几个声道
    Independent(u16),
    LeftSide,
    SideRight,
    MidSide,
}

/// 解出来的帧头
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct FrameHeader {
    /// 帧号（固定块大小）或者第一个样本的序号（可变块大小）
    pub(crate) number: u64,
    pub(crate) variable: bool,
    pub(crate) block: usize,
    pub(crate) sample_rate: Option<u32>,
    layout: Layout,
    pub(crate) bits: Option<u16>,
    /// 帧头占几个字节（含 CRC-8）
    pub(crate) len: usize,
}

impl FrameHeader {
    pub(crate) fn channels(&self) -> u16 {
        match self.layout {
            Layout::Independent(n) => n,
            _ => 2,
        }
    }

    /// 第一个样本的序号（固定块大小时按流信息的块大小乘帧号）
    pub(crate) fn first_sample(&self, info: &StreamInfo) -> u64 {
        if self.variable { self.number } else { self.number * u64::from(info.max_block.max(1)) }
    }
}

/// 从 `b` 的开头解帧头，校验 CRC-8；不是合法的帧头时是 `None`
pub(crate) fn parse_header(b: &[u8]) -> Option<FrameHeader> {
    if b.len() < 6 || b[0] != 0xFF || b[1] & 0xFE != 0xF8 {
        return None;
    }
    let variable = b[1] & 1 == 1;
    let (block_code, rate_code) = (b[2] >> 4, b[2] & 15);
    let (layout_code, size_code) = (b[3] >> 4, (b[3] >> 1) & 7);
    if b[3] & 1 != 0 || rate_code == 15 || size_code == 3 || layout_code > 10 {
        return None;
    }
    // 帧号或样本序号：类似 UTF-8 的变长写法
    let lead = b[4];
    let extra = lead.leading_ones() as usize;
    if extra == 1 || extra > 7 {
        return None;
    }
    let mut number = u64::from(if extra == 0 { lead } else { lead & (0x7f >> extra) });
    let mut at = 5;
    for _ in 1..extra.max(1) {
        let c = *b.get(at)?;
        if c & 0xC0 != 0x80 {
            return None;
        }
        number = number << 6 | u64::from(c & 0x3f);
        at += 1;
    }
    let mut read = |n: usize| -> Option<u32> {
        let v = b.get(at..at + n)?.iter().fold(0u32, |acc, &x| acc << 8 | u32::from(x));
        at += n;
        Some(v)
    };
    let block = match block_code {
        0 => return None,
        1 => 192,
        2..=5 => 576 << (block_code - 2),
        6 => read(1)? as usize + 1,
        7 => read(2)? as usize + 1,
        _ => 256 << (block_code - 8),
    };
    let sample_rate = match rate_code {
        0 => None,
        1 => Some(88_200),
        2 => Some(176_400),
        3 => Some(192_000),
        4 => Some(8_000),
        5 => Some(16_000),
        6 => Some(22_050),
        7 => Some(24_000),
        8 => Some(32_000),
        9 => Some(44_100),
        10 => Some(48_000),
        11 => Some(96_000),
        12 => Some(read(1)? * 1000),
        13 => Some(read(2)?),
        _ => Some(read(2)? * 10),
    };
    let crc = *b.get(at)?;
    if crc8(&b[..at]) != crc {
        return None;
    }
    let layout = match layout_code {
        8 => Layout::LeftSide,
        9 => Layout::SideRight,
        10 => Layout::MidSide,
        n => Layout::Independent(u16::from(n) + 1),
    };
    let bits = [None, Some(8), Some(12), None, Some(16), Some(20), Some(24), Some(32)][usize::from(size_code)];
    Some(FrameHeader { number, variable, block, sample_rate, layout, bits, len: at + 1 })
}

/// 帧头用的 CRC-8（多项式 0x07）
pub(crate) fn crc8(data: &[u8]) -> u8 {
    data.iter().fold(0u8, |mut crc, &b| {
        crc ^= b;
        for _ in 0..8 {
            crc = if crc & 0x80 != 0 { crc << 1 ^ 0x07 } else { crc << 1 };
        }
        crc
    })
}

/// 整帧用的 CRC-16（多项式 0x8005）；连同帧尾存的 CRC 一起算，对的帧结果是 0
pub(crate) fn crc16(data: &[u8]) -> u16 {
    data.iter().fold(0u16, |mut crc, &b| {
        crc ^= u16::from(b) << 8;
        for _ in 0..8 {
            crc = if crc & 0x8000 != 0 { crc << 1 ^ 0x8005 } else { crc << 1 };
        }
        crc
    })
}

// ---------- 帧 ----------

struct Decoded {
    block: usize,
    sample_rate: u32,
    bits: u16,
}

fn decode_frame(data: &[u8], info: &StreamInfo, channels: &mut Vec<Vec<i64>>) -> Result<Decoded, MediaError> {
    let bad = |what: &str| MediaError::decode(format!("FLAC 帧坏了：{what}"));
    let header = parse_header(data).ok_or_else(|| bad("帧头"))?;
    if data.len() < header.len + 2 || crc16(data) != 0 {
        return Err(bad("CRC-16 不对"));
    }
    let bits = header.bits.unwrap_or(info.bits);
    let sample_rate = header.sample_rate.unwrap_or(info.sample_rate);
    let n = usize::from(header.channels());
    channels.resize_with(n, Vec::new);
    let mut r = BitReader::new(&data[header.len..data.len() - 2]);
    for (ch, samples) in channels.iter_mut().enumerate() {
        // 侧声道（左右之差）多一位
        let side = matches!((header.layout, ch), (Layout::LeftSide, 1) | (Layout::SideRight, 0) | (Layout::MidSide, 1));
        samples.clear();
        decode_subframe(&mut r, header.block, u32::from(bits) + u32::from(side), samples).ok_or_else(|| bad("子帧"))?;
    }
    if let [a, b] = &mut channels[..] {
        for i in 0..header.block {
            let (x, y) = (a[i], b[i]);
            match header.layout {
                Layout::LeftSide => b[i] = x.wrapping_sub(y),
                Layout::SideRight => a[i] = x.wrapping_add(y),
                Layout::MidSide => {
                    let mid = x.wrapping_shl(1) | (y & 1);
                    a[i] = mid.wrapping_add(y) >> 1;
                    b[i] = mid.wrapping_sub(y) >> 1;
                }
                Layout::Independent(_) => break,
            }
        }
    }
    Ok(Decoded { block: header.block, sample_rate, bits })
}

/// 一个声道的子帧；样本放进 `out`
fn decode_subframe(r: &mut BitReader, block: usize, bits: u32, out: &mut Vec<i64>) -> Option<()> {
    if r.bits(1)? != 0 {
        return None;
    }
    let kind = r.bits(6)?;
    // 多余的低位（这个声道的样本都是某个 2 的幂的倍数）：先按少几位解，最后左移回去
    let wasted = if r.bits(1)? == 1 { r.unary()? + 1 } else { 0 };
    let bits = bits.checked_sub(wasted).filter(|b| *b > 0)?;
    match kind {
        0 => {
            let v = r.signed(bits)?;
            out.resize(block, v);
        }
        1 => {
            for _ in 0..block {
                out.push(r.signed(bits)?);
            }
        }
        8..=12 => {
            let order = (kind - 8) as usize;
            for _ in 0..order {
                out.push(r.signed(bits)?);
            }
            residual(r, block, order, out)?;
            restore_fixed(out, order);
        }
        32..=63 => {
            let order = (kind - 31) as usize;
            for _ in 0..order {
                out.push(r.signed(bits)?);
            }
            let precision = r.bits(4)? + 1;
            if precision == 16 {
                return None;
            }
            let shift = r.signed(5)?;
            if shift < 0 {
                return None;
            }
            let coefs: Vec<i64> = (0..order).map(|_| r.signed(precision)).collect::<Option<_>>()?;
            residual(r, block, order, out)?;
            restore_lpc(out, &coefs, shift as u32);
        }
        _ => return None,
    }
    if out.len() != block {
        return None;
    }
    if wasted > 0 {
        for s in out.iter_mut() {
            *s = s.wrapping_shl(wasted);
        }
    }
    Some(())
}

/// Rice 编码的残差：分成 2^order 段，每段一个参数（或者"转义"成原样的定长数）
fn residual(r: &mut BitReader, block: usize, predictor: usize, out: &mut Vec<i64>) -> Option<()> {
    let (param_bits, escape) = match r.bits(2)? {
        0 => (4, 15),
        1 => (5, 31),
        _ => return None,
    };
    let order = r.bits(4)?;
    let partitions = 1usize << order;
    let per = block >> order;
    if per < predictor || per << order != block {
        return None;
    }
    for p in 0..partitions {
        let count = if p == 0 { per - predictor } else { per };
        let k = r.bits(param_bits)?;
        if k == escape {
            let raw = r.bits(5)?;
            for _ in 0..count {
                out.push(if raw == 0 { 0 } else { r.signed(raw)? });
            }
        } else {
            for _ in 0..count {
                let q = u64::from(r.unary()?);
                let u = q << k | u64::from(r.bits(k)?);
                out.push((u >> 1) as i64 ^ -((u & 1) as i64));
            }
        }
    }
    Some(())
}

/// 固定预测：残差加回 0 到 4 阶的差分
fn restore_fixed(s: &mut [i64], order: usize) {
    for i in order..s.len() {
        let pred = match order {
            0 => 0,
            1 => s[i - 1],
            2 => s[i - 1].wrapping_mul(2).wrapping_sub(s[i - 2]),
            3 => s[i - 1].wrapping_mul(3).wrapping_sub(s[i - 2].wrapping_mul(3)).wrapping_add(s[i - 3]),
            _ => s[i - 1].wrapping_mul(4).wrapping_sub(s[i - 2].wrapping_mul(6)).wrapping_add(s[i - 3].wrapping_mul(4)).wrapping_sub(s[i - 4]),
        };
        s[i] = s[i].wrapping_add(pred);
    }
}

/// 线性预测：残差加回前 `coefs.len()` 个样本的加权和（右移 `shift`）
fn restore_lpc(s: &mut [i64], coefs: &[i64], shift: u32) {
    let order = coefs.len();
    for i in order..s.len() {
        let sum = coefs.iter().enumerate().fold(0i64, |acc, (j, &c)| acc.wrapping_add(c.wrapping_mul(s[i - 1 - j])));
        s[i] = s[i].wrapping_add(sum >> shift);
    }
}

/// 高位在前读位
struct BitReader<'a> {
    data: &'a [u8],
    bit: usize,
}

impl<'a> BitReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, bit: 0 }
    }

    /// 读 `n`（0..=40）位无符号数
    fn raw(&mut self, n: u32) -> Option<u64> {
        if n == 0 {
            return Some(0);
        }
        if n > 40 || self.bit + n as usize > self.data.len() * 8 {
            return None;
        }
        let mut v = 0u64;
        let mut left = n;
        while left > 0 {
            // 一次取当前字节里能取的几位
            let byte = self.data[self.bit / 8];
            let offset = (self.bit % 8) as u32;
            let take = (8 - offset).min(left);
            let chunk = (byte >> (8 - offset - take)) & ((1u16 << take) - 1) as u8;
            v = v << take | u64::from(chunk);
            self.bit += take as usize;
            left -= take;
        }
        Some(v)
    }

    /// 读 `n`（0..=32）位无符号数
    fn bits(&mut self, n: u32) -> Option<u32> {
        self.raw(n.min(32)).map(|v| v as u32)
    }

    /// 读 `n`（最多 33：32 位声音的侧声道）位有符号数（补码）
    fn signed(&mut self, n: u32) -> Option<i64> {
        let v = self.raw(n)? as i64;
        Some(if n > 0 && v >> (n - 1) & 1 == 1 { v - (1 << n) } else { v })
    }

    /// 一串 0 之后的 1：返回 0 的个数
    fn unary(&mut self) -> Option<u32> {
        let mut n = 0;
        loop {
            let byte = *self.data.get(self.bit / 8)?;
            // 这个字节剩下的位里第一个 1
            let rest = byte << (self.bit % 8);
            if rest != 0 {
                let z = rest.leading_zeros();
                n += z;
                self.bit += z as usize + 1;
                return Some(n);
            }
            let left = 8 - self.bit % 8;
            n += left as u32;
            self.bit += left;
        }
    }
}
