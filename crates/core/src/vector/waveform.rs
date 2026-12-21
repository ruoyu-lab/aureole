//! 波形快照复用画布的路径图集与着色方式，不需要逐帧构建和哈希整条折线。
use super::*;

impl Raster<'_> {
    pub(super) fn push_waveform(
        &mut self,
        cached: &mut CanvasRaster,
        frame: &crate::WaveformFrame,
        bounds: Rect,
        scale: f32,
        world: &Affine,
        ink: Ink,
        quads: &mut Vec<Quad>,
    ) {
        if self.full.is_some() {
            return;
        }
        let [width, height] = frame.size();
        // 更新只可应用到直接前一版。换路径、跳帧或图集被清空都需要重新写入。
        let previous = cached
            .slot
            .filter(|s| s.epoch == self.cache.epoch)
            .zip(cached.wave_id)
            .filter(|_| {
                cached
                    .entry
                    .is_some_and(|p| p.width == width && p.height == height)
            });
        if let Some((slot, id)) = previous {
            let region = frame.changes_since(id);
            if !region.is_empty() {
                // 尺寸和位置不变时上次清过的边缘仍然有效，无须为整帧另建带留白的缓冲。
                let mut packed = Vec::new();
                let pixels = if region.len() == width as usize {
                    frame.pixels()
                } else {
                    packed.reserve(region.len() * height as usize);
                    for row in frame.pixels().chunks_exact(width as usize) {
                        packed.extend_from_slice(&row[region.clone()]);
                    }
                    &packed
                };
                self.atlas.write(
                    AtlasKind::Path,
                    slot.x + region.start as u32,
                    slot.y,
                    region.len() as u32,
                    height,
                    pixels,
                );
            }
        } else {
            let p = raster::Placement {
                width,
                height,
                ..Default::default()
            };
            cached.entry = self.write_slot(&mut cached.slot, frame.pixels(), p);
            if cached.entry.is_none() {
                cached.wave_id = None;
                return;
            }
        }
        cached.wave_id = Some(frame.id());
        let Some(entry) = cached.entry else {
            return;
        };
        let [x, y] = bounds.center();
        let [cx, cy] = world.apply([x * scale, y * scale]);
        let (w, h) = (bounds.width * scale, bounds.height * scale);
        let mut quad = Quad::path(cx - w * 0.5, cy - h * 0.5, w, h, entry.uv, ink.color);
        quad.transform = world.linear;
        quad.opacity = ink.opacity;
        quad.gradient = ink.gradient;
        quads.push(quad);
    }
}
