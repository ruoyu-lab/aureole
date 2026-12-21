//! 富文本样式、行内代码的留白和链接命中。

use super::*;

/// 行内代码的字号是整段的这么多倍：等宽字体看起来比正文大一点
const CODE_SCALE: f32 = 0.9;

/// 行内代码的底上下相对大写字母顶与基线各外扩这么多（代码字号的倍数）：
/// 以大写字母顶到基线的视觉主体上下居中，同时稳稳包住 `g/p/q/y` 等下伸部，避免常见无下伸词在底框里明显偏上
const CODE_INSET_Y: f32 = 0.28;

/// 行内代码的底左右比字宽出这么多（代码字号的倍数）：略宽于上下，并随字号按比例缩放
const CODE_INSET_X: f32 = 0.28;

/// 行内代码的底和旁边的字之间再空这么多（代码字号的倍数）
const CODE_GAP: f32 = 0.15;

/// 一段行内代码的字号
pub(super) fn code_size(style: &TextStyle, span: &RichSpan) -> f32 {
    span.style.size.unwrap_or(style.size * CODE_SCALE)
}

/// 行内代码左右各要让出的宽度：(底比字宽出的, 加上和旁边的字的空隙)
pub(super) fn code_pads(size: f32) -> (f32, f32) {
    let inset = size * CODE_INSET_X;
    (inset, inset + size * CODE_GAP)
}

/// 富文本的样式按段交给排版：每段带上自己的刷子（段号），设了的样式只作用在这一段
pub(super) fn push_spans(builder: &mut RangedBuilder<'_>, style: &TextStyle, rich: &Rich, limit: usize) {
    for (i, (span, range)) in rich.spans.iter().zip(&rich.ranges).enumerate() {
        let range = range.start.min(limit)..range.end.min(limit);
        if range.is_empty() {
            continue;
        }
        let s = &span.style;
        let mut run = Style::from(*style);
        run.brush = i as SpanId + 1;
        run.text.size = s.size.unwrap_or(if s.code { style.size * CODE_SCALE } else { style.size });
        run.text.family = s.family.unwrap_or(style.family);
        run.mono = s.code && s.family.is_none();
        run.text.weight = s.weight.unwrap_or(style.weight);
        run.text.italic |= s.italic;
        run.text.letter_spacing = s.letter_spacing.unwrap_or(style.letter_spacing);
        run.text.underline |= s.underline;
        run.text.strikethrough |= s.strikethrough;
        run.keep = span.link.is_some() || s.code;
        builder.span(range, run);
    }
    push_code_gaps(builder, style, rich, limit);
}

/// 行内代码左右让出地方：排版没有空白的盒子，就把代码前一个字和代码最后一个字的字距加宽（复制出来的文字不变）。
/// 前一个字加宽的部分在代码外面，底往左多画一截盖住；代码最后一个字加宽的部分在代码里面，底少画一截空出缝
fn push_code_gaps(builder: &mut RangedBuilder<'_>, style: &TextStyle, rich: &Rich, limit: usize) {
    // (字的范围, 这个字原来的字距, 要加的宽度)
    let mut gaps: Vec<(Range<usize>, f32, f32)> = Vec::new();
    let spacing = |j: usize| rich.spans[j].style.letter_spacing.unwrap_or(style.letter_spacing);
    for (i, (span, range)) in rich.spans.iter().zip(&rich.ranges).enumerate() {
        if !span.style.code {
            continue;
        }
        let end = range.end.min(limit);
        let kept = &span.text[..end.saturating_sub(range.start).min(span.text.len())];
        let Some(last) = kept.chars().next_back() else { continue };
        let (_, pad) = code_pads(code_size(style, span));
        if last != '\n' {
            gaps.push((end - last.len_utf8()..end, spacing(i), pad));
        }
        // 前一个字：在前面最后一段不空的里；换行、行内元素的占位字不加
        let before = (0..i).rev().find(|&j| !rich.ranges[j].is_empty());
        if let Some(j) = before
            && let Some(c) = rich.spans[j].text.chars().next_back()
            && c != '\n'
            && !PLACEHOLDER.starts_with(c)
        {
            let at = rich.ranges[j].end;
            gaps.push((at - c.len_utf8()..at, spacing(j), pad));
        }
    }
    // 紧挨着的两段代码：中间那个字两边的都要加
    gaps.sort_by_key(|(r, ..)| r.start);
    let mut k = 0;
    while k < gaps.len() {
        let (range, base, mut extra) = gaps[k].clone();
        while gaps.get(k + 1).is_some_and(|g| g.0 == range) {
            k += 1;
            extra += gaps[k].2;
        }
        builder.spacing(range, base + extra);
        k += 1;
    }
}

/// 行内代码文字视觉主体在基线上下占多少：以大写字母顶到基线为光学居中基准，避免无下伸字符偏上
pub(super) fn code_extent(run: &crate::typeset::GlyphRun<'_>) -> (f32, f32) {
    let m = run.run().font_metrics();
    (m.cap_height.unwrap_or(run.run().font_size() * 0.7), 0.0)
}

/// 第 `id` 段行内代码的字要往下挪多少（负数往上）：字（大写字母的顶到下伸部分的底）的中线挪到正文的中线上。
/// 正文的中线是同一行正文字体上沿、下沿的正中，中文的方块字、西文都按它上下居中；一整行都是代码时用代码自己的字体。
/// 一段只算一个值（按它出现的第一行），字和底都用它
fn code_shift(layout: &Layout, id: SpanId, is_code: &dyn Fn(SpanId) -> bool) -> f32 {
    for line in layout.lines() {
        let runs = || line.items().filter_map(|item| match item {
            PositionedLayoutItem::GlyphRun(run) => Some(run),
            _ => None,
        });
        let Some(run) = runs().find(|run| run.style().brush == id) else { continue };
        let own = run.run().font_metrics();
        let body = runs()
            .filter(|run| !is_code(run.style().brush))
            .map(|run| (run.run().font_metrics().ascent, run.run().font_metrics().descent))
            .reduce(|(a0, d0), (a, d)| (a0.max(a), d0.max(d)));
        let (ascent, descent) = body.unwrap_or((own.ascent, own.descent));
        let (cap, descender) = code_extent(&run);
        // 都相对这一行的基线：正文的中线、字的中线
        let body_middle = -(ascent - descent) / 2.0;
        let glyph_middle = (descender - cap) / 2.0;
        return body_middle - glyph_middle;
    }
    0.0
}

/// 紧跟在第 `i` 段行内代码后面的下一段非空文字如果是行内代码，[`push_code_gaps`] 会把后一段的 `pad`
/// 累加到本段最后一个字上；画本段底框时要把归属后段的这一截扣掉，避免两段底框重叠
fn code_trailing_next_pad(rich: &Rich, style: &TextStyle, i: usize, limit: usize) -> f32 {
    let Some(next) = (i + 1..rich.spans.len()).find(|&k| !rich.ranges[k].is_empty()) else {
        return 0.0;
    };
    let range = &rich.ranges[next];
    let span = &rich.spans[next];
    if !span.style.code {
        return 0.0;
    }
    let end = range.end.min(limit);
    let kept = &span.text[..end.saturating_sub(range.start).min(span.text.len())];
    if kept.is_empty() {
        return 0.0;
    }
    code_pads(code_size(style, span)).1
}

impl Rich {
    pub fn new(spans: Vec<RichSpan>) -> Self {
        let links = spans.iter().enumerate().filter(|(_, s)| s.link.is_some()).map(|(i, _)| i).collect();
        let mut rich = Self { spans, ranges: Vec::new(), links, hovered: None, pressed: None, focused: None, inlines: Default::default() };
        rich.restart();
        rich
    }

    /// 重新累加每段的范围，返回全文
    pub(super) fn restart(&mut self) -> String {
        let mut content = String::with_capacity(self.spans.iter().map(|s| s.text.len()).sum());
        self.ranges.clear();
        for span in &self.spans {
            let start = content.len();
            content.push_str(&span.text);
            self.ranges.push(start..content.len());
        }
        self.refresh_plain(&content);
        content
    }

    /// 链接有几个
    pub fn links(&self) -> usize {
        self.links.len()
    }

    /// 第 `k` 个链接是第几段
    pub fn link_span(&self, k: usize) -> Option<usize> {
        self.links.get(k).copied()
    }

    /// 第 `k` 个链接的文字和点击时做什么
    pub fn link(&self, k: usize) -> Option<(&str, &Link)> {
        let span = &self.spans[self.link_span(k)?];
        Some((&span.text, span.link.as_ref()?))
    }

    /// 每段画成什么颜色：链接用默认的强调色，悬停时换成悬停色并加下划线，按着时是按下色
    pub fn inks(&self, links: LinkColors) -> Vec<SpanInk> {
        self.spans
            .iter()
            .enumerate()
            .map(|(i, span)| match span.link {
                Some(_) => {
                    let k = self.links.iter().position(|&s| s == i);
                    let (hovered, pressed) = (k.is_some() && k == self.hovered, k.is_some() && k == self.pressed);
                    let state = if pressed && hovered {
                        links.pressed
                    } else if hovered {
                        links.hover
                    } else {
                        links.normal
                    };
                    SpanInk { color: Some(span.color.unwrap_or(state)), underline: hovered, dy: 0.0 }
                }
                None => SpanInk { color: span.color, underline: false, dy: 0.0 },
            })
            .collect()
    }
}

/// 一段文字的排版：富文本按段带上各自的样式，只排前 `limit` 个字节对应的段（截断时）
pub(super) fn build_block(text: &mut TextSystem, content: &str, style: &TextStyle, rich: Option<&Rich>) -> Layout {
    match rich {
        None => text.build(content, style),
        Some(rich) => {
            let mut builder = text.builder(*style, false);
            push_spans(&mut builder, style, rich, content.len());
            rich.push_inline_boxes(&mut builder, content.len());
            builder.build(content)
        }
    }
}

/// 某一段（刷子是 `id`）在每一行上占的矩形，相对文字原点。`tight` 时上下只到字的上伸、下伸部分
/// （链接的焦点环），否则是整行的高度（判断指针在不在链接上）
pub(crate) fn span_boxes(layout: &Layout, id: SpanId, tight: bool) -> Vec<Rect> {
    let mut boxes: Vec<Rect> = Vec::new();
    for line in layout.lines() {
        let metrics = line.metrics();
        let first = boxes.len();
        for item in line.items() {
            let PositionedLayoutItem::GlyphRun(run) = item else { continue };
            if run.style().brush != id {
                continue;
            }
            let (y0, y1) = if tight {
                let m = run.run().font_metrics();
                (run.baseline() - m.ascent, run.baseline() + m.descent)
            } else {
                (metrics.block_min_coord, metrics.block_max_coord)
            };
            let x = run.offset();
            // 同一行里接着的几段（中英文回退成不同的字体时会分开）合成一个
            match boxes[first..].last_mut() {
                Some(last) if (last.x + last.width - x).abs() < 0.5 => {
                    let bottom = (last.y + last.height).max(y1);
                    last.y = last.y.min(y0);
                    last.width = x + run.advance() - last.x;
                    last.height = bottom - last.y;
                }
                _ => boxes.push(Rect { x, y: y0, width: run.advance(), height: y1 - y0 }),
            }
        }
    }
    boxes
}

/// 行内代码那一段在每行上的范围：横向是字的边；纵向上下对称，中线在大写字母的中线（和旁边的字对齐）和字从顶到下伸部分的中线
/// （字在底里居中）的正中，下边到下伸部分的底外扩 `pad`。字体没写大写字母的高度时按字号的 0.7 算
fn code_span_boxes(layout: &Layout, id: SpanId, pad: f32, dy: f32) -> Vec<Rect> {
    let mut boxes: Vec<Rect> = Vec::new();
    for line in layout.lines() {
        let first = boxes.len();
        for item in line.items() {
            let PositionedLayoutItem::GlyphRun(run) = item else { continue };
            if run.style().brush != id {
                continue;
            }
            // 底包住提上去的字：大写字母的顶到下伸部分的底，上下各宽出 `pad`（和正文的中线对齐，见 `code_shift`）
            let (cap, descender) = code_extent(&run);
            let baseline = run.baseline() + dy;
            let (y0, y1) = (baseline - cap - pad, baseline + descender + pad);
            let x = run.offset();
            // 同一行里接着的几段（中英文回退成不同的字体时会分开）合成一个
            match boxes[first..].last_mut() {
                Some(last) if (last.x + last.width - x).abs() < 0.5 => {
                    let bottom = (last.y + last.height).max(y1);
                    last.y = last.y.min(y0);
                    last.width = x + run.advance() - last.x;
                    last.height = bottom - last.y;
                }
                _ => boxes.push(Rect { x, y: y0, width: run.advance(), height: y1 - y0 }),
            }
        }
    }
    boxes
}

impl TextBlock {
    // ---- 富文本 ----

    /// 换成富文本（挂载时）：全文是各段连起来
    pub fn set_rich(&mut self, rich: Rich) {
        let mut rich = Box::new(rich);
        self.content = rich.restart().into();
        self.rich = Some(rich);
        self.clear_selection();
        self.invalidate();
    }

    pub fn rich(&self) -> Option<&Rich> {
        self.rich.as_deref()
    }

    pub fn rich_mut(&mut self) -> Option<&mut Rich> {
        self.rich.as_deref_mut()
    }

    /// 改富文本的第 `i` 段，返回 (要重新排版, 要重画)。文字变了时选区清空
    pub fn update_span(&mut self, i: usize, f: impl FnOnce(&mut RichSpan)) -> (bool, bool) {
        let Some(rich) = self.rich.as_deref_mut() else { return (false, false) };
        let Some(span) = rich.spans.get_mut(i) else { return (false, false) };
        let (text, style, color) = (span.text.clone(), span.style.clone(), span.color);
        f(span);
        let (text_changed, style_changed) = (span.text != text, span.style != style);
        let repaint = span.color != color;
        if text_changed {
            self.content = rich.restart().into();
            self.clear_selection();
        }
        if text_changed || style_changed {
            self.invalidate();
        }
        (text_changed || style_changed, repaint)
    }

    /// 指针在哪个链接上（`point` 相对文字原点）
    pub fn link_at(&self, point: [f32; 2]) -> Option<usize> {
        let (rich, layout) = (self.rich.as_deref()?, self.shown()?);
        (0..rich.links()).find(|&k| {
            let id = rich.link_span(k).map_or(0, |s| s as SpanId + 1);
            span_boxes(layout, id, false).iter().any(|r| r.contains(point))
        })
    }

    /// 第 `k` 个链接在每一行上的矩形（相对文字原点）；`tight` 见 [`span_boxes`]
    pub fn link_boxes(&self, k: usize, tight: bool) -> Vec<Rect> {
        match (self.rich.as_deref().and_then(|r| r.link_span(k)), self.shown()) {
            (Some(span), Some(layout)) => span_boxes(layout, span as SpanId + 1, tight),
            _ => Vec::new(),
        }
    }

    /// 行内代码的最终底矩形：(矩形, 字号)，相对文字原点；[`crate::editor::code_quad`] 直接按这个矩形绘制，不再外扩
    pub fn code_boxes(&self) -> Vec<(Rect, f32)> {
        let (Some(rich), Some(layout)) = (self.rich.as_deref(), self.shown()) else { return Vec::new() };
        let limit = match &self.truncated {
            Some(t) => t.text.len().saturating_sub(ELLIPSIS.len()),
            None => self.content.len(),
        };
        let mut boxes = Vec::new();
        let is_code = |id: SpanId| (id as usize).checked_sub(1).and_then(|i| rich.spans.get(i)).is_some_and(|s| s.style.code);
        for (i, (span, range)) in rich.spans.iter().zip(&rich.ranges).enumerate() {
            if !span.style.code {
                continue;
            }
            let end = range.end.min(limit);
            let kept = &span.text[..end.saturating_sub(range.start).min(span.text.len())];
            let Some(last_char) = kept.chars().next_back() else { continue };
            let size = code_size(&self.style, span);
            let dy = code_shift(layout, i as SpanId + 1, &is_code);
            let mut parts = code_span_boxes(layout, i as SpanId + 1, size * CODE_INSET_Y, dy);
            // 字左右各露出 inset：前面让出的在前一个字里（或行首由断行右移 inset），往左多画；
            // 后面让出的在代码里，扣掉右侧空隙 `pad - inset` 与紧邻后段代码借加的 `next_pad`
            let (inset, pad) = code_pads(size);
            let own_gap = if last_char != '\n' { pad - inset } else { 0.0 };
            let next_pad = if last_char != '\n' && !PLACEHOLDER.starts_with(last_char) {
                code_trailing_next_pad(rich, &self.style, i, limit)
            } else {
                0.0
            };
            for part in &mut parts {
                let left = inset.min(part.x.max(0.0));
                part.x -= left;
                part.width += left;
            }
            if let Some(last) = parts.last_mut() {
                last.width = (last.width - own_gap - next_pad).max(0.0);
            }
            boxes.extend(parts.into_iter().filter(|r| r.width > 0.0 && r.height > 0.0).map(|r| (r, size)));
        }
        boxes
    }

    /// 绘制时每段的颜色（普通文字是空的）
    pub fn inks(&self, links: LinkColors) -> Vec<SpanInk> {
        let Some(rich) = self.rich.as_deref() else { return Vec::new() };
        let mut inks = rich.inks(links);
        if let Some(layout) = self.shown()
            && rich.spans.iter().any(|s| s.style.code)
        {
            let is_code = |id: SpanId| (id as usize).checked_sub(1).and_then(|i| rich.spans.get(i)).is_some_and(|s| s.style.code);
            for (i, (span, ink)) in rich.spans.iter().zip(&mut inks).enumerate() {
                if span.style.code {
                    ink.dy = code_shift(layout, i as SpanId + 1, &is_code);
                }
            }
        }
        inks
    }
}
