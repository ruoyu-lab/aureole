//! 内置的按行词法：Rust、TypeScript、JavaScript、JSON、TOML、Python、SQL、Markdown（YAML、Shell、标记、样式表、差异、通用的在 `more`）

use std::ops::Range as StdRange;

use crate::{HighlightSpan, Highlighter, Language, LexerState, LineHighlight, TokenKind};

/// 内置的高亮器：[`Language`] 里的每种语言都认，跨行的注释、字符串带着状态到下一行
#[derive(Clone, Copy, Debug, Default)]
pub struct BuiltinHighlighter;

impl Highlighter for BuiltinHighlighter {
    fn tokenize_line(&self, lang: Language, line: &str, start_state: LexerState) -> LineHighlight {
        if line.is_empty() {
            return LineHighlight { spans: Vec::new(), end_state: start_state };
        }
        let (raw, end_state) = match lang {
            Language::Rust => lex_rust_line(line, start_state),
            Language::TypeScript => lex_ts_js_line(line, start_state, true),
            Language::JavaScript => lex_ts_js_line(line, start_state, false),
            Language::Json => lex_json_line(line, start_state),
            Language::Toml => lex_toml_line(line, start_state),
            Language::Python => lex_python_line(line, start_state),
            Language::Sql => lex_sql_line(line, start_state),
            Language::Markdown => lex_markdown_line(line, start_state),
            Language::Yaml => crate::more::lex_yaml_line(line),
            Language::Shell => crate::more::lex_shell_line(line),
            Language::Markup => crate::more::lex_markup_line(line, start_state),
            Language::Style => crate::more::lex_style_line(line, start_state),
            Language::Diff => crate::more::lex_diff_line(line),
            Language::Generic => crate::more::lex_generic_line(line, start_state),
            Language::PlainText => (vec![HighlightSpan { range: 0..line.len(), kind: TokenKind::Plain }], LexerState::Normal),
        };
        LineHighlight { spans: merge_spans(raw), end_state }
    }
}

// ---- 公共词法辅助工具 ----

pub(crate) fn push_span(out: &mut Vec<HighlightSpan>, range: StdRange<usize>, kind: TokenKind) {
    if !range.is_empty() {
        out.push(HighlightSpan { range, kind });
    }
}

fn merge_spans(spans: Vec<HighlightSpan>) -> Vec<HighlightSpan> {
    let mut merged: Vec<HighlightSpan> = Vec::with_capacity(spans.len());
    for span in spans {
        if let Some(last) = merged.last_mut()
            && last.kind == span.kind
            && last.range.end == span.range.start
        {
            last.range.end = span.range.end;
        } else {
            merged.push(span);
        }
    }
    merged
}

#[inline]
pub(crate) fn is_ident_start(b: u8) -> bool {
    b.is_ascii_alphabetic() || b == b'_'
}

#[inline]
pub(crate) fn is_ident_continue(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

pub(crate) fn is_pascal_type(word: &str) -> bool {
    let mut chars = word.chars();
    let Some(first) = chars.next() else { return false };
    first.is_ascii_uppercase() && chars.any(|c| c.is_ascii_lowercase())
}

fn is_screaming_const(word: &str) -> bool {
    word.len() >= 2 && word.bytes().all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_') && word.bytes().any(|b| b.is_ascii_uppercase())
}

pub(crate) fn next_non_space(bytes: &[u8], mut i: usize) -> Option<u8> {
    while i < bytes.len() && matches!(bytes[i], b' ' | b'\t') {
        i += 1;
    }
    bytes.get(i).copied()
}

pub(crate) fn step_utf8(s: &str, i: usize) -> usize {
    s[i..].chars().next().map_or(s.len(), |c| i + c.len_utf8())
}

pub(crate) fn scan_number(bytes: &[u8], start: usize) -> usize {
    let mut i = start;
    if bytes[i] == b'0' && i + 1 < bytes.len() && matches!(bytes[i + 1], b'x' | b'X' | b'b' | b'B' | b'o' | b'O') {
        i += 2;
        while i < bytes.len() && (bytes[i].is_ascii_hexdigit() || bytes[i] == b'_') {
            i += 1;
        }
    } else {
        while i < bytes.len() && (bytes[i].is_ascii_digit() || bytes[i] == b'_') {
            i += 1;
        }
        if i + 1 < bytes.len() && bytes[i] == b'.' && bytes[i + 1].is_ascii_digit() {
            i += 1;
            while i < bytes.len() && (bytes[i].is_ascii_digit() || bytes[i] == b'_') {
                i += 1;
            }
        }
        if i < bytes.len() && matches!(bytes[i], b'e' | b'E') {
            let save = i;
            i += 1;
            if i < bytes.len() && matches!(bytes[i], b'+' | b'-') {
                i += 1;
            }
            let d0 = i;
            while i < bytes.len() && (bytes[i].is_ascii_digit() || bytes[i] == b'_') {
                i += 1;
            }
            if i == d0 {
                i = save;
            }
        }
    }
    while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
        i += 1;
    }
    i
}

pub(crate) fn scan_quoted_single_line(bytes: &[u8], start: usize, quote: u8) -> usize {
    let mut i = start + 1;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\\' && i + 1 < bytes.len() {
            i += 2;
            continue;
        }
        if b == quote {
            return i + 1;
        }
        i += 1;
    }
    bytes.len()
}

pub(crate) fn scan_block_comment_in_line(bytes: &[u8], mut i: usize, mut depth: u16, nested: bool) -> (usize, LexerState) {
    while i + 1 < bytes.len() {
        if nested && bytes[i] == b'/' && bytes[i + 1] == b'*' {
            depth = depth.saturating_add(1);
            i += 2;
        } else if bytes[i] == b'*' && bytes[i + 1] == b'/' {
            depth -= 1;
            i += 2;
            if depth == 0 {
                return (i, LexerState::Normal);
            }
        } else {
            i += 1;
        }
    }
    (bytes.len(), LexerState::BlockComment { depth })
}

fn scan_raw_string_in_line(bytes: &[u8], mut i: usize, hashes: u8) -> (usize, LexerState) {
    let h = usize::from(hashes);
    while i < bytes.len() {
        if bytes[i] == b'"' {
            let close = bytes[i + 1..].iter().take_while(|&&b| b == b'#').count();
            if close >= h {
                return (i + 1 + h, LexerState::Normal);
            }
        }
        i += 1;
    }
    (bytes.len(), LexerState::RawString { hashes })
}

fn scan_triple_quote_in_line(bytes: &[u8], mut i: usize, quote: u8) -> (usize, LexerState) {
    while i < bytes.len() {
        if bytes[i] == b'\\' && i + 1 < bytes.len() {
            i += 2;
            continue;
        }
        if i + 2 < bytes.len() && bytes[i] == quote && bytes[i + 1] == quote && bytes[i + 2] == quote {
            return (i + 3, LexerState::Normal);
        }
        i += 1;
    }
    (bytes.len(), LexerState::TripleQuote { quote })
}

fn is_operator_byte(b: u8) -> bool {
    matches!(b, b'+' | b'-' | b'*' | b'/' | b'%' | b'=' | b'!' | b'<' | b'>' | b'&' | b'|' | b'^' | b'~' | b'?')
}

// ---- 1. Rust ----

fn lex_rust_line(line: &str, start_state: LexerState) -> (Vec<HighlightSpan>, LexerState) {
    const DECL_KEYWORDS: &[&str] = &[
        "as", "async", "const", "crate", "dyn", "enum", "extern", "fn", "impl", "in", "let", "mod", "move", "mut",
        "pub", "ref", "self", "static", "struct", "super", "trait", "type", "unsafe", "use", "where",
    ];
    const CTRL_KEYWORDS: &[&str] = &["await", "break", "continue", "else", "for", "if", "loop", "match", "return", "while"];
    const CONSTANTS: &[&str] = &["true", "false", "None", "Some", "Ok", "Err"];
    const TYPES: &[&str] = &[
        "Self", "bool", "char", "str", "u8", "u16", "u32", "u64", "u128", "usize", "i8", "i16", "i32", "i64", "i128",
        "isize", "f32", "f64", "String", "Vec", "Option", "Result", "Box", "Rc", "Arc", "HashMap", "HashSet",
    ];

    let bytes = line.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    let mut state = start_state;

    match state {
        LexerState::BlockComment { depth } => {
            let (end, next) = scan_block_comment_in_line(bytes, 0, depth, true);
            push_span(&mut out, 0..end, TokenKind::Comment);
            i = end;
            state = next;
        }
        LexerState::RawString { hashes } => {
            let (end, next) = scan_raw_string_in_line(bytes, 0, hashes);
            push_span(&mut out, 0..end, TokenKind::String);
            i = end;
            state = next;
        }
        _ => state = LexerState::Normal,
    }

    while i < bytes.len() {
        let b = bytes[i];
        if b.is_ascii_whitespace() {
            let start = i;
            while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            push_span(&mut out, start..i, TokenKind::Plain);
            continue;
        }
        if b == b'/' && i + 1 < bytes.len() {
            if bytes[i + 1] == b'/' {
                let kind = if matches!(bytes.get(i + 2), Some(b'/' | b'!')) { TokenKind::DocComment } else { TokenKind::Comment };
                push_span(&mut out, i..bytes.len(), kind);
                return (out, LexerState::Normal);
            }
            if bytes[i + 1] == b'*' {
                let (end, next) = scan_block_comment_in_line(bytes, i + 2, 1, true);
                push_span(&mut out, i..end, TokenKind::Comment);
                i = end;
                state = next;
                continue;
            }
        }
        // 属性 #[...] / #![...]
        if b == b'#' && (bytes.get(i + 1) == Some(&b'[') || (bytes.get(i + 1) == Some(&b'!') && bytes.get(i + 2) == Some(&b'['))) {
            let start = i;
            i += if bytes[i + 1] == b'!' { 3 } else { 2 };
            let mut depth = 1usize;
            while i < bytes.len() && depth > 0 {
                match bytes[i] {
                    b'"' => i = scan_quoted_single_line(bytes, i, b'"'),
                    b'[' => {
                        depth += 1;
                        i += 1;
                    }
                    b']' => {
                        depth -= 1;
                        i += 1;
                    }
                    _ => i += 1,
                }
            }
            push_span(&mut out, start..i, TokenKind::Macro);
            continue;
        }
        // 原始字符串 r#"..."# / br#"..."#
        if (b == b'r' || b == b'b') && let Some((prefix_end, hashes)) = match_rust_raw_string_open(bytes, i) {
            let (end, next) = scan_raw_string_in_line(bytes, prefix_end, hashes);
            push_span(&mut out, i..end, TokenKind::String);
            i = end;
            state = next;
            continue;
        }
        // 字节串 b"..." / 普通字符串 "..."
        if b == b'b' && bytes.get(i + 1) == Some(&b'"') {
            let end = scan_quoted_single_line(bytes, i + 1, b'"');
            push_span(&mut out, i..end, TokenKind::String);
            i = end;
            continue;
        }
        if b == b'"' {
            let end = scan_quoted_single_line(bytes, i, b'"');
            push_span(&mut out, i..end, TokenKind::String);
            i = end;
            continue;
        }
        // 字符字面量或生命周期 'a
        if b == b'\'' {
            if let Some(end) = scan_rust_char(line, i) {
                push_span(&mut out, i..end, TokenKind::String);
                i = end;
                continue;
            }
            if i + 1 < bytes.len() && is_ident_start(bytes[i + 1]) {
                let start = i;
                i += 2;
                while i < bytes.len() && is_ident_continue(bytes[i]) {
                    i += 1;
                }
                push_span(&mut out, start..i, TokenKind::Macro);
                continue;
            }
        }
        if b.is_ascii_digit() {
            let end = scan_number(bytes, i);
            push_span(&mut out, i..end, TokenKind::Number);
            i = end;
            continue;
        }
        if is_ident_start(b) {
            let start = i;
            i += 1;
            while i < bytes.len() && is_ident_continue(bytes[i]) {
                i += 1;
            }
            let word = &line[start..i];
            if bytes.get(i) == Some(&b'!') && bytes.get(i + 1) != Some(&b'=') {
                i += 1;
                push_span(&mut out, start..i, TokenKind::Macro);
            } else if CTRL_KEYWORDS.contains(&word) {
                push_span(&mut out, start..i, TokenKind::ControlKeyword);
            } else if DECL_KEYWORDS.contains(&word) {
                push_span(&mut out, start..i, TokenKind::Keyword);
            } else if CONSTANTS.contains(&word) || is_screaming_const(word) {
                push_span(&mut out, start..i, TokenKind::Constant);
            } else if TYPES.contains(&word) || is_pascal_type(word) {
                push_span(&mut out, start..i, TokenKind::Type);
            } else if next_non_space(bytes, i) == Some(b'(') {
                push_span(&mut out, start..i, TokenKind::Function);
            } else {
                push_span(&mut out, start..i, TokenKind::Plain);
            }
            continue;
        }
        if is_operator_byte(b) {
            push_span(&mut out, i..i + 1, TokenKind::Operator);
            i += 1;
        } else if b.is_ascii_punctuation() {
            push_span(&mut out, i..i + 1, TokenKind::Punctuation);
            i += 1;
        } else {
            let next = step_utf8(line, i);
            push_span(&mut out, i..next, TokenKind::Plain);
            i = next;
        }
    }
    (out, state)
}

fn match_rust_raw_string_open(bytes: &[u8], start: usize) -> Option<(usize, u8)> {
    let mut i = start;
    if bytes.get(i) == Some(&b'b') {
        i += 1;
    }
    if bytes.get(i) != Some(&b'r') {
        return None;
    }
    i += 1;
    let hashes = bytes[i..].iter().take_while(|&&b| b == b'#').count();
    i += hashes;
    if bytes.get(i) != Some(&b'"') {
        return None;
    }
    Some((i + 1, hashes.min(u8::MAX as usize) as u8))
}

fn scan_rust_char(line: &str, start: usize) -> Option<usize> {
    let bytes = line.as_bytes();
    let mut i = start + 1;
    if i >= bytes.len() {
        return None;
    }
    if bytes[i] == b'\\' {
        i += 2;
        while i < bytes.len() && bytes[i] != b'\'' && i - start <= 10 {
            i += 1;
        }
    } else {
        i = step_utf8(line, i);
    }
    (bytes.get(i) == Some(&b'\'')).then_some(i + 1)
}

// ---- 2 & 3. TypeScript & JavaScript ----

fn lex_ts_js_line(line: &str, start_state: LexerState, is_ts: bool) -> (Vec<HighlightSpan>, LexerState) {
    const DECL_KEYWORDS: &[&str] = &[
        "async", "class", "const", "constructor", "debugger", "default", "delete", "enum", "export", "extends",
        "from", "function", "get", "import", "in", "instanceof", "let", "new", "of", "set", "static", "super",
        "this", "typeof", "var", "void",
    ];
    const TS_DECL_KEYWORDS: &[&str] = &[
        "abstract", "as", "declare", "implements", "infer", "interface", "is", "keyof", "module", "namespace",
        "override", "private", "protected", "public", "readonly", "satisfies", "type",
    ];
    const CTRL_KEYWORDS: &[&str] = &[
        "await", "break", "case", "catch", "continue", "do", "else", "finally", "for", "if", "return", "switch",
        "throw", "try", "while", "with", "yield",
    ];
    const CONSTANTS: &[&str] = &["true", "false", "null", "undefined", "NaN", "Infinity"];
    const TS_TYPES: &[&str] = &[
        "any", "bigint", "boolean", "never", "number", "object", "string", "symbol", "unknown", "void",
        "Promise", "Array", "Record", "Partial", "Required", "Readonly", "Map", "Set", "Date", "Error",
    ];

    let bytes = line.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    let mut state = start_state;

    match state {
        LexerState::BlockComment { depth } => {
            let (end, next) = scan_block_comment_in_line(bytes, 0, depth, false);
            push_span(&mut out, 0..end, TokenKind::Comment);
            i = end;
            state = next;
        }
        LexerState::TemplateString => {
            let (end, next) = scan_template_string_in_line(bytes, 0);
            push_span(&mut out, 0..end, TokenKind::String);
            i = end;
            state = next;
        }
        _ => state = LexerState::Normal,
    }

    while i < bytes.len() {
        let b = bytes[i];
        if b.is_ascii_whitespace() {
            let start = i;
            while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            push_span(&mut out, start..i, TokenKind::Plain);
            continue;
        }
        if b == b'/' && i + 1 < bytes.len() {
            if bytes[i + 1] == b'/' {
                push_span(&mut out, i..bytes.len(), TokenKind::Comment);
                return (out, LexerState::Normal);
            }
            if bytes[i + 1] == b'*' {
                let kind = if bytes.get(i + 2) == Some(&b'*') { TokenKind::DocComment } else { TokenKind::Comment };
                let (end, next) = scan_block_comment_in_line(bytes, i + 2, 1, false);
                push_span(&mut out, i..end, kind);
                i = end;
                state = next;
                continue;
            }
        }
        if b == b'@' && i + 1 < bytes.len() && is_ident_start(bytes[i + 1]) {
            let start = i;
            i += 2;
            while i < bytes.len() && (is_ident_continue(bytes[i]) || bytes[i] == b'.') {
                i += 1;
            }
            push_span(&mut out, start..i, TokenKind::Macro);
            continue;
        }
        if b == b'`' {
            let (end, next) = scan_template_string_in_line(bytes, i + 1);
            push_span(&mut out, i..end, TokenKind::String);
            i = end;
            state = next;
            continue;
        }
        if b == b'"' || b == b'\'' {
            let end = scan_quoted_single_line(bytes, i, b);
            push_span(&mut out, i..end, TokenKind::String);
            i = end;
            continue;
        }
        if b.is_ascii_digit() {
            let end = scan_number(bytes, i);
            push_span(&mut out, i..end, TokenKind::Number);
            i = end;
            continue;
        }
        if is_ident_start(b) || b == b'$' {
            let start = i;
            i += 1;
            while i < bytes.len() && (is_ident_continue(bytes[i]) || bytes[i] == b'$') {
                i += 1;
            }
            let word = &line[start..i];
            if CTRL_KEYWORDS.contains(&word) {
                push_span(&mut out, start..i, TokenKind::ControlKeyword);
            } else if DECL_KEYWORDS.contains(&word) || (is_ts && TS_DECL_KEYWORDS.contains(&word)) {
                push_span(&mut out, start..i, TokenKind::Keyword);
            } else if CONSTANTS.contains(&word) || is_screaming_const(word) {
                push_span(&mut out, start..i, TokenKind::Constant);
            } else if (is_ts && TS_TYPES.contains(&word)) || is_pascal_type(word) {
                push_span(&mut out, start..i, TokenKind::Type);
            } else if next_non_space(bytes, i) == Some(b'(') {
                push_span(&mut out, start..i, TokenKind::Function);
            } else if next_non_space(bytes, i) == Some(b':') && bytes.get(i + 1) != Some(&b':') {
                push_span(&mut out, start..i, TokenKind::Property);
            } else {
                push_span(&mut out, start..i, TokenKind::Plain);
            }
            continue;
        }
        if is_operator_byte(b) {
            push_span(&mut out, i..i + 1, TokenKind::Operator);
            i += 1;
        } else if b.is_ascii_punctuation() {
            push_span(&mut out, i..i + 1, TokenKind::Punctuation);
            i += 1;
        } else {
            let next = step_utf8(line, i);
            push_span(&mut out, i..next, TokenKind::Plain);
            i = next;
        }
    }
    (out, state)
}

pub(crate) fn scan_template_string_in_line(bytes: &[u8], mut i: usize) -> (usize, LexerState) {
    while i < bytes.len() {
        if bytes[i] == b'\\' && i + 1 < bytes.len() {
            i += 2;
            continue;
        }
        if bytes[i] == b'`' {
            return (i + 1, LexerState::Normal);
        }
        i += 1;
    }
    (bytes.len(), LexerState::TemplateString)
}

// ---- 4. JSON / JSONC ----

fn lex_json_line(line: &str, start_state: LexerState) -> (Vec<HighlightSpan>, LexerState) {
    let bytes = line.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    let mut state = start_state;

    if let LexerState::BlockComment { depth } = state {
        let (end, next) = scan_block_comment_in_line(bytes, 0, depth, false);
        push_span(&mut out, 0..end, TokenKind::Comment);
        i = end;
        state = next;
    } else {
        state = LexerState::Normal;
    }

    while i < bytes.len() {
        let b = bytes[i];
        if b.is_ascii_whitespace() {
            let start = i;
            while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            push_span(&mut out, start..i, TokenKind::Plain);
        } else if b == b'/' && bytes.get(i + 1) == Some(&b'/') {
            push_span(&mut out, i..bytes.len(), TokenKind::Comment);
            return (out, LexerState::Normal);
        } else if b == b'/' && bytes.get(i + 1) == Some(&b'*') {
            let (end, next) = scan_block_comment_in_line(bytes, i + 2, 1, false);
            push_span(&mut out, i..end, TokenKind::Comment);
            i = end;
            state = next;
        } else if b == b'"' {
            let end = scan_quoted_single_line(bytes, i, b'"');
            let kind = if next_non_space(bytes, end) == Some(b':') { TokenKind::Property } else { TokenKind::String };
            push_span(&mut out, i..end, kind);
            i = end;
        } else if b.is_ascii_digit() || (b == b'-' && bytes.get(i + 1).is_some_and(u8::is_ascii_digit)) {
            let start = i;
            if b == b'-' {
                i += 1;
            }
            let end = scan_number(bytes, i);
            push_span(&mut out, start..end, TokenKind::Number);
            i = end;
        } else if is_ident_start(b) {
            let start = i;
            i += 1;
            while i < bytes.len() && is_ident_continue(bytes[i]) {
                i += 1;
            }
            let kind = if matches!(&line[start..i], "true" | "false" | "null") { TokenKind::Constant } else { TokenKind::Plain };
            push_span(&mut out, start..i, kind);
        } else if b.is_ascii_punctuation() {
            push_span(&mut out, i..i + 1, TokenKind::Punctuation);
            i += 1;
        } else {
            let next = step_utf8(line, i);
            push_span(&mut out, i..next, TokenKind::Plain);
            i = next;
        }
    }
    (out, state)
}

// ---- 5. TOML ----

fn lex_toml_line(line: &str, start_state: LexerState) -> (Vec<HighlightSpan>, LexerState) {
    let bytes = line.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    let mut state = start_state;

    if let LexerState::TripleQuote { quote } = state {
        let (end, next) = scan_triple_quote_in_line(bytes, 0, quote);
        push_span(&mut out, 0..end, TokenKind::String);
        i = end;
        state = next;
    } else {
        state = LexerState::Normal;
    }

    if state == LexerState::Normal && i == 0 {
        while i < bytes.len() && matches!(bytes[i], b' ' | b'\t') {
            i += 1;
        }
        push_span(&mut out, 0..i, TokenKind::Plain);
        if i < bytes.len() && bytes[i] == b'#' {
            push_span(&mut out, i..bytes.len(), TokenKind::Comment);
            return (out, LexerState::Normal);
        }
        if i < bytes.len() && bytes[i] == b'[' {
            let comment = find_toml_comment(bytes, i);
            if let Some(close) = line[..comment].rfind(']') {
                push_span(&mut out, i..close + 1, TokenKind::Section);
                push_span(&mut out, close + 1..comment, TokenKind::Plain);
            } else {
                push_span(&mut out, i..comment, TokenKind::Section);
            }
            push_span(&mut out, comment..bytes.len(), TokenKind::Comment);
            return (out, LexerState::Normal);
        }
        if let Some(eq) = find_toml_unquoted_eq(bytes, i) {
            let key_end = i + line[i..eq].trim_end().len();
            push_span(&mut out, i..key_end, TokenKind::Property);
            push_span(&mut out, key_end..eq, TokenKind::Plain);
            push_span(&mut out, eq..eq + 1, TokenKind::Operator);
            i = eq + 1;
        }
    }

    while i < bytes.len() {
        let b = bytes[i];
        if b.is_ascii_whitespace() {
            let start = i;
            while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            push_span(&mut out, start..i, TokenKind::Plain);
        } else if b == b'#' {
            push_span(&mut out, i..bytes.len(), TokenKind::Comment);
            return (out, LexerState::Normal);
        } else if (b == b'"' || b == b'\'') && bytes.get(i + 1) == Some(&b) && bytes.get(i + 2) == Some(&b) {
            let (end, next) = scan_triple_quote_in_line(bytes, i + 3, b);
            push_span(&mut out, i..end, TokenKind::String);
            i = end;
            state = next;
        } else if b == b'"' || b == b'\'' {
            let end = scan_quoted_single_line(bytes, i, b);
            push_span(&mut out, i..end, TokenKind::String);
            i = end;
        } else if b.is_ascii_digit() || (matches!(b, b'+' | b'-') && bytes.get(i + 1).is_some_and(u8::is_ascii_digit)) {
            let start = i;
            if matches!(b, b'+' | b'-') {
                i += 1;
            }
            i = scan_number(bytes, i);
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || matches!(bytes[i], b'-' | b':' | b'.')) {
                i += 1;
            }
            push_span(&mut out, start..i, TokenKind::Number);
        } else if is_ident_start(b) {
            let start = i;
            i += 1;
            while i < bytes.len() && (is_ident_continue(bytes[i]) || bytes[i] == b'-') {
                i += 1;
            }
            let word = &line[start..i];
            let kind = if matches!(word, "true" | "false" | "inf" | "nan") {
                TokenKind::Constant
            } else if next_non_space(bytes, i) == Some(b'=') {
                TokenKind::Property
            } else {
                TokenKind::Plain
            };
            push_span(&mut out, start..i, kind);
        } else if b.is_ascii_punctuation() {
            push_span(&mut out, i..i + 1, TokenKind::Punctuation);
            i += 1;
        } else {
            let next = step_utf8(line, i);
            push_span(&mut out, i..next, TokenKind::Plain);
            i = next;
        }
    }
    (out, state)
}

fn find_toml_comment(bytes: &[u8], mut i: usize) -> usize {
    while i < bytes.len() {
        match bytes[i] {
            b'"' | b'\'' => i = scan_quoted_single_line(bytes, i, bytes[i]),
            b'#' => return i,
            _ => i += 1,
        }
    }
    bytes.len()
}

fn find_toml_unquoted_eq(bytes: &[u8], mut i: usize) -> Option<usize> {
    while i < bytes.len() {
        match bytes[i] {
            b'=' => return Some(i),
            b'"' | b'\'' => i = scan_quoted_single_line(bytes, i, bytes[i]),
            b'#' => return None,
            _ => i += 1,
        }
    }
    None
}

// ---- 6. Python ----

fn lex_python_line(line: &str, start_state: LexerState) -> (Vec<HighlightSpan>, LexerState) {
    const DECL_KEYWORDS: &[&str] = &[
        "and", "as", "async", "class", "def", "del", "from", "global", "import", "in", "is", "lambda", "nonlocal",
        "not", "or", "pass", "type",
    ];
    const CTRL_KEYWORDS: &[&str] = &[
        "assert", "await", "break", "case", "continue", "elif", "else", "except", "finally", "for", "if", "match",
        "raise", "return", "try", "while", "with", "yield",
    ];
    const CONSTANTS: &[&str] = &["True", "False", "None", "self", "cls"];
    const BUILTINS: &[&str] = &[
        "int", "float", "str", "bool", "bytes", "list", "dict", "set", "tuple", "object", "Any", "Optional", "List",
        "Dict", "Tuple", "Union", "Callable", "Sequence",
    ];

    let bytes = line.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    let mut state = start_state;

    if let LexerState::TripleQuote { quote } = state {
        let (end, next) = scan_triple_quote_in_line(bytes, 0, quote);
        push_span(&mut out, 0..end, TokenKind::String);
        i = end;
        state = next;
    } else {
        state = LexerState::Normal;
    }

    let mut expect_def_name = false;
    let mut expect_class_name = false;

    while i < bytes.len() {
        let b = bytes[i];
        if b.is_ascii_whitespace() {
            let start = i;
            while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            push_span(&mut out, start..i, TokenKind::Plain);
            continue;
        }
        if b == b'#' {
            push_span(&mut out, i..bytes.len(), TokenKind::Comment);
            return (out, LexerState::Normal);
        }
        if b == b'@' && i + 1 < bytes.len() && is_ident_start(bytes[i + 1]) {
            let start = i;
            i += 2;
            while i < bytes.len() && (is_ident_continue(bytes[i]) || bytes[i] == b'.') {
                i += 1;
            }
            push_span(&mut out, start..i, TokenKind::Macro);
            continue;
        }
        // 字符串前缀（f/r/b/u 组合）+ 三引号或单引号
        if let Some((quote_pos, quote)) = match_python_string_prefix(bytes, i) {
            if bytes.get(quote_pos + 1) == Some(&quote) && bytes.get(quote_pos + 2) == Some(&quote) {
                let (end, next) = scan_triple_quote_in_line(bytes, quote_pos + 3, quote);
                push_span(&mut out, i..end, TokenKind::String);
                i = end;
                state = next;
            } else {
                let end = scan_quoted_single_line(bytes, quote_pos, quote);
                push_span(&mut out, i..end, TokenKind::String);
                i = end;
            }
            continue;
        }
        if b == b'"' || b == b'\'' {
            if bytes.get(i + 1) == Some(&b) && bytes.get(i + 2) == Some(&b) {
                let (end, next) = scan_triple_quote_in_line(bytes, i + 3, b);
                push_span(&mut out, i..end, TokenKind::String);
                i = end;
                state = next;
            } else {
                let end = scan_quoted_single_line(bytes, i, b);
                push_span(&mut out, i..end, TokenKind::String);
                i = end;
            }
            continue;
        }
        if b.is_ascii_digit() {
            let end = scan_number(bytes, i);
            push_span(&mut out, i..end, TokenKind::Number);
            i = end;
            continue;
        }
        if is_ident_start(b) {
            let start = i;
            i += 1;
            while i < bytes.len() && is_ident_continue(bytes[i]) {
                i += 1;
            }
            let word = &line[start..i];
            let kind = if expect_def_name {
                expect_def_name = false;
                TokenKind::Function
            } else if expect_class_name {
                expect_class_name = false;
                TokenKind::Type
            } else if CTRL_KEYWORDS.contains(&word) {
                TokenKind::ControlKeyword
            } else if DECL_KEYWORDS.contains(&word) {
                if word == "def" {
                    expect_def_name = true;
                } else if word == "class" {
                    expect_class_name = true;
                }
                TokenKind::Keyword
            } else if CONSTANTS.contains(&word) || is_screaming_const(word) {
                TokenKind::Constant
            } else if BUILTINS.contains(&word) || is_pascal_type(word) {
                TokenKind::Type
            } else if next_non_space(bytes, i) == Some(b'(') {
                TokenKind::Function
            } else {
                TokenKind::Plain
            };
            push_span(&mut out, start..i, kind);
            continue;
        }
        if is_operator_byte(b) {
            push_span(&mut out, i..i + 1, TokenKind::Operator);
            i += 1;
        } else if b.is_ascii_punctuation() {
            push_span(&mut out, i..i + 1, TokenKind::Punctuation);
            i += 1;
        } else {
            let next = step_utf8(line, i);
            push_span(&mut out, i..next, TokenKind::Plain);
            i = next;
        }
    }
    (out, state)
}

fn match_python_string_prefix(bytes: &[u8], start: usize) -> Option<(usize, u8)> {
    let mut i = start;
    let mut len = 0;
    while i < bytes.len() && len < 2 && matches!(bytes[i], b'f' | b'F' | b'r' | b'R' | b'b' | b'B' | b'u' | b'U') {
        i += 1;
        len += 1;
    }
    if len > 0 && matches!(bytes.get(i), Some(b'"' | b'\'')) {
        Some((i, bytes[i]))
    } else {
        None
    }
}

// ---- 7. SQL ----

fn lex_sql_line(line: &str, start_state: LexerState) -> (Vec<HighlightSpan>, LexerState) {
    const KEYWORDS: &[&str] = &[
        "ALL", "ALTER", "AND", "AS", "ASC", "BETWEEN", "BY", "CASE", "CREATE", "DEFAULT", "DELETE", "DESC",
        "DISTINCT", "DROP", "ELSE", "END", "EXISTS", "FROM", "GROUP", "HAVING", "IN", "INDEX", "INNER", "INSERT",
        "INTO", "IS", "JOIN", "KEY", "LEFT", "LIKE", "LIMIT", "NOT", "OFFSET", "ON", "OR", "ORDER", "OUTER",
        "OVER", "PARTITION", "PRIMARY", "RETURNING", "RIGHT", "SELECT", "SET", "TABLE", "THEN", "UNION", "UNIQUE",
        "UPDATE", "VALUES", "WHEN", "WHERE", "WITH",
    ];
    const FUNCTIONS: &[&str] = &["AVG", "COALESCE", "COUNT", "DENSE_RANK", "LOWER", "MAX", "MIN", "NOW", "RANK", "ROW_NUMBER", "SUM", "UPPER"];
    const TYPES: &[&str] = &["BIGINT", "BOOLEAN", "DATE", "DECIMAL", "INT", "INTEGER", "JSONB", "NUMERIC", "TEXT", "TIMESTAMP", "UUID", "VARCHAR"];
    const CONSTANTS: &[&str] = &["TRUE", "FALSE", "NULL"];

    let bytes = line.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    let mut state = start_state;

    if let LexerState::BlockComment { depth } = state {
        let (end, next) = scan_block_comment_in_line(bytes, 0, depth, false);
        push_span(&mut out, 0..end, TokenKind::Comment);
        i = end;
        state = next;
    } else {
        state = LexerState::Normal;
    }

    while i < bytes.len() {
        let b = bytes[i];
        if b.is_ascii_whitespace() {
            let start = i;
            while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            push_span(&mut out, start..i, TokenKind::Plain);
        } else if b == b'-' && bytes.get(i + 1) == Some(&b'-') {
            push_span(&mut out, i..bytes.len(), TokenKind::Comment);
            return (out, LexerState::Normal);
        } else if b == b'/' && bytes.get(i + 1) == Some(&b'*') {
            let (end, next) = scan_block_comment_in_line(bytes, i + 2, 1, false);
            push_span(&mut out, i..end, TokenKind::Comment);
            i = end;
            state = next;
        } else if b == b'\'' || b == b'"' {
            let end = scan_quoted_single_line(bytes, i, b);
            push_span(&mut out, i..end, if b == b'\'' { TokenKind::String } else { TokenKind::Property });
            i = end;
        } else if b.is_ascii_digit() {
            let end = scan_number(bytes, i);
            push_span(&mut out, i..end, TokenKind::Number);
            i = end;
        } else if is_ident_start(b) {
            let start = i;
            i += 1;
            while i < bytes.len() && is_ident_continue(bytes[i]) {
                i += 1;
            }
            let upper = line[start..i].to_ascii_uppercase();
            let kind = if CONSTANTS.contains(&upper.as_str()) {
                TokenKind::Constant
            } else if KEYWORDS.contains(&upper.as_str()) {
                TokenKind::Keyword
            } else if TYPES.contains(&upper.as_str()) {
                TokenKind::Type
            } else if FUNCTIONS.contains(&upper.as_str()) || next_non_space(bytes, i) == Some(b'(') {
                TokenKind::Function
            } else {
                TokenKind::Plain
            };
            push_span(&mut out, start..i, kind);
        } else if is_operator_byte(b) {
            push_span(&mut out, i..i + 1, TokenKind::Operator);
            i += 1;
        } else if b.is_ascii_punctuation() {
            push_span(&mut out, i..i + 1, TokenKind::Punctuation);
            i += 1;
        } else {
            let next = step_utf8(line, i);
            push_span(&mut out, i..next, TokenKind::Plain);
            i = next;
        }
    }
    (out, state)
}

// ---- 8. Markdown ----

fn lex_markdown_line(line: &str, start_state: LexerState) -> (Vec<HighlightSpan>, LexerState) {
    let trimmed = line.trim_start_matches([' ', '\t']);
    let indent = line.len() - trimmed.len();
    let bytes = line.as_bytes();

    // 围栏代码块内部或关闭
    if let LexerState::MarkdownCodeFence { marker, count } = start_state {
        let tbytes = trimmed.as_bytes();
        let fence_len = tbytes.iter().take_while(|&&b| b == marker).count();
        if fence_len >= usize::from(count) && trimmed[fence_len..].trim().is_empty() {
            return (vec![HighlightSpan { range: 0..line.len(), kind: TokenKind::Section }], LexerState::Normal);
        }
        return (vec![HighlightSpan { range: 0..line.len(), kind: TokenKind::String }], start_state);
    }

    // 围栏代码块开始
    if let Some(&first) = trimmed.as_bytes().first().filter(|&&b| b == b'`' || b == b'~') {
        let fence_len = trimmed.as_bytes().iter().take_while(|&&b| b == first).count();
        if fence_len >= 3 {
            let next = LexerState::MarkdownCodeFence { marker: first, count: fence_len.min(u8::MAX as usize) as u8 };
            return (vec![HighlightSpan { range: 0..line.len(), kind: TokenKind::Section }], next);
        }
    }

    // 标题
    if trimmed.starts_with('#') {
        let hashes = trimmed.bytes().take_while(|&b| b == b'#').count();
        if hashes <= 6 && trimmed.as_bytes().get(hashes).is_none_or(|&b| b == b' ' || b == b'\t') {
            return (vec![HighlightSpan { range: 0..line.len(), kind: TokenKind::Heading }], LexerState::Normal);
        }
    }

    // 引用行
    if trimmed.starts_with('>') {
        return (vec![HighlightSpan { range: 0..line.len(), kind: TokenKind::Comment }], LexerState::Normal);
    }

    let mut out = Vec::new();
    let mut i = 0;
    if indent > 0 {
        push_span(&mut out, 0..indent, TokenKind::Plain);
        i = indent;
    }

    // 无序列表项标记
    if matches!(bytes.get(i), Some(b'-' | b'*' | b'+')) && bytes.get(i + 1) == Some(&b' ') {
        push_span(&mut out, i..i + 1, TokenKind::Keyword);
        i += 1;
    }

    while i < bytes.len() {
        let b = bytes[i];
        if b == b'`' {
            let start = i;
            let ticks = bytes[i..].iter().take_while(|&&c| c == b'`').count();
            i += ticks;
            while i < bytes.len() {
                if bytes[i] == b'`' {
                    let close = bytes[i..].iter().take_while(|&&c| c == b'`').count();
                    if close == ticks {
                        i += close;
                        break;
                    }
                    i += close;
                } else {
                    i += 1;
                }
            }
            push_span(&mut out, start..i, TokenKind::Macro);
        } else if b == b'[' {
            let start = i;
            if let Some(close_bracket) = line[i + 1..].find(']') {
                let mid = i + 1 + close_bracket;
                if bytes.get(mid + 1) == Some(&b'(')
                    && let Some(close_paren) = line[mid + 2..].find(')')
                {
                    let end = mid + 2 + close_paren + 1;
                    push_span(&mut out, start..mid + 1, TokenKind::Function);
                    push_span(&mut out, mid + 1..end, TokenKind::String);
                    i = end;
                    continue;
                }
            }
            push_span(&mut out, i..i + 1, TokenKind::Punctuation);
            i += 1;
        } else if (b == b'*' || b == b'_') && bytes.get(i + 1) == Some(&b) {
            let start = i;
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b && bytes[i + 1] == b) {
                i += 1;
            }
            if i + 1 < bytes.len() {
                i += 2;
            } else {
                i = bytes.len();
            }
            push_span(&mut out, start..i, TokenKind::Keyword);
        } else {
            let next = step_utf8(line, i);
            push_span(&mut out, i..next, TokenKind::Plain);
            i = next;
        }
    }

    (out, LexerState::Normal)
}
