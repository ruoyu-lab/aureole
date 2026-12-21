use scene::{LayerTransform, Quad, Viewport};

/// 物理像素矩形，左上包含，右下不包含。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Region {
    /// 左边界。
    pub left: u32,
    /// 上边界。
    pub top: u32,
    /// 右边界。
    pub right: u32,
    /// 下边界。
    pub bottom: u32,
}

impl Region {
    /// 整个视口。
    pub fn full(v: Viewport) -> Self {
        Self {
            right: v.width,
            bottom: v.height,
            ..Self::default()
        }
    }

    /// 图元经过合成层变换后实际遍历的像素范围，包括阴影和抗锯齿余量。
    pub fn for_quad(q: &Quad, layer: LayerTransform, v: Viewport) -> Self {
        if layer.is_projective() {
            return Self::full(v);
        }
        let [l, t, r, b] = q.bounds();
        let mut lo = [f32::INFINITY; 2];
        let mut hi = [f32::NEG_INFINITY; 2];
        for corner in [[l, t], [l, b], [r, t], [r, b]] {
            let p = layer.apply(corner);
            for j in 0..2 {
                lo[j] = lo[j].min(p[j] * v.scale_factor);
                hi[j] = hi[j].max(p[j] * v.scale_factor);
            }
        }
        Self {
            left: lo[0].floor() as u32,
            top: lo[1].floor() as u32,
            right: hi[0].ceil() as u32,
            bottom: hi[1].ceil() as u32,
        }
        .intersect(Self::full(v))
    }

    /// 是否没有可画的像素。
    pub fn is_empty(self) -> bool {
        self.left >= self.right || self.top >= self.bottom
    }
    /// 宽度。
    pub fn width(self) -> u32 {
        self.right.saturating_sub(self.left)
    }
    /// 高度。
    pub fn height(self) -> u32 {
        self.bottom.saturating_sub(self.top)
    }
    /// 两个区域共同覆盖的部分。
    pub fn intersect(self, other: Self) -> Self {
        Self {
            left: self.left.max(other.left),
            top: self.top.max(other.top),
            right: self.right.min(other.right),
            bottom: self.bottom.min(other.bottom),
        }
    }
    /// 包含两个区域的最小矩形。
    pub fn union(self, other: Self) -> Self {
        if self.is_empty() {
            return other;
        }
        if other.is_empty() {
            return self;
        }
        Self {
            left: self.left.min(other.left),
            top: self.top.min(other.top),
            right: self.right.max(other.right),
            bottom: self.bottom.max(other.bottom),
        }
    }
}
