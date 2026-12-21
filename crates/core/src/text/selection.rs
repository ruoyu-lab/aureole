//! 文本命中、选区移动和选区矩形。

use super::*;

impl TextBlock {
    // ---- 选择 ----

    /// 按下指针（`point` 相对文字原点）：单击放下起点（按住 Shift 时扩展已有的选区），双击选词，三击选整段
    pub fn press(&mut self, point: [f32; 2], clicks: u32, extend: bool) {
        if self.press_inline(point, clicks, extend) {
            return;
        }
        let Some(layout) = self.shown() else { return };
        let [x, y] = point;
        let selection = match clicks {
            1 => match self.selection {
                Some(selection) if extend => selection.shift_click_extension(layout, x, y),
                _ => Selection::from_point(layout, x, y),
            },
            2 => {
                let word = word_range(layout, self.shown_text(), x, y);
                let selection = span_selection(layout, word.start, word.end);
                self.word = Some(word);
                self.selection = Some(selection);
                self.selected_all = false;
                return;
            }
            _ => Selection::hard_line_from_point(layout, x, y),
        };
        self.selection = Some(selection);
        self.word = None;
        self.selected_all = false;
    }

    /// 按住拖动：扩展选区（双击、三击之后按词、按段扩展）
    pub fn drag(&mut self, point: [f32; 2]) {
        if self.drag_inline(point) {
            return;
        }
        let (Some(layout), Some(selection)) = (self.shown(), self.selection) else { return };
        let [x, y] = point;
        self.selection = Some(match &self.word {
            // 双击之后：最初选中的词一直选着，另一头按词对齐（中日文按词典分的词）
            Some(initial) => {
                let target = word_range(layout, self.shown_text(), x, y);
                let (anchor, focus) = if target.start < initial.start {
                    (initial.end, target.start)
                } else {
                    (initial.start, target.end.max(initial.end))
                };
                span_selection(layout, anchor, focus)
            }
            None => selection.extend_to_point(layout, x, y),
        });
        self.selected_all = false;
    }

    pub fn select_all(&mut self) {
        let Some(layout) = self.shown() else { return };
        let end = self.shown_text().len();
        self.selection = Some(span_selection(layout, 0, end));
        self.word = None;
        self.selected_all = true;
    }

    pub fn clear_selection(&mut self) {
        self.selection = None;
        self.selection_boxes = None;
        self.word = None;
        self.selected_all = false;
    }

    /// 有选中的文字（不只是一个插入点）
    pub fn has_selection(&self) -> bool {
        self.selection.is_some_and(|s| !s.is_collapsed())
    }

    /// 选中的文字；全选时是完整的原文（截断了也是），否则是选中的那一段（不含省略号）
    pub fn selected_text(&self) -> Option<String> {
        let selection = self.selection.filter(|s| !s.is_collapsed())?;
        if self.selected_all {
            return Some(self.copy_text(&self.content, 0..self.content.len()));
        }
        let shown = self.shown_text();
        let range = selection.text_range();
        shown.get(range.clone())?;
        let mut selected = self.copy_text(shown, range);
        if self.truncated.is_some() && selected.ends_with(ELLIPSIS) {
            selected.truncate(selected.len() - ELLIPSIS.len());
        }
        Some(selected)
    }

    // ---- 跨元素的选择（见 `tree/selection.rs`）：位置都是显示出来的文字里的字节偏移 ----

    /// 这一点（相对文字原点）离哪个字的边界最近，贴着哪一边。点在行内元素上时是离得近的那一头
    pub fn caret_at(&self, [x, y]: [f32; 2]) -> Option<Cursor> {
        let layout = self.shown()?;
        if let Some(offset) = self.inline_offset([x, y]) {
            return Some(Cursor::from_byte_index(layout, offset, Affinity::Downstream));
        }
        Some(Cursor::from_point(layout, x, y))
    }

    /// 这一点所在的词（中日文按词典）
    pub fn word_at(&self, [x, y]: [f32; 2]) -> Option<Range<usize>> {
        if let Some(range) = self.inline_range([x, y]) {
            return Some(range);
        }
        Some(word_range(self.shown()?, self.shown_text(), x, y))
    }

    /// 这一点所在的整段（到换行符为止，连同换行符）
    pub fn line_at(&self, [x, y]: [f32; 2]) -> Option<Range<usize>> {
        Some(Selection::hard_line_from_point(self.shown()?, x, y).text_range())
    }

    /// 显示出来的文字有多长（字节）
    pub fn shown_len(&self) -> usize {
        self.shown_text().len()
    }

    /// 选中从 `anchor` 到 `focus`；`whole` 是整段都在选区里（复制完整的原文，截断了也是）
    pub fn select_range(&mut self, anchor: usize, focus: usize, whole: bool, selection_root: u64) {
        let Some(layout) = self.shown() else { return };
        let len = self.shown_text().len();
        self.selection = Some(span_selection(layout, anchor.min(len), focus.min(len)));
        self.word = None;
        self.selected_all = whole;
        self.selection_root = Some(selection_root);
    }

    /// 显示出来的排版和文字（键盘移动选区时用）
    pub fn shown_parts(&self) -> Option<(&Layout, &str)> {
        Some((self.shown()?, self.shown_text()))
    }

    /// 显示出来有几行
    pub fn shown_line_count(&self) -> usize {
        self.shown().map_or(0, |layout| layout.len())
    }

    /// 选区一端的矩形（相对文字原点，宽 1）：上下移动的横坐标、算它在第几行、滚到看得见都用它
    pub fn caret_box(&self, at: Cursor) -> Option<Rect> {
        let layout = self.shown()?;
        let r = at.geometry(layout, 0.0);
        Some(Rect { x: crate::editor::motion::x_of(layout, at), y: r.y0 as f32, width: 1.0, height: (r.y1 - r.y0) as f32 })
    }

    /// 键盘到行首行尾
    pub fn line_edge(&self, at: Cursor, end: bool) -> Option<Cursor> {
        let layout = self.shown()?;
        Some(if end { crate::editor::motion::line_end(layout, at) } else { crate::editor::motion::line_start(layout, at) })
    }

    /// 第 `line` 行上横坐标 `x` 处的位置（上下移动的落点）
    pub fn caret_on_line(&self, line: usize, x: f32) -> Option<Cursor> {
        let layout = self.shown()?;
        let target = layout.get(line)?;
        let metrics = target.metrics();
        let y = (metrics.block_min_coord + metrics.block_max_coord) * 0.5;
        self.caret_at([x, y])
    }

    /// 选区的活动端（这段文字自己的选区，不在选择根里时用）
    pub fn selection_focus(&self) -> Option<Cursor> {
        Some(self.selection?.focus())
    }

    /// 活动端挪到 `focus`，起点不动
    pub fn set_selection_focus(&mut self, focus: Cursor) {
        let Some(selection) = self.selection else { return };
        self.selection = Some(Selection::new(selection.anchor(), focus));
        self.word = None;
        self.selected_all = false;
    }

    /// 选区的矩形（相对文字原点）。选区的两端没变、排版没变时不再问排版。
    /// 有行内元素的文字每次都算：要去掉元素占的那几列，元素的位置在排版之外
    pub fn selection_rects(&mut self) -> &[BoundingBox] {
        let Some(selection) = self.selection else { return &[] };
        let (anchor, focus) = (selection.anchor(), selection.focus());
        let reusable = self.with_inlines().is_none() && self.selection_boxes.as_ref().is_some_and(|b| b.anchor == anchor && b.focus == focus);
        if !reusable {
            let Some(layout) = self.shown() else { return &[] };
            let mut boxes = Vec::new();
            if self.with_inlines().is_some() {
                // 行内元素占的宽度在各段字之外，中间的行要用排版记的整行宽度
                selection.geometry_with(layout, |rect, _| boxes.push(rect));
                boxes = self.around_inlines(boxes);
            } else {
                crate::editor::motion::selection_boxes(layout, &selection, |rect| boxes.push(rect));
            }
            self.selection_boxes = Some(Box::new(SelectionBoxes { anchor, focus, boxes }));
        }
        self.selection_boxes.as_ref().map_or(&[], |b| &b.boxes)
    }
}

/// 从 `anchor` 到 `focus`（字节偏移）的选区
pub(crate) fn span_selection(layout: &Layout, anchor: usize, focus: usize) -> Selection {
    let affinity = |at: usize, other: usize| if at <= other { Affinity::Downstream } else { Affinity::Upstream };
    Selection::new(
        Cursor::from_byte_index(layout, anchor, affinity(anchor, focus)),
        Cursor::from_byte_index(layout, focus, affinity(focus, anchor)),
    )
}

/// 这一点所在的词（双击）：中日文按词典分词（见 [`crate::segmentation`]），其他文字交给排版器
pub(crate) fn word_range(layout: &Layout, text: &str, x: f32, y: f32) -> Range<usize> {
    if let Some((cluster, _)) = Cluster::from_point(layout, x, y)
        && let Some(word) = crate::segmentation::word_at(text, cluster.text_range().start)
    {
        return word;
    }
    Selection::word_from_point(layout, x, y).text_range()
}
