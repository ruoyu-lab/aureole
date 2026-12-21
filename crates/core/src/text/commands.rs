//! 普通文字直接引用上一份显示列表的区间。每个字形只留字形原点、位图偏移和
//! 亚像素档位。图元仍由显示列表持有，渲染线程正在用的那份不会被改写。
use super::*;

#[derive(Default)]
pub(super) enum LabelGlyphs {
    #[default]
    Empty,
    Local(GlyphQuads),
    List(Commands),
}

impl LabelGlyphs {
    pub(super) fn clear(&mut self) {
        match self {
            Self::Local(local) => local.clear(),
            Self::List(cache) => cache.stamp = None,
            Self::Empty => {}
        }
    }

    pub(super) fn local(&mut self) -> &mut GlyphQuads {
        if !matches!(self, Self::Local(_)) {
            *self = Self::Local(GlyphQuads::default());
        }
        let Self::Local(local) = self else {
            unreachable!()
        };
        local
    }
}

#[derive(Default)]
pub(super) struct Commands {
    generation: u64,
    stamp: Option<GlyphStamp>,
    range: Range<usize>,
    pens: Vec<Pen>,
}

pub(super) struct Pen {
    pub x: f32,
    pub y: f32,
    pub left: i32,
    pub top: i32,
    pub bin: u8,
    pub visible: bool,
}

#[inline]
pub(super) fn snap_x(x: f32) -> (f32, u8) {
    let mut whole = x.floor();
    let mut bin = ((x - whole) * SUBPIXEL_BINS).round();
    if bin >= SUBPIXEL_BINS {
        whole += 1.;
        bin = 0.;
    }
    (whole, bin as u8)
}

// 同一分支连续局部更新时，未访问的前后两段仍来自第一次更新前的快照。
// 保留区间映射而非图元副本，下一次完整遍历时再修正每个标签的下标。
pub(super) struct Replacement {
    from: u64,
    to: u64,
    index: usize,
    before: Range<usize>,
    end: usize,
}

impl TextSystem {
    pub(crate) fn note_replacement(
        &mut self,
        previous: u64,
        current: u64,
        change: Option<(usize, Range<usize>, usize)>,
    ) {
        let Some((index, before, end)) = change else {
            self.replacement = None;
            return;
        };
        if let Some(old) = &mut self.replacement
            && old.to == previous
            && old.index == index
            && old.before.start == before.start
            && old.end == before.end
        {
            old.to = current;
            old.end = end;
            return;
        }
        self.replacement = Some(Replacement {
            from: previous,
            to: current,
            index,
            before,
            end,
        });
    }
}

impl Replacement {
    fn rebase(&self, cache: &mut Commands, source: u64) {
        if self.to != source || cache.generation != self.from {
            return;
        }
        if cache.range.start >= self.before.end {
            let start = self.end + (cache.range.start - self.before.end);
            cache.range = start..start + cache.range.len();
        } else if cache.range.end > self.before.start {
            // 被覆盖的区间不能沿用。
            return;
        }
        cache.generation = source;
    }
}

impl Commands {
    fn copy(
        &self,
        previous: (u64, &[Quad]),
        next: GlyphStamp,
        dst: &mut Vec<Quad>,
    ) -> Option<bool> {
        if previous.0 != self.generation {
            return None;
        }
        let stamp = self.stamp?;
        if stamp.ink != next.ink
            || stamp.scale != next.scale
            || stamp.atlas != next.atlas
            || stamp.forgotten != next.forgotten
        {
            return None;
        }
        let src = previous.1.get(self.range.clone())?;
        if stamp.origin == next.origin && stamp.world == next.world {
            dst.extend_from_slice(src);
            return Some(false);
        }
        // 先以新的原点重新取整，避免按两帧的差逐次平移造成累积误差。
        // 即使只移动整数像素，大坐标下也可能跨过亚像素档位的舍入边界。
        let start = dst.len();
        dst.extend_from_slice(src);
        let mut output = dst[start..].iter_mut();
        let scale = next.scale;
        for pen in &self.pens {
            let x = (next.origin[0] + pen.x) + next.world.offset[0];
            let (whole, bin) = snap_x(x * scale);
            if pen.bin != bin {
                dst.truncate(start);
                return None;
            }
            if pen.visible {
                let quad = output.next().expect("已记录的可见字形");
                let y = (next.origin[1] + pen.y) + next.world.offset[1];
                quad.rect[0] = (whole + pen.left as f32) / scale;
                quad.rect[1] = ((y * scale).round() - pen.top as f32) / scale;
            }
        }
        Some(true)
    }
}

impl TextBlock {
    pub(crate) fn simple_label(&self) -> bool {
        self.rich.is_none() && self.selection.is_none() && self.around.is_empty()
    }

    pub(crate) fn paint_label(
        &mut self,
        text: &mut TextSystem,
        width: f32,
        origin: [f32; 2],
        world: &Affine,
        ink: Ink,
        spans: &[SpanInk],
        previous: (u64, &[Quad]),
        quads: &mut Vec<Quad>,
    ) {
        if !world.is_translation()
            || self.rich.is_some()
            || !spans.is_empty()
            || self.style.underline
            || self.style.strikethrough
            || !self.around.is_empty()
        {
            self.paint_glyphs(text, width, origin, world, ink, spans, quads);
            return;
        }
        self.layout_at(text, width);
        let stamp = GlyphStamp {
            origin,
            world: *world,
            ink,
            scale: text.scale,
            atlas: text.atlas_generation,
            forgotten: text.forgotten,
        };
        if !matches!(self.glyphs, LabelGlyphs::List(_)) {
            self.glyphs = LabelGlyphs::List(Commands::default());
        }
        let LabelGlyphs::List(cache) = &mut self.glyphs else {
            unreachable!()
        };
        let start = quads.len();
        if cache.generation != previous.0
            && let Some(shift) = &text.replacement
        {
            shift.rebase(cache, previous.0);
        }
        if let Some(moved) = cache.copy(previous, stamp, quads) {
            if moved {
                text.translated_glyphs += quads.len() - start;
                text.text_patches += 1;
            } else if start == cache.range.start && start != quads.len() {
                // 只有源、目标区间完全相同才可跳过上传。层号和裁剪由提交前的平面列表检查保证。
                let end = quads.len() as u32;
                if let Some(last) = text.stable_text.last_mut()
                    && last.end == start as u32
                {
                    last.end = end;
                } else {
                    text.stable_text.push(start as u32..end);
                }
            }
        } else {
            let layout = match &self.truncated {
                Some(t) => &t.layout,
                None => self.layout.as_deref().expect("刚断过行"),
            };
            cache.pens.clear();
            cache.pens.reserve_exact(layout.glyph_count().min(4096));
            text.walk_glyphs(
                layout,
                0..usize::MAX,
                origin,
                world,
                ink,
                spans,
                quads,
                Some(&mut cache.pens),
                None,
            );
            text.generated += quads.len() - start;
        }
        cache.range = start..quads.len();
        cache.generation = previous.0.wrapping_add(1);
        cache.stamp = text.full.is_none().then_some(stamp);
    }
}
