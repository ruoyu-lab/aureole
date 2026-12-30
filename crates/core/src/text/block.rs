//! 文字绕排、测量、截断和布局。

use super::*;

/// 这一行（从 `y0` 到 `y1`）旁边让出的左右宽度
fn band(around: &[Around], y0: f32, y1: f32) -> (f32, f32) {
    around
        .iter()
        .filter(|a| a.top < y1 && a.bottom > y0)
        .fold((0.0, 0.0), |(left, right), a| (left.max(a.left), right.max(a.right)))
}

/// 断行时宽度多给这么多：布局按量出来的宽度回传时会带一点浮点误差（旁边的元素宽度在动时，正好整数宽的两个汉字
/// 拿到 27.999998），差这么一点不能多断一行。肉眼看不出超出的这一点
const BREAK_SLACK: f32 = 0.02;

/// 按 `alignment` 断行、对齐。有绕排的地方时一行一行地断（逐行断行可以给每行不同的起点和宽度）：和旁边的元素在同一高度的行
/// 从元素旁边开始、变短；剩下的宽度放不下两个字时这一行挪到元素下面。行高事先不知道，先按 `line` 估，
/// 断完发现实际行高碰到了另一组元素就退回去按实际行高重断一次（混排字号时）。
/// 富文本里有行内代码时，以代码开头的行右移左留白 `inset`，让段落开头、换行后与折行行首的底框都能对称且不负偏移出内容左边界
fn break_lines(
    layout: &mut Layout,
    width: Option<f32>,
    alignment: Alignment,
    around: &[Around],
    line: f32,
    style: &TextStyle,
    rich: Option<&Rich>,
) {
    break_lines_once(layout, width, alignment, around, line, style.size, &[]);
    let Some(rich) = rich.filter(|r| r.spans.iter().any(|s| s.style.code)) else {
        return;
    };
    let mut indents: Vec<f32> = Vec::new();
    for _ in 0..4 {
        let next = code_line_indents(layout, rich, style);
        if next.iter().all(|&v| v == 0.0) || next == indents {
            break;
        }
        indents = next;
        break_lines_once(layout, width, alignment, around, line, style.size, &indents);
    }
}

/// 找出以行内代码开头且靠行左边界不够左边留白 `inset` 的行，返回每行需要额外右移的宽度
fn code_line_indents(layout: &Layout, rich: &Rich, style: &TextStyle) -> Vec<f32> {
    layout
        .lines()
        .map(|line| {
            let Some(PositionedLayoutItem::GlyphRun(run)) = line.items().next() else { return 0.0 };
            let Some(idx) = (run.style().brush as usize).checked_sub(1) else { return 0.0 };
            let Some(span) = rich.spans.get(idx) else { return 0.0 };
            if !span.style.code {
                return 0.0;
            }
            let (inset, _) = code_pads(code_size(style, span));
            if run.offset() - line.metrics().inline_min_coord + 0.01 < inset { inset } else { 0.0 }
        })
        .collect()
}

fn break_lines_once(
    layout: &mut Layout,
    width: Option<f32>,
    alignment: Alignment,
    around: &[Around],
    line: f32,
    size: f32,
    indents: &[f32],
) {
    layout.set_alignment(alignment);
    let width = width.map(|w| w + BREAK_SLACK);
    if around.is_empty() && indents.is_empty() {
        layout.break_all_lines(width);
        return;
    }
    let total = width.unwrap_or(f32::MAX);
    let narrow = (size * 2.0).min(total * 0.5);
    layout.wrap_with(total, |y, actual, index| {
        let guess = actual.unwrap_or(line);
        let (left, right) = band(around, y, y + guess);
        let indent = indents.get(index).copied().unwrap_or(0.0);
        let room = (total - left - indent - right).max(0.0);
        if room < narrow && (left > 0.0 || right > 0.0) {
            let below = around.iter().filter(|a| a.top < y + guess && a.bottom > y).map(|a| a.bottom).fold(f32::MAX, f32::min);
            return Err(below);
        }
        Ok((left + indent, room))
    });
}

impl TextBlock {
    /// 按宽度断行；行数超过 `max_lines` 时截断
    pub(super) fn break_at(&mut self, text: &mut TextSystem, max_width: Option<f32>) -> Option<Measured> {
        if self.broken_at == Some(max_width) {
            return None;
        }
        let plain_width = max_width.map(|w| w + BREAK_SLACK).filter(|&width| {
            self.broken_at.is_some()
                && self.rich.is_none()
                && self.around.is_empty()
                && self.truncated.is_none()
                && self.max_lines == 0
                && self.style.letter_spacing >= 0.
                && self
                    .layout
                    .as_ref()
                    .is_some_and(|layout| layout.can_resize_plain_line(width))
        });
        // 短标签跨帧共享已断行的结果。指纹只负责准入，不能代替实际比较。
        let mut shared = None;
        let mut admit = false;
        if self.rich.is_none()
            && self.around.is_empty()
            && self.clear == 0.0
            && self.max_lines == 0
            && !self.content.is_empty()
            && self.content.len() <= 96
            && !matches!(self.layout, Some(BlockLayout::Local(_)))
        {
            if let Some((layout, measured, previous)) =
                text.labels.find(&self.content, &self.style, max_width)
            {
                self.layout = Some(BlockLayout::Shared(layout));
                shared = Some(measured);
                text.label_hits += 1;
                text.cross_frame_hits += usize::from(previous);
            } else {
                // 上次已有共享者时直接接纳新的宽度。不同宽度只借用整形结果，仍独立断行。
                admit = text.labels.admit(&self.content, self.layout.is_some());
                if self.layout.is_none()
                    && let Some(shape) = text.labels.shaped(&self.content, &self.style)
                {
                    self.layout = Some(BlockLayout::Local(shape.clone()));
                }
            }
        }
        if shared.is_none() {
            let (line, style) = (self.line_guess(), self.style);
            let rich = self.rich.as_deref();
            let layout = self.layout.get_or_insert_with(|| {
                BlockLayout::Local(build_block(text, &self.content, &style, rich))
            });
            if let Some(width) = plain_width {
                layout.resize_plain_line(width);
            } else {
                break_lines(
                    layout,
                    max_width,
                    style.align,
                    &self.around,
                    line,
                    &style,
                    rich,
                );
            }
        }
        self.broken_at = Some(max_width);
        // 仅行尾空白变化时，原点、变换和图集版本仍由绘制缓存校验。
        if plain_width.is_none() {
            self.glyphs.clear();
        }
        self.selection_boxes = None;
        self.forget_inline_places();
        let truncated = self.truncate(text, max_width);
        if truncated.is_some() || self.truncated.is_some() {
            self.selection = None;
        }
        self.truncated = truncated;
        if admit {
            let layout = match self.layout.take().expect("已断行") {
                BlockLayout::Local(l) => Rc::new(l),
                BlockLayout::Shared(l) => l,
            };
            self.layout = Some(BlockLayout::Shared(layout.clone()));
            let measured = self.metrics(max_width);
            text.labels.insert(Label {
                last: text.labels.frame,
                content: self.content.clone(),
                style: self.style,
                layout,
                measured,
            });
            return Some(measured);
        }
        shared
    }

    /// 显示出来的排版：截断过的或者完整的
    pub(super) fn shown(&self) -> Option<&Layout> {
        match &self.truncated {
            Some(t) => Some(&t.layout),
            None => self.layout.as_deref(),
        }
    }

    /// 显示出来的文字
    pub(super) fn shown_text(&self) -> &str {
        match &self.truncated {
            Some(t) => &t.text,
            None => &self.content,
        }
    }

    /// 截断：第 `max_lines` 行按字（簇）累加宽度，放不下"这些字 + 省略号"时停下，
    /// 然后把截下来的文字加上省略号重新排一次（前面各行的断行不变）。中文按字截断，英文也按字母截断
    fn truncate(&self, text: &mut TextSystem, width: Option<f32>) -> Option<Box<Truncated>> {
        let lines = self.max_lines;
        let full = self.layout.as_ref()?;
        // 文件名、网址等没有断点的长词即使越过右边界，断行结果仍可能只有一行。
        let overwide = lines == 1 && width.is_some_and(|w| full.width() > w + BREAK_SLACK);
        if lines == 0 || (full.len() <= lines && !overwide) {
            return None;
        }
        let last = full.get(lines - 1)?;
        let range = last.text_range();
        let mut ellipsis = text.build(ELLIPSIS, &self.style);
        ellipsis.break_all_lines(None);
        // 绕排时这一行可能比整段窄
        let m = last.metrics();
        let room = if self.around.is_empty() { width } else { width.map(|_| m.inline_max_coord - m.inline_min_coord) };
        let limit = room.map_or(f32::MAX, |w| w - ellipsis.full_width());
        let (mut end, mut advance) = (range.start, 0.0);
        let mut cluster = Cluster::from_byte_index(full, range.start);
        while let Some(c) = cluster {
            // 这一行原本在词尾断开，后面那个词也接着放，放到哪个字母算哪个
            if c.is_hard_line_break() {
                break;
            }
            // 行内元素是它的占位字符那一簇，宽度就是元素的宽度
            advance += c.advance();
            if advance > limit {
                break;
            }
            end = c.text_range().end;
            cluster = c.next_logical();
        }
        let mut kept = self.content[..end].trim_end().to_owned();
        loop {
            // 极窄的单行区域连省略号都放不下时，不把标记画到相邻控件里。
            let shown = if lines == 1 && limit < 0. { String::new() } else { format!("{kept}{ELLIPSIS}") };
            // 富文本：截下来的部分保留各段的样式，省略号用整段的样式
            let mut layout = match self.rich.as_deref() {
                Some(rich) => {
                    let mut builder = text.builder(self.style, false);
                    push_spans(&mut builder, &self.style, rich, kept.len());
                    rich.push_inline_boxes(&mut builder, kept.len());
                    builder.build(&shown)
                }
                None => text.build(&shown, &self.style),
            };
            break_lines(&mut layout, width, self.style.align, &self.around, self.line_guess(), &self.style, self.rich.as_deref());
            // 极少数情况下省略号被挤到下一行：再去掉一个字
            if layout.len() <= lines || kept.is_empty() {
                return Some(Box::new(Truncated { text: shown, layout }));
            }
            kept.pop();
            kept.truncate(kept.trim_end().len());
        }
    }

    /// 给定最大宽度时的尺寸（`None` 表示不限宽，不断行）。最近量过的宽度直接用量过的结果，不重新断行
    pub fn measure(&mut self, text: &mut TextSystem, max_width: Option<f32>) -> [f32; 2] {
        if let Some(m) = self
            .measured
            .iter()
            .flatten()
            .find(|m| m.width == max_width)
        {
            self.measured_baselines = Some(m.baselines);
            return m.size;
        }
        // 普通单行标签在更宽的约束下尺寸和基线不变。只复用测量值，不改 broken_at，
        // 绘制和选区仍由 layout_at 按最终宽度处理对齐、方向和行坐标。
        let fits = self.broken_at.is_some()
            && self.rich.is_none()
            && self.around.is_empty()
            && self.truncated.is_none()
            && self.style.letter_spacing >= 0.0
            && self.style.align != TextAlign::Justify
            && self.layout.as_ref().is_some_and(|layout| {
                layout.len() == 1
                    && max_width.is_none_or(|width| width >= layout.full_width().ceil())
            });
        let shared = if fits {
            None
        } else {
            self.break_at(text, max_width)
        };
        let measured = shared.unwrap_or_else(|| self.metrics(max_width));
        self.measured[self.measured_next as usize] = Some(measured);
        self.measured_next = (self.measured_next + 1) % 3;
        self.measured_baselines = Some(measured.baselines);
        measured.size
    }

    // 网格把本次测得的宽度作为再次放置的下界。悬挂空格、换行和混排
    // 可能需要比测量结果更宽的空间，不能只凭旧的溢出矩形判断。
    pub(crate) fn fits_grid_line(&self, measured_width: f32) -> bool {
        self.rich.is_none()
            && self.around.is_empty()
            && self.max_lines == 0
            && self.style.letter_spacing >= 0.
            && self.truncated.is_none()
            && self
                .layout
                .as_ref()
                .is_some_and(|l| l.can_resize_plain_line(measured_width))
    }

    fn metrics(&self, max_width: Option<f32>) -> Measured {
        let empty = self.content.is_empty();
        let layout = self.shown().expect("刚断过行");
        // 空文字不占宽度，但保留一行的高度；向上取整，避免布局把同样的宽度传回来时
        // 因为浮点误差多断一行
        let width = if empty { 0.0 } else { layout.width().ceil() };
        let height = layout.height();
        let size = [width, height.max(self.clear).ceil()];
        let baselines = self.shown_baselines();
        Measured {
            width: max_width,
            size,
            baselines,
        }
    }

    /// 第一行和最后一行的基线，相对文字顶部；最近一次测量的结果
    pub fn baselines(&self) -> Option<(f32, f32)> {
        self.measured_baselines.unwrap_or_else(|| self.shown_baselines())
    }

    /// 显示出来的排版的第一行和最后一行的基线
    fn shown_baselines(&self) -> Option<(f32, f32)> {
        let layout = self.shown()?;
        let first = layout.lines().next()?.metrics().baseline;
        let last = layout.lines().last()?.metrics().baseline;
        Some((first, last))
    }

    /// 按最终宽度断行、对齐，用于绘制和选择
    pub fn layout_at(&mut self, text: &mut TextSystem, width: f32) -> &Layout {
        self.break_at(text, Some(width));
        self.shown().expect("刚断过行")
    }

    /// 按最终宽度排好，生成字形图元（排版和生成的条件都没变时拷贝上次的）
    pub fn paint_glyphs(&mut self, text: &mut TextSystem, width: f32, origin: [f32; 2], world: &Affine, ink: Ink, spans: &[SpanInk], quads: &mut Vec<Quad>) {
        self.layout_at(text, width);
        let layout = match &self.truncated {
            Some(t) => &t.layout,
            None => self.layout.as_ref().expect("刚断过行"),
        };
        text.push_glyphs_cached(self.glyphs.local(), layout, 0..usize::MAX, origin, world, ink, spans, 0.0, [0, 0], quads);
    }
}
