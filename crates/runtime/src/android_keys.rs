//! Android 的按键码、修饰键和输入用途的换算（纯换算，不调系统）。

use aureole_core::KeyText;

use aureole_core::{ImePurpose, Key, KeyInput, Modifiers, NamedKey};

/// `KeyEvent.getMetaState()` 的几位
const META_SHIFT_ON: i32 = 0x1;
const META_ALT_ON: i32 = 0x2;
const META_CTRL_ON: i32 = 0x1000;
const META_META_ON: i32 = 0x10000;

/// `KeyEvent.KEYCODE_*` 到核心的键名；可打印的字符不在这里（按 `getUnicodeChar` 给的字）
pub(crate) fn named_key(code: i32) -> Option<NamedKey> {
    Some(match code {
        19 => NamedKey::ArrowUp,
        20 => NamedKey::ArrowDown,
        21 => NamedKey::ArrowLeft,
        22 => NamedKey::ArrowRight,
        61 => NamedKey::Tab,
        62 => NamedKey::Space,
        66 | 160 => NamedKey::Enter,
        67 => NamedKey::Backspace,
        92 => NamedKey::PageUp,
        93 => NamedKey::PageDown,
        111 => NamedKey::Escape,
        112 => NamedKey::Delete,
        115 => NamedKey::CapsLock,
        122 => NamedKey::Home,
        123 => NamedKey::End,
        124 => NamedKey::Insert,
        131 => NamedKey::F1,
        132 => NamedKey::F2,
        133 => NamedKey::F3,
        134 => NamedKey::F4,
        135 => NamedKey::F5,
        136 => NamedKey::F6,
        137 => NamedKey::F7,
        138 => NamedKey::F8,
        139 => NamedKey::F9,
        140 => NamedKey::F10,
        141 => NamedKey::F11,
        142 => NamedKey::F12,
        _ => return None,
    })
}

pub(crate) fn modifiers(meta: i32) -> Modifiers {
    let mut out = Modifiers::empty();
    if meta & META_SHIFT_ON != 0 {
        out |= Modifiers::SHIFT;
    }
    if meta & META_ALT_ON != 0 {
        out |= Modifiers::ALT;
    }
    if meta & META_CTRL_ON != 0 {
        out |= Modifiers::CONTROL;
    }
    if meta & META_META_ON != 0 {
        out |= Modifiers::SUPER;
    }
    out
}

/// 一次按键（外接键盘、模拟器的键盘）换成核心的按键。`unicode` 是 `KeyEvent.getUnicodeChar(metaState)`，
/// 0 表示不出字。`suppress_text`：输入框正在用输入法时可打印的字由输入法连接交来，这里不再带文字，免得插两次
pub(crate) fn key_input(code: i32, unicode: u32, meta: i32, repeat: bool, suppress_text: bool) -> Option<KeyInput> {
    let modifiers = modifiers(meta);
    let named = named_key(code);
    let printable = char::from_u32(unicode).filter(|c| !c.is_control());
    let key = match (named, printable) {
        (Some(n), _) => Key::Named(n),
        (None, Some(c)) => Key::Character(KeyText::new(c.encode_utf8(&mut [0; 4]))),
        (None, None) => return None,
    };
    let mut input = KeyInput::new(key, modifiers).repeated(repeat);
    if !suppress_text && !modifiers.has_control() && !modifiers.has_super() {
        if named == Some(NamedKey::Space) {
            input = input.text(" ");
        } else if named.is_none()
            && let Some(c) = printable
        {
            input = input.text(c.encode_utf8(&mut [0; 4]));
        }
    }
    Some(input)
}

/// 交给系统的键会走系统自己的处理（音量、电源、相机、主屏幕、通话、媒体键），不交给应用
pub(crate) fn is_system_key(code: i32) -> bool {
    matches!(code, 3 | 5 | 6 | 24 | 25 | 26 | 27 | 79 | 85..=91 | 126 | 127 | 164 | 187 | 220 | 221 | 223 | 224)
}

/// 输入用途换成 `EditorInfo` 的 `inputType` 和 `imeOptions`
pub(crate) fn editor_info(purpose: ImePurpose) -> (i32, i32) {
    const CLASS_TEXT: i32 = 0x1;
    const CLASS_NUMBER: i32 = 0x2;
    const CLASS_PHONE: i32 = 0x3;
    const NUMBER_FLAG_DECIMAL: i32 = 0x2000;
    const TEXT_FLAG_AUTO_CORRECT: i32 = 0x8000;
    const TEXT_FLAG_NO_SUGGESTIONS: i32 = 0x80000;
    const VARIATION_URI: i32 = 0x10;
    const VARIATION_EMAIL: i32 = 0x20;
    const VARIATION_PASSWORD: i32 = 0x80;
    const ACTION_UNSPECIFIED: i32 = 0;
    const ACTION_GO: i32 = 2;
    const ACTION_SEARCH: i32 = 3;
    /// 横屏时也不进全屏的编辑界面（框架自己画输入框）
    const FLAG_NO_EXTRACT_UI: i32 = 0x1000_0000;
    const FLAG_NO_FULLSCREEN: i32 = 0x0200_0000;
    let (input, action) = match purpose {
        ImePurpose::Password => (CLASS_TEXT | VARIATION_PASSWORD, ACTION_UNSPECIFIED),
        ImePurpose::Terminal => (CLASS_TEXT | TEXT_FLAG_NO_SUGGESTIONS, ACTION_UNSPECIFIED),
        ImePurpose::Number => (CLASS_NUMBER | NUMBER_FLAG_DECIMAL, ACTION_UNSPECIFIED),
        ImePurpose::Email => (CLASS_TEXT | VARIATION_EMAIL, ACTION_UNSPECIFIED),
        ImePurpose::Url => (CLASS_TEXT | VARIATION_URI, ACTION_GO),
        ImePurpose::Phone => (CLASS_PHONE, ACTION_UNSPECIFIED),
        ImePurpose::Search => (CLASS_TEXT | TEXT_FLAG_AUTO_CORRECT, ACTION_SEARCH),
        _ => (CLASS_TEXT | TEXT_FLAG_AUTO_CORRECT, ACTION_UNSPECIFIED),
    };
    (input, action | FLAG_NO_EXTRACT_UI | FLAG_NO_FULLSCREEN)
}
