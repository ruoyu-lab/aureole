//! 在图元外先求出轴对齐裁剪的外边界和必然全覆盖的中间条带。
//! 变换、亚像素边缘和圆角交叠仍按原顺序计算覆盖率。
use super::{Frame, Region};
use scene::LayerTransform;

pub(super) struct Plan {
    pub area: Region,
    inner: Region,
    horizontal: [u32; 2],
    vertical: [u32; 2],
}

impl Plan {
    pub fn full(&self) -> bool {
        self.inner.intersect(self.area) == self.area
            && ((self.horizontal[0] <= self.area.left && self.horizontal[1] >= self.area.right)
                || (self.vertical[0] <= self.area.top && self.vertical[1] >= self.area.bottom))
    }
    /// 当前行中所有裁剪都不改变覆盖率的连续区间。
    pub fn span(&self, y: u32) -> [u32; 2] {
        if y < self.inner.top || y >= self.inner.bottom {
            return [0; 2];
        }
        if y >= self.vertical[0] && y < self.vertical[1] {
            return [self.inner.left, self.inner.right];
        }
        [
            self.inner.left.max(self.horizontal[0]),
            self.inner.right.min(self.horizontal[1]),
        ]
    }
    pub fn clear(&self, x: u32, y: u32) -> bool {
        x >= self.inner.left
            && x < self.inner.right
            && y >= self.inner.top
            && y < self.inner.bottom
            && ((x >= self.horizontal[0] && x < self.horizontal[1])
                || (y >= self.vertical[0] && y < self.vertical[1]))
    }
}

impl Frame<'_> {
    pub(super) fn plan(&self, mut id: u32, mut area: Region) -> Plan {
        let original = area;
        let fallback = || Plan {
            area: original,
            inner: Region::default(),
            horizontal: [0; 2],
            vertical: [0; 2],
        };
        let scale = self.viewport.scale_factor;
        let mut inner = area;
        let mut horizontal = [area.left, area.right];
        let mut vertical = [area.top, area.bottom];
        let mut left = self.list.clips.len();
        while id != 0 {
            if left == 0 {
                return fallback();
            }
            left -= 1;
            let Some(c) = self.list.clips.get(id as usize - 1) else {
                return fallback();
            };
            let Ok(layer) = self.layer(c.layer & !scene::Clip::PROJECTIVE) else {
                return fallback();
            };
            if layer.linear != LayerTransform::IDENTITY.linear
                || c.inverse_linear != layer.linear
                || c.inverse_offset != [0.; 2]
                || !(0.25..=8.).contains(&scale)
            {
                return fallback();
            }
            let [cx, cy] = c.center;
            let [w, h] = c.half_size;
            let [tx, ty] = layer.offset;
            let values = [cx, cy, w, h, tx, ty].map(|v| v * scale);
            if values
                .iter()
                .any(|v| !v.is_finite() || v.abs() > 1_048_576.)
                || w <= 0.
                || h <= 0.
            {
                return fallback();
            }
            let [x, y, w, h, tx, ty] = values;
            let edges = [x + tx - w, y + ty - h, x + tx + w, y + ty + h];
            // 非整数边缘保留抗锯齿和浮点舍入余量。边带仍逐像素跑完整裁剪链。
            let exact = matches!(scale, 1. | 2. | 4. | 8.)
                && values.iter().all(|v| (2. * v).fract() == 0.)
                && edges.iter().all(|v| v.fract() == 0.)
                && c.radii.iter().all(|r| (r * scale).fract() == 0.);
            let pad = if exact { 0. } else { 2. };
            let [l, t, r, b] = edges;
            area = area.intersect(Region {
                left: (l - pad).floor() as u32,
                top: (t - pad).floor() as u32,
                right: (r + pad).ceil() as u32,
                bottom: (b + pad).ceil() as u32,
            });
            inner = inner.intersect(Region {
                left: (l + pad).ceil() as u32,
                top: (t + pad).ceil() as u32,
                right: (r - pad).floor() as u32,
                bottom: (b - pad).floor() as u32,
            });
            if area.is_empty() {
                break;
            }
            let norm = scene::normalize_radii(c.radii, c.half_size);
            let left_r = (norm[0].max(norm[3]) * scale).ceil() + pad;
            let right_r = (norm[1].max(norm[2]) * scale).ceil() + pad;
            let top_r = (norm[0].max(norm[1]) * scale).ceil() + pad;
            let bottom_r = (norm[2].max(norm[3]) * scale).ceil() + pad;
            let inner_x = [(l + left_r).ceil() as u32, (r - right_r).max(0.).floor() as u32];
            let inner_y = [(t + top_r).ceil() as u32, (b - bottom_r).max(0.).floor() as u32];
            if !(area.left >= inner_x[0] && area.right <= inner_x[1]
                || area.top >= inner_y[0] && area.bottom <= inner_y[1])
            {
                horizontal[0] = horizontal[0].max(inner_x[0]);
                horizontal[1] = horizontal[1].min(inner_x[1]);
                vertical[0] = vertical[0].max(inner_y[0]);
                vertical[1] = vertical[1].min(inner_y[1]);
            }
            id = c.parent;
        }
        Plan {
            area,
            inner,
            horizontal,
            vertical,
        }
    }
}
