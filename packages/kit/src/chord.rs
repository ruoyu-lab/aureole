//! 快捷键怎么写给人看：`CmdOrCtrl+Shift+N` 在 macOS 上是 ⇧⌘N，在 Windows、Linux 上是 Ctrl+Shift+N。

use aureole::{Chord, Key, KeyEvent, Modifiers, NamedKey};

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
    let Some(parsed) = Chord::parse(trimmed) else { return (vec![trimmed.to_owned()], mac) };
    let (key, modifiers) = parsed.resolve();
    let held = [modifiers.has_control(), modifiers.has_alt(), modifiers.has_shift(), modifiers.has_super()];
    const MAC: [&str; 4] = ["⌃", "⌥", "⇧", "⌘"];
    const WINDOWS: [&str; 4] = ["Ctrl", "Alt", "Shift", "Win"];
    const LINUX: [&str; 4] = ["Ctrl", "Alt", "Shift", "Super"];
    let key = match key {
        Key::Named(k) => key_label(k, mac),
        Key::Character(s) if s.as_str() == "+" => "+".to_owned(),
        // 解析时用于匹配的小写字符可能已展开为多个码点，显示保留用户输入的单键。
        Key::Character(_) => printable(trimmed.rsplit('+').next().unwrap().trim()),
        _ => unreachable!("组合键只有命名键和字符键"),
    };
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
        Key::Named(key) => key.name().to_owned(),
        Key::Character(s) if s.as_str() == " " => "Space".to_owned(),
        Key::Character(s) if s.as_str() == "+" => "Plus".to_owned(),
        Key::Character(s) if s.chars().count() == 1 && !s.trim().is_empty() => printable(s),
        _ => return None,
    };
    // 只记录可以交还给实际快捷键分发器的键。修饰键、死键与未支持的命名键不能独立登记。
    Chord::parse(&key_part)?;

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

// 某些字符（例如 ß）转成大写后变成多个字符，不能再作为一个键解析。
fn printable(text: &str) -> String {
    if text.is_ascii() { return text.to_ascii_uppercase(); }
    let upper = text.to_uppercase();
    if upper.chars().count() == 1 && upper.to_lowercase() == text.to_lowercase() { upper }
    else { text.to_owned() }
}

fn key_label(key: NamedKey, mac: bool) -> String {
    match key {
        NamedKey::ArrowUp => "↑",
        NamedKey::ArrowDown => "↓",
        NamedKey::ArrowLeft => "←",
        NamedKey::ArrowRight => "→",
        NamedKey::Enter if mac => "↩",
        NamedKey::Escape => if mac { "⎋" } else { "Esc" },
        NamedKey::Backspace if mac => "⌫",
        NamedKey::Delete if mac => "⌦",
        NamedKey::Space if mac => return crate::texts::with_kit_texts(|t| t.space_key.clone()),
        _ => key.name(),
    }.to_owned()
}
