//! 样本表：每个样本在文件里的位置、大小、解码时间、显示时间偏移、是不是关键帧。
//!
//! 普通 MP4 的样本表压缩着存（`stts` 时长、`ctts` 偏移、`stsc` 样本到块、`stsz` 大小、`stco` 块的位置、`stss` 关键帧），
//! 打开时一次展开成一张表；分片 MP4 的每个分片（`moof` 里的 `trun`）接在后面。

use super::reader::{Reader, find};
use crate::error::MediaError;

/// 一个样本
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Sample {
    pub(super) offset: u64,
    pub(super) size: u32,
    /// 解码时间（轨道的时间单位）
    pub(super) dts: i64,
    pub(super) duration: u32,
    /// 显示时间 = 解码时间 + 它（B 帧重排时不是零）
    pub(super) cts: i32,
    pub(super) sync: bool,
}

/// 展开的样本表最多多少个样本：防止坏文件声明一个巨大的个数把内存吃光（十个小时 120 帧每秒也够）
const MAX_SAMPLES: usize = 10_000_000;

/// 展开 `stbl` 里的样本表
pub(super) fn expand_stbl(stbl: &[u8]) -> Result<Vec<Sample>, MediaError> {
    let sizes = sample_sizes(stbl)?;
    let count = sizes.len();
    if count == 0 {
        return Ok(Vec::new());
    }

    // 时长（stts）：一串 (个数, 时长)
    let mut durations = Vec::with_capacity(count);
    if let Some(stts) = find(stbl, b"stts")? {
        let mut r = Reader::new(stts);
        r.full_box()?;
        let n = r.u32()?;
        for _ in 0..n {
            let (c, d) = (r.u32()? as usize, r.u32()?);
            let c = c.min(count - durations.len());
            durations.extend(std::iter::repeat_n(d, c));
            if durations.len() == count {
                break;
            }
        }
    }
    durations.resize(count, durations.last().copied().unwrap_or(0));

    // 显示时间偏移（ctts）：版本 0 是无符号，版本 1 是有符号
    let mut cts = vec![0i32; count];
    if let Some(ctts) = find(stbl, b"ctts")? {
        let mut r = Reader::new(ctts);
        let (version, _) = r.full_box()?;
        let n = r.u32()?;
        let mut i = 0usize;
        for _ in 0..n {
            let c = r.u32()? as usize;
            let raw = r.u32()?;
            let off = if version == 0 { raw.min(i32::MAX as u32) as i32 } else { raw as i32 };
            for slot in cts.iter_mut().skip(i).take(c) {
                *slot = off;
            }
            i = i.saturating_add(c);
            if i >= count {
                break;
            }
        }
    }

    // 关键帧（stss）：没有这个盒子时每个样本都是
    let mut sync = vec![true; count];
    if let Some(stss) = find(stbl, b"stss")? {
        sync.fill(false);
        let mut r = Reader::new(stss);
        r.full_box()?;
        let n = r.u32()?;
        for _ in 0..n {
            let index = r.u32()? as usize;
            if let Some(s) = index.checked_sub(1).and_then(|i| sync.get_mut(i)) {
                *s = true;
            }
        }
    }

    let offsets = sample_offsets(stbl, &sizes)?;
    let mut samples = Vec::with_capacity(count);
    let mut dts = 0i64;
    for i in 0..count {
        samples.push(Sample { offset: offsets[i], size: sizes[i], dts, duration: durations[i], cts: cts[i], sync: sync[i] });
        dts = dts.saturating_add(i64::from(durations[i]));
    }
    Ok(samples)
}

/// 每个样本的大小（`stsz`，或者紧凑的 `stz2`）
fn sample_sizes(stbl: &[u8]) -> Result<Vec<u32>, MediaError> {
    if let Some(stsz) = find(stbl, b"stsz")? {
        let mut r = Reader::new(stsz);
        r.full_box()?;
        let uniform = r.u32()?;
        let count = r.u32()? as usize;
        if count > MAX_SAMPLES {
            return Err(MediaError::invalid(format!("样本数 {count} 太多")));
        }
        if uniform != 0 {
            return Ok(vec![uniform; count]);
        }
        if r.remaining() < count * 4 {
            return Err(MediaError::invalid("stsz 比声明的短"));
        }
        return (0..count).map(|_| r.u32()).collect();
    }
    if let Some(stz2) = find(stbl, b"stz2")? {
        let mut r = Reader::new(stz2);
        r.full_box()?;
        r.skip(3)?;
        let field = r.u8()?;
        let count = r.u32()? as usize;
        if count > MAX_SAMPLES {
            return Err(MediaError::invalid(format!("样本数 {count} 太多")));
        }
        let mut out = Vec::with_capacity(count);
        match field {
            4 => {
                for _ in 0..count.div_ceil(2) {
                    let b = r.u8()?;
                    out.push(u32::from(b >> 4));
                    out.push(u32::from(b & 0x0f));
                }
                out.truncate(count);
            }
            8 => out.extend(r.bytes(count)?.iter().map(|&b| u32::from(b))),
            16 => {
                for _ in 0..count {
                    out.push(u32::from(r.u16()?));
                }
            }
            other => return Err(MediaError::invalid(format!("stz2 的字段宽度 {other} 不对"))),
        }
        return Ok(out);
    }
    Ok(Vec::new())
}

/// 每个样本在文件里的位置：块的位置（`stco` / `co64`）加上块里前面样本的大小，块里有几个样本看 `stsc`
fn sample_offsets(stbl: &[u8], sizes: &[u32]) -> Result<Vec<u64>, MediaError> {
    let chunks: Vec<u64> = if let Some(stco) = find(stbl, b"stco")? {
        let mut r = Reader::new(stco);
        r.full_box()?;
        let n = r.u32()? as usize;
        if r.remaining() < n * 4 {
            return Err(MediaError::invalid("stco 比声明的短"));
        }
        (0..n).map(|_| r.u32().map(u64::from)).collect::<Result<_, _>>()?
    } else if let Some(co64) = find(stbl, b"co64")? {
        let mut r = Reader::new(co64);
        r.full_box()?;
        let n = r.u32()? as usize;
        if r.remaining() < n * 8 {
            return Err(MediaError::invalid("co64 比声明的短"));
        }
        (0..n).map(|_| r.u64()).collect::<Result<_, _>>()?
    } else {
        return Err(MediaError::invalid("样本表缺少块的位置（stco / co64）"));
    };
    // (从第几块开始, 每块几个样本)，块号从 1 起
    let mut runs = Vec::new();
    if let Some(stsc) = find(stbl, b"stsc")? {
        let mut r = Reader::new(stsc);
        r.full_box()?;
        let n = r.u32()?;
        for _ in 0..n {
            let (first, per) = (r.u32()?, r.u32()?);
            r.skip(4)?;
            runs.push((first.max(1) as usize, per as usize));
        }
    }
    if runs.is_empty() {
        return Err(MediaError::invalid("样本表缺少样本到块的对应（stsc）"));
    }

    let mut offsets = Vec::with_capacity(sizes.len());
    let mut sample = 0usize;
    for (ri, &(first, per)) in runs.iter().enumerate() {
        let last = runs.get(ri + 1).map_or(chunks.len(), |&(next, _)| next.saturating_sub(1).min(chunks.len()));
        for chunk in first..=last {
            let Some(&base) = chunks.get(chunk - 1) else { break };
            let mut pos = base;
            for _ in 0..per {
                let Some(&size) = sizes.get(sample) else { return Ok(offsets) };
                offsets.push(pos);
                pos = pos.saturating_add(u64::from(size));
                sample += 1;
            }
        }
    }
    if offsets.len() < sizes.len() {
        return Err(MediaError::invalid(format!("块里的样本对不上：{} 个样本只找到 {} 个的位置", sizes.len(), offsets.len())));
    }
    Ok(offsets)
}

/// 分片里一条轨道的默认值（`trex`，`tfhd` 可以覆盖）
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct FragmentDefaults {
    pub(super) duration: u32,
    pub(super) size: u32,
    pub(super) flags: u32,
}

/// 样本标志里"不是关键帧"的那一位
const NON_SYNC: u32 = 0x0001_0000;

/// 一个分片（`moof`）里属于 `track_id` 的样本，接到 `out` 后面。`moof_offset` 是 `moof` 在文件里的位置，
/// `next_dts` 是这条轨道上一个分片结束时的解码时间（分片没给 `tfdt` 时接着它）
pub(super) fn append_fragment(
    moof: &[u8],
    moof_offset: u64,
    track_id: u32,
    trex: FragmentDefaults,
    next_dts: &mut i64,
    out: &mut Vec<Sample>,
) -> Result<(), MediaError> {
    for traf in super::reader::children(moof) {
        let (kind, traf) = traf?;
        if kind.0 != *b"traf" {
            continue;
        }
        let tfhd = find(traf, b"tfhd")?.ok_or_else(|| MediaError::invalid("traf 缺少 tfhd"))?;
        let mut r = Reader::new(tfhd);
        let (_, flags) = r.full_box()?;
        if r.u32()? != track_id {
            continue;
        }
        let mut base = moof_offset;
        let mut d = trex;
        if flags & 0x01 != 0 {
            base = r.u64()?;
        }
        if flags & 0x02 != 0 {
            r.skip(4)?;
        }
        if flags & 0x08 != 0 {
            d.duration = r.u32()?;
        }
        if flags & 0x10 != 0 {
            d.size = r.u32()?;
        }
        if flags & 0x20 != 0 {
            d.flags = r.u32()?;
        }
        // 没给基址、也没说以 moof 为基址时，老规矩是上一个 trun 的末尾；常见的文件都给了其中一个，这里按 moof 算
        if let Some(tfdt) = find(traf, b"tfdt")? {
            let mut r = Reader::new(tfdt);
            let (version, _) = r.full_box()?;
            *next_dts = i64::try_from(r.u32_or_u64(version)?).unwrap_or(i64::MAX);
        }
        let mut data_end = base;
        for trun in super::reader::children(traf) {
            let (kind, trun) = trun?;
            if kind.0 != *b"trun" {
                continue;
            }
            let mut r = Reader::new(trun);
            let (version, tf) = r.full_box()?;
            let count = r.u32()? as usize;
            if out.len().saturating_add(count) > MAX_SAMPLES {
                return Err(MediaError::invalid("分片里的样本太多"));
            }
            let mut pos = if tf & 0x01 != 0 { base.saturating_add_signed(i64::from(r.i32()?)) } else { data_end };
            let first_flags = if tf & 0x04 != 0 { Some(r.u32()?) } else { None };
            for i in 0..count {
                let duration = if tf & 0x100 != 0 { r.u32()? } else { d.duration };
                let size = if tf & 0x200 != 0 { r.u32()? } else { d.size };
                let sflags = if tf & 0x400 != 0 { r.u32()? } else if i == 0 { first_flags.unwrap_or(d.flags) } else { d.flags };
                let cts = if tf & 0x800 != 0 {
                    let raw = r.u32()?;
                    if version == 0 { raw.min(i32::MAX as u32) as i32 } else { raw as i32 }
                } else {
                    0
                };
                out.push(Sample { offset: pos, size, dts: *next_dts, duration, cts, sync: sflags & NON_SYNC == 0 });
                pos = pos.saturating_add(u64::from(size));
                *next_dts = next_dts.saturating_add(i64::from(duration));
            }
            data_end = pos;
        }
    }
    Ok(())
}
