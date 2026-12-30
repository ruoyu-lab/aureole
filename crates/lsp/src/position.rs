//! UTF-16 行列位置换算与 `file://` URI 路径转换。
//!
//! LSP 规范规定位置中的列号（`character`）默认按 UTF-16 码元计数，
//! 本模块保证含中文与表情符号的源码偏移与行列位置严格互逆。

use std::path::{Path, PathBuf};

use markup_syntax::Span;
use serde::{Deserialize, Serialize};

/// LSP 0 起始行列位置（`character` 为 UTF-16 码元偏移）。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct Position {
    /// 0 起始行号
    pub line: u32,
    /// 0 起始列号（UTF-16 码元）
    pub character: u32,
}

impl Position {
    /// 新建位置。
    pub const fn new(line: u32, character: u32) -> Self {
        Self { line, character }
    }
}

/// LSP 源码区间 `[start, end)`。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Range {
    /// 起始位置（含）
    pub start: Position,
    /// 结束位置（不含）
    pub end: Position,
}

impl Range {
    /// 新建区间。
    pub const fn new(start: Position, end: Position) -> Self {
        Self { start, end }
    }
}

/// LSP 源码定位（文件 URI + 区间）。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Location {
    /// 文档 URI
    pub uri: String,
    /// 文档内区间
    pub range: Range,
}

/// 针对单份文档构建的 UTF-8 字节偏移 <-> UTF-16 行列索引。
#[derive(Clone, Debug)]
pub struct TextIndex {
    line_starts: Vec<usize>,
}

impl TextIndex {
    /// 扫描源码行首字节偏移。
    pub fn new(text: &str) -> Self {
        let mut line_starts = vec![0];
        for (i, b) in text.bytes().enumerate() {
            if b == b'\n' {
                line_starts.push(i + 1);
            }
        }
        Self { line_starts }
    }

    /// 修改区间内的行首重新生成，后续行只平移。等长单行替换不扫描其他行。
    pub(crate) fn replace(&mut self, start: usize, end: usize, added: &str) {
        let first = self.line_starts.partition_point(|&at| at <= start);
        let last = self.line_starts.partition_point(|&at| at <= end);
        let removed = end - start;
        if removed != added.len() {
            for at in &mut self.line_starts[last..] {
                *at = *at - removed + added.len();
            }
        }
        if first != last || added.contains('\n') {
            self.line_starts.splice(first..last, added.match_indices('\n').map(|(i, _)| start + i + 1));
        }
    }

    /// 文档总行数（至少为 1）。
    pub fn line_count(&self) -> usize {
        self.line_starts.len()
    }

    /// 将 UTF-8 字节偏移换算为 LSP `Position`。
    pub fn position_at(&self, text: &str, offset: usize) -> Position {
        let clamped = clamp_to_char_boundary(text, offset);
        let line_idx = match self.line_starts.binary_search(&clamped) {
            Ok(i) => i,
            Err(i) => i.saturating_sub(1),
        };
        let line_start = self.line_starts[line_idx];
        let prefix = text.get(line_start..clamped).unwrap_or("");
        let utf16_col: usize = prefix.chars().map(char::len_utf16).sum();
        Position::new(line_idx as u32, utf16_col as u32)
    }

    /// 将 LSP `Position` 换算为 UTF-8 字节偏移。
    pub fn offset_at(&self, text: &str, pos: Position) -> usize {
        let line_idx = (pos.line as usize).min(self.line_starts.len().saturating_sub(1));
        let line_start = self.line_starts[line_idx];
        let line_end = self.line_starts.get(line_idx + 1).copied().unwrap_or(text.len());
        let line_str = text.get(line_start..line_end).unwrap_or("").trim_end_matches(['\r', '\n']);

        let target_u16 = pos.character as usize;
        let mut acc_u16 = 0usize;
        let mut byte_off = 0usize;
        for ch in line_str.chars() {
            let next_u16 = acc_u16 + ch.len_utf16();
            if next_u16 > target_u16 {
                break;
            }
            acc_u16 = next_u16;
            byte_off += ch.len_utf8();
            if acc_u16 == target_u16 {
                break;
            }
        }
        line_start + byte_off
    }

    /// 将语法层的字节区间 [`Span`] 换算为 LSP [`Range`]。
    pub fn span_to_range(&self, text: &str, span: Span) -> Range {
        let start = self.position_at(text, span.start);
        let end_off = span.end.max(span.start);
        let end = self.position_at(text, end_off);
        Range::new(start, end)
    }

    /// 取得整份文档的全区间。
    pub fn full_range(&self, text: &str) -> Range {
        Range::new(Position::new(0, 0), self.position_at(text, text.len()))
    }
}

/// 将任意字节偏移向下钳制到合法的 UTF-8 字符边界。
pub fn clamp_to_char_boundary(text: &str, offset: usize) -> usize {
    let mut o = offset.min(text.len());
    while o > 0 && !text.is_char_boundary(o) {
        o -= 1;
    }
    o
}

/// 将 `file://` URI 解码为本地文件系统路径（支持中文百分比编码与 Windows 盘符路径）。
pub fn uri_to_path(uri: &str) -> Option<PathBuf> {
    let rest = uri.strip_prefix("file://")?;
    let path_part = if let Some(after_localhost) = rest.strip_prefix("localhost/") {
        format!("/{after_localhost}")
    } else {
        rest.to_owned()
    };
    let decoded = percent_decode(&path_part);
    // Windows 形态：`file:///C:/dir/a.aur` -> `C:/dir/a.aur`
    let bytes = decoded.as_bytes();
    if bytes.len() >= 3 && bytes[0] == b'/' && bytes[1].is_ascii_alphabetic() && bytes[2] == b':' {
        Some(PathBuf::from(&decoded[1..]))
    } else {
        Some(PathBuf::from(decoded))
    }
}

/// 将本地路径编码为标准 `file://` URI。
pub fn path_to_uri(path: &Path) -> String {
    let raw = path.to_string_lossy().replace('\\', "/");
    let normalized = if raw.starts_with('/') { raw } else { format!("/{raw}") };
    let mut out = String::from("file://");
    for b in normalized.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'/' | b'-' | b'_' | b'.' | b'~' | b':') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// 按规范化规则解析相对路径（处理 `.` 与 `..` 而不要求文件已存在磁盘）。
pub fn resolve_relative_path(base_file: &Path, rel: &str) -> PathBuf {
    let joined = match base_file.parent() {
        Some(dir) if !dir.as_os_str().is_empty() => dir.join(rel),
        _ => PathBuf::from(rel),
    };
    normalize_path(&joined)
}

fn normalize_path(path: &Path) -> PathBuf {
    use std::path::Component;
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    out.push(comp);
                }
            }
            other => out.push(other),
        }
    }
    out
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let Ok(hex) = std::str::from_utf8(&bytes[i + 1..i + 3])
            && let Ok(val) = u8::from_str_radix(hex, 16)
        {
            out.push(val);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).unwrap_or_else(|_| input.to_owned())
}
