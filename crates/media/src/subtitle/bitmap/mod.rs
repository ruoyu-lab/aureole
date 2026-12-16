//! 位图只在进入显示区间时展开。索引保留压缩数据和该时刻的调色板快照。
mod dvd;
mod pgs;

use super::*;
use std::sync::Arc;

pub(crate) use dvd::Dvd;
pub use dvd::parse_vobsub;
pub(crate) use pgs::{Pgs, sup};

/// 原始 RGBA8 或压缩的调色板图像。克隆时共享压缩数据。
#[derive(Clone, Debug, PartialEq)]
pub struct SubtitlePixels(Arc<Pixels>);

#[derive(Debug, PartialEq)]
enum Pixels {
    Rgba(Arc<[u8]>),
    Pgs(pgs::Image),
    Dvd(dvd::Image),
}

impl SubtitlePixels {
    /// 由紧密排列的直通透明度 RGBA8 像素创建，交付时校验尺寸。
    pub fn rgba(data: impl Into<Arc<[u8]>>) -> Self {
        Self(Arc::new(Pixels::Rgba(data.into())))
    }

    pub(super) fn bytes(&self) -> usize {
        match self.0.as_ref() {
            Pixels::Rgba(b) => b.len(),
            Pixels::Pgs(p) => p.data.len() + 1024,
            Pixels::Dvd(p) => p.data.len(),
        }
    }
}

impl SubtitleBitmap {
    /// 按行展开为 RGBA8。数据损坏、尺寸超限或与声明不符时返回空值。
    pub fn rgba(&self) -> Option<Arc<[u8]>> {
        let len = area(self.size)?.checked_mul(4)?;
        match self.pixels.0.as_ref() {
            Pixels::Rgba(bytes) => (bytes.len() == len).then(|| bytes.clone()),
            Pixels::Pgs(p) => p.decode(self.size),
            Pixels::Dvd(p) => p.decode(self.size),
        }
    }
}

fn area([w, h]: [u32; 2]) -> Option<usize> {
    (w > 0 && h > 0 && w <= 8192 && h <= 8192 && w * h <= 16_777_216).then(|| (w * h) as usize)
}

fn take<'a>(data: &mut &'a [u8], n: usize) -> Option<&'a [u8]> {
    let (v, rest) = data.split_at_checked(n)?;
    *data = rest;
    Some(v)
}

fn byte(data: &mut &[u8]) -> Option<u8> {
    Some(take(data, 1)?[0])
}
fn word(data: &mut &[u8]) -> Option<u16> {
    Some(u16::from_be_bytes(take(data, 2)?.try_into().ok()?))
}
fn point(data: &mut &[u8]) -> Option<[u32; 2]> {
    Some([word(data)?.into(), word(data)?.into()])
}

fn cue(start: MediaTime, duration: MediaTime, images: Vec<SubtitleBitmap>) -> SubtitleCue {
    let end = if duration > MediaTime::ZERO { start + duration } else { MediaTime::MAX };
    SubtitleCue { start, end, content: SubtitleContent::Bitmap(images.into()) }
}
