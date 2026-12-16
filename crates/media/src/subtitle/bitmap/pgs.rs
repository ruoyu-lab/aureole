//! SUP 和 Matroska 的 PGS 共用显示集解码器，支持分片、复用对象、裁剪、调色板更新和清屏。
use super::*;
use crate::{ColorInfo, yuv::YuvTransform};
use std::collections::HashMap;

type Palette = [[u8; 4]; 256];

#[derive(Debug, PartialEq)]
pub(super) struct Image {
    pub(super) data: Arc<[u8]>,
    palette: Arc<Palette>,
    source: [u32; 2],
    crop: [u32; 2],
}

impl Image {
    pub(super) fn decode(&self, size: [u32; 2]) -> Option<Arc<[u8]>> {
        let [width, height] = self.source;
        let [left, top] = self.crop;
        if left.checked_add(size[0])? > width || top.checked_add(size[1])? > height {
            return None;
        }
        let mut data = self.data.as_ref();
        let mut out = vec![0; area(size)? * 4];
        for y in 0..height {
            let mut x = 0;
            loop {
                if data.is_empty() && x == width && y + 1 == height {
                    break;
                }
                let code = byte(&mut data)?;
                let (n, index) = if code != 0 {
                    (1, code)
                } else {
                    let flags = byte(&mut data)?;
                    if flags == 0 {
                        break;
                    }
                    let mut n = u32::from(flags & 63);
                    if flags & 64 != 0 {
                        n = n * 256 + u32::from(byte(&mut data)?);
                    }
                    (n, if flags & 128 != 0 { byte(&mut data)? } else { 0 })
                };
                if n == 0 || x + n > width {
                    return None;
                }
                let (a, b) = (x.max(left), (x + n).min(left + size[0]));
                if y >= top && y < top + size[1] && b > a {
                    let at = ((y - top) * size[0] + (a - left)) as usize * 4;
                    out[at..at + (b - a) as usize * 4].as_chunks_mut::<4>().0.fill(self.palette[index as usize]);
                }
                x += n;
            }
        }
        Some(out.into())
    }
}

#[derive(Default)]
struct Object {
    size: [u32; 2],
    expected: usize,
    parts: Vec<u8>,
    ready: Option<Arc<[u8]>>,
}

struct Placement {
    id: u16,
    origin: [u32; 2],
    crop: Option<([u32; 2], [u32; 2])>,
}

#[derive(Default)]
pub(crate) struct Pgs {
    canvas: [u32; 2],
    selected: u8,
    objects: HashMap<u16, Object>,
    palettes: HashMap<u8, Arc<Palette>>,
    placements: Vec<Placement>,
    time: Option<(MediaTime, MediaTime)>,
}

impl Pgs {
    fn composition(&mut self, mut data: &[u8], pts: MediaTime, duration: MediaTime) -> Option<()> {
        self.time = None;
        self.canvas = point(&mut data)?;
        take(&mut data, 3)?;
        if byte(&mut data)? & 0x80 != 0 {
            self.objects.clear();
            self.palettes.clear();
        }
        byte(&mut data)?;
        self.selected = byte(&mut data)?;
        self.placements.clear();
        let count = byte(&mut data)?;
        if count > 64 {
            return None;
        }
        for _ in 0..count {
            let id = word(&mut data)?;
            byte(&mut data)?;
            let flags = byte(&mut data)?;
            let origin = point(&mut data)?;
            let crop = if flags & 0x80 != 0 { Some((point(&mut data)?, point(&mut data)?)) } else { None };
            self.placements.push(Placement { id, origin, crop });
        }
        self.time = Some((pts, duration));
        Some(())
    }

    fn object(&mut self, mut data: &[u8]) -> Option<()> {
        let id = word(&mut data)?;
        byte(&mut data)?;
        let flags = byte(&mut data)?;
        if flags & 0x80 != 0 {
            let len = usize::from(byte(&mut data)?) * 65536 + usize::from(word(&mut data)?);
            let size = point(&mut data)?;
            area(size)?;
            let expected = len.checked_sub(4)?;
            if self.objects.len() >= 256 && !self.objects.contains_key(&id) {
                return None;
            }
            let reserved: usize = self.objects.iter().filter(|(key, _)| **key != id).map(|(_, o)| o.expected).sum();
            if reserved + expected > 32 * 1024 * 1024 {
                return None;
            }
            self.objects.insert(id, Object { size, expected, ..Default::default() });
        }
        let obj = self.objects.get_mut(&id)?;
        if obj.ready.is_some() || data.len() > obj.expected - obj.parts.len() {
            return None;
        }
        obj.parts.extend_from_slice(data);
        if flags & 64 != 0 {
            if obj.parts.len() != obj.expected {
                return None;
            }
            obj.ready = Some(std::mem::take(&mut obj.parts).into());
        }
        Some(())
    }

    fn palette(&mut self, mut data: &[u8]) -> Option<()> {
        let id = byte(&mut data)?;
        byte(&mut data)?;
        let palette = Arc::make_mut(self.palettes.entry(id).or_insert_with(|| Arc::new([[0; 4]; 256])));
        let yuv = YuvTransform::new(ColorInfo::default().resolved(self.canvas[1]), 8, 8);
        let (entries, tail) = data.as_chunks::<5>();
        if !tail.is_empty() {
            return None;
        }
        // PGS 顺序为 Y、Cr、Cb。透明度不参与颜色转换。
        for &[index, y, cr, cb, alpha] in entries {
            let rgb = yuv.rgb([y, cb, cr].map(|v| f32::from(v) / 255.0));
            let [r, g, b] = rgb.map(|v| (v * 255.0).round() as u8);
            palette[index as usize] = [r, g, b, alpha];
        }
        Some(())
    }

    fn finish(&mut self) -> Option<SubtitleCue> {
        let (pts, duration) = self.time.take()?;
        let mut images = Vec::new();
        let mut pixels = 0;
        for p in &self.placements {
            let Some(obj) = self.objects.get(&p.id) else { continue };
            let (crop, size) = p.crop.unwrap_or(([0; 2], obj.size));
            pixels += area(size)?;
            if pixels > 16_777_216 {
                return None;
            }
            let image = Image { data: obj.ready.clone()?, palette: self.palettes.get(&self.selected)?.clone(), source: obj.size, crop };
            images.push(SubtitleBitmap {
                canvas: self.canvas,
                origin: p.origin,
                size,
                pixels: SubtitlePixels(Arc::new(Pixels::Pgs(image))),
            });
        }
        Some(cue(pts, duration, images))
    }

    /// Matroska 每包包含一个或多个带类型与长度的段。
    pub(crate) fn packet(&mut self, mut data: &[u8], pts: MediaTime, duration: MediaTime, out: &mut Vec<SubtitleCue>) -> Option<()> {
        while !data.is_empty() {
            let kind = byte(&mut data)?;
            let size = word(&mut data)?;
            let segment = take(&mut data, size.into())?;
            match kind {
                0x14 => self.palette(segment)?,
                0x15 => self.object(segment)?,
                0x16 => self.composition(segment, pts, duration)?,
                0x80 => {
                    if let Some(c) = self.finish() {
                        out.push(c);
                    }
                }
                _ => {}
            }
        }
        Some(())
    }
}

pub(crate) fn sup(mut data: &[u8]) -> Result<SubtitleDocument, MediaError> {
    let mut decoder = Pgs::default();
    let mut out = Vec::new();
    let invalid = || MediaError::invalid("PGS 显示集损坏或不完整");
    let (mut epoch, mut last) = (0_i64, 0_u32);
    while !data.is_empty() {
        let head = take(&mut data, 10).ok_or_else(invalid)?;
        if &head[..2] != b"PG" {
            return Err(invalid());
        }
        let tick = u32::from_be_bytes(head[2..6].try_into().unwrap());
        if last.saturating_sub(tick) > 1 << 31 {
            epoch += 1 << 32;
        }
        last = tick;
        let pts = MediaTime::from_rational(epoch + i64::from(tick), 90_000);
        let &[_, a, b] = data.first_chunk().ok_or_else(invalid)?;
        let n = u16::from_be_bytes([a, b]);
        let packet = take(&mut data, 3 + n as usize).ok_or_else(invalid)?;
        decoder.packet(packet, pts, MediaTime::ZERO, &mut out).ok_or_else(invalid)?;
    }
    if !out.iter().any(|c| matches!(&c.content, SubtitleContent::Bitmap(b) if !b.is_empty())) {
        return Err(invalid());
    }
    Ok(SubtitleDocument::new(SubtitleFormat::Pgs, out))
}
