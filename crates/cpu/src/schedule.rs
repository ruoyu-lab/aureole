//! 依据可见图元的实际覆盖范围估计整帧重画所需工作量。
use crate::Region;
use scene::{LayerTransform, Quad, Viewport};

/// 以百万像素为单位的估算。纯色填充和需要逐像素着色的内容分开统计。
#[derive(Clone, Copy, Default)]
pub struct Workload {
    /// 目标区域的像素数。
    pub megapixels: f64,
    /// 需要采样、计算效果或混合的覆盖量，包含不同图元之间的重复覆盖。
    pub shaded: f64,
}

impl Workload {
    /// 只用于决定调度方式。无法估计的变换按覆盖整个区域计算，不改变实际渲染。
    pub fn estimate(
        quads: &[Quad],
        layers: &[LayerTransform],
        viewport: Viewport,
        region: Region,
    ) -> Self {
        let pixels = f64::from(region.width()) * f64::from(region.height());
        let mut work = 0.;
        for q in quads {
            let layer = layers
                .get(q.layer as usize)
                .copied()
                .unwrap_or(LayerTransform::IDENTITY);
            if layer.opacity <= 0. || q.opacity <= 0. {
                continue;
            }
            let simple = q.kind == Quad::SHAPE
                && q.gradient == 0
                && q.border_gradient() == 0
                && q.clip == 0
                && q.shadow_color.is_transparent()
                && q.transform == LayerTransform::IDENTITY.linear
                && layer.linear == q.transform
                && !layer.is_projective();
            if simple && q.opacity == 1. && layer.opacity == 1. && q.fill.0[3] == 255 {
                continue;
            }
            let area = Region::for_quad(q, layer, viewport).intersect(region);
            let weight = if simple {
                0.25
            } else if q.kind == Quad::SHAPE {
                1.
            } else {
                1.5
            };
            work += weight * f64::from(area.width()) * f64::from(area.height());
            if work >= pixels * 8. {
                break;
            }
        }
        Self {
            megapixels: pixels / 1e6,
            shaded: work.min(pixels * 8.) / 1e6,
        }
    }
}
