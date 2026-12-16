use super::*;

#[derive(Default)]
pub(super) struct Position {
    pub top_left: [f32; 2],
    pub origin: [f32; 2],
    pub clip: Option<[f32; 4]>,
}

#[derive(Default)]
pub(super) struct Flow {
    top: f32,
    bottom: f32,
    columns: [f32; 2],
    regions: Vec<(Arc<SubtitleRegion>, f32)>,
}

impl Flow {
    pub fn place(&mut self, entry: &Entry, [w, h]: [f32; 2], [dx, dy]: [f32; 2]) -> Position {
        let p = &entry.placement;
        let [width, height] = entry.plan.size;
        let line = entry.plan.line;
        let [ax, ay] = p.anchor;
        let [cw, ch] = p.canvas.unwrap_or([1.0; 2]);
        let (sx, sy) = (w / cw.max(1.0), h / ch.max(1.0));
        let [l, r, v] = p.margins;
        let margin = if p.canvas.is_none() { 16.0_f32.min(h * 0.08) } else { v * sy };
        let mut x = p.position[0].map_or(l * sx + (w - (l + r) * sx) * ax, |x| x * sx);
        let mut y = p.position[1].map_or(margin + (h - 2.0 * margin) * ay, |y| y * sy);
        let mut clip = p.clip.map(|[l, t, r, b]| [l * sx + dx, t * sy + dy, r * sx + dx, b * sy + dy]);
        if let Some(region) = &p.region {
            let rw = region.width * w;
            let rh = line * f32::from(region.lines);
            let left = w * region.viewport[0] - rw * region.anchor[0];
            let top = h * region.viewport[1] - rh * region.anchor[1];
            clip = Some([left + dx, top + dy, left + rw + dx, top + rh + dy]);
            let i = self.regions.iter().position(|(r, _)| r == region).unwrap_or_else(|| {
                self.regions.push((region.clone(), 0.0));
                self.regions.len() - 1
            });
            x = left + (rw - width) * p.align + width * ax;
            y = top + self.regions[i].1 + height * ay;
            self.regions[i].1 += height;
        } else if let Some(rl) = p.vertical {
            let used = &mut self.columns[usize::from(rl)];
            let offset = p.line.map_or(*used, |n| if n < 0 { w + n as f32 * line } else { n as f32 * line });
            if p.line.is_none() {
                *used += width + 10.0;
            }
            x = if rl { w - offset - width } else { offset } + width * ax;
            if let Some(value) = p.position[1] {
                x = value * w;
            }
            y = p.position[0].map_or((h - height) * p.align + height * ay, |v| h * v + height * (ay - ax));
        } else if let Some(n) = p.line {
            y = if n < 0 { h + (n as f32 + 1.0) * line } else { n as f32 * line };
        } else if p.position[1].is_none() {
            if ay == 1.0 {
                y -= self.bottom;
                self.bottom += height + 10.0;
            } else if ay == 0.0 {
                y += self.top;
                self.top += height + 10.0;
            }
        }
        if !entry.plain
            && let Some(motion) = &entry.text.motion
        {
            let t = timeline::progress(entry.elapsed, motion.start, motion.end);
            [x, y] = timeline::point([x, y], [motion.to[0] * sx, motion.to[1] * sy], t);
        }
        let [ox, oy] = p.origin.map_or([x, y], |[x, y]| [x * sx, y * sy]);
        Position { top_left: [x + dx - ax * width, y + dy - ay * height], origin: [ox + dx, oy + dy], clip }
    }

    pub fn scroll(&self, entries: &mut [Entry]) {
        if self.regions.is_empty() {
            return;
        }
        for e in entries {
            let Some(region) = &e.placement.region else { continue };
            if let Some((_, used)) = self.regions.iter().find(|(r, _)| r == region) {
                let spare = f32::from(region.lines) * e.plan.line - used;
                let shift = if region.scroll { spare } else { spare.max(0.0) };
                e.position.top_left[1] += shift;
                e.position.origin[1] += shift;
            }
        }
    }
}
