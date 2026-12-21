//! 复用一次垂直滚动前的画面。只移动前后两帧都处于裁剪内部且背景一致的像素，
//! 圆角、固定浮层和滚动条所在的边带从背景重新合成。
use super::Snapshot;
use crate::{Region, Renderer};
use scene::{LayerTransform, Quad, Viewport};
use std::sync::Arc;

#[derive(Debug)]
pub(super) struct Scroll {
    area: Region,
    left: u32,
    right: u32,
    dy: i32,
    corner: u32,
    fringe: u32,
    repairs: Vec<Region>,
}

impl Snapshot {
    /// 尝试平移上一帧的像素并修补边带。只有成功复用时才取走底图。
    /// 调用方保证视口、图集未变，底图对应 old。
    pub fn reuse_scroll(
        &self,
        old: &Self,
        viewport: Viewport,
        renderer: &mut Renderer,
        retained: &mut Option<Vec<u8>>,
    ) -> crate::Result<Option<Vec<u8>>> {
        let Some(pixels) = retained.as_ref() else {
            return Ok(None);
        };
        let n = crate::count(viewport.width, viewport.height)?;
        if pixels.len() != n * 4 {
            return Err(crate::Error::Invalid("滚动底图大小"));
        }
        let Some(plan) = self.scroll(old, viewport) else {
            return Ok(None);
        };
        plan.render(self, viewport, renderer, retained.take().unwrap())
            .map(Some)
    }

    pub(super) fn scroll(&self, old: &Self, viewport: Viewport) -> Option<Scroll> {
        let scale = viewport.scale_factor;
        if !Arc::ptr_eq(&self.list, &old.list)
            || !self.list.groups.is_empty()
            || self.background != old.background
            || self.layers.len() != old.layers.len()
            || !(0.25..=8.).contains(&scale)
        {
            return None;
        }
        // 只有整物理像素的垂直平移，才有完全相同的纹理和文字采样位置。
        let (index, (new, prior)) = self
            .layers
            .iter()
            .zip(&old.layers)
            .enumerate()
            .find(|(_, (a, b))| a != b)?;
        let mut translated = *prior;
        translated.offset[1] = new.offset[1];
        let y0 = prior.offset[1] * scale;
        let y1 = new.offset[1] * scale;
        if translated != *new
            || new.is_projective()
            || new.linear != LayerTransform::IDENTITY.linear
            || [y0, y1]
                .iter()
                .any(|y| y.fract() != 0. || y.abs() > 1_048_576.)
        {
            return None;
        }
        let dy = (y1 - y0) as i32;
        let moving = index as u32;
        // 移动层的所有图元共用同一固定视口。内层裁剪必须与内容一起移动。
        let mut root = None;
        for q in self.list.quads.iter().filter(|q| q.layer == moving) {
            let mut id = q.clip;
            for _ in 0..self.list.clips.len() {
                let clip = self.list.clips.get(id.checked_sub(1)? as usize)?;
                if clip.layer != moving {
                    break;
                }
                id = clip.parent;
            }
            if root.replace(id).is_some_and(|old| old != id) {
                return None;
            }
        }
        let root = root?;
        let clip = self.list.clips.get(root.checked_sub(1)? as usize)?;
        let fixed = clip.layer as usize;
        if clip.parent != 0
            || fixed == index
            || self.layers.get(fixed)? != &LayerTransform::IDENTITY
            || self.layers[fixed] != old.layers[fixed]
            || clip.inverse_linear != LayerTransform::IDENTITY.linear
            || clip.inverse_offset != [0.; 2]
        {
            return None;
        }
        let [cx, cy] = clip.center;
        let [w, h] = clip.half_size;
        let [l, t, r, b] = [cx - w, cy - h, cx + w, cy + h].map(|v| v * scale);
        if [l, t, r, b]
            .iter()
            .any(|v| !v.is_finite() || v.abs() > 1_048_576.)
        {
            return None;
        }
        let exact = matches!(scale, 1. | 2. | 4. | 8.)
            && [cx, cy, w, h]
                .iter()
                .all(|v| (v * scale * 2.).fract() == 0.)
            && [l, t, r, b].iter().all(|v| v.fract() == 0.)
            && clip.radii.iter().all(|v| (*v * scale).fract() == 0.);
        let pad = if exact { 0. } else { 2. };
        let fringe = if exact { 0 } else { 4 };
        let area = Region {
            left: (l - pad).floor() as u32,
            top: (t - pad).floor() as u32,
            right: (r + pad).ceil() as u32,
            bottom: (b + pad).ceil() as u32,
        }
        .intersect(Region::full(viewport));
        if area.is_empty() || dy == 0 || dy.unsigned_abs() >= area.height() / 2 {
            return None;
        }
        let mut corner = (clip.radii.into_iter().fold(0., f32::max) * scale).ceil() as u32;
        if area.width().min(area.height()) <= fringe * 4 {
            return None;
        }
        let mut left = area.left + fringe;
        let mut right = area.right - fringe;
        for q in &self.list.quads {
            if q.layer == moving {
                continue;
            }
            let layer = *self.layers.get(q.layer as usize)?;
            let before = old.layers[q.layer as usize];
            if q.clip != root && (q.clip != 0 || layer != before) {
                return None;
            }
            let bounds = Region::for_quad(q, layer, viewport)
                .union(Region::for_quad(q, before, viewport))
                .intersect(area);
            if bounds.is_empty() {
                continue;
            }
            // 覆盖视口的实色背景只有四角不能直接平移。
            if layer == LayerTransform::IDENTITY
                && layer == before
                && q.kind == Quad::SHAPE
                && q.gradient == 0
                && q.transform == layer.linear
                && q.border_width == 0.
                && q.shadow_color.is_transparent()
            {
                let [x, y, width, height] = q.rect.map(|v| v * scale);
                let margin = q.radii.into_iter().fold(0., f32::max) * scale;
                if [x, y, width, height, margin]
                    .iter()
                    .all(|v| (!exact || v.fract() == 0.) && v.abs() <= 1_048_576.)
                    && y <= t
                    && y + height >= b
                    && x <= l
                    && x + width >= r
                {
                    corner = corner.max(margin.ceil() as u32);
                    continue;
                }
            }
            // 留下较宽的连续区间，排除新旧固定图元（例如滚动条）的投影。
            if bounds.left.saturating_sub(left) >= right.saturating_sub(bounds.right) {
                right = right.min(bounds.left);
            } else {
                left = left.max(bounds.right);
            }
        }
        corner = corner.saturating_add(fringe);
        if corner >= area.width().min(area.height()) / 2 {
            return None;
        }
        if right.saturating_sub(left) <= area.width() / 2 {
            return None;
        }
        let mut repairs: Vec<Region> = Vec::new();
        if !exact {
            // 1.25、1.5 等倍率下，先除再平移可能相差一个浮点单位。
            // 仅复用逆变换后采样点逐位相同的行，邻近的不同行合并成窄条。
            let top = area.top + dy.max(0) as u32;
            let bottom = area.bottom - (-dy).max(0) as u32;
            for y in top..bottom {
                let src = (i64::from(y) - i64::from(dy)) as u32;
                let here = (y as f32 + 0.5) / scale - new.offset[1];
                let there = (src as f32 + 0.5) / scale - prior.offset[1];
                if here == there {
                    continue;
                }
                if let Some(last) = repairs.last_mut()
                    && y - last.bottom <= 4
                {
                    last.bottom = y + 1;
                } else if repairs.len() < 16 {
                    repairs.push(Region {
                        left,
                        right,
                        top: y,
                        bottom: y + 1,
                    });
                } else {
                    return None;
                }
            }
            if repairs.iter().map(|r| r.height()).sum::<u32>() > area.height() / 2 {
                return None;
            }
        }
        Some(Scroll {
            area,
            left,
            right,
            dy,
            corner,
            fringe,
            repairs,
        })
    }
}

impl Scroll {
    // 源像素和目标像素任一落入圆角区都要重画。将中间复制区两端的四个角
    // 单独列出，长列表的两条直边不必沿整高重新采样。
    fn strips(&self) -> [Region; 8] {
        let Self {
            area,
            left,
            right,
            dy,
            corner,
            fringe,
            ..
        } = *self;
        let (top, bottom) = if dy < 0 {
            (area.top, area.bottom - dy.unsigned_abs())
        } else {
            (area.top + dy.unsigned_abs(), area.bottom)
        };
        let (top, bottom) = (top + fringe, bottom - fringe);
        let tl = Region {
            left,
            right: (area.left + corner).min(right),
            top,
            bottom: top + corner,
        };
        let tr = Region {
            left: (area.right - corner).max(left),
            right,
            ..tl
        };
        [
            Region {
                bottom: top,
                ..area
            },
            Region {
                top: bottom,
                ..area
            },
            Region {
                top,
                bottom,
                right: left,
                ..area
            },
            Region {
                top,
                bottom,
                left: right,
                ..area
            },
            tl,
            tr,
            Region {
                top: bottom - corner,
                bottom,
                ..tl
            },
            Region {
                top: bottom - corner,
                bottom,
                ..tr
            },
        ]
    }

    pub fn render(
        self,
        current: &Snapshot,
        viewport: Viewport,
        renderer: &mut Renderer,
        mut pixels: Vec<u8>,
    ) -> Result<Vec<u8>, crate::Error> {
        let Self {
            area,
            left,
            right,
            dy,
            ..
        } = self;
        let stride = viewport.width as usize * 4;
        let shift = dy.unsigned_abs() as usize;
        let start = area.top as usize;
        let end = area.bottom as usize;
        // 先整行平移，再重画两边。视口外的固定内容不能移动。
        let row = |i| if dy < 0 { start + i } else { end - 1 - i };
        for i in 0..end - start - shift {
            let src = row(i + shift) * stride + left as usize * 4;
            let dst = row(i) * stride + left as usize * 4;
            pixels.copy_within(src..src + (right - left) as usize * 4, dst);
        }
        for strip in self.strips().into_iter().chain(self.repairs) {
            if strip.is_empty() {
                continue;
            }
            let tile = renderer.render_region(
                &current.list,
                &current.layers,
                viewport,
                current.background,
                strip,
            )?;
            patch(&mut pixels, viewport, strip, &tile);
        }
        Ok(pixels)
    }
}

/// 将一块紧密排列的 RGBA8 像素写回同尺寸底图。
/// 输入长度和更新区域须与物理视口匹配。
pub fn patch(pixels: &mut [u8], viewport: Viewport, strip: Region, tile: &[u8]) {
    let stride = viewport.width as usize * 4;
    for (y, row) in tile.chunks_exact(strip.width() as usize * 4).enumerate() {
        let offset = (strip.top as usize + y) * stride + strip.left as usize * 4;
        pixels[offset..offset + row.len()].copy_from_slice(row);
    }
}
