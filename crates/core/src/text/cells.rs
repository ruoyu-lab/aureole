//! 字符网格的字面、度量与字形。

use super::*;
use super::glyphs::GlyphEvent;

/// 字符网格画字用的字面：哪个字体、可变字体的坐标、合成的粗体和斜体
#[derive(Clone)]
pub(crate) struct CellFace {
    font: FontData,
    embolden: bool,
    skew: i8,
}

impl CellFace {
    fn of(run: &crate::typeset::Run<'_>) -> Self {
        let synthesis = run.synthesis();
        Self {
            font: run.font().clone(),
            embolden: synthesis.embolden(),
            skew: synthesis.skew().map_or(0, |degrees| degrees.round() as i8),
        }
    }
}

/// 字符网格里一个字的字形（不用整形的字，字形号直接查字符表）
pub(crate) struct CellGlyph {
    pub face: CellFace,
    pub glyph: u32,
    /// 字形的宽（逻辑像素）：回退来的字和格子不一样宽时放在格子正中
    pub advance: f32,
}

/// 字符网格里整形好的一段字（一个字素簇；连字开着时是同样式连续的一串格子）。位置都是逻辑像素，相对这段字（或者字形组）的起点，
/// 和格子无关：缓存之后放到哪一列都能用
#[derive(Default)]
pub(crate) struct CellShape {
    faces: Vec<CellFace>,
    /// 按字形组排：一组是一个字素簇，或者连成一个连字的几个字素簇
    pub units: Vec<CellShapeUnit>,
    glyphs: Vec<CellShapeGlyph>,
    /// 整形时用：正在往哪一组放字形、每组从哪开始（和 `units` 对应，只有整形时才有）
    walk: CellShapeWalk,
}

/// 整形时往组里分字形的进度
#[derive(Default)]
struct CellShapeWalk {
    /// 这一段字形（一个字体）的组从第几个开始，现在到第几个
    first: usize,
    current: usize,
    /// 每组的起点在这一段字形里的位置
    starts: Vec<f32>,
    /// 这一段的笔走到哪了（相对这一段的开头）
    pen: f32,
    rtl: bool,
    /// 这一段文字的起点：同一段文字（同一个字体）拆成几个字形段时不用重新分组
    text_start: Option<usize>,
    /// 这个字形段的笔的起点和基线（把排版器放好的位置换回偏移）
    run_pen: f32,
    baseline: f32,
}

/// 整形结果里的一组字形
pub(crate) struct CellShapeUnit {
    /// 这组字形对应的文字（字节范围）
    pub text: Range<u32>,
    /// 这组字形的总宽
    pub advance: f32,
    face: u32,
    glyphs: Range<u32>,
}

/// 整形结果里的一个字形
#[derive(Clone, Copy)]
pub(crate) struct CellShapeGlyph {
    pub id: u32,
    /// 相对字形组起点的横向位置
    pub x: f32,
    /// 相对基线的纵向偏移（往下是正的）
    pub y: f32,
}

impl CellShape {
    pub fn face(&self, unit: &CellShapeUnit) -> &CellFace {
        &self.faces[unit.face as usize]
    }

    pub fn glyphs(&self, unit: &CellShapeUnit) -> &[CellShapeGlyph] {
        &self.glyphs[unit.glyphs.start as usize..unit.glyphs.end as usize]
    }

    /// 一共几个字形（缓存按它算占了多少）
    pub fn glyph_count(&self) -> usize {
        self.glyphs.len()
    }

    /// 开始一段字形（一个字体的 `source`，笔的起点和基线）：换了一段文字（换了字体）时按字素簇分好组，连字的几个簇合成一组
    fn begin_glyph_run(&mut self, source: &crate::typeset::Run<'_>, offset: f32, baseline: f32) {
        let walk = &mut self.walk;
        walk.run_pen = offset;
        walk.baseline = baseline;
        let text_start = source.text_range().start;
        if walk.text_start == Some(text_start) {
            return;
        }
        walk.text_start = Some(text_start);
        walk.first = self.units.len();
        walk.current = walk.first;
        walk.starts.clear();
        walk.pen = 0.0;
        walk.rtl = source.is_rtl();
        let face = self.faces.len() as u32;
        self.faces.push(CellFace::of(source));
        // 从左到右排：从右到左的文字里连字的第一个簇在最右边
        let mut start = 0.0;
        let mut joins_next = false;
        for cluster in source.visual_clusters() {
            let range = cluster.text_range();
            let (range, advance) = ((range.start as u32, range.end as u32), cluster.advance());
            let joined = if walk.rtl { joins_next } else { cluster.is_ligature_continuation() };
            joins_next = cluster.is_ligature_continuation();
            match self.units.last_mut().filter(|_| joined) {
                Some(unit) => {
                    unit.text.start = unit.text.start.min(range.0);
                    unit.text.end = unit.text.end.max(range.1);
                    unit.advance += advance;
                }
                None => {
                    let at = self.glyphs.len() as u32;
                    self.units.push(CellShapeUnit { text: range.0..range.1, advance, face, glyphs: at..at });
                    walk.starts.push(start);
                }
            }
            start += advance;
        }
    }

    /// 一个放好位置的字形（`positioned_glyphs` 的）：笔走到哪一组的范围里就算哪一组。字宽是 0 的字形（变音符号）跟着前面的字形；
    /// 从右到左的文字里它排在基字前面，跟着后面的
    fn add_glyph(&mut self, glyph: crate::typeset::Glyph) {
        const NEAR: f32 = 1e-3;
        let walk = &mut self.walk;
        if self.units.len() == walk.first {
            return;
        }
        let zero_width = glyph.advance.abs() < NEAR;
        loop {
            let i = walk.current - walk.first;
            let Some(&next) = walk.starts.get(i + 1) else { break };
            let past = walk.pen > next - NEAR;
            let stays = zero_width && !walk.rtl && walk.pen <= next + NEAR;
            if !past || stays {
                break;
            }
            walk.current += 1;
            let at = self.glyphs.len() as u32;
            self.units[walk.current].glyphs = at..at;
        }
        let start = walk.starts[walk.current - walk.first];
        self.glyphs.push(CellShapeGlyph { id: glyph.id, x: walk.pen - start + (glyph.x - walk.run_pen), y: glyph.y - walk.baseline });
        self.units[walk.current].glyphs.end = self.glyphs.len() as u32;
        walk.pen += glyph.advance;
        walk.run_pen += glyph.advance;
    }
}

/// 字符网格的格子：宽（等宽字体的字宽）、高（字号 × 行高）、基线、下划线、删除线，都对齐到物理像素（逻辑像素）
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct CellMetrics {
    pub width: f32,
    pub height: f32,
    pub baseline: f32,
    /// 下划线的顶在基线下面多少、多粗
    pub underline_offset: f32,
    pub underline_size: f32,
    /// 删除线的顶在基线上面多少、多粗
    pub strikethrough_offset: f32,
    pub strikethrough_size: f32,
}

impl TextSystem {
    // ---- 字符网格（见 `char_grid.rs`）：不排版，按字查字形 ----

    /// 字符网格的排版：没指定字体族时用系统的等宽字体（和行内代码一样的列表）。带 U+FE0F 的簇明说了要 emoji 的样子，
    /// 先找 emoji 字体：不然等宽字体里正好有这个字（❤ ☀ ↔）时会画成单色的
    fn build_cell(&mut self, content: &str, style: &TextStyle) -> Layout {
        let mut builder = self.builder(*style, false);
        if style.family == 0 {
            builder.default.mono = true;
        }
        if content.contains('\u{FE0F}') {
            let mut start = 0;
            for end in crate::segmentation::graphemes(content).skip(1) {
                if content[start..end].contains('\u{FE0F}') {
                    builder.span(start..end, Style { emoji: true, ..builder.default });
                }
                start = end;
            }
        }
        builder.build(content)
    }

    /// 格子的尺寸：等宽字体里 M 的宽、字号 × 行高，基线让字在格子里上下居中；都取整到物理像素
    pub(crate) fn cell_metrics(&mut self, style: &TextStyle) -> CellMetrics {
        let mut layout = self.build_cell("M", style);
        layout.break_all_lines(None);
        let scale = self.scale;
        let snap = |v: f32| (v * scale).round().max(1.0) / scale;
        let (mut ascent, mut descent, mut offset, mut size) = (style.size * 0.8, style.size * 0.2, style.size * 0.1, style.size * 0.06);
        if let Some(run) = layout.lines().next().and_then(|l| {
            l.items().find_map(|i| match i {
                PositionedLayoutItem::GlyphRun(run) => Some(run),
                _ => None,
            })
        }) {
            let m = run.run().font_metrics();
            (ascent, descent) = (m.ascent, m.descent);
            (offset, size) = (-m.underline_offset, m.underline_size);
        }
        let height = snap(style.size * style.line_height);
        // 删除线和普通文字同一个规矩（见 `push_glyphs`）：按字号定，不用字体自带的位置
        let strike = (style.size * 0.06).max(1.0);
        CellMetrics {
            width: snap(layout.width()),
            height,
            baseline: snap((height - (ascent + descent)) * 0.5 + ascent),
            underline_offset: snap(offset.max(1.0 / scale)),
            underline_size: snap(size),
            strikethrough_offset: snap(style.size * 0.35 + strike * 0.5),
            strikethrough_size: snap(strike),
        }
    }

    /// 一个字用哪个字体的哪个字形：调用排版器查询这个字（字体回退、粗体斜体的字面或合成都在里面），
    /// 取出第一个字形。哪个字体里都没有时是 `None`
    pub(crate) fn cell_glyph(&mut self, ch: char, style: &TextStyle) -> Option<CellGlyph> {
        let mut buf = [0u8; 4];
        let mut layout = self.build_cell(ch.encode_utf8(&mut buf), style);
        layout.break_all_lines(None);
        let line = layout.lines().next()?;
        let run = line.items().find_map(|i| match i {
            PositionedLayoutItem::GlyphRun(run) => Some(run),
            _ => None,
        })?;
        let face = CellFace::of(run.run());
        // 字形号按排版选中的字体的字符表查（一个字不用整形）；不重复遍历字形，免得它的迭代器在绘制文字的
        // 热循环里不再被内联
        let glyph = face.font.parsed.charmap().map_unicode(ch).map_or(0, |glyph| glyph.to_u32());
        Some(CellGlyph { face, glyph, advance: run.advance() })
    }

    /// 整形一段字（字素簇，或者连字开着时同样式连续的一串格子）：字体回退、连字、变音符号的位置、合成都来自这次排版。
    /// 字形走 [`Self::walk_glyphs`]（见那里为什么），分组靠字素簇的宽度（[`CellShape::add_glyph`]）
    #[cold]
    #[inline(never)]
    pub(crate) fn cell_shape(&mut self, content: &str, style: &TextStyle) -> CellShape {
        let mut layout = self.build_cell(content, style);
        layout.break_all_lines(None);
        let mut shape = CellShape::default();
        let ink = Ink { color: Color::TRANSPARENT, opacity: 1.0, gradient: 0 };
        self.walk_glyphs(&layout, 0..usize::MAX, [0.0, 0.0], &Affine::IDENTITY, ink, &[], &mut Vec::new(), None, Some(&mut |event| match event {
            GlyphEvent::Run { source, offset, baseline } => shape.begin_glyph_run(&source, offset, baseline),
            GlyphEvent::Glyph(glyph) => shape.add_glyph(glyph),
        }));
        // 结果要缓存，分组的进度不留
        shape.walk = CellShapeWalk::default();
        shape
    }

    /// 字形放进图集（有缓存），返回图元。`pen` 是笔的位置（物理像素，整数：横坐标是格子左边，纵坐标是基线），
    /// 图元的位置换回逻辑像素
    pub(crate) fn cell_quad(&mut self, face: &CellFace, glyph: u32, size: f32, pen: [f32; 2], color: Color) -> Option<Quad> {
        let key = GlyphKey {
            font: face.font.id,
            index: face.font.index,
            glyph,
            size: size.to_bits(),
            subpixel: 0,
            coords: face.font.coords_hash,
            embolden: face.embolden,
            skew: face.skew,
        };
        let entry = self.entry(key, &face.font, size, 0.0)?;
        let scale = self.scale;
        let (w, h) = (entry.width as f32 / scale, entry.height as f32 / scale);
        let (x, y) = ((pen[0] + entry.left as f32) / scale, (pen[1] - entry.top as f32) / scale);
        Some(Quad::glyph(x, y, w, h, entry.uv, color, entry.kind == AtlasKind::Color))
    }
}
