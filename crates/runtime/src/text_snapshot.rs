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

/// 把 `s` 中的 UTF-16 码元偏移换算成 UTF-8 字节偏移（落在代理对中间时向左回退到该字符起点，越界夹紧到末尾）
pub(crate) fn utf16_to_utf8_floor(s: &str, utf16_offset: usize) -> usize {
    let mut units = 0usize;
    for (byte_idx, ch) in s.char_indices() {
        let ch_u16 = ch.len_utf16();
        if units + ch_u16 > utf16_offset {
            return byte_idx;
        }
        units += ch_u16;
        if units == utf16_offset {
            return byte_idx + ch.len_utf8();
        }
    }
    s.len()
}

/// 把 `s` 中的 UTF-16 码元偏移换算成 UTF-8 字节偏移（落在代理对中间时向右扩到该字符终点，越界夹紧到末尾）
pub(crate) fn utf16_to_utf8_ceil(s: &str, utf16_offset: usize) -> usize {
    if utf16_offset == 0 {
        return 0;
    }
    let mut units = 0usize;
    for (byte_idx, ch) in s.char_indices() {
        if units >= utf16_offset {
            return byte_idx;
        }
        units += ch.len_utf16();
        if units >= utf16_offset {
            return byte_idx + ch.len_utf8();
        }
    }
    s.len()
}

/// 把 `s` 中的 UTF-16 码元范围换算成 UTF-8 字节范围（自动规整起止顺序；非空范围覆盖代理对时不截断）
pub(crate) fn utf16_range_to_utf8(s: &str, range: Range<usize>) -> Range<usize> {
    let lo = range.start.min(range.end);
    let hi = range.start.max(range.end);
    if lo == hi {
        let b = utf16_to_utf8_floor(s, lo);
        return b..b;
    }
    let a = utf16_to_utf8_floor(s, lo);
    let b = utf16_to_utf8_ceil(s, hi).max(a);
    a..b
}

/// 按 UTF-16 码元范围从 `s` 中安全切出子串
pub(crate) fn utf16_slice(s: &str, range: Range<usize>) -> &str {
    let bytes = utf16_range_to_utf8(s, range);
    &s[bytes]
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
    /// 选区在 `text` 里的 UTF-16 码元范围
    pub selection: Range<usize>,
    /// 组字中的预编辑文字在 `text` 里的 UTF-16 码元范围
    pub composing: Option<Range<usize>>,
    /// `text` 在客户端全文里的起始 UTF-8 字节偏移（单行或首段为 0）
    pub base: usize,
}

impl TextInputSnapshot {
    /// 由核心推来的 [`TextInputState`] 构造成本地 UTF-16 快照
    pub(crate) fn from_core(state: &TextInputState) -> Self {
        let sel_start = utf8_to_utf16(&state.text, state.selection.start);
        let sel_end = utf8_to_utf16(&state.text, state.selection.end).max(sel_start);
        let composing = state.composing.as_ref().and_then(|r| {
            let a = utf8_to_utf16(&state.text, r.start);
            let b = utf8_to_utf16(&state.text, r.end).max(a);
            (a < b).then_some(a..b)
        });
        Self { text: state.text.clone(), selection: sel_start..sel_end, composing, base: state.base }
    }

    /// 文档当前快照的 UTF-16 总长度
    pub(crate) fn utf16_len(&self) -> usize {
        utf16_len(&self.text)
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
    pub(crate) fn diff_core(&self, state: Option<&TextInputState>) -> (Self, SnapshotSync) {
        let next = state.map(Self::from_core).unwrap_or_default();
        let text_changed = next.text != self.text || next.composing != self.composing || next.base != self.base;
        let selection_changed = next.selection != self.selection;
        (next, SnapshotSync { text_changed, selection_changed })
    }

    /// `reset_ime` 时构造清掉当前组字区后的目标快照；未在组字时返回 `None`
    pub(crate) fn cleared_composing(&self) -> Option<Self> {
        let composing = self.composing.clone()?;
        let mut next = self.clone();
        let bytes = utf16_range_to_utf8(&next.text, composing.clone());
        let start_u16 = utf8_to_utf16(&next.text, bytes.start);
        next.text.replace_range(bytes, "");
        next.composing = None;
        next.selection = start_u16..start_u16;
        Some(next)
    }

    /// UIKit `setMarkedText:selectedRange:`：先更新本地快照，再返回交给核心的 `Ime::Preedit`
    pub(crate) fn apply_set_marked_text(&mut self, marked_text: &str, selected_in_marked: Option<Range<usize>>) -> Ime {
        let target_u16 = self.composing.clone().unwrap_or_else(|| self.selection.clone());
        let target_bytes = utf16_range_to_utf8(&self.text, target_u16);
        let start_u16 = utf8_to_utf16(&self.text, target_bytes.start);
        self.text.replace_range(target_bytes, marked_text);

        if marked_text.is_empty() {
            self.composing = None;
            self.selection = start_u16..start_u16;
            return Ime::Preedit(String::new(), None);
        }

        let marked_u16_len = utf16_len(marked_text);
        self.composing = Some(start_u16..(start_u16 + marked_u16_len));
        let (rel_u16_start, rel_u16_end, rel_bytes) = match selected_in_marked {
            Some(sel) => {
                let lo = sel.start.min(sel.end).min(marked_u16_len);
                let hi = sel.start.max(sel.end).min(marked_u16_len);
                let b = utf16_range_to_utf8(marked_text, lo..hi);
                (utf8_to_utf16(marked_text, b.start), utf8_to_utf16(marked_text, b.end), (b.start, b.end))
            }
            None => (marked_u16_len, marked_u16_len, (marked_text.len(), marked_text.len())),
        };
        self.selection = (start_u16 + rel_u16_start)..(start_u16 + rel_u16_end);
        Ime::Preedit(marked_text.to_owned(), Some(rel_bytes))
    }

    /// UIKit `unmarkText`：提交当前组字文字；未在组字时返回 `None`
    pub(crate) fn apply_unmark_text(&mut self) -> Option<Ime> {
        let composing = self.composing.take()?;
        let marked = utf16_slice(&self.text, composing.clone()).to_owned();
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
        let target_bytes = utf16_range_to_utf8(&self.text, target_u16);
        let start_u16 = utf8_to_utf16(&self.text, target_bytes.start);
        self.text.replace_range(target_bytes, text);
        let end_u16 = start_u16 + utf16_len(text);
        self.selection = end_u16..end_u16;
        TextEditAction::Ime(Ime::Commit(text.to_owned()))
    }

    /// UIKit `deleteBackward`：组字中删预编辑末字；非组字时乐观删本地选区或前一字，并发核心退格键保证与桌面一致
    pub(crate) fn apply_delete_backward(&mut self) -> TextEditAction {
        if let Some(composing) = self.composing.clone() {
            let bytes = utf16_range_to_utf8(&self.text, composing);
            let mut marked = self.text[bytes.clone()].to_owned();
            marked.pop();
            let start_u16 = utf8_to_utf16(&self.text, bytes.start);
            self.text.replace_range(bytes, &marked);
            if marked.is_empty() {
                self.composing = None;
                self.selection = start_u16..start_u16;
                return TextEditAction::Ime(Ime::Preedit(String::new(), None));
            }
            let len_u16 = utf16_len(&marked);
            self.composing = Some(start_u16..(start_u16 + len_u16));
            self.selection = (start_u16 + len_u16)..(start_u16 + len_u16);
            let len_bytes = marked.len();
            return TextEditAction::Ime(Ime::Preedit(marked, Some((len_bytes, len_bytes))));
        }

        // 乐观更新本地快照，若遇复杂字素簇/跨段合并/密码框，同一轮内核心推回精确快照并自动同步
        let sel_bytes = utf16_range_to_utf8(&self.text, self.selection.clone());
        if sel_bytes.start < sel_bytes.end {
            let start_u16 = utf8_to_utf16(&self.text, sel_bytes.start);
            self.text.replace_range(sel_bytes, "");
            self.selection = start_u16..start_u16;
        } else if sel_bytes.start > 0
            && let Some((prev_start, _)) = self.text[..sel_bytes.start].char_indices().next_back()
        {
            let prev_u16 = utf8_to_utf16(&self.text, prev_start);
            self.text.replace_range(prev_start..sel_bytes.start, "");
            self.selection = prev_u16..prev_u16;
        }
        TextEditAction::Backspace
    }

    /// UIKit `replaceRange:withText:`：先更新本地快照，再按客户端全文字节坐标发出 `Ime::ReplaceRange`
    pub(crate) fn apply_replace_range(&mut self, range_u16: Range<usize>, text: &str) -> Ime {
        let local_bytes = utf16_range_to_utf8(&self.text, range_u16);
        let full_range = self.base.saturating_add(local_bytes.start)..self.base.saturating_add(local_bytes.end);
        let start_u16 = utf8_to_utf16(&self.text, local_bytes.start);
        self.text.replace_range(local_bytes, text);
        self.composing = None;
        let end_u16 = start_u16 + utf16_len(text);
        self.selection = end_u16..end_u16;
        Ime::ReplaceRange { range: full_range, text: text.to_owned() }
    }

    /// UIKit `setSelectedTextRange:`：先更新本地选区，再按客户端全文字节坐标发出 `Ime::SetSelection`
    pub(crate) fn apply_set_selection(&mut self, range_u16: Range<usize>) -> Ime {
        let local_bytes = utf16_range_to_utf8(&self.text, range_u16);
        let a = utf8_to_utf16(&self.text, local_bytes.start);
        let b = utf8_to_utf16(&self.text, local_bytes.end);
        self.selection = a..b;
        Ime::SetSelection(self.base.saturating_add(local_bytes.start)..self.base.saturating_add(local_bytes.end))
    }

    /// Android `deleteSurroundingText`：删选区（组字区）前 `before`、后 `after` 个 UTF-16 码元，不删选区本身。
    /// 先更新快照，再按字节数发出 `Ime::DeleteSurrounding`；两边都不用删时返回 `None`
    #[cfg(target_os = "android")]
    pub(crate) fn apply_delete_surrounding(&mut self, before: usize, after: usize) -> Option<Ime> {
        let anchor = self.composing.clone().unwrap_or_else(|| self.selection.clone());
        let bytes = utf16_range_to_utf8(&self.text, anchor);
        let start = utf16_to_utf8_floor(&self.text, utf8_to_utf16(&self.text, bytes.start).saturating_sub(before));
        let end = utf16_to_utf8_ceil(&self.text, utf8_to_utf16(&self.text, bytes.end).saturating_add(after).min(self.utf16_len()));
        let (before_bytes, after_bytes) = (bytes.start - start, end - bytes.end);
        if before_bytes == 0 && after_bytes == 0 {
            return None;
        }
        self.text.replace_range(bytes.end..end, "");
        self.text.replace_range(start..bytes.start, "");
        let start_u16 = utf8_to_utf16(&self.text, start);
        let width = |r: &Range<usize>| r.end - r.start;
        self.selection = start_u16..start_u16 + width(&self.selection);
        if let Some(c) = &self.composing {
            self.composing = Some(start_u16..start_u16 + width(c));
        }
        Some(Ime::DeleteSurrounding { before: before_bytes, after: after_bytes })
    }

    /// Android `setComposingRegion`：把已有的一段文字标成组字区（拼写检查、回到一个词里改）。
    /// 核心没有"标出已有文字"的事件：先把这段换成空，再把它当预编辑文字放回去，插入点在末尾
    #[cfg(target_os = "android")]
    pub(crate) fn apply_set_composing_region(&mut self, range_u16: Range<usize>) -> Vec<Ime> {
        let bytes = utf16_range_to_utf8(&self.text, range_u16);
        if bytes.is_empty() {
            return self.apply_unmark_text().into_iter().collect();
        }
        let word = self.text[bytes.clone()].to_owned();
        let mut out = Vec::new();
        if let Some(commit) = self.apply_unmark_text() {
            out.push(commit);
        }
        let start_u16 = utf8_to_utf16(&self.text, bytes.start);
        out.push(self.apply_replace_range(start_u16..start_u16 + utf16_len(&word), ""));
        out.push(self.apply_set_marked_text(&word, None));
        out
    }
}
