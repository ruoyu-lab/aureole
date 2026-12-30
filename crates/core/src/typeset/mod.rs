//! 主线程排版。整形结果按逻辑字节顺序共享，行与视觉顺序属于每一份布局。
//! 重排只改行、显示片段和行内盒子，不重复查找字体或整形。

mod breaks;
mod cursor;
mod lines;
mod shape;

use super::text::TextStyle;
pub(crate) use super::text::{InlineAlign as VerticalAlign, TextAlign as Alignment};
use aureole_inline::InlineVec;
pub(crate) use cursor::{Affinity, BoundingBox, Cursor, Selection};
pub(crate) use shape::{FontContext, LayoutContext, RangedBuilder};
use std::ops::Range;
use std::slice;
use std::sync::Arc;

#[derive(Clone)]
pub(crate) struct FontData {
    pub parsed: skrifa::Font,
    pub id: u64,
    pub coords_hash: u64,
    pub index: u32,
}

impl FontData {
    #[cfg(feature = "glyph-probe")]
    pub fn name(&self, id: read_fonts::types::NameId) -> Option<String> {
        let entry = self.parsed.names().get(id)?.english_or_first()?;
        Some(entry.name().to_string())
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct FontMetrics {
    pub ascent: f32,
    pub descent: f32,
    pub cap_height: Option<f32>,
    pub x_height: Option<f32>,
    pub underline_size: f32,
    pub underline_offset: f32,
}

struct Face {
    source: FontData,
    coverage: Arc<shape::Coverage>,
    synthesis: fontique::Synthesis,
    metrics: FontMetrics,
    size: f32,
}

#[derive(Clone, Copy, Default, PartialEq)]
pub(crate) struct Style {
    pub text: TextStyle,
    pub brush: u32,
    pub mono: bool,
    pub emoji: bool,
    pub keep: bool,
}
impl From<TextStyle> for Style {
    fn from(text: TextStyle) -> Self {
        Self {
            text,
            ..Default::default()
        }
    }
}
#[derive(Clone, Copy)]
pub(crate) struct Decoration {
    pub offset: Option<f32>,
    pub size: Option<f32>,
}
#[derive(Clone, Copy)]
pub(crate) struct Paint {
    pub brush: u32,
    pub underline: Option<Decoration>,
    pub strikethrough: Option<Decoration>,
}
impl From<Style> for Paint {
    fn from(s: Style) -> Self {
        let d = Decoration {
            offset: None,
            size: None,
        };
        Self {
            brush: s.brush,
            underline: s.text.underline.then_some(d),
            strikethrough: s.text.strikethrough.then_some(d),
        }
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Glyph {
    pub id: u32,
    pub x: f32,
    pub y: f32,
    pub advance: f32,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct InlineBox {
    pub id: u64,
    pub index: usize,
    pub width: f32,
    pub height: f32,
    pub baseline: Option<f32>,
    pub vertical_align: VerticalAlign,
}
#[derive(Clone, Copy, Debug)]
pub(crate) struct PlacedBox {
    pub id: u64,
    pub x: f32,
    pub y: f32,
    pub width: f32,
}

/// 选中换行符时补出的宽度，以末尾字体高度为单位。
pub(crate) const NEWLINE_WIDTH: f64 = 0.25;

const SOFT: u16 = 1;
const HARD: u16 = 2;
const SPACE: u16 = 4;
const WORD: u16 = 8;
const EMOJI: u16 = 16;
const JOINED: u16 = 32;
const NBSP: u16 = 64;
const OBJECT: u16 = 128;
const SIMPLE: u16 = 256;
const KEEP: u16 = 512;
const TRIM: u16 = 1024;
const TAB: u16 = 2048;
const WHITESPACE: u16 = 4096;
const BASE_RTL: u16 = 8192;

// 单个、没有偏移的字形直接存编号。其余字形存在共享的 glyphs 里。
#[derive(Clone, Copy, Default)]
struct Unit {
    byte: u32,
    run: u32,
    glyph: u32,
    width: f32,
    flags: u16,
    count: u32,
}
impl Unit {
    fn has(self, bits: u16) -> bool {
        self.flags & bits != 0
    }
}

#[derive(Clone, Copy, Default)]
struct Strut {
    above: f32,
    below: f32,
    ascent: f32,
    descent: f32,
    x_height: f32,
}
impl Strut {
    fn new(style: TextStyle, metrics: FontMetrics) -> Self {
        let ascent = metrics.ascent;
        let descent = metrics.descent;
        let height = style.size * style.line_height;
        let above = ascent + (height - (ascent + descent)) * 0.5;
        Self {
            above,
            below: height - above,
            ascent,
            descent,
            x_height: metrics.x_height.unwrap_or(style.size * 0.5),
        }
    }
}
struct Segment {
    face: Arc<Face>,
    paint: Paint,
    strut: Strut,
    level: u8,
}

#[derive(Default)]
struct Paragraph {
    units: Vec<Unit>,
    segments: Vec<Segment>,
    glyphs: Vec<Glyph>,
    bytes: usize,
    base: Strut,
    rtl: bool,
    mixed: bool,
    round: bool,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum BreakReason {
    #[default]
    None,
    Regular,
    Explicit,
}

#[derive(Clone, Copy, Default, Debug)]
pub(crate) struct LineMetrics {
    pub line_height: f32,
    pub baseline: f32,
    pub offset: f32,
    pub advance: f32,
    pub hanging_advance: f32,
    pub inline_min_coord: f32,
    pub inline_max_coord: f32,
    pub block_min_coord: f32,
    pub block_max_coord: f32,
    pub content_block_min_coord: f32,
    pub content_block_max_coord: f32,
}
#[derive(Clone)]
struct Row {
    units: Range<u32>,
    parts: Range<u32>,
    metrics: LineMetrics,
    reason: BreakReason,
    rtl: bool,
    justify: f32,
    stretch_until: u32,
}
#[derive(Clone)]
struct Part {
    units: Range<u32>,
    x: f32,
    advance: f32,
    y: f32,
    rtl: bool,
}

#[derive(Clone, Default)]
pub(crate) struct Layout {
    shaped: Arc<Paragraph>,
    boxes: Vec<InlineBox>,
    rows: Vec<Row>,
    parts: Vec<Part>,
    align: Alignment,
    width: f32,
    full: f32,
    height: f32,
}
impl Layout {
    // 单字形单元直接内联字形编号，不占用段落的附加字形表。
    pub(crate) fn glyph_count(&self) -> usize {
        self.shaped.units.iter().map(|u| u.count as usize).sum()
    }

    pub fn width(&self) -> f32 {
        self.width
    }
    pub fn full_width(&self) -> f32 {
        self.full
    }
    pub fn height(&self) -> f32 {
        self.height
    }
    pub fn len(&self) -> usize {
        self.rows.len()
    }
    pub fn is_rtl(&self) -> bool {
        self.shaped.rtl
    }
    pub fn set_alignment(&mut self, a: Alignment) {
        self.align = a;
    }
    pub fn inline_boxes(&self) -> slice::Iter<'_, InlineBox> {
        self.boxes.iter()
    }
    pub fn edit_inline_box(&mut self, i: usize, f: impl FnOnce(&mut InlineBox)) {
        f(&mut self.boxes[i]);
    }
    fn byte(&self, i: usize) -> usize {
        self.shaped
            .units
            .get(i)
            .map_or(self.shaped.bytes, |u| u.byte as usize)
    }
    fn byte_range(&self, r: &Range<u32>) -> Range<usize> {
        self.byte(r.start as usize)..self.byte(r.end as usize)
    }
    fn unit_at(&self, byte: usize) -> usize {
        if byte == 0 {
            return 0;
        }
        if byte >= self.shaped.bytes {
            return self.shaped.units.len();
        }
        self.shaped
            .units
            .partition_point(|c| c.byte as usize <= byte)
            .saturating_sub(1)
    }
    fn raw_advance(&self, i: usize) -> f32 {
        let u = self.shaped.units[i];
        if u.has(OBJECT) {
            self.boxes[u.glyph as usize].width
        } else {
            u.width
        }
    }
    fn advance(&self, i: usize, row: usize) -> f32 {
        let line = &self.rows[row];
        let stretch = if i < line.stretch_until as usize && self.shaped.units[i].has(SPACE) {
            line.justify
        } else {
            0.
        };
        self.raw_advance(i) + stretch
    }
    pub fn lines(&self) -> impl DoubleEndedIterator<Item = Line<'_>> + ExactSizeIterator {
        (0..self.len()).map(|i| Line { layout: self, i })
    }
    pub fn get(&self, i: usize) -> Option<Line<'_>> {
        (i < self.len()).then_some(Line { layout: self, i })
    }
}

#[derive(Clone, Copy)]
pub(crate) struct Line<'a> {
    layout: &'a Layout,
    i: usize,
}
impl<'a> Line<'a> {
    fn row(&self) -> &'a Row {
        &self.layout.rows[self.i]
    }
    pub fn metrics(&self) -> &'a LineMetrics {
        &self.row().metrics
    }
    pub fn text_range(&self) -> Range<usize> {
        self.layout.byte_range(&self.row().units)
    }
    pub fn break_reason(&self) -> BreakReason {
        self.row().reason
    }
    fn all(&self) -> impl DoubleEndedIterator<Item = Run<'a>> + Clone + use<'a> {
        let line = *self;
        self.row().parts.clone().map(move |part| Run {
            line,
            part: part as usize,
        })
    }
    pub fn runs(&self) -> impl DoubleEndedIterator<Item = Run<'a>> + Clone + use<'a> {
        self.all().filter(|r| !r.first().has(OBJECT))
    }
    pub fn items(&self) -> impl DoubleEndedIterator<Item = PositionedLayoutItem<'a>> + Clone {
        self.all().map(|run| {
            let first = run.first();
            if first.has(OBJECT) {
                let b = run.line.layout.boxes[first.glyph as usize];
                let p = run.part();
                PositionedLayoutItem::InlineBox(PlacedBox {
                    id: b.id,
                    x: p.x,
                    y: p.y,
                    width: b.width,
                })
            } else {
                PositionedLayoutItem::GlyphRun(GlyphRun(run))
            }
        })
    }
}
#[derive(Clone, Copy)]
pub(crate) struct Run<'a> {
    line: Line<'a>,
    part: usize,
}
impl<'a> Run<'a> {
    fn part(&self) -> &'a Part {
        &self.line.layout.parts[self.part]
    }
    fn first(&self) -> Unit {
        self.line.layout.shaped.units[self.part().units.start as usize]
    }
    fn segment(&self) -> &'a Segment {
        &self.line.layout.shaped.segments[self.first().run as usize]
    }
    pub fn font(&self) -> &'a FontData {
        &self.segment().face.source
    }
    pub fn synthesis(&self) -> &'a fontique::Synthesis {
        &self.segment().face.synthesis
    }
    pub fn font_size(&self) -> f32 {
        self.segment().face.size
    }
    pub fn font_metrics(&self) -> &'a FontMetrics {
        &self.segment().face.metrics
    }
    pub fn advance(&self) -> f32 {
        self.part().advance
    }
    #[cfg(feature = "char-grid")]
    pub fn text_range(&self) -> Range<usize> {
        self.line.layout.byte_range(&self.part().units)
    }
    pub fn is_rtl(&self) -> bool {
        self.part().rtl
    }
    pub fn visual_clusters(self) -> impl DoubleEndedIterator<Item = Cluster<'a>> + Clone {
        let r = self;
        let p = r.part();
        p.units.clone().map(move |index| {
            let i = if p.rtl {
                p.units.end - 1 - (index - p.units.start)
            } else {
                index
            };
            Cluster {
                run: r,
                i: i as usize,
            }
        })
    }
}

pub(crate) enum PositionedLayoutItem<'a> {
    GlyphRun(GlyphRun<'a>),
    InlineBox(PlacedBox),
}
#[derive(Clone, Copy)]
pub(crate) struct GlyphRun<'a>(Run<'a>);
impl<'a> GlyphRun<'a> {
    pub fn run(&self) -> &Run<'a> {
        &self.0
    }
    pub fn offset(&self) -> f32 {
        self.0.part().x
    }
    pub fn advance(&self) -> f32 {
        self.0.advance()
    }
    pub fn baseline(&self) -> f32 {
        self.0.line.metrics().baseline
    }
    pub fn style(&self) -> &'a Paint {
        &self.0.segment().paint
    }
    pub fn glyphs(&self) -> impl Iterator<Item = Glyph> + 'a {
        self.0.visual_clusters().flat_map(|c| {
            let u = c.unit();
            let l = c.run.line.layout;
            (0..u.count).map(move |n| {
                let mut g = if u.has(SIMPLE) {
                    Glyph {
                        id: u.glyph,
                        advance: u.width,
                        ..Default::default()
                    }
                } else {
                    l.shaped.glyphs[u.glyph as usize + n as usize]
                };
                if n + 1 == u.count {
                    g.advance += c.advance() - u.width;
                }
                g
            })
        })
    }
    pub fn positioned_glyphs(&self) -> impl Iterator<Item = Glyph> + 'a {
        let (mut x, y) = (self.offset(), self.baseline());
        self.glyphs().map(move |mut g| {
            g.x += x;
            g.y = y - g.y;
            x += g.advance;
            g
        })
    }
}
#[derive(Clone, Copy)]
pub(crate) struct Cluster<'a> {
    run: Run<'a>,
    i: usize,
}
impl<'a> Cluster<'a> {
    fn unit(self) -> Unit {
        self.run.line.layout.shaped.units[self.i]
    }
    pub fn run(&self) -> Run<'a> {
        self.run
    }
    pub fn line(&self) -> Line<'a> {
        self.run.line
    }
    pub fn text_range(&self) -> Range<usize> {
        let l = self.run.line.layout;
        l.byte(self.i)..l.byte(self.i + 1)
    }
    pub fn advance(&self) -> f32 {
        self.run.line.layout.advance(self.i, self.run.line.i)
    }
    pub fn is_rtl(&self) -> bool {
        self.run.is_rtl()
    }
    pub fn is_word_boundary(&self) -> bool {
        self.unit().has(WORD)
    }
    pub fn is_space_or_nbsp(&self) -> bool {
        self.unit().has(SPACE | NBSP | TAB)
    }
    pub fn is_emoji(&self) -> bool {
        self.unit().has(EMOJI)
    }
    pub fn is_hard_line_break(&self) -> bool {
        self.unit().has(HARD)
    }
    #[cfg(feature = "char-grid")]
    pub fn is_ligature_continuation(&self) -> bool {
        self.unit().has(JOINED)
    }
    pub fn next_logical(&self) -> Option<Self> {
        self.run.line.layout.cluster(self.i + 1)
    }
}
