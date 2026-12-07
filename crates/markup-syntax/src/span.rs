//! 源码字节范围、行列索引与诊断信息格式化。

use std::fmt;

/// 源码里的字节范围 `[start, end)`。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Span {
    /// 起始字节偏移（含）
    pub start: usize,
    /// 结束字节偏移（不含）
    pub end: usize,
}

impl Span {
    /// 新建范围。
    pub const fn new(start: usize, end: usize) -> Self {
        Self { start, end }
    }

    /// 合并两个范围的外包区间。
    pub const fn merge(self, other: Self) -> Self {
        let start = if self.start < other.start { self.start } else { other.start };
        let end = if self.end > other.end { self.end } else { other.end };
        Self { start, end }
    }

    /// 整体平移字节偏移（用于将内联样式块内的子范围映射回原 `.aur` 文档）。
    pub const fn offset(self, delta: usize) -> Self {
        Self { start: self.start + delta, end: self.end + delta }
    }
}

/// 1 起始的行列号（列按字符计数）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LineCol {
    /// 1 起始行号
    pub line: usize,
    /// 1 起始列号
    pub col: usize,
}

/// 源码行首偏移表，用于把字节偏移快速换算为 `file:line:col`。
#[derive(Clone, Debug)]
pub struct LineIndex {
    line_starts: Vec<usize>,
}

impl LineIndex {
    /// 为一段源码构建行索引。
    pub fn new(src: &str) -> Self {
        let mut line_starts = vec![0];
        for (i, b) in src.bytes().enumerate() {
            if b == b'\n' {
                line_starts.push(i + 1);
            }
        }
        Self { line_starts }
    }

    /// 字节偏移转 1 起始的行列号。
    pub fn line_col(&self, src: &str, offset: usize) -> LineCol {
        let clamped = offset.min(src.len());
        let line_idx = match self.line_starts.binary_search(&clamped) {
            Ok(i) => i,
            Err(i) => i.saturating_sub(1),
        };
        let line_start = self.line_starts[line_idx];
        let prefix = src.get(line_start..clamped).unwrap_or("");
        LineCol { line: line_idx + 1, col: prefix.chars().count() + 1 }
    }

    /// 取 1 起始行号对应的单行内容（不含换行符）。
    pub fn line_text<'a>(&self, src: &'a str, line: usize) -> &'a str {
        if line == 0 || line > self.line_starts.len() {
            return "";
        }
        let start = self.line_starts[line - 1];
        let end = self.line_starts.get(line).copied().unwrap_or(src.len());
        src.get(start..end).unwrap_or("").trim_end_matches(['\r', '\n'])
    }
}

/// 词法、语法或静态校验产生的错误诊断。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Diagnostic {
    /// 错误说明
    pub message: String,
    /// 出错位置
    pub span: Span,
    /// 可选的修正建议
    pub hint: Option<String>,
}

impl Diagnostic {
    /// 创建诊断。
    pub fn new(message: impl Into<String>, span: Span) -> Self {
        Self { message: message.into(), span, hint: None }
    }

    /// 附上修正提示。
    pub fn with_hint(mut self, hint: impl Into<String>) -> Self {
        self.hint = Some(hint.into());
        self
    }

    /// 整体平移诊断的源码范围。
    pub fn shift(mut self, delta: usize) -> Self {
        self.span = self.span.offset(delta);
        self
    }

    /// 格式化成带 `file:line:col` 与源码高亮行的可读错误文本。
    pub fn format_with(&self, file: &str, src: &str) -> String {
        let index = LineIndex::new(src);
        let lc = index.line_col(src, self.span.start);
        let line_text = index.line_text(src, lc.line);
        let mut out = format!("{file}:{}:{}: {}", lc.line, lc.col, self.message);
        if !line_text.is_empty() {
            let gutter = lc.line.to_string();
            let pad = " ".repeat(gutter.len());
            let caret_pad = " ".repeat(lc.col.saturating_sub(1));
            let end_col = index.line_col(src, self.span.end.max(self.span.start));
            let width = if end_col.line == lc.line && end_col.col > lc.col {
                (end_col.col - lc.col).min(line_text.chars().count().saturating_sub(lc.col - 1).max(1))
            } else {
                1
            };
            let carets = "^".repeat(width.max(1));
            out.push_str(&format!("\n {pad} |\n {gutter} | {line_text}\n {pad} | {caret_pad}{carets}"));
        }
        if let Some(hint) = &self.hint {
            out.push_str(&format!("\n   = 提示：{hint}"));
        }
        out
    }
}

impl fmt::Display for Diagnostic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.message)?;
        if let Some(hint) = &self.hint {
            write!(f, "（提示：{hint}）")?;
        }
        Ok(())
    }
}

impl std::error::Error for Diagnostic {}

/// 格式化一组诊断信息。
pub fn format_diagnostics(file: &str, src: &str, diagnostics: &[Diagnostic]) -> String {
    diagnostics.iter().map(|d| d.format_with(file, src)).collect::<Vec<_>>().join("\n\n")
}
