//! iOS 文字输入与外接键盘的纯换算逻辑（不依赖 UIKit，可在桌面上跑单元测试）。
//!
//! - UTF-8 字节与 UTF-16 码元换算：对齐多字节汉字、代理对（表情）、组合字符与越界夹紧；
//! - [`TextInputSnapshot`]：视图上缓存的当前段文字、选区与组字范围快照，先在本地乐观应用
//!   UIKit 编辑并产出交给核心的 [`Ime`] / 按键动作，核心推回最新快照时比对差异以决定是否通知 `inputDelegate`；
//! - [`IosKeyboardTraits`]：[`ImePurpose`] 到 iOS 软键盘类型、回车键样式、纠错/大写与内容类型的映射；
//! - [`IosKeyTranslator`]：外接键盘 `UIKey`（HID 键码、字符、修饰键）到核心 [`KeyInput`] 的换算，
//!   并在输入框活跃时把可打印字符分流给 UIKit 文字输入协议以防止重复插字。

use std::ops::Range;
use std::time::Duration;

use smallvec::SmallVec;
use smol_str::SmolStr;

use aureole_core::{Ime, ImePurpose, InputEvent, InputKind, Key, KeyInput, Modifiers, NamedKey, PhysicalKey, TextInputState};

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
    pub(crate) fn has_text(&self, purpose: ImePurpose) -> bool {
        purpose == ImePurpose::Password || self.base > 0 || !self.text.is_empty()
    }

    /// 供 `UITextInput::positionFromPosition:offset:` 使用：越界必须返回 `None`（UIKit 依赖 `nil` 识别文档边界）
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
}

// ---- ImePurpose -> UIKit UITextInputTraits 映射 ----

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum IosKeyboardType {
    Default,
    AsciiCapable,
    DecimalPad,
    EmailAddress,
    Url,
    PhonePad,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum IosReturnKey {
    Default,
    Go,
    Search,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum IosAutocorrection {
    Default,
    No,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum IosAutocapitalization {
    None,
    Sentences,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum IosContentType {
    Password,
    EmailAddress,
    Url,
    TelephoneNumber,
}

/// 对应 `UITextInputTraits` 的完整键盘配置（与平台解耦，便于单元测试）
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct IosKeyboardTraits {
    pub keyboard_type: IosKeyboardType,
    pub return_key: IosReturnKey,
    pub autocorrection: IosAutocorrection,
    pub autocapitalization: IosAutocapitalization,
    pub secure: bool,
    pub content_type: Option<IosContentType>,
}

impl IosKeyboardTraits {
    pub(crate) fn from_purpose(purpose: ImePurpose) -> Self {
        match purpose {
            ImePurpose::Password => Self {
                keyboard_type: IosKeyboardType::AsciiCapable,
                return_key: IosReturnKey::Default,
                autocorrection: IosAutocorrection::No,
                autocapitalization: IosAutocapitalization::None,
                secure: true,
                content_type: Some(IosContentType::Password),
            },
            ImePurpose::Number => Self {
                keyboard_type: IosKeyboardType::DecimalPad,
                return_key: IosReturnKey::Default,
                autocorrection: IosAutocorrection::No,
                autocapitalization: IosAutocapitalization::None,
                secure: false,
                content_type: None,
            },
            ImePurpose::Email => Self {
                keyboard_type: IosKeyboardType::EmailAddress,
                return_key: IosReturnKey::Default,
                autocorrection: IosAutocorrection::No,
                autocapitalization: IosAutocapitalization::None,
                secure: false,
                content_type: Some(IosContentType::EmailAddress),
            },
            ImePurpose::Url => Self {
                keyboard_type: IosKeyboardType::Url,
                return_key: IosReturnKey::Go,
                autocorrection: IosAutocorrection::No,
                autocapitalization: IosAutocapitalization::None,
                secure: false,
                content_type: Some(IosContentType::Url),
            },
            ImePurpose::Phone => Self {
                keyboard_type: IosKeyboardType::PhonePad,
                return_key: IosReturnKey::Default,
                autocorrection: IosAutocorrection::No,
                autocapitalization: IosAutocapitalization::None,
                secure: false,
                content_type: Some(IosContentType::TelephoneNumber),
            },
            ImePurpose::Search => Self {
                keyboard_type: IosKeyboardType::Default,
                return_key: IosReturnKey::Search,
                autocorrection: IosAutocorrection::Default,
                autocapitalization: IosAutocapitalization::None,
                secure: false,
                content_type: None,
            },
            ImePurpose::Terminal => Self {
                keyboard_type: IosKeyboardType::AsciiCapable,
                return_key: IosReturnKey::Default,
                autocorrection: IosAutocorrection::No,
                autocapitalization: IosAutocapitalization::None,
                secure: false,
                content_type: None,
            },
            _ => Self {
                keyboard_type: IosKeyboardType::Default,
                return_key: IosReturnKey::Default,
                autocorrection: IosAutocorrection::Default,
                autocapitalization: IosAutocapitalization::Sentences,
                secure: false,
                content_type: None,
            },
        }
    }
}

// ---- 外接键盘 UIKey -> 核心 KeyInput 换算 ----

/// 与 UIKit `UIKeyModifierFlags` 位布局一致的常量
pub(crate) const MOD_SHIFT: isize = 1 << 17;
pub(crate) const MOD_CONTROL: isize = 1 << 18;
pub(crate) const MOD_ALTERNATE: isize = 1 << 19;
pub(crate) const MOD_COMMAND: isize = 1 << 20;

/// 从 `UIKey` 抽出的纯数据（解耦 UIKit 对象以便桌面单元测试）
#[derive(Clone, Copy, Debug)]
pub(crate) struct RawIosKey<'a> {
    /// USB HID Usage Page 0x07 键码（`UIKeyboardHIDUsage`）
    pub key_code: isize,
    /// `UIKey::characters`
    pub characters: &'a str,
    /// `UIKey::charactersIgnoringModifiers`
    pub characters_ignoring_modifiers: &'a str,
    /// `UIKey::modifierFlags` 原始位掩码
    pub modifier_bits: isize,
}

/// 一次硬件按键的分流结果
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum KeyRoute {
    /// 交给核心处理（不再传给 `super`，防止重复触发输入法）
    Core(Vec<InputEvent>),
    /// 交给 UIKit 默认响应链（`super.pressesBegan/Ended/Cancelled:`），走文字输入协议
    System,
}

/// 把 `UIKeyModifierFlags` 原始位掩码换算成核心 [`Modifiers`]
pub(crate) fn modifiers_from_uikit_bits(bits: isize) -> Modifiers {
    let mut mods = Modifiers::empty();
    mods.set(Modifiers::SHIFT, (bits & MOD_SHIFT) != 0);
    mods.set(Modifiers::CONTROL, (bits & MOD_CONTROL) != 0);
    mods.set(Modifiers::ALT, (bits & MOD_ALTERNATE) != 0);
    mods.set(Modifiers::SUPER, (bits & MOD_COMMAND) != 0);
    mods
}

/// 外接键盘换算器：跟踪哪些键交给了核心以便 `KeyUp` 严格配对，并保持修饰键按下/松开状态一致
#[derive(Debug, Default)]
pub(crate) struct IosKeyTranslator {
    /// 已在 `pressesBegan` 中交给核心的 HID 键码，用于 `pressesEnded`/`pressesCancelled` 成对发送 `KeyUp`
    forwarded_to_core: SmallVec<[isize; 8]>,
    /// 按着的修饰键（区分左右 HID 键码）
    held_modifiers: SmallVec<[(isize, Modifiers); 4]>,
    modifiers: Modifiers,
}

impl IosKeyTranslator {
    /// 处理外接键盘按下（`pressesBegan:withEvent:`）
    pub(crate) fn began(&mut self, raw: RawIosKey<'_>, text_input_active: bool, composing: bool, time: Duration) -> KeyRoute {
        let base_mods = modifiers_from_uikit_bits(raw.modifier_bits);
        let mods = self.update_modifier(raw.key_code, base_mods, true);
        let is_modifier_key = modifier_for_hid(raw.key_code).is_some();

        if !self.should_forward_to_core(raw, mods, text_input_active, composing, is_modifier_key) {
            return KeyRoute::System;
        }

        let repeated = self.forwarded_to_core.contains(&raw.key_code);
        if !repeated {
            self.forwarded_to_core.push(raw.key_code);
        }
        let mut events = Vec::with_capacity(1 + usize::from(is_modifier_key));
        if is_modifier_key {
            events.push(InputEvent::new(time, InputKind::Modifiers(mods)));
        }
        let input = translate_raw_key(raw, mods, repeated, text_input_active);
        events.push(InputEvent::new(time, InputKind::KeyDown(input)));
        KeyRoute::Core(events)
    }

    /// 处理外接键盘松开或取消（`pressesEnded:withEvent:` / `pressesCancelled:withEvent:`）
    pub(crate) fn ended(&mut self, raw: RawIosKey<'_>, time: Duration) -> KeyRoute {
        let base_mods = modifiers_from_uikit_bits(raw.modifier_bits);
        let mods = self.update_modifier(raw.key_code, base_mods, false);
        let is_modifier_key = modifier_for_hid(raw.key_code).is_some();

        let Some(pos) = self.forwarded_to_core.iter().position(|&code| code == raw.key_code) else {
            return KeyRoute::System;
        };
        self.forwarded_to_core.remove(pos);

        let mut events = Vec::with_capacity(1 + usize::from(is_modifier_key));
        if is_modifier_key {
            events.push(InputEvent::new(time, InputKind::Modifiers(mods)));
        }
        let input = translate_raw_key(raw, mods, false, false);
        events.push(InputEvent::new(time, InputKind::KeyUp(input)));
        KeyRoute::Core(events)
    }

    /// 失焦或进入后台时清掉跟踪表
    pub(crate) fn reset(&mut self) {
        self.forwarded_to_core.clear();
        self.held_modifiers.clear();
        self.modifiers = Modifiers::empty();
    }

    fn update_modifier(&mut self, key_code: isize, reported: Modifiers, pressed: bool) -> Modifiers {
        self.modifiers = reported;
        if let Some(own) = modifier_for_hid(key_code) {
            self.held_modifiers.retain(|(code, _)| *code != key_code);
            if pressed {
                self.held_modifiers.push((key_code, own));
            }
            let still = self.held_modifiers.iter().any(|(_, m)| *m == own);
            self.modifiers.set(own, still);
        }
        self.modifiers
    }

    /// 决定按下时是交给核心还是交给 UIKit 文字输入系统
    fn should_forward_to_core(&self, raw: RawIosKey<'_>, mods: Modifiers, text_input_active: bool, composing: bool, is_modifier_key: bool) -> bool {
        if !text_input_active || is_modifier_key {
            return true;
        }
        // Command / Control 组合快捷键（⌘C/⌘V/⌘A/⌘Z/⌘← 等）直接交给核心，不让 UIKit 吞掉或重复插字
        if mods.has_super() || mods.has_control() {
            return true;
        }
        // 正在组字时，非快捷键一律交给 UIKit 输入法（拼音选词、方向键挑候选、回车确认、退格删拼音、Esc 取消）
        if composing {
            return false;
        }
        // 在输入框中且未组字：非字符功能键交给核心，空格与可打印字符走 UIKit `insertText:` / `setMarkedText:`
        matches!(
            hid_to_named_key(raw.key_code),
            Some(
                NamedKey::Enter
                    | NamedKey::Escape
                    | NamedKey::Backspace
                    | NamedKey::Delete
                    | NamedKey::Tab
                    | NamedKey::ArrowLeft
                    | NamedKey::ArrowRight
                    | NamedKey::ArrowUp
                    | NamedKey::ArrowDown
                    | NamedKey::Home
                    | NamedKey::End
                    | NamedKey::PageUp
                    | NamedKey::PageDown
                    | NamedKey::Insert
                    | NamedKey::CapsLock
                    | NamedKey::F1
                    | NamedKey::F2
                    | NamedKey::F3
                    | NamedKey::F4
                    | NamedKey::F5
                    | NamedKey::F6
                    | NamedKey::F7
                    | NamedKey::F8
                    | NamedKey::F9
                    | NamedKey::F10
                    | NamedKey::F11
                    | NamedKey::F12
                    | NamedKey::F13
                    | NamedKey::F14
                    | NamedKey::F15
                    | NamedKey::F16
                    | NamedKey::F17
                    | NamedKey::F18
                    | NamedKey::F19
                    | NamedKey::F20
                    | NamedKey::F21
                    | NamedKey::F22
                    | NamedKey::F23
                    | NamedKey::F24
            )
        )
    }
}

/// 把一条 `RawIosKey` 换算成核心 [`KeyInput`]（和桌面 `translate.rs` 保持同一套构造规则）
pub(crate) fn translate_raw_key(raw: RawIosKey<'_>, modifiers: Modifiers, repeated: bool, suppress_text: bool) -> KeyInput {
    let named = hid_to_named_key(raw.key_code);
    let key = match named {
        Some(n) => Key::Named(n),
        None => printable_str(raw.characters)
            .or_else(|| printable_str(raw.characters_ignoring_modifiers))
            .map_or(Key::Unidentified, |s| Key::Character(SmolStr::new(s))),
    };
    let base = match named {
        Some(n) => Some(Key::Named(n)),
        None => printable_str(raw.characters_ignoring_modifiers).map(|s| Key::Character(SmolStr::new(s))),
    };
    let mut input = KeyInput::new(key, modifiers).repeated(repeated);
    if let Some(base) = base {
        input = input.base(base);
    }
    if let Some(physical) = hid_to_physical_key(raw.key_code) {
        input = input.physical(PhysicalKey::new(physical));
    }
    // 组合键（Command/Control）或输入框模式下不附带可打印文本，避免与文字输入协议重复插字
    if !suppress_text && !modifiers.has_super() && !modifiers.has_control() {
        if named == Some(NamedKey::Space) {
            input = input.text(" ");
        } else if named.is_none()
            && let Some(chars) = printable_str(raw.characters)
        {
            input = input.text(chars);
        }
    }
    input
}

/// 过滤 UIKit 里的控制字符、私人使用区（`U+F700..=U+F8FF`）及 `UIKeyInput*` 哨兵名，只保留真正的可打印字符
fn printable_str(s: &str) -> Option<&str> {
    if s.is_empty() || s.starts_with("UIKeyInput") {
        return None;
    }
    if s.chars().any(|c| c.is_control() || ('\u{F700}'..='\u{F8FF}').contains(&c)) {
        return None;
    }
    Some(s)
}

fn modifier_for_hid(code: isize) -> Option<Modifiers> {
    match code {
        0xE0 | 0xE4 => Some(Modifiers::CONTROL),
        0xE1 | 0xE5 => Some(Modifiers::SHIFT),
        0xE2 | 0xE6 => Some(Modifiers::ALT),
        0xE3 | 0xE7 => Some(Modifiers::SUPER),
        _ => None,
    }
}

/// USB HID 键码（`UIKeyboardHIDUsage`）到核心 [`NamedKey`] 的映射
pub(crate) fn hid_to_named_key(code: isize) -> Option<NamedKey> {
    Some(match code {
        0x28 | 0x58 | 0x9E => NamedKey::Enter,
        0x29 => NamedKey::Escape,
        0x2A => NamedKey::Backspace,
        0x2B => NamedKey::Tab,
        0x2C => NamedKey::Space,
        0x39 => NamedKey::CapsLock,
        0x3A => NamedKey::F1,
        0x3B => NamedKey::F2,
        0x3C => NamedKey::F3,
        0x3D => NamedKey::F4,
        0x3E => NamedKey::F5,
        0x3F => NamedKey::F6,
        0x40 => NamedKey::F7,
        0x41 => NamedKey::F8,
        0x42 => NamedKey::F9,
        0x43 => NamedKey::F10,
        0x44 => NamedKey::F11,
        0x45 => NamedKey::F12,
        0x46 => NamedKey::PrintScreen,
        0x47 => NamedKey::ScrollLock,
        0x48 => NamedKey::Pause,
        0x49 => NamedKey::Insert,
        0x4A => NamedKey::Home,
        0x4B => NamedKey::PageUp,
        0x4C => NamedKey::Delete,
        0x4D => NamedKey::End,
        0x4E => NamedKey::PageDown,
        0x4F => NamedKey::ArrowRight,
        0x50 => NamedKey::ArrowLeft,
        0x51 => NamedKey::ArrowDown,
        0x52 => NamedKey::ArrowUp,
        0x53 => NamedKey::NumLock,
        0x65 => NamedKey::ContextMenu,
        0x68 => NamedKey::F13,
        0x69 => NamedKey::F14,
        0x6A => NamedKey::F15,
        0x6B => NamedKey::F16,
        0x6C => NamedKey::F17,
        0x6D => NamedKey::F18,
        0x6E => NamedKey::F19,
        0x6F => NamedKey::F20,
        0x70 => NamedKey::F21,
        0x71 => NamedKey::F22,
        0x72 => NamedKey::F23,
        0x73 => NamedKey::F24,
        0xE0 | 0xE4 => NamedKey::Control,
        0xE1 | 0xE5 => NamedKey::Shift,
        0xE2 | 0xE6 => NamedKey::Alt,
        0xE3 | 0xE7 => NamedKey::Super,
        _ => return None,
    })
}

/// USB HID 键码到物理键位名（与桌面 `translate.rs` 的命名一致）
pub(crate) fn hid_to_physical_key(code: isize) -> Option<&'static str> {
    Some(match code {
        0x04 => "KeyA",
        0x05 => "KeyB",
        0x06 => "KeyC",
        0x07 => "KeyD",
        0x08 => "KeyE",
        0x09 => "KeyF",
        0x0A => "KeyG",
        0x0B => "KeyH",
        0x0C => "KeyI",
        0x0D => "KeyJ",
        0x0E => "KeyK",
        0x0F => "KeyL",
        0x10 => "KeyM",
        0x11 => "KeyN",
        0x12 => "KeyO",
        0x13 => "KeyP",
        0x14 => "KeyQ",
        0x15 => "KeyR",
        0x16 => "KeyS",
        0x17 => "KeyT",
        0x18 => "KeyU",
        0x19 => "KeyV",
        0x1A => "KeyW",
        0x1B => "KeyX",
        0x1C => "KeyY",
        0x1D => "KeyZ",
        0x1E => "Digit1",
        0x1F => "Digit2",
        0x20 => "Digit3",
        0x21 => "Digit4",
        0x22 => "Digit5",
        0x23 => "Digit6",
        0x24 => "Digit7",
        0x25 => "Digit8",
        0x26 => "Digit9",
        0x27 => "Digit0",
        0x28 | 0x9E => "Enter",
        0x29 => "Escape",
        0x2A => "Backspace",
        0x2B => "Tab",
        0x2C => "Space",
        0x2D => "Minus",
        0x2E => "Equal",
        0x2F => "BracketLeft",
        0x30 => "BracketRight",
        0x31 => "Backslash",
        0x33 => "Semicolon",
        0x34 => "Quote",
        0x35 => "Backquote",
        0x36 => "Comma",
        0x37 => "Period",
        0x38 => "Slash",
        0x39 => "CapsLock",
        0x3A => "F1",
        0x3B => "F2",
        0x3C => "F3",
        0x3D => "F4",
        0x3E => "F5",
        0x3F => "F6",
        0x40 => "F7",
        0x41 => "F8",
        0x42 => "F9",
        0x43 => "F10",
        0x44 => "F11",
        0x45 => "F12",
        0x49 => "Insert",
        0x4A => "Home",
        0x4B => "PageUp",
        0x4C => "Delete",
        0x4D => "End",
        0x4E => "PageDown",
        0x4F => "ArrowRight",
        0x50 => "ArrowLeft",
        0x51 => "ArrowDown",
        0x52 => "ArrowUp",
        0x58 => "NumpadEnter",
        0xE0 => "ControlLeft",
        0xE1 => "ShiftLeft",
        0xE2 => "AltLeft",
        0xE3 => "SuperLeft",
        0xE4 => "ControlRight",
        0xE5 => "ShiftRight",
        0xE6 => "AltRight",
        0xE7 => "SuperRight",
        _ => return None,
    })
}
