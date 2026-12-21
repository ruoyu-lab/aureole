//! 字形栅格化：Skrifa 和 read-fonts 读轮廓、彩色图层和位图，aureole-raster 把轮廓画成遮罩。
//!
//! 一个字形依次试三种来源，第一种有这个字形的就用：COLRv0 的彩色图层（Windows 的 Segoe UI Emoji），
//! sbix、CBDT 里的 PNG 位图（macOS 的 Apple Color Emoji、Linux 上常见的 Noto Color Emoji），普通轮廓。COLRv1 的渐变不画：
//! 只有 COLRv1 的字形当成没有彩色图层，往下找位图和轮廓（只有 COLRv1 的字体，比如 Noto 的 COLRv1 版，emoji 画不出来）。
//!
//! 不开微调，可变字体按排版给的坐标。轮廓的坐标 y 朝上，单位是物理像素；画出的图左上角在
//! （`left`，`top`）——相对笔的位置，`top` 朝上。合成斜体是给轮廓（包括彩色图层）加一个倾斜变换，位图不倾斜；
//! 合成粗体是轮廓往外扩（[`embolden`]），字体带着彩色图层或者位图时整个不加粗

use std::io::Cursor;
use std::ops::Range;

use read_fonts::{
    TableProvider,
    model::glyph::{
        bitmap::{BitmapSource, Pixels},
        outline::{DrawMemory, DrawOptions, PathSink},
    },
    types::NameId,
};
use skrifa::{Font, GlyphId};
use raster::{Command, Fill, Mask, Placement, Point, Target};

/// 彩色图层里用文字本身颜色的那层画成的颜色（不知道文字的颜色，用灰色）
const FOREGROUND: [u8; 4] = [128, 128, 128, 255];

/// 单个彩色字形栅格化边长与像素缓冲上限，防止畸形字体触发整数溢出或巨额分配
const MAX_COLOR_GLYPH_SIDE: u32 = 4096;
const MAX_COLOR_GLYPH_BYTES: usize = 64 * 1024 * 1024;

/// 校验 RGBA8 像素缓冲尺寸，拦截 0 尺寸、越界超大尺寸与乘法溢出
fn checked_rgba_bytes(width: u32, height: u32) -> Option<usize> {
    if width == 0 || height == 0 || width > MAX_COLOR_GLYPH_SIDE || height > MAX_COLOR_GLYPH_SIDE {
        return None;
    }
    let bytes = usize::try_from(width).ok()?.checked_mul(usize::try_from(height).ok()?)?.checked_mul(4)?;
    (bytes <= MAX_COLOR_GLYPH_BYTES).then_some(bytes)
}

/// 校验浮点边长（来自轮廓边界或位图缩放）并安全转为合法正整数像素尺寸
fn checked_side(value: f32) -> Option<u32> {
    if !value.is_finite() || value <= 0.0 || value > MAX_COLOR_GLYPH_SIDE as f32 {
        return None;
    }
    let px = value as u32;
    (px > 0 && px <= MAX_COLOR_GLYPH_SIDE).then_some(px)
}

/// 栅格化一个字形要的：字形号、字号（物理像素）、横向的亚像素偏移（物理像素），
/// 合成的粗体和斜体（倾斜的角度，0 是不倾斜）
pub(super) struct GlyphRequest {
    pub glyph: u32,
    pub size: f32,
    pub offset: f32,
    pub embolden: bool,
    #[cfg(target_os = "macos")]
    pub smooth: bool,
    pub skew: i8,
}

enum Weight {
    Original,
    Synthetic(f32),
    #[cfg(target_os = "macos")]
    Smooth(f32),
}

impl GlyphRequest {
    fn weight(&self) -> Weight {
        #[cfg(target_os = "macos")]
        if self.smooth {
            #[cfg(feature = "glyph-probe")]
            if crate::testing::glyph_probe::original() {
                return Weight::Original;
            }
            // 对齐 CoreText 的字体平滑。按物理字号增长，大字号封顶，见 font_calibration。
            return Weight::Smooth((self.size * 0.01).min(0.23));
        }
        Weight::Original
    }
}

/// 画好的字形：遮罩（每像素一个字节）或者彩色图（RGBA），位置相对笔的位置（`top` 朝上）。
/// 数据在 [`Rasterizer`] 里，下次栅格化之前有效
pub(super) struct GlyphImage<'a> {
    pub color: bool,
    pub left: i32,
    pub top: i32,
    pub width: u32,
    pub height: u32,
    pub data: &'a [u8],
}

/// 栅格化用的缓冲，每个 [`super::TextSystem`] 一份，反复用不再分配
pub(super) struct Rasterizer {
    scratch: raster::Rasterizer,
    outline: Outline,
    work: Vec<u8>,
    /// 画好的图
    image: Vec<u8>,
    /// 彩色字形一层的遮罩；位图要缩放时是解出来的原图
    layer: Vec<u8>,
    /// 位图横向缩放之后、纵向缩放之前
    resized: Vec<u8>,
}

impl Rasterizer {
    pub fn new() -> Self {
        Self {
            scratch: raster::Rasterizer::default(),
            outline: Outline::default(),
            work: Vec::new(),
            image: Vec::new(),
            layer: Vec::new(),
            resized: Vec::new(),
        }
    }

    /// 复用排版选中的字体实例。没有这个字形或只含空轮廓时返回 None。
    pub fn render(&mut self, font: &Font, request: &GlyphRequest) -> Option<GlyphImage<'_>> {
        let has_outlines = font.outline_glyphs().source().is_some();
        let has_layers = !font.color_glyphs().is_empty() && !font.palettes().is_empty();
        let bitmaps = font.bitmap_strikes().source();
        let glyph = GlyphId::new(request.glyph);
        let size = (request.size > 0.0).then_some(request.size);
        // 轮廓坐标 y 朝上：x 加上 y·tan(角度)，上端往右倒
        let skew = (request.skew as f32).to_radians().tan();
        let offset = request.offset;

        // 合成粗体只对普通的轮廓有意义：字体带着彩色字形、位图时不加粗
        let (color, placement) = if request.embolden && has_outlines && !has_layers && bitmaps.is_none() {
            (false, self.outline_mask(font, glyph, size, Weight::Synthetic(request.size / 40.0), skew, offset)?)
        } else if has_layers && let Some(placement) = self.color_layers(font, glyph, size, skew, offset) {
            (true, placement)
        } else if let Some(bitmaps) = bitmaps
            && let Some(placement) = self.color_bitmap(font, bitmaps, glyph, request.size)
        {
            (true, placement)
        } else if has_outlines {
            (false, self.outline_mask(font, glyph, size, request.weight(), skew, offset)?)
        } else {
            return None;
        };
        if placement.width == 0 || placement.height == 0 {
            return None;
        }
        let Placement { left, top, width, height } = placement;
        Some(GlyphImage { color, left, top, width, height, data: &self.image })
    }

    /// 普通轮廓画成遮罩。字体里没有这个字形的轮廓时是 `None`
    fn outline_mask(
        &mut self,
        font: &Font,
        glyph: GlyphId,
        size: Option<f32>,
        weight: Weight,
        skew: f32,
        offset: f32,
    ) -> Option<Placement> {
        let outline = &mut self.outline;
        outline.clear();
        if !outline.draw(font, glyph, size, &mut self.work, None) {
            return None;
        }
        match weight {
            Weight::Original => {}
            Weight::Synthetic(strength) => embolden(&mut outline.points, &outline.verbs, strength, strength),
            #[cfg(target_os = "macos")]
            Weight::Smooth(strength) => embolden(&mut outline.points, &outline.verbs, strength, 0.0),
        }
        outline.skew(skew);
        mask(&outline.points, &outline.verbs, offset, &mut self.scratch, &mut self.image)
    }

    /// COLRv0 的彩色图层：每层一个字形的轮廓、一个调色板（第一个）里的颜色，从下往上叠成 RGBA。
    /// 这个字形没有 COLRv0 的图层（包括只有 COLRv1 的）、或者有一层画不出时是 `None`
    fn color_layers(
        &mut self,
        font: &Font,
        glyph: GlyphId,
        size: Option<f32>,
        skew: f32,
        offset: f32,
    ) -> Option<Placement> {
        let gid = u16::try_from(glyph.to_u32()).ok()?;
        let colr = font.tables().colr().ok()?;
        let bases = colr.base_glyph_records()?.ok()?;
        let base = &bases[bases.binary_search_by_key(&gid, |g| g.glyph_id().to_u16()).ok()?];
        let first = base.first_layer_index() as usize;
        let layers = colr.layer_records()?.ok()?.get(first..first + base.num_layers() as usize)?;
        let outline = &mut self.outline;
        outline.clear();
        for layer in layers {
            let index = layer.palette_index();
            let color = (index != 0xFFFF).then_some(index);
            if !outline.draw(font, layer.glyph_id().into(), size, &mut self.work, color) {
                return None;
            }
        }
        outline.skew(skew);
        let palette = font.palettes().get(0);

        // 整张图的范围按所有层的点（包括控制点）算
        let mut min = [f32::INFINITY; 2];
        let mut max = [f32::NEG_INFINITY; 2];
        for &[x, y] in &outline.points {
            min[0] = min[0].min(x + offset);
            min[1] = min[1].min(y);
            max[0] = max[0].max(x + offset);
            max[1] = max[1].max(y);
        }
        let x = min[0].floor() as i32;
        let top = max[1].ceil() as i32;
        let width = checked_side(max[0].ceil() - min[0].floor())?;
        let height = checked_side(max[1].ceil() - min[1].floor())?;
        let bytes = checked_rgba_bytes(width, height)?;
        self.image.clear();
        self.image.resize(bytes, 0);
        let mut start = (0, 0);
        for &(points, verbs, color) in &outline.layers {
            let path = (&outline.points[start.0..points], &outline.verbs[start.1..verbs]);
            start = (points, verbs);
            let placement = mask(path.0, path.1, offset, &mut self.scratch, &mut self.layer)?;
            let color = match (color, &palette) {
                (Some(index), Some(palette)) => palette.colors().get(index as usize)
                    .map_or([0; 4], |c| [c.red, c.green, c.blue, c.alpha]),
                _ => FOREGROUND,
            };
            let at = [placement.left.checked_sub(x)?, top.checked_sub(placement.top)?];
            blit(&self.layer, [placement.width, placement.height], at, color, &mut self.image, [width, height]);
        }
        Some(Placement { left: x, top, width, height })
    }

    /// sbix 或者 CBDT 里的 PNG 位图，按字号缩放（Mitchell 滤波）。没有这个字形、或者 PNG 解不开时是 `None`；
    /// iOS 上 `Apple Color Emoji` 的 `sbix` 使用私有压缩格式 `emjc`，回退交给系统 CoreText 光栅化
    fn color_bitmap(&mut self, font: &Font, source: BitmapSource, glyph: GlyphId, size: f32) -> Option<Placement> {
        if !size.is_finite() || size <= 0.0 {
            return None;
        }
        let Some(bitmap) = font.bitmap_strikes().select_bitmap(glyph, Some(size.trunc())) else {
            #[cfg(target_os = "ios")]
            if source == BitmapSource::Sbix {
                return ios_sbix_coretext(font, glyph, size, &mut self.image);
            }
            return None;
        };
        let Pixels::Png(png) = bitmap.pixels() else { return None };
        let ppem = f32::from(bitmap.ppem_y());
        if ppem == 0.0 { return None; }
        let left = bitmap.inner_x_bearing();
        let mut top = bitmap.inner_y_bearing();
        let width = u32::from_be_bytes(png.get(16..20)?.try_into().ok()?);
        let height = u32::from_be_bytes(png.get(20..24)?.try_into().ok()?);
        checked_rgba_bytes(width, height)?;
        if source == BitmapSource::Sbix {
            // Apple Color Emoji 以基线下 100 设计单位为图像下缘。
            if top == 0 && font.names().get(NameId::FAMILY_NAME)
                .and_then(|name| name.english_or_first())
                .is_some_and(|name| name.name().chars().eq("Apple Color Emoji".chars()))
            {
                top = (-100.0 * (ppem / f32::from(font.units_per_em()))).round() as i32;
            }
            top += height as i32;
        }
        let scale = size / ppem;
        if scale == 1.0 {
            decode_png(png, [width, height], &mut self.image)?;
            return Some(Placement { left, top, width, height });
        }
        let w = checked_side(width as f32 * scale)?;
        let h = checked_side(height as f32 * scale)?;
        let target_bytes = checked_rgba_bytes(w, h)?;
        checked_rgba_bytes(w, height)?;
        decode_png(png, [width, height], &mut self.layer)?;
        self.image.clear();
        self.image.resize(target_bytes, 0);
        resize(&self.layer, [width, height], &mut self.image, [w, h], &mut self.resized)?;
        let (left, top) = ((left as f32 * scale) as i32, (top as f32 * scale) as i32);
        Some(Placement { left, top, width: w, height: h })
    }
}

/// 字体轮廓 y 朝上，转成遮罩坐标时翻转一次，图集放置时再换回基线距离。
/// 横向的亚像素相位同时参与边界取整和覆盖率计算。
fn mask(points: &[Point], verbs: &[Verb], offset: f32, scratch: &mut raster::Rasterizer, into: &mut Vec<u8>) -> Option<Placement> {
    let mut points = points.iter();
    let mut next = || {
        let &[x, y] = points.next().expect("轮廓笔的指令与点数一一对应");
        [x + offset, -y]
    };
    let commands = verbs.iter().map(|v| match v {
        Verb::MoveTo => Command::MoveTo(next()),
        Verb::LineTo => Command::LineTo(next()),
        Verb::QuadTo => Command::QuadTo(next(), next()),
        Verb::CurveTo => Command::CurveTo(next(), next(), next()),
        Verb::Close => Command::Close,
    });
    let mut mask = Mask { pixels: std::mem::take(into), ..Default::default() };
    let result = scratch.fill_into(commands, Fill::NonZero, Target::Bounds(MAX_COLOR_GLYPH_SIDE), &mut mask);
    *into = mask.pixels;
    result.ok()?;
    Some(Placement { left: mask.left, top: mask.top.checked_neg()?, width: mask.width, height: mask.height })
}

#[derive(Clone, Copy, PartialEq)]
enum Verb { MoveTo, LineTo, QuadTo, CurveTo, Close }

/// 画出来的轮廓：点与绘制动作，分成几层（彩色字形一层一个颜色，普通字形只有一层）
#[derive(Default)]
struct Outline {
    points: Vec<Point>,
    verbs: Vec<Verb>,
    /// 每层的结尾（点、动作的下标）和调色板里的颜色（`None` 是文字本身的颜色）
    layers: Vec<(usize, usize, Option<u16>)>,
}

impl Outline {
    fn clear(&mut self) {
        self.points.clear();
        self.verbs.clear();
        self.layers.clear();
    }

    /// 画一个字形的轮廓，成为新的一层。字体里没有这个字形的轮廓、或者读不出来时返回 false
    fn draw(&mut self, font: &Font, glyph: GlyphId, size: Option<f32>, work: &mut Vec<u8>, color: Option<u16>) -> bool {
        let Some(glyph) = font.outline_glyphs().get(glyph) else { return false };
        let required = glyph.required_memory_size();
        // 常规轮廓共用缓冲，超大字形交给上游按次申请临时内存。
        let memory = if required > 256 * 1024 {
            DrawMemory::Scratch
        } else {
            if work.len() < required { work.resize(required, 0); }
            DrawMemory::Buffer(work)
        };
        if glyph.draw(&DrawOptions::new().with_ppem(size), memory, self).is_err() {
            return false;
        }
        self.finish_contour();
        self.layers.push((self.points.len(), self.verbs.len(), color));
        true
    }

    /// 合上最后一条轮廓（字体里的轮廓不一定写了合上）
    fn finish_contour(&mut self) {
        if self.verbs.last().is_some_and(|&verb| verb != Verb::Close) {
            self.verbs.push(Verb::Close);
        }
    }

    fn skew(&mut self, slope: f32) {
        if slope != 0. {
            for [x, y] in &mut self.points {
                *x += *y * slope;
            }
        }
    }
}

impl PathSink for Outline {
    fn move_to(&mut self, x: f32, y: f32) {
        self.finish_contour();
        self.points.push([x, y]);
        self.verbs.push(Verb::MoveTo);
    }

    fn line_to(&mut self, x: f32, y: f32) {
        self.points.push([x, y]);
        self.verbs.push(Verb::LineTo);
    }

    fn quad_to(&mut self, cx0: f32, cy0: f32, x: f32, y: f32) {
        self.points.extend([[cx0, cy0], [x, y]]);
        self.verbs.push(Verb::QuadTo);
    }

    fn curve_to(&mut self, cx0: f32, cy0: f32, cx1: f32, cy1: f32, x: f32, y: f32) {
        self.points.extend([[cx0, cy0], [cx1, cy1], [x, y]]);
        self.verbs.push(Verb::CurveTo);
    }

    fn close(&mut self) {
        self.verbs.push(Verb::Close);
    }
}

/// 每条轮廓的点的范围
fn contours(verbs: &[Verb]) -> impl Iterator<Item = Range<usize>> + '_ {
    let (mut start, mut end) = (0, 0);
    let mut verbs = verbs.iter();
    std::iter::from_fn(move || {
        for verb in verbs.by_ref() {
            match verb {
                Verb::MoveTo | Verb::Close => {
                    let contour = start..end;
                    start = end;
                    end += usize::from(*verb == Verb::MoveTo);
                    if !contour.is_empty() {
                        return Some(contour);
                    }
                }
                Verb::LineTo => end += 1,
                Verb::QuadTo => end += 2,
                Verb::CurveTo => end += 3,
            }
        }
        // 最后一条没合上
        let contour = start..end;
        start = end;
        (!contour.is_empty()).then_some(contour)
    })
}

/// 轮廓往外扩 `strength`（每个点沿两条邻边的角平分线往外挪，再整体往右上挪 `shift`，平滑补偿时不挪）。往外是哪边要看轮廓的方向：
/// 每条轮廓各算各的面积，加起来的正负就是字的外圈的方向，里面的洞方向相反，跟着往里缩。不能把所有轮廓的点连成一个
/// 多边形算面积：笔画分开的字（i、j、冒号）两条轮廓之间的连线围出的面积可能比笔画还大，方向算反，字反而变细变淡
fn embolden(points: &mut [Point], verbs: &[Verb], strength: f32, shift: f32) {
    let area: f32 = contours(verbs).map(|contour| signed_area(&points[contour])).sum();
    let counterclockwise = area > 0.0;
    for contour in contours(verbs) {
        embolden_contour(&mut points[contour], counterclockwise, strength, shift);
    }
}

/// 多边形面积的两倍，逆时针（y 朝上）是正的
fn signed_area(points: &[Point]) -> f32 {
    let Some(&last) = points.last() else { return 0.0 };
    let mut previous = last;
    let mut area = 0.0;
    for &point in points {
        area += (point[1] - previous[1]) * (point[0] + previous[0]);
        previous = point;
    }
    area
}

/// 一条轮廓往外扩。重合的点跳过；拐角太尖（两条边夹角小于 20°）的点不沿角平分线挪，只整体平移，免得挪出去太远
fn embolden_contour(points: &mut [Point], counterclockwise: bool, strength: f32, translate: f32) {
    let Some(last) = points.len().checked_sub(1) else { return };
    let next = |i: usize| if i < last { i + 1 } else { 0 };
    let (mut i, mut j, mut k) = (last, 0, usize::MAX);
    let (mut in_len, mut anchor_len) = (0.0, 0.0);
    let (mut incoming, mut anchor) = ([0.; 2], [0.; 2]);
    while j != i && i != k {
        let (out, out_len) = if j != k {
            let mut out = [points[j][0] - points[i][0], points[j][1] - points[i][1]];
            let len = (out[0] * out[0] + out[1] * out[1]).sqrt();
            if len == 0.0 {
                j = next(j);
                continue;
            }
            let s = 1.0 / len;
            out[0] *= s;
            out[1] *= s;
            (out, len)
        } else {
            (anchor, anchor_len)
        };
        if in_len != 0.0 {
            if k == usize::MAX {
                k = i;
                anchor = incoming;
                anchor_len = in_len;
            }
            let mut d = incoming[0] * out[0] + incoming[1] * out[1];
            let shift = if d > -0.9396 {
                d += 1.0;
                let (mut sx, mut sy) = (incoming[1] + out[1], incoming[0] + out[0]);
                let mut q = out[0] * incoming[1] - out[1] * incoming[0];
                if counterclockwise {
                    sy = -sy;
                } else {
                    sx = -sx;
                    q = -q;
                }
                let l = f32::min(in_len, out_len);
                if strength * q <= l * d {
                    sx = sx * strength / d;
                    sy = sy * strength / d;
                } else {
                    sx = sx * l / q;
                    sy = sy * l / q;
                }
                [sx, sy]
            } else {
                [0.; 2]
            };
            while i != j {
                points[i][0] += translate + shift[0];
                points[i][1] += translate + shift[1];
                i = next(i);
            }
        } else {
            i = j;
        }
        incoming = out;
        in_len = out_len;
        j = next(j);
    }
}

/// 一层的遮罩按颜色叠到 RGBA 图上（`at` 是遮罩左上角在图里的位置，超出图的部分裁掉）
fn blit(mask: &[u8], [mask_width, mask_height]: [u32; 2], [x, y]: [i32; 2], color: [u8; 4], target: &mut [u8], [width, height]: [u32; 2]) {
    if mask_width == 0 || mask_height == 0 || width == 0 || height == 0 {
        return;
    }
    let (source_x, source_y) = (if x < 0 { x.unsigned_abs() as usize } else { 0 }, if y < 0 { y.unsigned_abs() as usize } else { 0 });
    let (mask_width, mask_height) = (mask_width as usize, mask_height as usize);
    if source_x >= mask_width || source_y >= mask_height {
        return;
    }
    let (dest_x, dest_y) = (x.max(0) as usize, y.max(0) as usize);
    let (width, height) = (width as usize, height as usize);
    if dest_x >= width || dest_y >= height {
        return;
    }
    let source_end_x = mask_width.min(width - dest_x + source_x);
    let source_end_y = mask_height.min(height - dest_y + source_y);
    let alpha = color[3] as u32;
    for (row, sy) in (source_y..source_end_y).enumerate() {
        let source = &mask[sy * mask_width..];
        let dest = &mut target[(dest_y + row) * width * 4..];
        for (column, sx) in (source_x..source_end_x).enumerate() {
            let pixel = &mut dest[(dest_x + column) * 4..][..4];
            let a = (source[sx] as u32 * alpha) >> 8;
            if a >= 255 {
                pixel[..3].copy_from_slice(&color[..3]);
                pixel[3] = 255;
            } else if a != 0 {
                let inverse = 255 - a;
                for i in 0..3 {
                    pixel[i] = ((inverse * pixel[i] as u32 + a * color[i] as u32) >> 8) as u8;
                }
                pixel[3] = ((inverse * pixel[3] as u32 + a * 255) >> 8) as u8;
            }
        }
    }
}

/// iOS 上的 `Apple Color Emoji` 在 `sbix` 中存放 Apple 私有压缩格式（`emjc`）而非 PNG，
/// 无法由纯 Rust PNG 解码器读取；这里交给系统 CoreText 在 sRGB RGBA8 位图上下文里光栅化，再反预乘成直通 RGBA
#[cfg(target_os = "ios")]
fn ios_sbix_coretext(font: &Font, glyph: GlyphId, size: f32, into: &mut Vec<u8>) -> Option<Placement> {
    use std::ptr::NonNull;

    use objc2_core_foundation::{CFString, CGPoint};
    use objc2_core_graphics::{CGBitmapContextCreate, CGColorSpace, CGImageAlphaInfo, CGImageByteOrderInfo, kCGColorSpaceSRGB};
    use objc2_core_text::{CTFont, CTFontOrientation};

    // 确认该字形在 sbix 里确实有位图（emjc 等），否则让调用方回退到轮廓
    let sbix = font.tables().sbix().ok()?;
    if !sbix.strikes().iter().flatten().any(|s| {
        s.glyph_data(glyph).ok().flatten().is_some_and(|image| !image.data().is_empty())
    }) {
        return None;
    }
    let glyph_id = u16::try_from(glyph.to_u32()).ok()?;
    let names = font.names();
    let font_name = names.get(NameId::POSTSCRIPT_NAME).or_else(|| names.get(NameId::FAMILY_NAME))?
        .english_or_first()?.name().to_string();
    if font_name.is_empty() {
        return None;
    }

    let cf_name = CFString::from_str(&font_name);
    // SAFETY: `cf_name` 是有效的 CFString，matrix 传空指针表示单位矩阵
    let ct_font = unsafe { CTFont::with_name(&cf_name, f64::from(size), std::ptr::null()) };
    // SAFETY: 传入单个有效 glyph 指针与 count=1，bounding_rects 传空指针返回总外接矩形
    let rect = unsafe { ct_font.bounding_rects_for_glyphs(CTFontOrientation::Horizontal, NonNull::from(&glyph_id), std::ptr::null_mut(), 1) };
    if !rect.origin.x.is_finite()
        || !rect.origin.y.is_finite()
        || !rect.size.width.is_finite()
        || !rect.size.height.is_finite()
        || rect.size.width <= 0.0
        || rect.size.height <= 0.0
    {
        return None;
    }

    let left = rect.origin.x.floor() as i32;
    let bottom = rect.origin.y.floor() as i32;
    let right = (rect.origin.x + rect.size.width).ceil() as i32;
    let top = (rect.origin.y + rect.size.height).ceil() as i32;
    let width = checked_side((right - left) as f32)?;
    let height = checked_side((top - bottom) as f32)?;
    let bytes = checked_rgba_bytes(width, height)?;

    into.clear();
    into.resize(bytes, 0);

    // SAFETY: `kCGColorSpaceSRGB` 是系统常量 sRGB 色彩空间名
    let space = unsafe { CGColorSpace::with_name(Some(kCGColorSpaceSRGB)) }.or_else(CGColorSpace::new_device_rgb)?;
    let bitmap_info = CGImageAlphaInfo::PremultipliedLast.0 | CGImageByteOrderInfo::Order32Big.0;
    // SAFETY: `into` 长度严格等于 `width * height * 4`，在 `ctx` 生命周期内不被重新分配或释放
    let ctx = unsafe { CGBitmapContextCreate(into.as_mut_ptr().cast(), width as usize, height as usize, 8, (width as usize) * 4, Some(&space), bitmap_info) }?;

    let pos = CGPoint::new(-f64::from(left), -f64::from(bottom));
    // SAFETY: 传入单个有效 glyph 与 position 指针、count=1 及有效的位图上下文
    unsafe {
        ct_font.draw_glyphs(NonNull::from(&glyph_id), NonNull::from(&pos), 1, &ctx);
    }
    drop(ctx);

    // CoreGraphics 位图上下文输出的是预乘 RGBA，反预乘回图集期望的直通 RGBA
    for pixel in into.as_chunks_mut::<4>().0 {
        let a = pixel[3] as u32;
        if a > 0 && a < 255 {
            let half = a / 2;
            pixel[0] = (((pixel[0] as u32) * 255 + half) / a).min(255) as u8;
            pixel[1] = (((pixel[1] as u32) * 255 + half) / a).min(255) as u8;
            pixel[2] = (((pixel[2] as u32) * 255 + half) / a).min(255) as u8;
        }
    }

    Some(Placement { left, top, width, height })
}

/// 解 PNG 成 RGBA（每通道 8 位），大小要和 PNG 头里的一样
fn decode_png(png: &[u8], [width, height]: [u32; 2], into: &mut Vec<u8>) -> Option<()> {
    use png::{ColorType, Transformations};
    let bytes = checked_rgba_bytes(width, height)?;
    let pixels = bytes / 4;
    let mut decoder = png::Decoder::new(Cursor::new(png));
    decoder.set_transformations(Transformations::EXPAND | Transformations::STRIP_16 | Transformations::ALPHA);
    let mut reader = decoder.read_info().ok()?;
    let needed = reader.output_buffer_size()?.max(bytes);
    if needed > MAX_COLOR_GLYPH_BYTES {
        return None;
    }
    into.clear();
    into.resize(needed, 0);
    let frame = reader.next_frame(into).ok()?;
    if (frame.width, frame.height) != (width, height) {
        return None;
    }
    match frame.color_type {
        ColorType::Rgba => {}
        ColorType::GrayscaleAlpha => {
            // 从后往前展开，不另外要缓冲
            for i in (0..pixels).rev() {
                let (gray, alpha) = (into[i * 2], into[i * 2 + 1]);
                into[i * 4..][..4].copy_from_slice(&[gray, gray, gray, alpha]);
            }
        }
        _ => return None,
    }
    into.truncate(bytes);
    Some(())
}

/// RGBA 图缩放：先横向再纵向，Mitchell 滤波，颜色按透明度加权（透明的像素不把颜色带进来）
fn resize(source: &[u8], [width, height]: [u32; 2], target: &mut [u8], [target_width, target_height]: [u32; 2], scratch: &mut Vec<u8>) -> Option<()> {
    let source_bytes = checked_rgba_bytes(width, height)?;
    let target_bytes = checked_rgba_bytes(target_width, target_height)?;
    let scratch_bytes = checked_rgba_bytes(target_width, height)?;
    if source.len() < source_bytes || target.len() < target_bytes {
        return None;
    }
    const S: f32 = 1.0 / 255.0;
    let pixel = |data: &[u8], at: usize| [data[at] as f32 * S, data[at + 1] as f32 * S, data[at + 2] as f32 * S, data[at + 3] as f32 * S];
    fn store(data: &mut [u8], p: &[f32; 4]) {
        for (byte, value) in data.iter_mut().zip(p) {
            *byte = (value * 255.0) as u8;
        }
    }
    scratch.resize(scratch_bytes, 0);
    let (w, tw) = (width as usize, target_width as usize);
    resample(width, height, target_width, |x, y| pixel(source, (y * w + x) * 4), |x, y, p| store(&mut scratch[(y * tw + x) * 4..][..4], p));
    let scratch = &*scratch;
    resample(height, target_width, target_height, |y, x| pixel(scratch, (y * tw + x) * 4), |y, x, p| store(&mut target[(y * tw + x) * 4..][..4], p));
    Some(())
}

/// 沿一个方向重新采样：`input(i, j)` 是第 `j` 行（列）第 `i` 个像素，长度从 `len` 变成 `new_len`，共 `lines` 行（列）
fn resample(len: u32, lines: u32, new_len: u32, input: impl Fn(usize, usize) -> [f32; 4], mut output: impl FnMut(usize, usize, &[f32; 4])) {
    const SUPPORT: f32 = 2.0;
    const MAX_WEIGHTS: usize = 64;
    let mut weights = [0f32; MAX_WEIGHTS];
    let ratio = len as f32 / new_len as f32;
    let sratio = ratio.max(1.0);
    let src_support = SUPPORT * sratio;
    let isratio = 1.0 / sratio;
    for out in 0..new_len as usize {
        let center = (out as f32 + 0.5) * ratio;
        let mut left = ((center - src_support).floor() as i32).max(0).min(len as i32 - 1) as usize;
        let mut right = ((center + src_support).ceil() as i32).max(left as i32 + 1).min(len as i32) as usize;
        let center = center - 0.5;
        while right - left > MAX_WEIGHTS {
            right -= 1;
            left += 1;
        }
        let mut sum = 0.0;
        for (weight, i) in weights.iter_mut().zip(left..right) {
            *weight = mitchell((i as f32 - center) * isratio);
            sum += *weight;
        }
        let isum = 1.0 / sum;
        let weights = &weights[..right - left];
        for line in 0..lines as usize {
            let mut accum = [0f32; 4];
            for (i, w) in weights.iter().enumerate() {
                let p = input(left + i, line);
                let a = p[3];
                accum[0] += p[0] * w * a;
                accum[1] += p[1] * w * a;
                accum[2] += p[2] * w * a;
                accum[3] += p[3] * w;
            }
            if accum[3] != 0.0 {
                let a = 1.0 / accum[3];
                accum[0] *= a;
                accum[1] *= a;
                accum[2] *= a;
                accum[3] *= isum;
            }
            output(out, line, &accum);
        }
    }
}

fn mitchell(x: f32) -> f32 {
    let x = x.abs();
    if x < 1.0 {
        ((16.0 + x * x * (21.0 * x - 36.0)) / 18.0).abs()
    } else if x < 2.0 {
        ((32.0 + x * (-60.0 + x * (36.0 - 7.0 * x))) / 18.0).abs()
    } else {
        0.0
    }
}
