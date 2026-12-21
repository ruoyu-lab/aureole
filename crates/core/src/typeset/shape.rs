//! 字体选择和整形。每个字素只选一个字体，相邻的同字体、同脚本、同方向字素一起整形。
//! 一个字形跨越多个字素时，保留各自的插入点，同时禁止在其中断行。
use super::*;
mod cache;
#[cfg(target_os = "macos")]
mod system;
use cache::ShapeCache;
use fontique::{
    Attributes, Collection, FallbackKey, FontStyle, FontWeight, GenericFamily, QueryFamily,
    QueryFont, QueryStatus, SourceCache,
};
use harfrust::{Direction, Feature, Script, ShaperFont};
use icu_properties::{CodePointSetData, props::EmojiPresentation};
use icu_segmenter::{LineSegmenter, WordSegmenter};
use skrifa::{
    Font, MetadataProvider, Tag,
    instance::{LocationRef, Size},
};
use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, Ordering};

#[derive(Clone)]
pub(crate) struct FontContext {
    pub collection: Collection,
    #[cfg(target_os = "macos")]
    generation: u64,
    sources: SourceCache,
    faces: Arc<Mutex<FaceCache>>,
}
impl FontContext {
    #[cfg(target_os = "macos")]
    pub fn is_current(&self) -> bool {
        self.generation == system::current()
    }
    pub fn new() -> Self {
        #[cfg(target_os = "macos")]
        {
            system::context()
        }
        #[cfg(not(target_os = "macos"))]
        {
            Self {
                collection: Collection::new(Default::default()),
                sources: SourceCache::default(),
                faces: Default::default(),
            }
        }
    }
}

#[derive(Copy, Clone, PartialEq, Eq, Hash)]
struct Request {
    family: u32,
    size: u32,
    weight: u32,
    italic: bool,
    mono: bool,
    emoji: bool,
    script: Script,
}
impl Request {
    fn new(s: Style, script: Script, emoji: bool) -> Self {
        Self {
            family: s.text.family,
            size: s.text.size.to_bits(),
            weight: s.text.weight.to_bits(),
            italic: s.text.italic,
            mono: s.mono,
            emoji: emoji || s.emoji,
            script,
        }
    }
}

// 覆盖信息与字面一起共享。非 ASCII 项同时写入码点与命中位，碰撞时重新向字体查询。
pub(super) struct Coverage {
    ascii: u128,
    recent: [AtomicU32; 32],
}

impl Coverage {
    fn new(font: &Font) -> Self {
        let map = font.charmap();
        let mut ascii = 0;
        for c in 0u8..128 {
            if c.is_ascii_control() || map.map_unicode(char::from(c)).is_some() {
                ascii |= 1u128 << c;
            }
        }
        Self {
            ascii,
            recent: [const { AtomicU32::new(0) }; 32],
        }
    }

    #[inline]
    fn contains(&self, font: &Font, c: char) -> bool {
        if c.is_ascii() {
            return self.ascii & (1u128 << c as u8) != 0;
        }
        if matches!(c,'\u{200C}'|'\u{200D}'|'\u{FE00}'..='\u{FE0F}'|'\u{E0020}'..='\u{E007F}'|'\u{E0100}'..='\u{E01EF}')
            || c.is_control()
        {
            return true;
        }
        let code = u32::from(c);
        let slot = &self.recent[(code.wrapping_mul(0x9e3779b9) >> 27) as usize];
        let entry = slot.load(Ordering::Relaxed);
        if entry >> 1 == code {
            return entry & 1 != 0;
        }
        let hit = font.charmap().map_unicode(c).is_some();
        slot.store((code << 1) | u32::from(hit), Ordering::Relaxed);
        hit
    }
}

#[inline]
fn covers(face: &Face, cluster: &str) -> bool {
    cluster
        .chars()
        .all(|c| face.coverage.contains(&face.source.parsed, c))
}

#[derive(Default)]
struct Candidates {
    faces: Vec<Arc<Face>>,
    exhausted: bool,
}
#[derive(Default)]
pub(crate) struct LayoutContext {
    fonts: HashMap<Request, Candidates>,
    shaper: ShapeCache,
}

impl LayoutContext {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn reset_fonts(&mut self) {
        self.fonts.clear();
        self.shaper.reset_fonts();
    }
    pub fn builder<'a>(
        &'a mut self,
        fonts: &'a mut FontContext,
        text: TextStyle,
        round: bool,
    ) -> RangedBuilder<'a> {
        if self.fonts.len() > 128 {
            self.reset_fonts();
        }
        RangedBuilder {
            context: self,
            fonts,
            default: text.into(),
            round,
            spans: Vec::new(),
            spacing: Vec::new(),
            boxes: Vec::new(),
        }
    }

    fn resolve(&mut self, fc: &mut FontContext, key: Request, s: &str) -> Option<Arc<Face>> {
        let candidates = self.fonts.entry(key).or_default();
        if let Some(f) = candidates.faces.iter().find(|f| covers(f, s)) {
            return Some(f.clone());
        }
        if candidates.exhausted {
            return candidates.faces.first().cloned();
        }
        let named = crate::font::family_name(key.family);
        let mut families = InlineVec::<QueryFamily<'_>, 8>::new();
        if key.emoji {
            families.push(GenericFamily::Emoji.into());
        }
        if key.mono {
            families.extend(
                ["SF Mono", "Menlo", "Consolas", "DejaVu Sans Mono"].map(QueryFamily::Named),
            );
            families.push(GenericFamily::Monospace.into());
        } else if let Some(names) = named.as_deref() {
            families.extend(crate::text::family_names(names).map(QueryFamily::Named));
        }
        families.push(GenericFamily::SystemUi.into());
        let script = fontique::Script::from_bytes(key.script.tag().to_be_bytes());
        let han = fontique::Script::from_bytes(*b"Hani");
        for script in [script, han] {
            let fallback = FallbackKey::new(script, None);
            for id in fc.collection.fallback_families(fallback) {
                if !families.contains(&QueryFamily::Id(id)) {
                    families.push(QueryFamily::Id(id));
                }
            }
        }
        let mut query = fc.collection.query(&mut fc.sources);
        query.set_families(families);
        query.set_attributes(Attributes::new(
            Default::default(),
            if key.italic {
                FontStyle::Italic
            } else {
                FontStyle::Normal
            },
            FontWeight::new(f32::from_bits(key.weight)),
        ));
        let mut chosen = None;
        // 重新从首选项检查，避免先遇到罕用字时改变后续字符的字体优先级。
        query.matches_with(|q| {
            if candidates.faces.iter().any(|f| {
                f.source.id == q.blob.id()
                    && f.source.index == q.index
                    && f.synthesis == q.synthesis
            }) {
                return QueryStatus::Continue;
            }
            let Some(face) = make_face(&fc.faces, q, key) else {
                return QueryStatus::Continue;
            };
            let good = covers(&face, s);
            let face = Arc::new(face);
            candidates.faces.push(face.clone());
            if good {
                chosen = Some(face);
                QueryStatus::Stop
            } else {
                QueryStatus::Continue
            }
        });
        candidates.exhausted = chosen.is_none();
        chosen.or_else(|| candidates.faces.first().cloned())
    }
}

// 与 Fontique 文件缓存具有相同的生命周期。仅保存不可变的基础字面，
// 请求的字号、字重与合成设置仍在各自窗口里解析。
#[derive(Default)]
struct FaceCache {
    entries: Vec<Source>,
}
struct Source {
    key: (u64, u32),
    font: Font,
    coverage: Arc<Coverage>,
}
impl FaceCache {
    fn load(&mut self, blob: &fontique::Blob<u8>, index: u32) -> Option<(Font, Arc<Coverage>)> {
        const LIMIT: usize = 8;
        let key = (blob.id(), index);
        if let Some(i) = self.entries.iter().rposition(|e| e.key == key) {
            self.entries[i..].rotate_left(1);
        } else {
            let bytes: Arc<dyn AsRef<[u8]> + Send + Sync> = Arc::new(blob.clone());
            let font = Font::new(bytes, index)?;
            let coverage = Arc::new(Coverage::new(&font));
            if self.entries.len() >= LIMIT {
                self.entries.remove(0);
            }
            self.entries.push(Source {
                key,
                font,
                coverage,
            });
        }
        self.entries
            .last()
            .map(|entry| (entry.font.clone(), entry.coverage.clone()))
    }
}
fn make_face(cache: &Mutex<FaceCache>, q: &QueryFont, key: Request) -> Option<Face> {
    let index = q.index;
    let size = f32::from_bits(key.size);
    let (base, coverage) = cache
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .load(&q.blob, index)?;
    let axes = q.synthesis.variation_settings();
    let optical = (key.family != 0 && !key.mono).then_some((Tag::new(b"opsz"), size));
    let font = if axes.is_empty() && optical.is_none() {
        base
    } else {
        base.instance_builder()
            .variations(axes.iter().copied().chain(optical))
            .build()
    };
    let file = skrifa::FontRef::from_index(q.blob.data(), index).ok()?;
    let metrics = file.metrics(Size::new(size), LocationRef::new(font.normalized_coords()));
    let metrics = FontMetrics {
        ascent: metrics.ascent,
        descent: -metrics.descent,
        cap_height: metrics.cap_height,
        x_height: metrics.x_height,
        underline_offset: metrics.underline.map_or(-size * 0.1, |d| d.offset),
        underline_size: metrics.underline.map_or(size * 0.05, |d| d.thickness),
    };
    Some(Face {
        coverage,
        source: FontData {
            id: q.blob.id(),
            coords_hash: crate::text::hash_coords(font.normalized_coords()),
            parsed: font,
            index,
        },
        synthesis: q.synthesis,
        metrics,
        size,
    })
}

pub(crate) struct RangedBuilder<'a> {
    context: &'a mut LayoutContext,
    fonts: &'a mut FontContext,
    pub default: Style,
    round: bool,
    spans: Vec<(Range<usize>, Style)>,
    spacing: Vec<(Range<usize>, f32)>,
    boxes: Vec<InlineBox>,
}
impl RangedBuilder<'_> {
    pub fn span(&mut self, r: Range<usize>, s: Style) {
        self.spans.push((r, s));
    }
    pub fn spacing(&mut self, r: Range<usize>, s: f32) {
        self.spacing.push((r, s));
    }
    pub fn push_inline_box(&mut self, b: InlineBox) {
        self.boxes.push(b);
    }
    pub fn build(&mut self, s: &str) -> Layout {
        let mut out = Layout::default();
        self.build_into(&mut out, s);
        out
    }
    pub fn build_into(&mut self, out: &mut Layout, s: &str) {
        out.rows.clear();
        out.parts.clear();
        out.boxes = std::mem::take(&mut self.boxes);
        out.width = 0.;
        out.full = 0.;
        out.height = 0.;
        if Arc::get_mut(&mut out.shaped).is_none() {
            out.shaped = Arc::default();
        }
        let p = Arc::get_mut(&mut out.shaped).unwrap();
        p.units.clear();
        p.glyphs.clear();
        p.segments.clear();
        p.bytes = s.len();
        p.round = self.round;
        let primary_key = Request::new(self.default, Script::LATIN, false);
        let primary = self.context.resolve(self.fonts, primary_key, "");
        // 短标签中连续数字与标点只检查一次字体覆盖，缺字的子集字体仍按字素回退。
        let primary_ascii = primary
            .as_ref()
            .is_some_and(|f| f.coverage.ascii == u128::MAX);
        let metrics = primary
            .as_ref()
            .map(|f| f.metrics)
            .unwrap_or_else(|| FontMetrics {
                ascent: self.default.text.size * 0.8,
                descent: self.default.text.size * 0.2,
                ..Default::default()
            });
        p.base = Strut::new(self.default.text, metrics);
        // 纯左到右文本避免生成逐字节的双向层级表。
        let bidi = (!s.is_ascii()
            && s.chars().any(|c| {
                matches!(
                    unicode_bidi::bidi_class(c),
                    unicode_bidi::BidiClass::R
                        | unicode_bidi::BidiClass::AL
                        | unicode_bidi::BidiClass::RLE
                        | unicode_bidi::BidiClass::RLO
                        | unicode_bidi::BidiClass::RLI
                        | unicode_bidi::BidiClass::AN
                )
            }))
        .then(|| unicode_bidi::BidiInfo::new(s, None));
        p.rtl = bidi
            .as_ref()
            .and_then(|b| b.paragraphs.first())
            .is_some_and(|para| para.level.is_rtl());
        p.mixed = bidi.is_some();
        if s.is_empty() {
            return;
        }
        let lines = LineSegmenter::new_for_non_complex_scripts(Default::default());
        let words = WordSegmenter::new_for_non_complex_scripts(Default::default());
        let mut breaks = lines.segment_str(s).peekable();
        let mut boundaries = words.segment_str(s).peekable();
        let emojis = CodePointSetData::new::<EmojiPresentation>();
        let mut script = s
            .chars()
            .map(|c| harfrust::unicode::script(c as u32))
            .find(|s| strong(*s))
            .unwrap_or(Script::LATIN);
        let (mut span, mut gap, mut object) = (0, 0, 0);
        let mut last = None;
        let mut active = None;
        let mut paragraph = 0;
        let mut previous: Option<(Request, Arc<Face>)> = None;
        let mut run_start = 0;
        let mut start = 0;
        // 短标签通常只有一个片段，避免每个标签都按向量默认值保留四份。
        p.units.reserve_exact(s.chars().count());
        p.segments.reserve_exact(self.spans.len().max(1));
        for end in crate::segmentation::graphemes(s).skip(1) {
            let cluster = &s[start..end];
            let c = cluster.chars().next().unwrap();
            let sc = harfrust::unicode::script(c as u32);
            if strong(sc) {
                script = sc;
            }
            // 拉丁数字和西文标点使用对应的字距，不能继承前一组汉字的排印规则。
            let script = if !strong(sc)
                && matches!(
                    script,
                    Script::HAN | Script::HIRAGANA | Script::KATAKANA | Script::HANGUL
                )
                && (c.is_ascii() || c == '·')
            {
                Script::LATIN
            } else {
                script
            };
            while self.spans.get(span).is_some_and(|(r, _)| r.end <= start) {
                span += 1;
            }
            let mut style = self
                .spans
                .get(span)
                .filter(|(r, _)| r.contains(&start))
                .map_or(self.default, |(_, s)| *s);
            while self.spacing.get(gap).is_some_and(|(r, _)| r.end <= start) {
                gap += 1;
            }
            if let Some((_, v)) = self.spacing.get(gap).filter(|(r, _)| r.contains(&start)) {
                style.text.letter_spacing = *v;
            }
            let single_ascii = cluster.len() == 1;
            let emoji = !single_ascii
                && (emojis.contains(c)
                    || cluster.contains('\u{fe0f}')
                    || cluster.contains('\u{20e3}'));
            let level = bidi.as_ref().map_or(0, |b| b.levels[start].number());
            let key = Request::new(style, script, emoji && !cluster.contains('\u{fe0e}'));
            let hard = matches!(
                c,
                '\n' | '\r' | '\u{2028}' | '\u{2029}' | '\u{0085}' | '\u{b}' | '\u{c}'
            );
            let is_box = out.boxes.get(object).is_some_and(|b| b.index == start);
            let separate = hard || is_box;
            // 字素沿用首选字面时只借用。仅在增添排版片段时增加共享计数。
            let resolved;
            let face = if key == primary_key
                && let Some(f) = &primary
                && (single_ascii && primary_ascii || covers(f, cluster))
            {
                f
            } else if let Some((prev, f)) = &previous
                && *prev == key
                && covers(f, cluster)
            {
                f
            } else {
                let Some(f) = self
                    .context
                    .resolve(self.fonts, key, cluster)
                    .or_else(|| primary.clone())
                else {
                    start = end;
                    continue;
                };
                // 仅缓存首选字体。回退字体覆盖基本拉丁字母时不能吞掉后续首选字形。
                if self
                    .context
                    .fonts
                    .get(&key)
                    .and_then(|v| v.faces.first())
                    .is_some_and(|base| Arc::ptr_eq(base, &f))
                {
                    previous = Some((key, f.clone()));
                }
                resolved = f;
                &resolved
            };
            if separate
                || last != Some((style, script, level))
                || p.segments
                    .last()
                    .is_none_or(|r| !Arc::ptr_eq(&r.face, face))
            {
                if let Some((script, style)) = active.take() {
                    self.context.shape(p, run_start, script, style, s, start);
                }
                run_start = p.units.len();
                let strut = if style.text == self.default.text && !style.mono {
                    p.base
                } else {
                    let preferred = self.context.resolve(
                        self.fonts,
                        Request::new(style, Script::LATIN, false),
                        "",
                    );
                    Strut::new(style.text, preferred.map_or(face.metrics, |f| f.metrics))
                };
                p.segments.push(Segment {
                    face: Arc::clone(face),
                    paint: style.into(),
                    strut,
                    level,
                });
                last = (!separate).then_some((style, script, level));
                active = (!separate).then_some((script, style));
            }
            let mut flags = 0;
            if let Some(info) = &bidi {
                while paragraph + 1 < info.paragraphs.len()
                    && info.paragraphs[paragraph].range.end <= start
                {
                    paragraph += 1;
                }
                if info.paragraphs[paragraph].level.is_rtl() {
                    flags |= BASE_RTL;
                }
            }
            while breaks.peek().is_some_and(|&i| i < start) {
                breaks.next();
            }
            while boundaries.peek().is_some_and(|&i| i < start) {
                boundaries.next();
            }
            if breaks.peek() == Some(&start) {
                flags |= SOFT
            }
            if boundaries.peek() == Some(&start) || crate::segmentation::is_ideographic(c) {
                flags |= WORD
            }
            if emoji {
                flags |= EMOJI
            }
            if hard {
                flags |= HARD
            }
            if style.keep {
                flags |= KEEP
            }
            if c.is_whitespace() {
                flags |= WHITESPACE;
            }
            if c == ' ' {
                flags |= SPACE | TRIM;
            }
            if c == '\u{a0}' {
                flags |= NBSP;
            }
            if c == '\t' {
                flags |= TAB | TRIM;
            }
            if c == '\u{3000}' {
                flags |= TRIM;
            }
            let mut u = Unit {
                byte: start as u32,
                flags,
                run: (p.segments.len() - 1) as u32,
                ..Default::default()
            };
            if is_box {
                u.flags |= OBJECT;
                u.glyph = object as u32;
                object += 1;
            }
            p.units.push(u);
            start = end;
        }
        if let Some((script, style)) = active {
            self.context.shape(p, run_start, script, style, s, s.len());
        }
    }
}

fn strong(sc: Script) -> bool {
    !matches!(sc, Script::COMMON | Script::INHERITED | Script::UNKNOWN)
}

impl LayoutContext {
    fn shape(
        &mut self,
        p: &mut Paragraph,
        begin: usize,
        script: Script,
        style: Style,
        text: &str,
        end: usize,
    ) {
        let seg = &p.segments[p.units[begin].run as usize];
        let rtl = seg.level % 2 == 1;
        let face = &seg.face;
        let scale = face.size / f32::from(face.source.parsed.units_per_em().max(1));
        // 使用字素编号作为整形输入的簇号，连字可以跨多个字素，编辑器仍保留原始插入点。
        let units = &p.units[begin..];
        let input = units.iter().enumerate().flat_map(|(i, u)| {
            let next = units.get(i + 1).map_or(end, |v| v.byte as usize);
            text[u.byte as usize..next]
                .chars()
                .map(move |c| (c, i as u32))
        });
        let dir = if rtl {
            Direction::RightToLeft
        } else {
            Direction::LeftToRight
        };
        let tnum = [Feature::new(Tag::new(b"tnum"), 1, ..)];
        let features = if style.text.tabular { &tnum[..] } else { &[] };
        let Some((infos, positions)) =
            self.shaper
                .run(&face.source.parsed, script, dir, face.size, features, input)
        else {
            let shaper = ShaperFont::new(&face.source.parsed);
            // 字体整形数据不完整时保留字素和插入点，尝试从字符表取基础字形。
            for unit in &mut p.units[begin..] {
                let c = text[unit.byte as usize..].chars().next().unwrap();
                let id = shaper.nominal_glyph(c as u32).unwrap_or_default();
                unit.flags |= SIMPLE;
                unit.glyph = id.to_u32();
                unit.count = 1;
                unit.width = shaper.glyph_h_advance(id) as f32 * scale + style.text.letter_spacing;
            }
            return;
        };
        let mut cur = if rtl { infos.len() } else { 0 };
        let mut index = begin;
        while index < p.units.len() {
            let a = cur;
            if rtl {
                while cur > 0 && infos[cur - 1].cluster as usize + begin == index {
                    cur -= 1;
                }
            } else {
                while cur < infos.len() && infos[cur].cluster as usize + begin == index {
                    cur += 1;
                }
            }
            let range = a.min(cur)..a.max(cur);
            let limit = if rtl { cur.checked_sub(1) } else { Some(cur) }
                .and_then(|k| infos.get(k))
                .map_or(p.units.len(), |g| begin + g.cluster as usize)
                .clamp(index + 1, p.units.len());
            let n = (limit - index) as f32;
            let u = &mut p.units[index];
            let mut width = 0.;
            if range.len() == 1
                && limit == index + 1
                && positions[range.start].x_offset == 0
                && positions[range.start].y_offset == 0
            {
                u.flags |= SIMPLE;
                u.glyph = infos[range.start].glyph_id;
                u.count = 1;
                width = positions[range.start].x_advance as f32 * scale;
            } else {
                u.glyph = p.glyphs.len() as u32;
                for i in range {
                    let pos = positions[i];
                    let g = Glyph {
                        id: infos[i].glyph_id,
                        x: pos.x_offset as f32 * scale,
                        y: pos.y_offset as f32 * scale,
                        advance: pos.x_advance as f32 * scale,
                    };
                    u.count += 1;
                    width += g.advance;
                    p.glyphs.push(g);
                }
                if u.count > 0 {
                    p.glyphs.last_mut().unwrap().advance += n * style.text.letter_spacing;
                }
            }
            let advance = width / n + style.text.letter_spacing;
            for (j, unit) in p.units[index..limit].iter_mut().enumerate() {
                unit.width = advance;
                if j != 0 {
                    unit.flags |= JOINED;
                    unit.flags &= !SOFT;
                }
            }
            index = limit;
        }
    }
}
