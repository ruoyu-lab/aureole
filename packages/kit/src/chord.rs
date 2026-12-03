//! 快捷键怎么写给人看：`CmdOrCtrl+Shift+N` 在 macOS 上是 ⇧⌘N，在 Windows、Linux 上是 Ctrl+Shift+N。

use aureole::Modifiers;

/// `chord` 按此刻平台的习惯写出来；不是组合键的写法（已经写好的 `⌘E`、一个字）原样返回
pub(crate) fn chord_label(chord: &str) -> String {
    let mac = aureole::conventions().primary_modifier == Modifiers::SUPER;
    let keys: Vec<&str> = chord.split('+').map(str::trim).collect();
    let Some((key, modifiers)) = keys.split_last() else { return chord.to_owned() };
    // 按着的键，按各平台排的顺序
    const MAC: [&str; 4] = ["⌃", "⌥", "⇧", "⌘"];
    const OTHER: [&str; 4] = ["Ctrl", "Alt", "Shift", "Win"];
    let mut held = [false; 4];
    for modifier in modifiers {
        let at = match modifier.to_ascii_lowercase().as_str() {
            "ctrl" | "control" => 0,
            "alt" | "option" => 1,
            "shift" => 2,
            "cmd" | "command" | "super" | "meta" => 3,
            "cmdorctrl" | "commandorcontrol" | "primary" => if mac { 3 } else { 0 },
            _ => return chord.to_owned(),
        };
        held[at] = true;
    }
    let key = key_label(key, mac);
    let names = if mac { MAC } else { OTHER };
    let held = names.into_iter().zip(held).filter(|(_, on)| *on).map(|(name, _)| name);
    if mac { held.collect::<String>() + &key } else { held.map(str::to_owned).chain([key]).collect::<Vec<_>>().join("+") }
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
        "space" if mac => "空格",
        "plus" => "+",
        _ if key.chars().count() == 1 => return key.to_uppercase(),
        _ => key,
    };
    named.to_owned()
}
