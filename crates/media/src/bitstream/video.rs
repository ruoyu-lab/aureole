//! MP4、Matroska 和 MPEG-TS 共用的参数集和静态 SEI。只读取色彩描述需要的字段。
//! 可选信息损坏时仍保留容器的声明，所有变长循环都受码流长度或语法上限约束。

use crate::{Codec, ColorInfo, ColorPrimaries, HdrMetadata, MasteringDisplay, MatrixCoefficients, TransferFunction};

struct Bits {
    bytes: Vec<u8>,
    bit: usize,
}

impl Bits {
    fn take(&mut self, n: usize) -> Option<u32> {
        let mut value = 0;
        for _ in 0..n {
            let bit = (self.bytes.get(self.bit / 8)? >> (7 - self.bit % 8)) & 1;
            self.bit += 1;
            value = (value << 1) | u32::from(bit);
        }
        Some(value)
    }

    fn ue(&mut self) -> Option<u32> {
        let mut zeros = 0;
        while self.take(1)? == 0 {
            zeros += 1;
            if zeros > 30 { return None; }
        }
        Some((1 << zeros) - 1 + self.take(zeros)?)
    }

    fn scaling(&mut self, size: usize) -> Option<()> {
        let (mut last, mut next) = (8i64, 8i64);
        for _ in 0..size {
            if next != 0 {
                let code = i64::from(self.ue()?);
                let delta = if code % 2 == 0 { -code / 2 } else { (code + 1) / 2 };
                next = (last + delta).rem_euclid(256);
            }
            if next != 0 { last = next; }
        }
        Some(())
    }
}

fn rbsp(data: &[u8]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(data.len());
    let mut zeros = 0;
    for &b in data {
        if zeros >= 2 && b == 3 { zeros = 0; continue; }
        zeros = if b == 0 { zeros + 1 } else { 0 };
        bytes.push(b);
    }
    bytes
}

pub(crate) fn avc_sps(sps: &[u8]) -> Option<(u32, u32, ColorInfo)> {
    let mut r = Bits { bytes: rbsp(sps.get(4..)?), bit: 0 };
    r.ue()?;
    let mut chroma = 1;
    if matches!(sps[1], 44 | 83 | 86 | 100 | 110 | 118 | 122 | 128 | 134 | 135 | 138 | 139 | 144 | 244) {
        chroma = r.ue()?;
        if chroma > 3 { return None; }
        if chroma == 3 && r.take(1)? == 1 { chroma = 0; }
        r.ue()?;
        r.ue()?;
        r.take(1)?;
        if r.take(1)? == 1 {
            for i in 0..if chroma == 3 { 12 } else { 8 } {
                if r.take(1)? == 1 { r.scaling(if i < 6 { 16 } else { 64 })?; }
            }
        }
    }
    r.ue()?;
    match r.ue()? {
        0 => { r.ue()?; }
        1 => {
            r.take(1)?;
            r.ue()?;
            r.ue()?;
            let n = r.ue()?;
            if n > 255 { return None; }
            for _ in 0..n { r.ue()?; }
        }
        2 => {}
        _ => return None,
    }
    r.ue()?;
    r.take(1)?;
    let mut width = (r.ue()? + 1).checked_mul(16)?;
    let rows = r.ue()? + 1;
    let factor = 2 - r.take(1)?;
    let mut height = rows.checked_mul(16 * factor)?;
    if factor == 2 { r.take(1)?; }
    r.take(1)?;
    if r.take(1)? == 1 {
        let x = if matches!(chroma, 1 | 2) { 2 } else { 1 };
        let y = if chroma == 1 { 2 } else { 1 } * factor;
        width = width.checked_sub((r.ue()? + r.ue()?).checked_mul(x)?)?;
        height = height.checked_sub((r.ue()? + r.ue()?).checked_mul(y)?)?;
    }
    let color = r.vui().unwrap_or_default();
    (width > 0 && height > 0 && width <= 32768 && height <= 32768).then_some((width, height, color))
}

impl Bits {
    fn skip(&mut self, bits: usize) -> Option<()> {
        self.bit = self.bit.checked_add(bits)?;
        (self.bit <= self.bytes.len() * 8).then_some(())
    }

    fn flag(&mut self) -> Option<bool> { Some(self.take(1)? != 0) }

    // AVC 和 HEVC 的 VUI 从宽高比到 colour_description 使用相同的语法。
    fn vui(&mut self) -> Option<ColorInfo> {
        if !self.flag()? { return None; }
        if self.flag()? && self.take(8)? == 255 { self.skip(32)?; }
        if self.flag()? { self.skip(1)?; }
        if !self.flag()? { return None; }
        self.skip(3)?;
        let full = self.flag()?;
        if !self.flag()? { return Some(ColorInfo { full_range: full, ..ColorInfo::default() }); }
        Some(ColorInfo::from_codes(self.take(8)? as u16, self.take(8)? as u16, self.take(8)? as u16, full))
    }

    fn hevc_scaling(&mut self) -> Option<()> {
        for size in 0..4 {
            for _ in 0..if size == 3 { 2 } else { 6 } {
                if !self.flag()? { self.ue()?; continue; }
                if size > 1 { self.ue()?; }
                for _ in 0..if size == 0 { 16 } else { 64 } { self.ue()?; }
            }
        }
        Some(())
    }

    fn references(&mut self, poc_bits: usize) -> Option<()> {
        let sets = self.ue()?;
        if sets > 64 { return None; }
        let mut previous = 0;
        for i in 0..sets {
            if i != 0 && self.flag()? {
                self.skip(1)?;
                self.ue()?;
                let mut n = 0;
                for _ in 0..=previous {
                    if self.flag()? || self.flag()? { n += 1; }
                }
                previous = n;
            } else {
                previous = self.ue()?.checked_add(self.ue()?)?;
                if previous > 32 { return None; }
                for _ in 0..previous { self.ue()?; self.skip(1)?; }
            }
        }
        if self.flag()? {
            let n = self.ue()?;
            if n > 32 { return None; }
            self.skip(n as usize * (poc_bits + 1))?;
        }
        Some(())
    }
}

fn hevc_sps(sps: &[u8]) -> Option<ColorInfo> {
    let mut r = Bits { bytes: rbsp(sps.get(2..)?), bit: 0 };
    r.skip(4)?;
    let layers = r.take(3)?;
    r.skip(1 + 96)?; // temporal_id_nesting_flag、general_profile_tier_level
    if layers > 0 {
        let mut extra = 0;
        for _ in 0..layers {
            if r.flag()? { extra += 88; }
            if r.flag()? { extra += 8; }
        }
        r.skip((8 - layers as usize) * 2 + extra)?;
    }
    r.ue()?;
    if r.ue()? == 3 { r.skip(1)?; }
    r.ue()?;
    r.ue()?;
    if r.flag()? { for _ in 0..4 { r.ue()?; } }
    r.ue()?;
    r.ue()?;
    let poc = r.ue()? + 4;
    if poc > 16 { return None; }
    let first = if r.flag()? { 0 } else { layers };
    for _ in first..=layers { r.ue()?; r.ue()?; r.ue()?; }
    for _ in 0..6 { r.ue()?; }
    if r.flag()? && r.flag()? { r.hevc_scaling()?; }
    r.skip(2)?;
    if r.flag()? { r.skip(8)?; r.ue()?; r.ue()?; r.skip(1)?; }
    r.references(poc as usize)?;
    r.skip(2)?;
    r.vui()
}

fn sei_number(data: &mut &[u8]) -> Option<usize> {
    let mut n = 0;
    loop {
        let (byte, rest) = data.split_first()?;
        *data = rest;
        n += usize::from(*byte);
        if *byte != 255 { return Some(n); }
    }
}

fn sei(bytes: &[u8], hdr: &mut HdrMetadata) -> Option<()> {
    if bytes.len() > 65_535 { return None; }
    let body = rbsp(bytes);
    let mut data = body.as_slice();
    while data.len() > 1 {
        let tag = sei_number(&mut data)?;
        let size = sei_number(&mut data)?;
        let (payload, rest) = data.split_at_checked(size)?;
        match tag {
            137 => hdr.mastering = MasteringDisplay::parse(payload).or(hdr.mastering),
            144 => hdr.read_light(payload),
            _ => {}
        }
        data = rest;
    }
    Some(())
}

pub(super) fn nal<'a>(data: &mut &'a [u8], width: usize) -> Option<&'a [u8]> {
    let (header, rest) = data.split_at_checked(width)?;
    let len = header.iter().fold(0usize, |n, &b| (n << 8) | usize::from(b));
    let (unit, tail) = rest.split_at_checked(len)?;
    *data = tail;
    Some(unit)
}

/// 一些片源把静态 SEI 放在关键帧的图像数据前。只扫描头部，不复制图像负载。
pub(crate) fn supplement_packet(color: &mut ColorInfo, codec: Codec, width: u8, mut data: &[u8]) {
    if !matches!(codec, Codec::H264 | Codec::Hevc) || !(1..=4).contains(&width) || !color.is_hdr() { return; }
    let meta = color.hdr;
    if meta.mastering.is_some() && meta.max_cll.is_some() && meta.max_fall.is_some() { return; }
    let mut hdr = HdrMetadata::default();
    while let Some(unit) = nal(&mut data, width.into()) {
        let Some(&header) = unit.first() else { break };
        if codec == Codec::Hevc {
            match (header >> 1) & 63 {
                0..=31 => break,
                39 if unit.len() > 2 => { sei(&unit[2..], &mut hdr); }
                _ => {}
            }
        } else {
            match header & 31 {
                1..=5 => break,
                6 => { sei(&unit[1..], &mut hdr); }
                _ => {}
            }
        }
    }
    color.hdr.supplement(hdr);
}

fn hevc_config(config: &[u8], hdr: &mut HdrMetadata) -> Option<ColorInfo> {
    let mut data = config.get(23..)?;
    let mut color = None;
    for _ in 0..config[22] {
        let (head, rest) = data.split_at_checked(3)?;
        data = rest;
        for _ in 0..u16::from_be_bytes([head[1], head[2]]) {
            let unit = nal(&mut data, 2)?;
            match head[0] & 63 {
                33 if color.is_none() => color = hevc_sps(unit),
                39 | 40 if unit.len() > 2 => { sei(&unit[2..], hdr); }
                _ => {}
            }
        }
    }
    color
}

pub(crate) fn supplement(color: &mut ColorInfo, codec: Codec, config: &[u8], range_known: bool) {
    let mut hdr = HdrMetadata::default();
    let extra = match codec {
        Codec::Hevc => hevc_config(config, &mut hdr),
        Codec::H264 if config.get(5).is_some_and(|n| n & 31 != 0) => {
            let mut data = &config[6..];
            nal(&mut data, 2).and_then(avc_sps).map(|(_, _, c)| c)
        }
        Codec::Vp9 if config.len() >= 10 => Some(ColorInfo::from_codes(config[7].into(), config[8].into(), config[9].into(), config[6] & 1 != 0)),
        _ => None,
    };
    color.hdr.supplement(hdr);
    if let Some(extra) = extra {
        if color.primaries == ColorPrimaries::Unspecified { color.primaries = extra.primaries; }
        if color.transfer == TransferFunction::Unspecified { color.transfer = extra.transfer; }
        if color.matrix == MatrixCoefficients::Unspecified { color.matrix = extra.matrix; }
        if !range_known { color.full_range = extra.full_range; }
    }
}
