//! 快捷键怎么写给人看：`CmdOrCtrl+Shift+N` 在 macOS 上是 ⇧⌘N，在 Windows、Linux 上是 Ctrl+Shift+N。

use aureole::{Key, KeyEvent, Modifiers, NamedKey};

/// `chord` 按此刻平台的习惯拆成按键列表，并返回当前是否 macOS 风格（决定按键胶囊之间是否显示 `+`）。
/// 不是组合键的写法（已经写好的 `⌘E`、单个字）按单项原样返回
pub fn chord_tokens(chord: &str) -> (Vec<String>, bool) {
    let c = aureole::conventions();
    let mac = c.primary_modifier == Modifiers::SUPER;
    let windows = !mac && c.accepts_y_for_redo;
    let trimmed = chord.trim();
    if trimmed.is_empty() {
        return (Vec::new(), mac);
    }
    let keys: Vec<&str> = trimmed.split('+').map(str::trim).collect();
    let Some((key, modifiers)) = keys.split_last() else { return (vec![trimmed.to_owned()], mac) };
    // 按着的键，按各平台排的顺序（macOS 用 ⌘、Windows 用 Win、Linux 用 Super）
    const MAC: [&str; 4] = ["⌃", "⌥", "⇧", "⌘"];
    const WINDOWS: [&str; 4] = ["Ctrl", "Alt", "Shift", "Win"];
    const LINUX: [&str; 4] = ["Ctrl", "Alt", "Shift", "Super"];
    let mut held = [false; 4];
    for modifier in modifiers {
        let at = match modifier.to_ascii_lowercase().as_str() {
            "ctrl" | "control" => 0,
            "alt" | "option" => 1,
            "shift" => 2,
            "cmd" | "command" | "super" | "meta" => 3,
            "cmdorctrl" | "commandorcontrol" | "primary" => if mac { 3 } else { 0 },
            _ => return (vec![trimmed.to_owned()], mac),
        };
        held[at] = true;
    }
    let key = key_label(key, mac);
    let names = if mac {
        MAC
    } else if windows {
        WINDOWS
    } else {
        LINUX
    };
    let mut out: Vec<String> = names.into_iter().zip(held).filter(|(_, on)| *on).map(|(name, _)| name.to_owned()).collect();
    out.push(key);
    (out, mac)
}

/// `chord` 按此刻平台的习惯写出来；不是组合键的写法（已经写好的 `⌘E`、一个字）原样返回
pub fn chord_label(chord: &str) -> String {
    let (tokens, mac) = chord_tokens(chord);
    if mac { tokens.concat() } else { tokens.join("+") }
}

/// 把键盘按下事件格式化成跨平台标准组合键串（如 `"CmdOrCtrl+Shift+K"`、`"Alt+ArrowUp"`、`"F5"`）。
/// 单独按修饰键或不可录入键时返回 `None`
pub fn chord_from_event(e: &KeyEvent) -> Option<String> {
    let key_part = match &e.base {
        Key::Named(named) => {
            if is_modifier_key(*named) {
                return None;
            }
            named.name().to_owned()
        }
        Key::Character(s) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                if s.contains(' ') { "Space".to_owned() } else { return None }
            } else if trimmed == "+" {
                "Plus".to_owned()
            } else if trimmed.chars().count() == 1 {
                trimmed.to_uppercase()
            } else {
                trimmed.to_owned()
            }
        }
        Key::Dead(_) | Key::Unidentified => return None,
    };

    let mac = aureole::conventions().primary_modifier == Modifiers::SUPER;
    let m = e.modifiers;
    let mut parts: Vec<&str> = Vec::new();
    let has_primary = if mac { m.has_super() } else { m.has_control() };
    if has_primary {
        parts.push("CmdOrCtrl");
    }
    if mac && m.has_control() {
        parts.push("Ctrl");
    }
    if !mac && m.has_super() {
        parts.push("Super");
    }
    if m.has_alt() {
        parts.push("Alt");
    }
    if m.has_shift() {
        parts.push("Shift");
    }
    parts.push(&key_part);
    Some(parts.join("+"))
}

fn is_modifier_key(k: NamedKey) -> bool {
    matches!(
        k,
        NamedKey::Alt
            | NamedKey::AltGraph
            | NamedKey::CapsLock
            | NamedKey::Control
            | NamedKey::Fn
            | NamedKey::FnLock
            | NamedKey::NumLock
            | NamedKey::ScrollLock
            | NamedKey::Shift
            | NamedKey::Symbol
            | NamedKey::SymbolLock
            | NamedKey::Meta
            | NamedKey::Hyper
            | NamedKey::Super
    )
}

fn key_label(key: &str, mac: bool) -> String {
    let named = match key.to_ascii_lowercase().as_str() {
        "up" | "arrowup" => "↑",
        "down" | "arrowdown" => "↓",
        "left" | "arrowleft" => "←",
        "right" | "arrowright" => "→",
        "enter" | "return" if mac => "↩",
        "escape" | "esc" => if mac { "⎋" } else { "Esc" },
        "backspace" if mac => "⌫",
        "delete" | "del" if mac => "⌦",
        "space" if mac => return crate::texts::with_kit_texts(|t| t.space_key.clone()),
        "plus" => "+",
        _ if key.chars().count() == 1 => return key.to_uppercase(),
        _ => key,
    };
    named.to_owned()
}
