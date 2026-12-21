//! 供原生连续截图等调用方使用的保留画面。
use crate::{Region, Renderer, Result, Snapshot, patch_rgba};
use scene::{AtlasUpdate, Viewport};

/// 连续渲染到同一张 RGBA8 画面。首帧和调整尺寸时完整绘制。
#[derive(Default)]
pub struct Surface {
    renderer: Renderer,
    last: Option<(Snapshot, Viewport)>,
    pixels: Option<Vec<u8>>,
}

impl Surface {
    /// 设置局部和整帧光栅化的并发上限，与 [Renderer::set_parallelism] 相同。
    pub fn set_parallelism(&mut self, workers: usize) {
        self.renderer.set_parallelism(workers);
    }

    /// 应用本帧图集增量，返回完整的借用画面。失败后不再复用旧底图。
    pub fn draw(
        &mut self,
        current: Snapshot,
        viewport: Viewport,
        atlas: &[AtlasUpdate],
    ) -> Result<&[u8]> {
        let last = self.last.take();
        self.renderer.apply_atlas(atlas)?;
        let old = last.as_ref().filter(|(_, v)| {
            v.width == viewport.width
                && v.height == viewport.height
                && v.scale_factor == viewport.scale_factor
        });
        let full = Region::full(viewport);
        if let Some((previous, _)) = old {
            if atlas.is_empty()
                && let Some(pixels) = current.reuse_scroll(
                    previous,
                    viewport,
                    &mut self.renderer,
                    &mut self.pixels,
                )?
            {
                self.pixels = Some(pixels);
            } else {
                for r in current.regions(previous, viewport, !atlas.is_empty()) {
                    let bytes = self.renderer.render_region(
                        &current.list,
                        &current.layers,
                        viewport,
                        current.background,
                        r,
                    )?;
                    if r == full {
                        self.pixels = Some(bytes);
                    } else {
                        patch_rgba(self.pixels.as_mut().unwrap(), viewport, r, &bytes);
                    }
                }
            }
        } else {
            self.pixels = Some(self.renderer.render(
                &current.list,
                &current.layers,
                viewport,
                current.background,
            )?);
        }
        self.last = Some((current, viewport));
        Ok(self.pixels.as_deref().unwrap())
    }
}
