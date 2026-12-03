//! 源码：工具和应用在同一台机器上，源码就在磁盘上。按应用的工作目录找到文件，读信号的名字
//! （`let draft = signal(..)` 那一行里的 `draft`），在编辑器里打开某一行。
//!
//! 编辑器用环境变量 `AUREOLE_EDITOR` 给的命令行，`{file}`、`{line}`、`{column}` 换成位置
//! （没写这几个时在后面加上 `文件:行:列`）；没设时用系统默认的程序打开文件。

use std::path::{Path, PathBuf};
use std::process::Command;

use devtools::protocol::SourceLocation;

use crate::model::cached_name;

/// 环境变量：打开源码的命令行
pub const EDITOR_VAR: &str = "AUREOLE_EDITOR";

/// 源码文件在哪：绝对路径直接用；相对路径从应用的工作目录往上找（应用可能在工作区的子目录里运行）
pub fn resolve(cwd: &str, file: &str) -> Option<PathBuf> {
    let path = Path::new(file);
    if path.is_absolute() {
        return path.exists().then(|| path.to_path_buf());
    }
    let base = if cwd.is_empty() { std::env::current_dir().ok()? } else { PathBuf::from(cwd) };
    base.ancestors().take(6).map(|dir| dir.join(path)).find(|p| p.exists())
}

/// 这一行里在第 `column` 个字前面起的名字：`let draft = signal(..)`、`tasks: signal(..)`、`count = memo(..)`。
/// 写在下一行（`let draft =` 换了行）时看上一行
pub fn name_in(lines: &[&str], line: u32, column: u32) -> Option<String> {
    let index = usize::try_from(line).ok()?.checked_sub(1)?;
    let text = lines.get(index)?;
    let before: String = text.chars().take(chars_before(text, column)).collect();
    let before = before.trim_end();
    let before = if before.is_empty() || before.chars().all(|c| c == '(' || c.is_whitespace()) { lines.get(index.checked_sub(1)?)?.trim_end() } else { before };
    name_before(before)
}

/// 源码位置的列（从 1 数）前面有几个字：编译器按显示的宽度数列，中文这些宽字算两列
fn chars_before(text: &str, column: u32) -> usize {
    let target = column.saturating_sub(1) as usize;
    let mut width = 0;
    for (i, c) in text.chars().enumerate() {
        if width >= target {
            return i;
        }
        width += if wide(c) { 2 } else { 1 };
    }
    text.chars().count()
}

/// 显示时占两列的字（中日韩的字、全角符号、表情）
fn wide(c: char) -> bool {
    matches!(c as u32,
        0x1100..=0x115F | 0x2E80..=0x303E | 0x3041..=0x33FF | 0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xA000..=0xA4CF | 0xAC00..=0xD7A3 | 0xF900..=0xFAFF
        | 0xFE30..=0xFE4F | 0xFF00..=0xFF60 | 0xFFE0..=0xFFE6 | 0x1F300..=0x1F64F | 0x1F900..=0x1F9FF | 0x20000..=0x3FFFD)
}

fn name_before(text: &str) -> Option<String> {
    let ident = |s: &str| -> Option<String> {
        let name: String = s.chars().rev().take_while(|c| c.is_alphanumeric() || *c == '_').collect::<Vec<_>>().into_iter().rev().collect();
        (!name.is_empty() && !name.chars().next().is_some_and(|c| c.is_ascii_digit())).then_some(name)
    };
    if let Some(rest) = text.strip_suffix('=') {
        // `==`、`<=` 这些不是赋值
        if rest.ends_with(['=', '<', '>', '!', '+', '-', '*', '/']) {
            return None;
        }
        let rest = rest.trim_end();
        // `let mut draft: Signal<String> =`：名字在 `let` 后面、冒号前面
        if let Some(at) = rest.rfind("let ") {
            let after = rest[at + 4..].trim_start();
            let after = after.strip_prefix("mut ").unwrap_or(after).trim_start();
            let name: String = after.chars().take_while(|c| c.is_alphanumeric() || *c == '_').collect();
            return (!name.is_empty()).then_some(name);
        }
        return ident(rest);
    }
    if let Some(rest) = text.strip_suffix(':')
        && !rest.ends_with(':')
    {
        return ident(rest.trim_end());
    }
    None
}

/// 信号的名字：读它创建的那一行；读不到时是 `None`。读过的记着
pub fn name_at(cwd: &str, location: &SourceLocation) -> Option<String> {
    cached_name((location.file.clone(), location.line, location.column), || {
        let path = resolve(cwd, &location.file)?;
        let source = std::fs::read_to_string(path).ok()?;
        let lines: Vec<&str> = source.lines().collect();
        name_in(&lines, location.line, location.column)
    })
}

/// 写信号的那一行写的是哪个信号：`draft.set(..)`、`self.tasks.update(..)` 里的 `draft`、`tasks`。
/// 位置可能指着方法名，也可能指着整个调用的开头
pub fn receiver_in(text: &str, column: u32) -> Option<String> {
    let chars: Vec<char> = text.chars().collect();
    usize::try_from(column).ok()?.checked_sub(1)?;
    let start = chars_before(text, column);
    let rest: String = chars.get(start..)?.iter().collect();
    let call: String = rest.chars().take_while(|&c| c != '(').collect();
    let call = call.trim();
    let ident = |s: &str| -> Option<String> {
        let name: String = s.chars().rev().take_while(|c| c.is_alphanumeric() || *c == '_').collect::<Vec<_>>().into_iter().rev().collect();
        (!name.is_empty()).then_some(name)
    };
    if let Some((receiver, _method)) = call.rsplit_once('.') {
        return ident(receiver.trim_end_matches(['(', ')']));
    }
    // 位置指着方法名：接收者在前面的点之前
    let before: String = chars[..start].iter().collect();
    ident(before.trim_end().strip_suffix('.')?.trim_end().trim_end_matches(['(', ')']))
}

/// 写信号的那一行写的是哪个信号（[`receiver_in`]）；读不到时是 `None`。读过的记着
pub fn receiver_at(cwd: &str, location: &SourceLocation) -> Option<String> {
    cached_name((format!("写 {}", location.file), location.line, location.column), || {
        let path = resolve(cwd, &location.file)?;
        let source = std::fs::read_to_string(path).ok()?;
        let line = source.lines().nth(usize::try_from(location.line).ok()?.checked_sub(1)?)?;
        receiver_in(line, location.column)
    })
}

/// 在编辑器里打开源码的这一行
pub fn open(cwd: &str, location: &SourceLocation) -> Result<(), String> {
    let path = resolve(cwd, &location.file).ok_or_else(|| format!("找不到 {}（应用的工作目录是 {cwd}）", location.file))?;
    let file = path.display().to_string();
    let command = match std::env::var(EDITOR_VAR) {
        Ok(template) if !template.trim().is_empty() => editor_command(&template, &file, location.line, location.column),
        _ => system_open(&file),
    };
    let Some((program, args)) = command.split_first() else { return Err("打开源码的命令是空的".to_owned()) };
    Command::new(program).args(args).spawn().map(|_| ()).map_err(|e| format!("打不开 {file}：{e}（用 {EDITOR_VAR} 设打开源码的命令）"))
}

/// 按模板拼出命令行：`{file}`、`{line}`、`{column}` 换成位置，没写时在后面加上 `文件:行:列`
pub fn editor_command(template: &str, file: &str, line: u32, column: u32) -> Vec<String> {
    let has_place = template.contains("{file}");
    let mut parts: Vec<String> = template
        .split_whitespace()
        .map(|part| part.replace("{file}", file).replace("{line}", &line.to_string()).replace("{column}", &column.to_string()))
        .collect();
    if !has_place {
        parts.push(format!("{file}:{line}:{column}"));
    }
    parts
}

/// 系统默认的程序打开文件（不能跳到某一行）
fn system_open(file: &str) -> Vec<String> {
    if cfg!(target_os = "macos") {
        vec!["open".to_owned(), file.to_owned()]
    } else if cfg!(windows) {
        vec!["cmd".to_owned(), "/C".to_owned(), "start".to_owned(), String::new(), file.to_owned()]
    } else {
        vec!["xdg-open".to_owned(), file.to_owned()]
    }
}
