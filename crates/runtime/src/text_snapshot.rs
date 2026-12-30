//! 手机上的文字输入快照（iOS 和 Android 共用，不调系统，桌面上跑单元测试）。
//!
//! - UTF-8 字节与 UTF-16 码元换算：对齐多字节汉字、代理对（表情）、组合字符与越界夹紧（两个系统的输入法都按 UTF-16 算位置）；
//! - [`TextInputSnapshot`]：视图上缓存的当前段文字、选区与组字范围快照，先在本地乐观应用系统输入法的编辑
//!   （iOS 的文字输入协议、Android 的输入法连接）并产出交给核心的 [`Ime`] / 按键动作，
//!   核心推回最新快照时比对差异以决定要不要通知系统的输入法重新同步。

use std::ops::Range;

use aureole_core::{Ime, TextInputState};

// ---- UTF-8 字节 <-> UTF-16 码元换算 ----

/// 字符串的 UTF-16 码元长度
pub(crate) fn utf16_len(s: &str) -> usize {
    s.encode_utf16().count()
}

/// 把 `s` 中的 UTF-8 字节偏移换算成 UTF-16 码元偏移（越界夹紧，落在字符中间时向左对齐到字符起点）
pub(crate) fn utf8_to_utf16(s: &str, byte_offset: usize) -> usize {
    let mut b = byte_offset.min(s.len());
    while !s.is_char_boundary(b) {
        b -= 1;
    }
    s[..b].encode_utf16().count()
}

/// 同一片段的两种坐标。成员始终落在完整字符的边界上。
struct Span {
    bytes: Range<usize>,
    units: Range<usize>,
}

/// 从更近的端点查找。常见的末尾追加与更新短预编辑串无需扫描前面的文档。
fn boundary(text: &str, total: usize, at: usize, up: bool) -> (usize, usize) {
    if at >= total { return (text.len(), total); }
    if at == 0 { return (0, 0); }
    if at <= total / 2 {
        let mut pos = 0;
        for (byte, ch) in text.char_indices() {
            if pos == at { return (byte, pos); }
            let next = pos + ch.len_utf16();
            if next > at {
                return if up { (byte + ch.len_utf8(), next) } else { (byte, pos) };
            }
            pos = next;
        }
    } else {
        let mut pos = total;
        for (byte, ch) in text.char_indices().rev() {
            let prev = pos - ch.len_utf16();
            if prev <= at {
                return if up && prev < at { (byte + ch.len_utf8(), pos) } else { (byte, prev) };
            }
            pos = prev;
        }
    }
    unreachable!("快照长度与文本不一致")
}

fn resolve(text: &str, total: usize, range: Range<usize>) -> Span {
    let (lo, hi) = (range.start.min(range.end), range.start.max(range.end));
    let start = boundary(text, total, lo, false);
    let end = if lo == hi { start } else { boundary(text, total, hi, true) };
    Span { bytes: start.0..end.0, units: start.1..end.1 }
}

// ---- 本地文字快照与双向同步状态机 ----

/// UIKit 改动文字后需要交给核心执行的动作
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum TextEditAction {
    /// 走核心输入法事件通道
    Ime(Ime),
    /// 走和桌面一致的回车键（单行提交、多行按设置换行或提交）
    Enter,
    /// 走和桌面一致的退格键（有选区删选区、无选区按字素删除前一个字、跨行合并段落、密码框删除）
    Backspace,
}

/// 核心推回快照与本地快照的差异：用来决定是否通过 `UITextInputDelegate` 通知 UIKit 重新同步
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct SnapshotSync {
    pub text_changed: bool,
    pub selection_changed: bool,
}

impl SnapshotSync {
    pub(crate) fn any_changed(self) -> bool {
        self.text_changed || self.selection_changed
    }
}

/// 视图上缓存的当前段文字、选区与组字范围快照（偏移均采用 UTF-16 码元，与 UIKit `UITextInput` 对齐）
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct TextInputSnapshot {
    /// 当前段文字（含正在组字的预编辑文字）
    pub text: String,
    /// UTF-16 总长度，只通过 replace 修改正文与长度。
    units: usize,
    /// 选区在 `text` 里的 UTF-16 码元范围
    pub selection: Range<usize>,
    /// 组字中的预编辑文字在 `text` 里的 UTF-16 码元范围
    pub composing: Option<Range<usize>>,
    /// `text` 在客户端全文里的起始 UTF-8 字节偏移（单行或首段为 0）
    pub base: usize,
}

#[cfg(target_os = "android")]
pub(crate) enum DeleteUnit { Utf16, Scalar }

impl TextInputSnapshot {
    /// 由核心推来的 [`TextInputState`] 构造成本地 UTF-16 快照
    pub(crate) fn from_core(state: &TextInputState) -> Self {
        let sel_start = utf8_to_utf16(&state.text, state.selection.start);
        let sel_end = if state.selection.is_empty() { sel_start } else { utf8_to_utf16(&state.text, state.selection.end).max(sel_start) };
        let composing = state.composing.as_ref().and_then(|r| {
            let a = utf8_to_utf16(&state.text, r.start);
            let b = utf8_to_utf16(&state.text, r.end).max(a);
            (a < b).then_some(a..b)
        });
        Self { text: state.text.clone(), units: utf16_len(&state.text), selection: sel_start..sel_end, composing, base: state.base }
    }

    /// 文档当前快照的 UTF-16 总长度
    pub(crate) fn utf16_len(&self) -> usize {
        self.units
    }

    fn span(&self, range: Range<usize>) -> Span {
        resolve(&self.text, self.units, range)
    }

    pub(crate) fn slice(&self, range: Range<usize>) -> &str {
        &self.text[self.span(range).bytes]
    }

    /// 用新内容替换整个片段，返回新内容在快照中的 UTF-16 范围。
    fn replace(&mut self, target: Span, inserted: &str) -> Range<usize> {
        let len = utf16_len(inserted);
        self.text.replace_range(target.bytes, inserted);
        self.units = self.units - target.units.len() + len;
        target.units.start..target.units.start + len
    }

    /// 供 `UIKeyInput::hasText` 回答：密码框和前面还有段落的多行文档必须返回 `true`，否则退格键可能不会触发
    #[cfg(target_os = "ios")]
    pub(crate) fn has_text(&self, purpose: aureole_core::ImePurpose) -> bool {
        purpose == aureole_core::ImePurpose::Password || self.base > 0 || !self.text.is_empty()
    }

    /// 供 `UITextInput::positionFromPosition:offset:` 使用：越界必须返回 `None`（UIKit 依赖 `nil` 识别文档边界）
    #[cfg(target_os = "ios")]
    pub(crate) fn position_by_offset(&self, pos: usize, offset: isize) -> Option<usize> {
        let len = self.utf16_len();
        let start = pos.min(len);
        let next = start.checked_add_signed(offset)?;
        (next <= len).then_some(next)
    }

    /// 计算核心新快照与当前本地快照的差异（不修改自身，便于调用方在 `WillChange`/`DidChange` 之间写入）
    pub(crate) fn diff_core(&self, state: Option<&TextInputState>) -> Option<(Self, SnapshotSync)> {
        // 核心确认刚刚的本地编辑时，避免再次克隆整段并把选区反向转换两遍。
        if let Some(state) = state
            && self.base == state.base && self.text == state.text
            && self.span(self.selection.clone()).bytes == state.selection
            && self.composing.clone().map(|c| self.span(c).bytes) == state.composing
        {
            return None;
        }
        let next = state.map(Self::from_core).unwrap_or_default();
        let changed = SnapshotSync {
            text_changed: next.text != self.text || next.composing != self.composing || next.base != self.base,
            selection_changed: next.selection != self.selection,
        };
        changed.any_changed().then_some((next, changed))
    }

    /// `reset_ime` 时构造清掉当前组字区后的目标快照；未在组字时返回 `None`
    pub(crate) fn cleared_composing(&self) -> Option<Self> {
        let composing = self.composing.clone()?;
        let mut next = self.clone();
        next.selection = next.replace(next.span(composing), "");
        next.composing = None;
        Some(next)
    }

    /// UIKit `setMarkedText:selectedRange:`：先更新本地快照，再返回交给核心的 `Ime::Preedit`
    pub(crate) fn apply_set_marked_text(&mut self, marked_text: &str, selected_in_marked: Option<Range<usize>>) -> Ime {
        let target_u16 = self.composing.clone().unwrap_or_else(|| self.selection.clone());
        let marked = self.replace(self.span(target_u16), marked_text);
        let start_u16 = marked.start;

        if marked_text.is_empty() {
            self.composing = None;
            self.selection = start_u16..start_u16;
            return Ime::Preedit(String::new(), None);
        }

        let marked_u16_len = marked.len();
        self.composing = Some(marked);
        let (rel_u16_start, rel_u16_end, rel_bytes) = match selected_in_marked {
            Some(sel) => {
                let lo = sel.start.min(sel.end).min(marked_u16_len);
                let hi = sel.start.max(sel.end).min(marked_u16_len);
                let span = resolve(marked_text, marked_u16_len, lo..hi);
                (span.units.start, span.units.end, (span.bytes.start, span.bytes.end))
            }
            None => (marked_u16_len, marked_u16_len, (marked_text.len(), marked_text.len())),
        };
        self.selection = (start_u16 + rel_u16_start)..(start_u16 + rel_u16_end);
        Ime::Preedit(marked_text.to_owned(), Some(rel_bytes))
    }

    /// UIKit `unmarkText`：提交当前组字文字；未在组字时返回 `None`
    pub(crate) fn apply_unmark_text(&mut self) -> Option<Ime> {
        let composing = self.composing.take()?;
        let marked = self.slice(composing.clone()).to_owned();
        let end = composing.end.min(self.utf16_len());
        self.selection = end..end;
        Some(Ime::Commit(marked))
    }

    /// UIKit `insertText:`：单个换行符且不在组字时走回车键以保持单行提交、多行换行；其余先更新快照再发 `Ime::Commit`
    pub(crate) fn apply_insert_text(&mut self, text: &str) -> TextEditAction {
        if text == "\n" && self.composing.is_none() {
            return TextEditAction::Enter;
        }
        let target_u16 = self.composing.take().unwrap_or_else(|| self.selection.clone());
        let end_u16 = self.replace(self.span(target_u16), text).end;
        self.selection = end_u16..end_u16;
        TextEditAction::Ime(Ime::Commit(text.to_owned()))
    }

    /// UIKit `deleteBackward`：组字中删预编辑末字；非组字时乐观删本地选区或前一字，并发核心退格键保证与桌面一致
    pub(crate) fn apply_delete_backward(&mut self) -> TextEditAction {
        if let Some(composing) = self.composing.clone() {
            let span = self.span(composing);
            let marked = &self.text[span.bytes.clone()];
            let keep = aureole_core::host::last_grapheme_start(marked);
            let text = marked[..keep].to_owned();
            let start = span.units.end - utf16_len(&marked[keep..]);
            self.selection = self.replace(Span {
                bytes: span.bytes.start + keep..span.bytes.end, units: start..span.units.end,
            }, "");
            self.composing = (span.units.start < start).then_some(span.units.start..start);
            let cursor = (!text.is_empty()).then_some((keep, keep));
            return TextEditAction::Ime(Ime::Preedit(text, cursor));
        }

        let mut target = self.span(self.selection.clone());
        if target.bytes.is_empty() && target.bytes.start > 0 {
            let before = &self.text[..target.bytes.start];
            let start = aureole_core::host::last_grapheme_start(before);
            target.units.start -= utf16_len(&before[start..]);
            target.bytes.start = start;
        }
        self.selection = self.replace(target, "");
        TextEditAction::Backspace
    }

    /// UIKit `replaceRange:withText:`：先更新本地快照，再按客户端全文字节坐标发出 `Ime::ReplaceRange`
    pub(crate) fn apply_replace_range(&mut self, range_u16: Range<usize>, text: &str) -> Ime {
        let target = self.span(range_u16);
        let full_range = self.base.saturating_add(target.bytes.start)..self.base.saturating_add(target.bytes.end);
        let end_u16 = self.replace(target, text).end;
        self.composing = None;
        self.selection = end_u16..end_u16;
        Ime::ReplaceRange { range: full_range, text: text.to_owned() }
    }

    /// UIKit `setSelectedTextRange:`：先更新本地选区，再按客户端全文字节坐标发出 `Ime::SetSelection`
    pub(crate) fn apply_set_selection(&mut self, range_u16: Range<usize>) -> Ime {
        let Span { bytes: local_bytes, units } = self.span(range_u16);
        self.selection = units;
        Ime::SetSelection(self.base.saturating_add(local_bytes.start)..self.base.saturating_add(local_bytes.end))
    }

    /// Android `deleteSurroundingText`：按 UTF-16 码元或 Unicode 标量删除选区（组字区）两边的文字，不删选区本身。
    /// 先更新快照，再按字节数发出 `Ime::DeleteSurrounding`；两边都不用删时返回 `None`
    #[cfg(target_os = "android")]
    pub(crate) fn apply_delete_surrounding(&mut self, before: usize, after: usize, unit: DeleteUnit) -> Option<Ime> {
        let anchor = self.composing.clone().unwrap_or_else(|| self.selection.clone());
        let anchor = self.span(anchor);
        // 在同一快照内定位再删除。按标量计数不能用选区内的文字换算组字区外的长度。
        let (before, after) = match unit {
            DeleteUnit::Utf16 => (before, after),
            DeleteUnit::Scalar => (
                self.text[..anchor.bytes.start].chars().rev().take(before).map(char::len_utf16).sum(),
                self.text[anchor.bytes.end..].chars().take(after).map(char::len_utf16).sum(),
            ),
        };
        let left = self.span(anchor.units.start.saturating_sub(before)..anchor.units.start);
        let right = self.span(anchor.units.end..anchor.units.end.saturating_add(after));
        let (before_bytes, after_bytes) = (left.bytes.len(), right.bytes.len());
        if before_bytes == 0 && after_bytes == 0 { return None; }
        // 两边都在原文上定位，先删右边。选区可能在组字区内部，应保留相对位置。
        let shift = left.units.len();
        self.replace(right, "");
        self.replace(left, "");
        let adjust = |r: &Range<usize>| r.start.saturating_sub(shift)..r.end.saturating_sub(shift);
        self.composing = self.composing.as_ref().map(adjust);
        self.selection = adjust(&self.selection);
        Some(Ime::DeleteSurrounding { before: before_bytes, after: after_bytes })
    }

    /// Android `setComposingRegion`：把已有的一段文字标成组字区（拼写检查、回到一个词里改）。
    /// 核心没有"标出已有文字"的事件：先把这段换成空，再把它当预编辑文字放回去，插入点在末尾
    #[cfg(target_os = "android")]
    pub(crate) fn apply_set_composing_region(&mut self, range_u16: Range<usize>) -> Vec<Ime> {
        let Span { bytes, units } = self.span(range_u16);
        if bytes.is_empty() {
            return self.apply_unmark_text().into_iter().collect();
        }
        let word = self.text[bytes.clone()].to_owned();
        let mut out = Vec::new();
        if let Some(commit) = self.apply_unmark_text() {
            out.push(commit);
        }
        out.push(self.apply_replace_range(units, ""));
        out.push(self.apply_set_marked_text(&word, None));
        out
    }
}
