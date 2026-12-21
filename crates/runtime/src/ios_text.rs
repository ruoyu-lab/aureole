//! iOS 软键盘外观与外接键盘的纯换算逻辑（不依赖 UIKit，可在桌面上跑单元测试）。文字快照在 [`crate::text_snapshot`]。
//!
//! - [`IosKeyboardTraits`]：[`ImePurpose`] 到 iOS 软键盘类型、回车键样式、纠错/大写与内容类型的映射；
//! - [`IosKeyTranslator`]：外接键盘 `UIKey`（HID 键码、字符、修饰键）到核心 [`KeyInput`] 的换算，
//!   并在输入框活跃时把可打印字符分流给 UIKit 文字输入协议以防止重复插字。

use std::time::Duration;

use aureole_inline::InlineVec;
use aureole_core::KeyText;

use aureole_core::{ImePurpose, InputEvent, InputKind, Key, KeyInput, Modifiers, NamedKey, PhysicalKey};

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
    forwarded_to_core: InlineVec<isize, 8>,
    /// 按着的修饰键（区分左右 HID 键码）
    held_modifiers: InlineVec<(isize, Modifiers), 4>,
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
            .map_or(Key::Unidentified, |s| Key::Character(KeyText::new(s))),
    };
    let base = match named {
        Some(n) => Some(Key::Named(n)),
        None => printable_str(raw.characters_ignoring_modifiers).map(|s| Key::Character(KeyText::new(s))),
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
