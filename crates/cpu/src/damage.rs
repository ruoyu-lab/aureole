//! 比较相邻两帧的屏幕覆盖范围。只保留一份旧场景，绘制失败时不更新基准。
use crate::Region;
use scene::{Color, DisplayList, LayerTransform, Quad, Viewport};
use std::sync::Arc;

/// 一次绘制使用的不可变场景、合成姿态和清屏色。共享显示列表即可。
pub struct Snapshot {
    /// 当前显示列表。
    pub list: Arc<DisplayList>,
    /// 当前所有层的变换。
    pub layers: Vec<LayerTransform>,
    /// 当前清屏色。
    pub background: Color,
}

impl Snapshot {
    fn layer(&self, quad: &Quad) -> Option<LayerTransform> {
        self.layers.get(quad.layer as usize).copied()
    }

    fn bounds(&self, q: &Quad, viewport: Viewport) -> Region {
        self.layer(q).map_or_else(
            || Region::full(viewport),
            |l| Region::for_quad(q, l, viewport),
        )
    }

    /// 所有变化的外接矩形，供只接受一次提交的宿主使用。
    pub fn changes(&self, old: &Self, viewport: Viewport, atlas_changed: bool) -> Region {
        self.collect(old, viewport, atlas_changed, None)
    }

    /// 最多保留八处互不相交的变化。分开画至少省一半像素时才返回多块。
    /// 两帧视口必须相同，尺寸变化时调用方需要完整重画。
    pub fn regions(&self, old: &Self, viewport: Viewport, atlas_changed: bool) -> Vec<Region> {
        let mut parts = Vec::new();
        let bounds = self.collect(old, viewport, atlas_changed, Some(&mut parts));
        if parts.len() > 1 && parts.iter().copied().map(pixels).sum::<u64>() * 2 < pixels(bounds) {
            return parts;
        }
        parts.clear();
        if !bounds.is_empty() {
            parts.push(bounds);
        }
        parts
    }

    fn collect(
        &self,
        old: &Self,
        viewport: Viewport,
        atlas_changed: bool,
        mut pieces: Option<&mut Vec<Region>>,
    ) -> Region {
        let (a, b) = (&old.list, &self.list);
        // 裁剪和分组可以引用图元自身以外的层，效果表中的下标也可能复用。
        // 这些关联变化时整帧重绘，不能仅比较 Quad。
        if self.background != old.background
            || a.extended != b.extended
            || a.clips != b.clips
            || a.groups != b.groups
            || a.gradients != b.gradients
            || a.quad_effects != b.quad_effects
            || (self.layers != old.layers
                && (!b.groups.is_empty()
                    || b.clips.iter().any(|clip| {
                        // 滚动条淡出等只改变自身的层，不影响其他图元的裁剪。
                        let i = (clip.layer & !scene::Clip::PROJECTIVE) as usize;
                        self.layers.get(i) != old.layers.get(i)
                    })))
        {
            return Region::full(viewport);
        }
        let mut region = Region::default();
        for i in 0..a.quads.len().max(b.quads.len()) {
            let (before, after) = (a.quads.get(i), b.quads.get(i));
            if let (Some(p), Some(q)) = (before, after) {
                let uses_atlas = matches!(
                    q.kind,
                    Quad::MASK_GLYPH
                        | Quad::COLOR_GLYPH
                        | Quad::PATH
                        | Quad::IMAGE
                        | Quad::IMAGE_TEXTURE
                );
                if p == q && !(atlas_changed && uses_atlas) && old.layer(p) == self.layer(q) {
                    continue;
                }
            }
            // 同时清除旧位置、绘制新位置。范围内的背景和所有相交图元都会重新参与混合。
            for r in [
                before.map(|q| old.bounds(q, viewport)),
                after.map(|q| self.bounds(q, viewport)),
            ]
            .into_iter()
            .flatten()
            {
                if r.is_empty() {
                    continue;
                }
                region = region.union(r);
                if let Some(parts) = pieces.as_deref_mut() {
                    merge(parts, r);
                    if parts.len() > 8 {
                        parts.clear();
                        pieces = None;
                    }
                }
            }
        }
        region
    }
}

pub(super) fn pixels(r: Region) -> u64 {
    u64::from(r.width()) * u64::from(r.height())
}

// 合并重叠或紧邻的区域，避免把标题与远处滚动条之间未变化的内容也重画。
fn merge(parts: &mut Vec<Region>, mut rect: Region) {
    let mut i = 0;
    while i < parts.len() {
        let r = parts[i];
        let joined = r.union(rect);
        if !r.intersect(rect).is_empty() || pixels(joined) * 4 <= (pixels(r) + pixels(rect)) * 5 {
            rect = joined;
            parts.swap_remove(i);
            i = 0;
        } else {
            i += 1;
        }
    }
    parts.push(rect);
}
