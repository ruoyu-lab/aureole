//! 直接消费 Aureole 显示列表的 SDR 软件渲染器。无需 GPU、窗口或系统字体接口。
//! 图集在帧间保留。像素在线性光下预乘合成，最终输出直通 RGBA8 sRGB。
mod blend;
mod cache;
pub use cache::{CacheStats, DEFAULT_CACHE_BUDGET};
mod clip;
mod color;
mod damage;
pub use damage::Snapshot;
mod scroll;
pub use scroll::patch as patch_rgba;
mod surface;
pub use surface::Surface;
mod effects;
mod paint;
#[cfg(not(target_arch = "wasm32"))]
mod parallel;
mod recolor;
mod region;
mod schedule;
pub use schedule::Workload;
mod solid;
pub use region::Region;
mod texture;
use paint::Paint;
use scene::{AtlasUpdate, BlendMode, Color, DisplayList, LayerTransform, Quad, Viewport};
use std::fmt;
use texture::Textures;

/// 无法呈现时明确区分坏数据和未支持的效果，避免无声漏画。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    /// 输入不完整或越界。
    Invalid(&'static str),
    /// 需要 GPU 或此后端暂不支持。
    Unsupported(&'static str),
    /// 画面或中间缓冲超过预算。
    TooLarge,
}
impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid(s) => write!(f, "无效场景数据：{s}"),
            Self::Unsupported(s) => write!(f, "CPU 渲染暂不支持{s}"),
            Self::TooLarge => f.write_str("CPU 渲染尺寸或分组深度超限"),
        }
    }
}
impl std::error::Error for Error {}
type Result<T> = std::result::Result<T, Error>;
type Pixel = [f32; 4];
type Point = [f32; 2];
fn count(w: u32, h: u32) -> Result<usize> {
    match w.checked_mul(h) {
        Some(0) => Err(Error::Invalid("空尺寸")),
        Some(n) if n <= 16 * 1024 * 1024 => Ok(n as usize),
        _ => Err(Error::TooLarge),
    }
}
fn mul(c: Pixel, a: f32) -> Pixel {
    c.map(|v| v * a)
}
fn mix(a: Pixel, b: Pixel, t: f32) -> Pixel {
    std::array::from_fn(|i| a[i] + (b[i] - a[i]) * t)
}
fn premul([r, g, b, a]: Pixel) -> Pixel {
    [r * a, g * a, b * a, a]
}
fn encode([r, g, b, a]: Pixel) -> Color {
    if a > 0. {
        Color::from_linear([r / a, g / a, b / a, a])
    } else {
        Color::TRANSPARENT
    }
}
fn over(dst: &mut Pixel, src: Pixel) {
    let f = 1. - src[3];
    for i in 0..4 {
        dst[i] = src[i] + dst[i] * f;
    }
}
fn transform([a, b, c, d]: Pixel, [x, y]: Point, [tx, ty]: Point) -> Point {
    [a * x + c * y + tx, b * x + d * y + ty]
}
fn inverse([a, b, c, d]: Pixel) -> Option<Pixel> {
    let det = a * d - b * c;
    (det.abs() > 1e-9).then(|| [d / det, -b / det, -c / det, a / det])
}
fn sub([x, y]: Point, [a, b]: Point) -> Point {
    [x - a, y - b]
}
fn distance(p: Point, half: Point, r: Pixel) -> f32 {
    scene::sd_rounded_rect(p, half, r)
}
fn coverage(d: f32, scale: f32) -> f32 {
    (0.5 - d * scale).clamp(0., 1.)
}

// 不透明纯色块只在边界对齐物理像素、无圆角、无裁剪和阴影时才能直接填充。
fn solid_rect(q: &Quad, layer: LayerTransform, scale: f32) -> Option<Region> {
    let [x, y, w, h] = q.rect;
    if q.kind == Quad::SHAPE
        && q.clip == 0
        && q.gradient == 0
        && q.opacity == 1.
        && layer.opacity == 1.
        && q.fill.0[3] == 255
        && q.radii == [0.; 4]
        && q.border_width == 0.
        && q.shadow_color.is_transparent()
        && q.transform == [1., 0., 0., 1.]
        && layer.linear == q.transform
    {
        let [left, top] = layer.apply([x, y]);
        let edges = [left, top, left + w, top + h].map(|s| s * scale);
        if edges.iter().all(|e| e.fract() == 0.) {
            let [left, top, right, bottom] = edges.map(|e| e as u32);
            return Some(Region {
                left,
                top,
                right,
                bottom,
            });
        }
    }
    None
}

/// 软件渲染上下文。每个窗口独立维护一份，按顺序应用图集增量。
#[derive(Default)]
pub struct Renderer {
    textures: Textures,
    effects: effects::Effects,
    buffer: Vec<Pixel>,
    cache: cache::Cache,
    workers: usize,
}
impl Renderer {
    /// 设置原生光栅化并发上限（含调用线程）。0 自动选择，1 强制串行。
    /// 单线程 WASM 不在模块内部启动原生线程。
    pub fn set_parallelism(&mut self, workers: usize) {
        self.workers = workers;
    }

    /// 设置各分组共享的光栅缓存预算。移动端默认 32 MiB，桌面默认 64 MiB，0 关闭，降低时立即淘汰旧条目。
    pub fn set_cache_budget(&mut self, bytes: usize) {
        self.cache.set_budget(bytes);
    }
    /// 释放可以重新生成的像素、分组、遮罩和渐变缓存，保留图集与应用设置。
    pub fn release_caches(&mut self) {
        self.buffer = Vec::new();
        self.effects = effects::Effects::default();
        self.cache.clear();
    }
    /// 最近一次绘制的缓存统计。
    pub fn cache_stats(&self) -> CacheStats {
        self.cache.stats
    }
    /// 上传图集增量或完整快照。
    pub fn apply_atlas(&mut self, updates: &[AtlasUpdate]) -> Result<()> {
        if !updates.is_empty() {
            self.cache.clear();
        }
        self.textures.apply(updates)
    }
    /// 按物理尺寸输出 RGBA8，逐行紧密排列。空层表表示只有单位根层。
    pub fn render(
        &mut self,
        list: &DisplayList,
        layers: &[LayerTransform],
        viewport: Viewport,
        background: Color,
    ) -> Result<Vec<u8>> {
        self.render_region(list, layers, viewport, background, Region::full(viewport))
    }

    /// 仅重绘视口内指定的物理像素区域。按原来的层次顺序重放全部相交图元，
    /// 坐标、裁剪和采样仍相对于完整视口。返回值不含行间填充。
    pub fn render_region(
        &mut self,
        list: &DisplayList,
        layers: &[LayerTransform],
        viewport: Viewport,
        background: Color,
        region: Region,
    ) -> Result<Vec<u8>> {
        let mut pixels = Vec::new();
        self.render_region_into(list, layers, viewport, background, region, &mut pixels)?;
        Ok(pixels)
    }

    /// 与 render_region 相同，复用调用方的输出存储。所有旧像素都会被覆盖。
    pub fn render_region_into(
        &mut self,
        list: &DisplayList,
        layers: &[LayerTransform],
        viewport: Viewport,
        background: Color,
        region: Region,
        out: &mut Vec<u8>,
    ) -> Result<()> {
        if region.intersect(Region::full(viewport)) != region {
            return Err(Error::Invalid("重绘范围越界"));
        }
        let n = count(region.width(), region.height())?;
        if !viewport.scale_factor.is_finite() || viewport.scale_factor <= 0. {
            return Err(Error::Invalid("缩放系数"));
        }
        if list.extended {
            return Err(Error::Unsupported("扩展色域"));
        }
        let layers = if layers.is_empty() {
            &[LayerTransform::IDENTITY][..]
        } else {
            layers
        };
        self.cache.stats.repairs = 0;
        self.cache.stats.hits = 0;
        self.cache.stats.misses = 0;
        let mut frame = Frame {
            cache: &mut self.cache,
            #[cfg(not(target_arch = "wasm32"))]
            workers: self.workers,
            list,
            layers,
            textures: &self.textures,
            effects: &self.effects,
            viewport,
            group: 0,
            region,
        };
        if frame.packed(background, n, out).is_some() {
            return Ok(());
        }
        // 画面只有一个分组时直接与清屏色合成并编码，避免再写一整张浮点缓冲。
        if let [group] = list.groups.as_slice()
            && group.clip == 0
            && !list.quads.is_empty()
            && group.quads == (0..list.quads.len() as u32)
        {
            frame.group = 1;
            let (signature, raster) = frame.raster(group, 0)?;
            let alpha = frame.layer(group.layers.start)?.group_opacity;
            let bg = premul(background.to_linear());
            let area = raster.area;
            out.resize(n * 4, 0);
            if area != region {
                out.as_chunks_mut::<4>().0.fill(encode(bg).0);
            }
            let pitch = region.width() as usize;
            let first =
                (area.top - region.top) as usize * pitch + (area.left - region.left) as usize;
            color::group(
                self.workers,
                &raster.pixels,
                area.width() as usize,
                &mut out.as_chunks_mut::<4>().0[first..],
                pitch,
                |s| {
                    let mut dst = bg;
                    blend::apply(&mut dst, s, alpha);
                    dst
                },
            );
            frame.cache.store(signature, raster);
            return Ok(());
        }
        // 首帧与窗口缩放时，大片纯色底无需分配等大的浮点合成缓冲。
        // 先填好最终 RGBA8，再仅合成前景的外接矩形。
        let flat = if region == Region::full(viewport) {
            frame.flat_background()?
        } else {
            None
        };
        if let Some((_, work)) = flat {
            frame.region = work;
        }
        let work = frame.region;
        let length = work.width() as usize * work.height() as usize;
        self.buffer.clear();
        self.buffer.resize(length, premul(background.to_linear()));
        frame.paint_range(0, list.quads.len(), 0, &mut self.buffer)?;
        if frame.group != list.groups.len() {
            return Err(Error::Invalid("分组范围"));
        }
        out.resize(n * 4, 0);
        if let Some((color, _)) = flat {
            out.as_chunks_mut::<4>().0.fill(color.0);
        }
        let pitch = region.width() as usize;
        let first = (work.top - region.top) as usize * pitch + (work.left - region.left) as usize;
        color::write(
            &self.buffer,
            work.width() as usize,
            &mut out.as_chunks_mut::<4>().0[first..],
            pitch,
            |c| *c,
        );
        Ok(())
    }
}

struct Frame<'a> {
    cache: &'a mut cache::Cache,
    #[cfg(not(target_arch = "wasm32"))]
    workers: usize,
    list: &'a DisplayList,
    layers: &'a [LayerTransform],
    textures: &'a Textures,
    effects: &'a effects::Effects,
    viewport: Viewport,
    group: usize,
    region: Region,
}
impl Frame<'_> {
    fn flat_background(&self) -> Result<Option<(Color, Region)>> {
        let Some((base, rest)) = self.list.quads.split_first() else {
            return Ok(None);
        };
        if self.list.groups.first().is_some_and(|g| g.quads.start == 0) {
            return Ok(None);
        }
        let Some(block) = solid_rect(base, self.layer(base.layer)?, self.viewport.scale_factor)
        else {
            return Ok(None);
        };
        if block.intersect(self.region) != self.region {
            return Ok(None);
        }
        let mut work = Region::default();
        for q in rest {
            work = work.union(Region::for_quad(q, self.layer(q.layer)?, self.viewport));
            if work == self.region {
                return Ok(None);
            }
        }
        Ok((!work.is_empty()).then_some((base.fill, work)))
    }

    fn layer(&self, id: u32) -> Result<LayerTransform> {
        let l = *self
            .layers
            .get(id as usize)
            .ok_or(Error::Invalid("合成层下标"))?;
        if l.is_projective() {
            return Err(Error::Unsupported("透视变换"));
        }
        Ok(l)
    }
    fn clip(&self, mut id: u32, p: Point) -> Result<f32> {
        let mut alpha = 1.;
        let mut depth = 0;
        while id != 0 {
            depth += 1;
            if depth > self.list.clips.len() {
                return Err(Error::Invalid("裁剪循环"));
            }
            let c = self
                .list
                .clips
                .get(id as usize - 1)
                .ok_or(Error::Invalid("裁剪下标"))?;
            let layer = self.layer(c.layer & !scene::Clip::PROJECTIVE)?;
            let Some(inv) = inverse(layer.linear) else {
                return Ok(0.);
            };
            let local = transform(inv, sub(p, layer.offset), [0.; 2]);
            let xy = transform(c.inverse_linear, local, c.inverse_offset);
            alpha *= coverage(
                distance(sub(xy, c.center), c.half_size, c.radii),
                self.viewport.scale_factor,
            );
            if alpha == 0. {
                break;
            }
            id = c.parent;
        }
        Ok(alpha)
    }

    fn raster(
        &mut self,
        g: &scene::Group,
        depth: usize,
    ) -> Result<(Option<cache::Signature>, cache::Raster)> {
        let i = g.quads.start as usize;
        let stop = g.quads.end as usize;
        if g.blur != 0. || g.filter != 0 || g.mask.is_some() || g.blend != BlendMode::Normal {
            return Err(Error::Unsupported("分组滤镜、模糊、遮罩或特殊混合"));
        }
        if depth >= 32
            || self.region.width() as usize * self.region.height() as usize * (depth + 2)
                > 32 * 1024 * 1024
        {
            return Err(Error::TooLarge);
        }
        self.layer(g.layers.start)?;
        let mut area = Region::default();
        for q in &self.list.quads[i..stop] {
            area = area.union(Region::for_quad(q, self.layer(q.layer)?, self.viewport));
        }
        area = area.intersect(self.region);
        // 即使整组都在屏外，也要沿原路径检查纹理、分组和不支持的效果。
        if area.is_empty() {
            area = self.region;
        }
        let (signature, hit) = self.cached(g, area);
        let raster = match hit {
            Some(cache::Reuse::Exact(hit)) => hit,
            Some(cache::Reuse::Repair(mut raster, regions)) => {
                let parent = self.region;
                self.region = area;
                #[cfg(not(target_arch = "wasm32"))]
                let threaded = if self.workers != 1
                    && regions.iter().map(|r| damage::pixels(r.area)).sum::<u64>() >= 256 * 1024
                {
                    self.parallel(i, stop, &mut raster.pixels, Some(&regions))
                } else {
                    None
                };
                #[cfg(target_arch = "wasm32")]
                let threaded: Option<Result<()>> = None;
                if let Some(result) = threaded {
                    result?;
                } else {
                    self.replay(i, stop, &regions, &mut raster.pixels)?;
                }
                self.region = parent;
                raster
            }
            None => {
                let parent = std::mem::replace(&mut self.region, area);
                let mut pixels = vec![[0.; 4]; area.width() as usize * area.height() as usize];
                self.paint_range(i, stop, depth + 1, &mut pixels)?;
                self.region = parent;
                cache::Raster { area, pixels }
            }
        };
        Ok((signature, raster))
    }

    fn paint_range(
        &mut self,
        start: usize,
        end: usize,
        depth: usize,
        dst: &mut [Pixel],
    ) -> Result<()> {
        // 只拆不含子分组的连续图元。分组入缓存和叠加透明度仍由调用线程执行。
        #[cfg(not(target_arch = "wasm32"))]
        if self.workers != 1
            && dst.len() >= 256 * 1024
            && self.list.groups.get(self.group).is_none_or(|g| {
                g.quads.start > end as u32 || (g.quads.start == end as u32 && !g.quads.is_empty())
            })
            && let Some(result) = self.parallel(start, end, dst, None)
        {
            return result;
        }
        self.range(start, end, depth, dst)
    }

    // 分组按前序连续排列，同一个起点也可能有多层。组内先叠放，最后只乘一次透明度。
    fn range(&mut self, mut i: usize, end: usize, depth: usize, dst: &mut [Pixel]) -> Result<()> {
        let w = self.region.width() as usize;
        let scale = self.viewport.scale_factor;
        while i < end
            || self
                .list
                .groups
                .get(self.group)
                .is_some_and(|g| g.quads.is_empty() && g.quads.start as usize == i)
        {
            if let Some(g) = self
                .list
                .groups
                .get(self.group)
                .filter(|g| g.quads.start as usize == i)
            {
                let stop = g.quads.end as usize;
                if stop < i || stop > end {
                    return Err(Error::Invalid("交叉分组"));
                }
                self.group += 1;
                if i == stop {
                    continue;
                }
                let (signature, raster) = self.raster(g, depth)?;
                let area = raster.area;
                let alpha = self.layer(g.layers.start)?.group_opacity;
                let plan = self.plan(g.clip, area);
                let visible = plan.area;
                if !visible.is_empty() {
                    for y in visible.top..visible.bottom {
                        let start = (y - self.region.top) as usize * w
                            + (visible.left - self.region.left) as usize;
                        let from = (y - area.top) as usize * area.width() as usize
                            + (visible.left - area.left) as usize;
                        let len = visible.width() as usize;
                        let row = &mut dst[start..start + len];
                        let src = &raster.pixels[from..from + len];
                        if plan.full() {
                            blend::row(row, src, alpha);
                        } else {
                            for (x, (out, &pixel)) in
                                (visible.left..visible.right).zip(row.iter_mut().zip(src))
                            {
                                if pixel[3] <= 0. {
                                    continue;
                                }
                                let p = [(x as f32 + 0.5) / scale, (y as f32 + 0.5) / scale];
                                let clip = if plan.clear(x, y) {
                                    1.
                                } else {
                                    self.clip(g.clip, p)?
                                };
                                over(out, mul(pixel, alpha * clip));
                            }
                        }
                    }
                }
                self.cache.store(signature, raster);
                i = stop;
            } else {
                self.draw(i, &self.list.quads[i], dst)?;
                i += 1;
            }
        }
        Ok(())
    }

    fn draw(&self, i: usize, q: &Quad, dst: &mut [Pixel]) -> Result<()> {
        let area = Region::for_quad(q, self.layer(q.layer)?, self.viewport).intersect(self.region);
        self.draw_area(i, q, dst, area)
    }

    fn draw_area(&self, i: usize, q: &Quad, dst: &mut [Pixel], area: Region) -> Result<()> {
        let layer = self.layer(q.layer)?;
        let (Some(inv), Some(local)) = (inverse(layer.linear), inverse(q.transform)) else {
            return Ok(());
        };
        let [x, y, w, h] = q.rect;
        if w <= 0. || h <= 0. || q.opacity <= 0. || layer.opacity <= 0. {
            return Ok(());
        }
        let tex = self
            .textures
            .get(q.kind, i as u32, &self.list.quad_effects)?;
        let half = [w * 0.5, h * 0.5];
        let center = [x + half[0], y + half[1]];
        let scale = self.viewport.scale_factor;
        if area.is_empty() {
            return Ok(());
        }
        let plan = self.plan(q.clip, area);
        let area = plan.area;
        let mut unclipped;
        let q = if q.clip != 0 && plan.full() {
            unclipped = *q;
            unclipped.clip = 0;
            &unclipped
        } else {
            q
        };
        let stride = self.region.width() as usize;
        if q.border_gradient() == 0
            && let Some(block) = solid_rect(q, layer, scale)
        {
            let block = block.intersect(area);
            if !block.is_empty() {
                let color = q.fill.to_linear();
                for py in block.top..block.bottom {
                    let start = (py - self.region.top) as usize * stride
                        + (block.left - self.region.left) as usize;
                    dst[start..start + block.width() as usize].fill(color);
                }
            }
            return Ok(());
        }
        // 裁剪收窄过的范围不能让整块填充越过边界。
        if !area.is_empty() && solid::draw(q, layer, scale, self.region, area, dst) {
            return Ok(());
        }
        if q.gradient != 0
            && matches!(
                q.kind,
                Quad::COLOR_GLYPH | Quad::IMAGE | Quad::IMAGE_TEXTURE
            )
        {
            return Err(Error::Unsupported("图片颜色滤镜"));
        }
        let fill = Paint::new(self.list, q.gradient, q.fill)?;
        let border = Paint::new(self.list, q.border_gradient(), q.border_color)?;
        if area.is_empty() {
            return Ok(());
        }
        let axis = |v| {
            let [x, y] = transform(layer.linear, transform(q.transform, v, [0.; 2]), [0.; 2]);
            (x * x + y * y).sqrt()
        };
        let aa = scale * axis([1., 0.]).min(axis([0., 1.]));
        let shadow = self.effects.shadow(q, layer, scale);
        let mut shader = paint::Shader::new(
            q,
            half,
            aa,
            tex,
            fill,
            border,
            area.width() as usize,
            self.effects,
        );
        let opaque_gradient = q.kind == Quad::SHAPE
            && q.border_width == 0.
            && q.opacity == 1.
            && layer.opacity == 1.
            && shader.opaque_linear();
        let skip_center = (q.kind == Quad::SHADOW || opaque_gradient)
            && inv == LayerTransform::IDENTITY.linear
            && local == inv;
        let norm = scene::normalize_radii(q.radii, half);
        let radius = norm.into_iter().fold(0., f32::max);
        for py in area.top..area.bottom {
            // 独立外阴影在形状完全覆盖处的贡献恒为零。左右两端都在内部时跳过整段。
            let (mut l, mut r) = (area.left, area.left);
            if skip_center {
                let ly = (py as f32 + 0.5) / scale - layer.offset[1] - center[1];
                let inset = if ly < -half[1] + norm[0].max(norm[1]) || ly > half[1] - norm[2].max(norm[3]) {
                    radius
                } else {
                    0.
                };
                let [a, b] = plan.span(py);
                let start = (((x + layer.offset[0] + inset) * scale).ceil() as u32).max(a);
                let end = (((x + w + layer.offset[0] - inset) * scale).floor() as u32).min(b);
                let inside = |px: u32| {
                    let lx = (px as f32 + 0.5) / scale - layer.offset[0] - center[0];
                    coverage(distance([lx, ly], half, q.radii), aa) == 1.
                };
                if start < end && inside(start) && inside(end - 1) {
                    (l, r) = (start, end);
                    if opaque_gradient {
                        let offset = (py - self.region.top) as usize * stride
                            + (start - self.region.left) as usize;
                        let y = (py as f32 + 0.5) / scale - layer.offset[1];
                        shader.linear_span(
                            &mut dst[offset..offset + (end - start) as usize],
                            start,
                            area.left,
                            scale,
                            layer.offset[0],
                            y,
                        );
                    }
                }
            }
            for px in (area.left..l).chain(r..area.right) {
                let p = [(px as f32 + 0.5) / scale, (py as f32 + 0.5) / scale];
                let clip = if q.clip == 0 || plan.clear(px, py) {
                    1.
                } else {
                    self.clip(q.clip, p)?
                };
                if clip <= 0. {
                    continue;
                }
                let pos = transform(inv, sub(p, layer.offset), [0.; 2]);
                let xy = transform(local, sub(pos, center), [0.; 2]);
                let mask = shadow
                    .as_ref()
                    .map(|s| s.mask.at(px as i32 - s.origin[0], py as i32 - s.origin[1]));
                let c = shader.at(xy, pos, (px - area.left) as usize, mask);
                let slot =
                    (py - self.region.top) as usize * stride + (px - self.region.left) as usize;
                over(&mut dst[slot], mul(c, clip * q.opacity * layer.opacity));
            }
        }
        shader.recycle(self.effects);
        Ok(())
    }
}
