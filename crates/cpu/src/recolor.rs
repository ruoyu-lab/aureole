//! 几何与图集未变的叶子分组，只有线性渐变换色时可以原地修补。
//! 确定色标影响区后从透明底重放该区域的所有图元，保留抗锯齿和遮挡顺序。
use super::{Frame, Pixel, Region, Result};
use scene::{LayerTransform, Quad};

/// 返回变化色标和相邻色标覆盖的参数闭区间。端点色还作用于渐变外。
fn interval(old: &[Pixel], new: &[Pixel], first: usize) -> Option<(f32, f32)> {
    let header = new.get(first..)?.get(..2)?;
    let [_, _, flags, n] = header[1];
    let count = n as usize;
    if (flags as u32 & 3) != 0 || count == 0 || count > new.len() {
        return None;
    }
    let colors = first + 2 + count.div_ceil(4);
    if old.get(first..colors)? != new.get(first..colors)? {
        return None;
    }
    let a = old.get(colors..colors + count)?;
    let b = new.get(colors..colors + count)?;
    let stop = |i: usize| new[first + 2 + i / 4][i % 4];
    let changed = |i: &usize| a[*i] != b[*i];
    let mut changed = (0..count).filter(changed);
    // 空区间表示该图元引用的渐变没变，表中其他渐变仍需检查。
    let Some(left) = changed.next() else {
        return Some((1., 0.));
    };
    let right = changed.next_back().unwrap_or(left);
    if (0..count).any(|i| !stop(i).is_finite() || (i > 0 && stop(i) < stop(i - 1))) {
        return None;
    }
    Some((
        if left == 0 {
            f32::NEG_INFINITY
        } else {
            stop(left - 1)
        },
        if right + 1 == count {
            f32::INFINITY
        } else {
            stop(right + 1)
        },
    ))
}

// 参数是物理采样点的仿射函数。在主轴上二分，副轴两个端点给出每列的最小值和最大值。
// 与着色器相同的 f32 计算顺序，避免在重复色标处反解坐标产生舍入偏差。
fn trim(
    mut area: Region,
    [a, _, c, _]: Pixel,
    offset: f32,
    [dx, dy]: [f32; 2],
    scale: f32,
    (lo, hi): (f32, f32),
) -> Region {
    let horizontal = a.abs() >= c.abs();
    let (start, end, near, far, dir) = if horizontal {
        (area.left, area.right, area.top, area.bottom - 1, a)
    } else {
        (area.top, area.bottom, area.left, area.right - 1, c)
    };
    let t = |i: u32, j: u32| {
        let (x, y) = if horizontal { (i, j) } else { (j, i) };
        a * ((x as f32 + 0.5) / scale - dx) + c * ((y as f32 + 0.5) / scale - dy) + offset
    };
    // 极端参数溢出时保守地重画全部候选区域。
    if [start, end - 1]
        .into_iter()
        .any(|i| !t(i, near).is_finite() || !t(i, far).is_finite())
    {
        return area;
    }
    let split = |before: bool| {
        let (mut l, mut r) = (start, end);
        while l < r {
            let i = l + (r - l) / 2;
            let (p, q) = (t(i, near), t(i, far));
            let low = p.max(q) < lo;
            let high = p.min(q) > hi;
            let skip = match (dir >= 0., before) {
                (true, true) => low,
                (true, false) => !high,
                (false, true) => high,
                (false, false) => !low,
            };
            if skip {
                l = i + 1;
            } else {
                r = i;
            }
        }
        l
    };
    let range = (split(true), split(false));
    if horizontal {
        (area.left, area.right) = range;
    } else {
        (area.top, area.bottom) = range;
    }
    area
}

pub(super) struct Patch {
    pub(super) area: Region,
    // 已完全被不透明图元覆盖的部分，无需擦除与重画底层。
    opaque: Option<usize>,
}

impl Frame<'_> {
    pub(super) fn replay(
        &self,
        first: usize,
        end: usize,
        parts: &[Patch],
        dst: &mut [Pixel],
    ) -> Result<()> {
        let stride = self.region.width() as usize;
        // 在同一块缓存中原位绘制。所有区域仍使用原分组的行距与绝对坐标。
        let mut draws = Vec::new();
        for i in first..end {
            let q = &self.list.quads[i];
            let bounds =
                Region::for_quad(q, self.layer(q.layer)?, self.viewport).intersect(self.region);
            if !bounds.is_empty() {
                draws.push((i, q, bounds));
            }
        }
        for part in parts {
            let area = part.area.intersect(self.region);
            if area.is_empty() {
                continue;
            }
            if part.opaque.is_none() {
                for y in area.top..area.bottom {
                    let offset = (y - self.region.top) as usize * stride
                        + (area.left - self.region.left) as usize;
                    dst[offset..offset + area.width() as usize].fill([0.; 4]);
                }
            }
            let start = part.opaque.map_or(first, |i| first + i);
            for &(i, q, bounds) in &draws {
                if i < start {
                    continue;
                }
                let visible = bounds.intersect(area);
                if !visible.is_empty() {
                    self.draw_area(i, q, dst, visible)?;
                }
            }
        }
        Ok(())
    }

    pub(super) fn recolor(
        &self,
        quads: &[Quad],
        old: &[Pixel],
        region: Region,
    ) -> Option<Vec<Patch>> {
        let new = &self.list.gradients;
        if old.len() != new.len() {
            return None;
        }
        let scale = self.viewport.scale_factor;
        let mut parts = Vec::new();
        for (index, q) in quads.iter().enumerate() {
            if q.border_gradient() != 0 {
                return None;
            }
            if q.gradient == 0 {
                continue;
            }
            let id = q.gradient as usize;
            let range = interval(old, new, id)?;
            if range.0 > range.1 {
                continue;
            }
            let layer = self.layers.get(q.layer as usize)?;
            if q.kind != Quad::SHAPE
                || q.transform != LayerTransform::IDENTITY.linear
                || layer.linear != q.transform
                || layer.is_projective()
                || !new[id].iter().all(|v| v.is_finite())
                || !new[id + 1][0].is_finite()
            {
                return None;
            }
            let mut area = Region::for_quad(q, *layer, self.viewport).intersect(region);
            if area.is_empty() {
                continue;
            }
            // 投影只取决于轮廓和阴影色，渐变变色不会影响形状外的像素。
            let [x, y, w, h] = q.rect;
            let [tx, ty] = layer.offset;
            let aligned = matches!(scale, 1. | 2. | 4. | 8.)
                && [x, y, w, h, tx, ty]
                    .into_iter()
                    .chain(q.radii)
                    .all(|v| (v * scale).fract() == 0. && (v * scale).abs() <= 1_048_576.);
            if aligned {
                area = area.intersect(Region {
                    left: ((x + tx) * scale) as u32,
                    top: ((y + ty) * scale) as u32,
                    right: ((x + w + tx) * scale) as u32,
                    bottom: ((y + h + ty) * scale) as u32,
                });
            }
            area = self.plan(q.clip, area).area;
            if area.is_empty() {
                continue;
            }
            let patch = trim(area, new[id], new[id + 1][0], layer.offset, scale, range);
            if patch.is_empty() {
                continue;
            }
            let radius = q.radii.into_iter().fold(0., f32::max);
            let center = patch.intersect(Region {
                left: ((x + tx + radius) * scale).ceil() as u32,
                right: ((x + w + tx - radius) * scale).floor() as u32,
                ..patch
            });
            let count = new[id + 1][3] as usize;
            let start = id + 2 + count.div_ceil(4);
            if aligned
                && q.border_width == 0.
                && q.opacity == 1.
                && layer.opacity == 1.
                && new[start..start + count].iter().all(|c| c[3] == 1.)
                && !center.is_empty()
                && self.plan(q.clip, center).full()
            {
                parts.push(Patch {
                    area: center,
                    opaque: Some(index),
                });
                for edge in [
                    Region {
                        right: center.left,
                        ..patch
                    },
                    Region {
                        left: center.right,
                        ..patch
                    },
                ] {
                    if !edge.is_empty() {
                        parts.push(Patch {
                            area: edge,
                            opaque: None,
                        });
                    }
                }
            } else {
                parts.push(Patch {
                    area: patch,
                    opaque: None,
                });
            }
            if parts.len() > 64 {
                return None;
            }
        }
        let cost = parts
            .iter()
            .map(|p| super::damage::pixels(p.area))
            .sum::<u64>();
        (cost * 4 < super::damage::pixels(region) * 3).then_some(parts)
    }
}
