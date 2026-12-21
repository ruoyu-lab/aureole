//! 纯色矩形按行填充。物理像素对齐时，四个相等的圆角只算一次再镜像。
//! 混合场景仍用线性浮点合成。能证明底色均匀且图元互不相交时才直接写 RGBA8。
use super::{Frame, Pixel, Region, encode, mul, over, premul};
use scene::{Color, LayerTransform, Quad};

struct Rect {
    area: Region,
    radius: usize,
    border: usize,
    fill: Pixel,
    stroke: Pixel,
    opacity: f32,
}

fn simple(q: &Quad, layer: LayerTransform) -> bool {
    q.kind == Quad::SHAPE
        && q.clip == 0
        && q.gradient == 0
        && q.border_gradient() == 0
        && q.shadow_color.is_transparent()
        && !layer.is_projective()
        && q.transform == LayerTransform::IDENTITY.linear
        && layer.linear == q.transform
        && q.radii == [q.radii[0]; 4]
        && (0.0..=1.0).contains(&q.opacity)
        && (0.0..=1.0).contains(&layer.opacity)
}

impl Rect {
    fn new(q: &Quad, layer: LayerTransform, scale: f32, region: Region) -> Option<Self> {
        if !simple(q, layer) || !matches!(scale, 1. | 2. | 4. | 8.) {
            return None;
        }
        // 仅在中心、半像素采样和半径能精确换算为物理坐标时用对称性。
        let [x, y, w, h] = q.rect;
        let [tx, ty] = layer.offset;
        let values = [x, y, tx, ty, w, h, q.radii[0], q.border_width].map(|v| v * scale);
        if values
            .iter()
            .any(|v| v.abs() > 1_048_576. || v.fract() != 0.)
        {
            return None;
        }
        let [x, y, tx, ty, w, h, r, b] = values.map(|v| v as i32);
        let (l, t) = (x + tx, y + ty);
        if l < 0 || t < 0 || w <= 0 || h <= 0 || b < 0 || r < 0 || 2 * r.max(b) > w.min(h) {
            return None;
        }
        let area = Region {
            left: l as u32,
            top: t as u32,
            right: (l + w) as u32,
            bottom: (t + h) as u32,
        };
        if area.intersect(region) != area {
            return None;
        }
        Some(Self {
            area,
            radius: r as usize,
            border: b as usize,
            fill: premul(q.fill.to_linear()),
            stroke: premul(q.border_color.to_linear()),
            opacity: q.opacity * layer.opacity,
        })
    }

    fn draw<T: Copy>(
        &self,
        dst: &mut [T],
        region: Region,
        convert: impl Fn(Pixel) -> T,
        span: impl Fn(&mut [T], T),
    ) {
        let (r, b) = (self.radius, self.border);
        let w = self.area.width() as usize;
        let h = self.area.height() as usize;
        let stride = region.width() as usize;
        let start = (self.area.top - region.top) as usize * stride
            + (self.area.left - region.left) as usize;
        let fill = convert(mul(self.fill, self.opacity));
        let stroke = convert(mul(self.stroke, self.opacity));
        for y in 0..h {
            let i = start + y * stride;
            let row = &mut dst[i..i + w];
            let edge = y.min(h - 1 - y);
            let corner = if edge < r { r } else { 0 };
            // 距离最近的直边小于边框宽度时，像素完全落在向内的描边中。
            if edge < b {
                span(&mut row[corner..w - corner], stroke);
            } else {
                let inset = b.max(corner);
                if b > corner {
                    span(&mut row[corner..b], stroke);
                    span(&mut row[w - b..w - corner], stroke);
                }
                span(&mut row[inset..w - inset], fill);
            }
        }
        // 四个角的源颜色相同，目标像素仍各自参与混合。
        for y in 0..r {
            let dy = r as f32 - (y as f32 + 0.5);
            let top = start + y * stride;
            let bottom = start + (h - 1 - y) * stride;
            for x in 0..r {
                let dx = r as f32 - (x as f32 + 0.5);
                let d = (dx * dx + dy * dy).sqrt() - r as f32;
                let cov = super::coverage(d, 1.);
                if cov == 0. {
                    continue;
                }
                let inner = super::coverage(d + b as f32, 1.);
                let color = if inner == 1. {
                    fill
                } else if cov == 1. && inner == 0. {
                    stroke
                } else {
                    let c = std::array::from_fn(|i| {
                        self.fill[i] * inner + self.stroke[i] * (cov - inner)
                    });
                    convert(mul(c, self.opacity))
                };
                for row in [top, bottom] {
                    let left = row + x;
                    let right = row + w - 1 - x;
                    span(&mut dst[left..=left], color);
                    span(&mut dst[right..=right], color);
                }
            }
        }
    }
}

fn blend(row: &mut [Pixel], src: Pixel) {
    if src[3] == 1. {
        row.fill(src);
    } else if src[3] > 0. {
        for pixel in row {
            over(pixel, src);
        }
    }
}

pub(super) fn draw(
    q: &Quad,
    layer: LayerTransform,
    scale: f32,
    region: Region,
    area: Region,
    dst: &mut [Pixel],
) -> bool {
    if let Some(rect) = Rect::new(q, layer, scale, area) {
        rect.draw(dst, region, |c| c, blend);
        return true;
    }
    if !simple(q, layer) {
        return false;
    }
    // 非整数缩放、亚像素动画和局部重绘仍在原来的采样点算覆盖率。
    // 沿同一行从中心向两侧，内外覆盖率均单调不增。两端都和中心相同时，
    // 中间整段可以共用一个颜色。边缘区间只作估计，覆盖率不等就逐像素算。
    let [x, y, w, h] = q.rect;
    let half = [w * 0.5, h * 0.5];
    let cx = x + half[0];
    let cy = y + half[1];
    let r = q.radii[0].min(half[0].min(half[1])).max(0.);
    let b = q.border_width.max(0.);
    let fill = premul(q.fill.to_linear());
    let stroke = premul(q.border_color.to_linear());
    let opacity = q.opacity * layer.opacity;
    let color = |[outer, inner]: [f32; 2]| {
        mul(
            std::array::from_fn(|i| fill[i] * inner + stroke[i] * (outer - inner)),
            opacity,
        )
    };
    let stride = region.width() as usize;
    let local = |px: u32| ((px as f32 + 0.5) / scale - layer.offset[0]) - cx;
    for py in area.top..area.bottom {
        let ly = ((py as f32 + 0.5) / scale - layer.offset[1]) - cy;
        let mask = |lx| {
            let d = super::distance([lx, ly], half, q.radii);
            [super::coverage(d, scale), super::coverage(d + b, scale)]
        };
        let offset = (py - region.top) as usize * stride + (area.left - region.left) as usize;
        let row = &mut dst[offset..offset + area.width() as usize];
        let margin = if ly.abs() + r > half[1] { r.max(b) } else { b };
        let inset = margin * scale + 1.;
        let l = (((x + layer.offset[0]) * scale + inset).ceil() as u32).max(area.left);
        let end = (((x + w + layer.offset[0]) * scale - inset).floor() as u32).min(area.right);
        let shade = |px: u32, slot: &mut Pixel| {
            let c = mask(local(px));
            if c[0] > 0. {
                over(slot, color(c));
            }
        };
        if end > l.saturating_add(3) {
            let center = mask(0.);
            if mask(local(l)) == center && mask(local(end - 1)) == center {
                let (left, rest) = row.split_at_mut((l - area.left) as usize);
                let (middle, right) = rest.split_at_mut((end - l) as usize);
                blend(middle, color(center));
                for (px, slot) in (area.left..l).zip(left) {
                    shade(px, slot);
                }
                for (px, slot) in (end..area.right).zip(right) {
                    shade(px, slot);
                }
                continue;
            }
        }
        for (px, slot) in (area.left..area.right).zip(row) {
            shade(px, slot);
        }
    }
    true
}

impl Frame<'_> {
    // 外层背景可以是清屏色或覆盖整个区域的第一个实色图元。前景按互不相交的
    // 水平带从左到右排列时，每个像素最多混合一次，不会因提前编码丢掉精度。
    pub(super) fn packed(&self, background: Color, count: usize, out: &mut Vec<u8>) -> Option<()> {
        if !self.list.groups.is_empty() {
            return None;
        }
        let mut quads = self.list.quads.as_slice();
        let mut bg = premul(background.to_linear());
        let scale = self.viewport.scale_factor;
        if let Some((first, rest)) = quads.split_first()
            && let Some(area) = super::solid_rect(first, self.layer(first.layer).ok()?, scale)
            && area.intersect(self.region) == self.region
        {
            bg = first.fill.to_linear();
            quads = rest;
        }
        let mut rects = Vec::new();
        let (mut right, mut bottom) = (0, 0);
        let mut band_top = 0;
        for q in quads {
            let rect = Rect::new(q, self.layer(q.layer).ok()?, scale, self.region)?;
            let a = rect.area;
            if a.top >= bottom {
                band_top = bottom;
                right = 0;
            }
            if a.left < right || a.top < band_top {
                return None;
            }
            right = a.right;
            bottom = bottom.max(a.bottom);
            rects.push(rect);
        }
        let color = encode(bg).0;
        if out.len() == count * 4 {
            out.as_chunks_mut::<4>().0.fill(color);
        } else {
            *out = color.repeat(count);
        }
        let pixels = out.as_chunks_mut::<4>().0;
        for rect in rects {
            rect.draw(
                pixels,
                self.region,
                |src| {
                    let mut c = bg;
                    over(&mut c, src);
                    encode(c).0
                },
                |row, c| row.fill(c),
            );
        }
        Some(())
    }
}
