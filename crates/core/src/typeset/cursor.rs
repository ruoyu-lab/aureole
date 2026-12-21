//! 逻辑字节位置和视觉边缘之间的双向映射。双向边界和软换行处，
//! 同一字节位置可以贴在前一个字素末端，也可以贴在后一个字素开头。
use super::*;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct BoundingBox {
    pub x0: f64,
    pub y0: f64,
    pub x1: f64,
    pub y1: f64,
}
impl BoundingBox {
    pub fn union(self, b: Self) -> Self {
        Self::new(
            self.x0.min(b.x0),
            self.y0.min(b.y0),
            self.x1.max(b.x1),
            self.y1.max(b.y1),
        )
    }
    pub fn new(x0: f64, y0: f64, x1: f64, y1: f64) -> Self {
        Self { x0, y0, x1, y1 }
    }
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Affinity {
    #[default]
    Downstream,
    Upstream,
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Cursor {
    index: usize,
    affinity: Affinity,
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Selection {
    anchor: Cursor,
    focus: Cursor,
}

impl Layout {
    pub(super) fn cluster(&self, i: usize) -> Option<Cluster<'_>> {
        if i >= self.shaped.units.len() {
            return None;
        }
        let row = self
            .rows
            .partition_point(|line| line.units.end as usize <= i);
        let line = self.get(row)?;
        let run = line.all().find(|r| r.part().units.contains(&(i as u32)))?;
        Some(Cluster { run, i })
    }
    fn line_at(&self, y: f32) -> Option<Line<'_>> {
        let row = self
            .rows
            .partition_point(|l| y >= l.metrics.block_max_coord);
        self.get(row.min(self.len().saturating_sub(1)))
    }
}
impl<'a> Line<'a> {
    fn edge(&self, right: bool) -> Option<Cluster<'a>> {
        if right {
            self.all().next_back()?.visual_clusters().next_back()
        } else {
            self.all().next()?.visual_clusters().next()
        }
    }
}

impl<'a> Cluster<'a> {
    pub fn from_byte_index(layout: &'a Layout, index: usize) -> Option<Self> {
        layout.cluster(layout.unit_at(index))
    }
    pub fn from_point(layout: &'a Layout, x: f32, y: f32) -> Option<(Self, bool)> {
        let line = layout.line_at(y)?;
        for run in line.all() {
            let mut at = run.part().x;
            if at + run.advance() < x {
                continue;
            }
            for c in run.visual_clusters() {
                let end = at + c.advance();
                if x <= end {
                    return Some((c, x >= (at + end) * 0.5));
                }
                at = end;
            }
        }
        Some((line.edge(true)?, true))
    }
    fn edge(&self, right: bool) -> Cursor {
        let range = self.text_range();
        if right == self.is_rtl() {
            Cursor {
                index: range.start,
                affinity: Affinity::Downstream,
            }
        } else {
            Cursor {
                index: range.end,
                affinity: Affinity::Upstream,
            }
        }
    }
    fn adjacent(&self, right: bool) -> Option<Self> {
        let r = self.run;
        let range = &r.part().units;
        if right != r.is_rtl() {
            if self.i + 1 < range.end as usize {
                return Some(Self {
                    i: self.i + 1,
                    ..*self
                });
            }
        } else if self.i > range.start as usize {
            return Some(Self {
                i: self.i - 1,
                ..*self
            });
        }
        let part = if right {
            r.part + 1
        } else {
            r.part.checked_sub(1)?
        };
        if !r.line.row().parts.contains(&(part as u32)) {
            return None;
        }
        let run = Run { part, ..r };
        if right {
            run.visual_clusters().next()
        } else {
            run.visual_clusters().next_back()
        }
    }
    fn edge_x(&self, right: bool) -> f32 {
        let p = self.run.part();
        let (a, b) = if p.rtl {
            (self.i + 1, p.units.end as usize)
        } else {
            (p.units.start as usize, self.i)
        };
        let mut x = p.x;
        for j in a..b {
            x += self.line().layout.advance(j, self.line().i);
        }
        if right {
            x += self.advance();
        }
        x
    }
}

impl Cursor {
    pub fn index(self) -> usize {
        self.index
    }
    pub fn affinity(self) -> Affinity {
        self.affinity
    }
    pub fn from_byte_index(layout: &Layout, index: usize, affinity: Affinity) -> Self {
        let i = layout.unit_at(index);
        let index = layout.byte(i);
        let affinity = if index == 0 {
            Affinity::Downstream
        } else if index == layout.shaped.bytes {
            Affinity::Upstream
        } else {
            affinity
        };
        Self { index, affinity }
    }
    pub fn from_point(layout: &Layout, x: f32, y: f32) -> Self {
        if let Some((c, right)) = Cluster::from_point(layout, x, y) {
            return if c.is_hard_line_break() {
                c.edge(c.is_rtl())
            } else {
                c.edge(right)
            };
        }
        let at = layout.line_at(y).map_or(0, |l| l.text_range().start);
        Self::from_byte_index(layout, at, Affinity::Downstream)
    }
    pub fn logical_clusters(self, layout: &Layout) -> [Option<Cluster<'_>>; 2] {
        let i = layout.unit_at(self.index);
        [
            i.checked_sub(1).and_then(|v| layout.cluster(v)),
            layout.cluster(i),
        ]
    }
    fn locate(self, layout: &Layout) -> (usize, Option<Cluster<'_>>, bool) {
        let i = layout.unit_at(self.index);
        let before =
            self.affinity == Affinity::Upstream && i > 0 && !layout.shaped.units[i - 1].has(HARD);
        if let Some(c) = layout.cluster(if before { i - 1 } else { i }) {
            (c.line().i, Some(c), before != c.is_rtl())
        } else {
            (layout.len().saturating_sub(1), None, false)
        }
    }
    pub fn visual_clusters(self, layout: &Layout) -> [Option<Cluster<'_>>; 2] {
        let (row, c, right) = self.locate(layout);
        let (mut left, mut next) = match c {
            Some(c) if right => (Some(c), c.adjacent(true)),
            Some(c) => (c.adjacent(false), Some(c)),
            None => (None, None),
        };
        if left.is_none() && row > 0 {
            left = layout.get(row - 1).and_then(|l| l.edge(true));
        }
        if next.is_none() {
            next = layout.get(row + 1).and_then(|l| l.edge(false));
        }
        [left, next]
    }
    pub fn geometry(self, layout: &Layout, width: f32) -> BoundingBox {
        let (row, c, right) = self.locate(layout);
        let Some(line) = layout.get(row) else {
            return BoundingBox::default();
        };
        let m = line.metrics();
        let x = c.map_or(m.inline_min_coord + m.offset, |c| c.edge_x(right));
        BoundingBox::new(
            x as f64,
            m.block_min_coord.min(m.content_block_min_coord) as f64,
            (x + width) as f64,
            m.block_max_coord.max(m.content_block_max_coord) as f64,
        )
    }
    fn step(self, layout: &Layout, right: bool) -> Self {
        let (row, c, edge) = self.locate(layout);
        if let Some(c) = c {
            let to = if edge == right {
                c.adjacent(right)
            } else {
                Some(c)
            };
            if let Some(to) = to {
                return to.edge(right);
            }
        }
        let forward = right != layout.is_rtl();
        let neighbor = if forward {
            layout.get(row + 1)
        } else {
            row.checked_sub(1).and_then(|i| layout.get(i))
        };
        let Some(line) = neighbor else { return self };
        if let Some(c) = line.edge(!right) {
            if c.is_hard_line_break() {
                return c.edge(c.is_rtl());
            }
            return c.edge(!right);
        }
        Self::from_byte_index(layout, line.text_range().start, Affinity::Downstream)
    }
    pub fn next_visual(self, l: &Layout) -> Self {
        self.step(l, true)
    }
    pub fn previous_visual(self, l: &Layout) -> Self {
        self.step(l, false)
    }
    pub fn previous_logical_word(self, l: &Layout) -> Self {
        let i = l.unit_at(self.index);
        let start = l.shaped.units[..i]
            .iter()
            .rfind(|u| u.has(WORD) && !u.has(WHITESPACE))
            .map_or(0, |c| c.byte as usize);
        Self::from_byte_index(l, start, Affinity::Downstream)
    }
    pub fn next_logical_word(self, l: &Layout) -> Self {
        let i = l.unit_at(self.index);
        let end = l
            .shaped
            .units
            .iter()
            .skip(i + 1)
            .find(|u| u.has(WORD) && !u.has(WHITESPACE))
            .map_or(l.shaped.bytes, |c| c.byte as usize);
        Self::from_byte_index(l, end, Affinity::Downstream)
    }
}
impl From<Cursor> for Selection {
    fn from(c: Cursor) -> Self {
        Self::new(c, c)
    }
}
impl Selection {
    pub fn new(anchor: Cursor, focus: Cursor) -> Self {
        Self { anchor, focus }
    }
    pub fn anchor(self) -> Cursor {
        self.anchor
    }
    pub fn focus(self) -> Cursor {
        self.focus
    }
    pub fn text_range(self) -> Range<usize> {
        let (a, b) = (self.anchor.index, self.focus.index);
        a.min(b)..a.max(b)
    }
    pub fn is_collapsed(self) -> bool {
        self.anchor.index == self.focus.index
    }
    pub fn from_point(l: &Layout, x: f32, y: f32) -> Self {
        Cursor::from_point(l, x, y).into()
    }
    pub fn extend_to_point(self, l: &Layout, x: f32, y: f32) -> Self {
        Self::new(self.anchor, Cursor::from_point(l, x, y))
    }
    pub fn shift_click_extension(self, l: &Layout, x: f32, y: f32) -> Self {
        self.extend_to_point(l, x, y)
    }
    fn range(l: &Layout, range: Range<usize>) -> Self {
        Self::new(
            Cursor::from_byte_index(l, range.start, Affinity::Downstream),
            Cursor::from_byte_index(l, range.end, Affinity::Upstream),
        )
    }
    pub fn word_from_point(l: &Layout, x: f32, y: f32) -> Self {
        let Some((c, _)) = Cluster::from_point(l, x, y) else {
            return Self::from_point(l, x, y);
        };
        let mut a = c.i;
        let mut b = a + 1;
        while a > 0 && !l.shaped.units[a].has(WORD) {
            a -= 1;
        }
        while b < l.shaped.units.len() && !l.shaped.units[b].has(WORD) {
            b += 1;
        }
        Self::range(l, l.byte(a)..l.byte(b))
    }
    pub fn hard_line_from_point(l: &Layout, x: f32, y: f32) -> Self {
        let i = l.unit_at(Cursor::from_point(l, x, y).index);
        let mut a = i;
        let mut b = i;
        while a > 0 && !l.shaped.units[a - 1].has(HARD) {
            a -= 1;
        }
        while b < l.shaped.units.len() {
            b += 1;
            if l.shaped.units[b - 1].has(HARD) {
                break;
            }
        }
        Self::range(l, l.byte(a)..l.byte(b))
    }
    pub fn line_start(self, l: &Layout, extend: bool) -> Self {
        self.line_edge(l, false, extend)
    }
    pub fn line_end(self, l: &Layout, extend: bool) -> Self {
        self.line_edge(l, true, extend)
    }
    fn line_edge(self, l: &Layout, end: bool, extend: bool) -> Self {
        let Some(line) = l.get(self.focus.locate(l).0) else {
            return self;
        };
        let r = line.text_range();
        let to = if end {
            let index = if line.break_reason() == BreakReason::Explicit {
                l.byte(line.row().units.end.saturating_sub(1) as usize)
            } else {
                r.end
            };
            Cursor::from_byte_index(l, index, Affinity::Upstream)
        } else {
            Cursor::from_byte_index(l, r.start, Affinity::Downstream)
        };
        if extend {
            Self::new(self.anchor, to)
        } else {
            to.into()
        }
    }
    pub fn geometry_with(self, l: &Layout, mut f: impl FnMut(BoundingBox, usize)) {
        let selected = self.text_range();
        for line in l.lines() {
            let r = line.text_range();
            if r.end <= selected.start || r.start >= selected.end {
                continue;
            }
            let m = line.metrics();
            let y0 = m.block_min_coord.min(m.content_block_min_coord) as f64;
            let y1 = m.block_max_coord.max(m.content_block_max_coord) as f64;
            let mut x = (m.inline_min_coord + m.offset) as f64;
            let mut a = x;
            for c in line.all().flat_map(|r| r.visual_clusters()) {
                if selected.contains(&c.text_range().start) {
                    x += if c.is_hard_line_break() {
                        let fm = c.run().font_metrics();
                        (fm.ascent as f64 + fm.descent as f64) * NEWLINE_WIDTH
                    } else {
                        c.advance() as f64
                    };
                } else {
                    if x > a {
                        f(BoundingBox::new(a, y0, x, y1), line.i);
                    }
                    x += c.advance() as f64;
                    a = x;
                }
            }
            if x > a {
                f(BoundingBox::new(a, y0, x, y1), line.i);
            }
        }
    }
}
