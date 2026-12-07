//! 按行词法的另外几种：YAML、Shell、标记（XML、SVG）、样式表、差异、通用的类 C 语言。
//! 原来在组件包的 Markdown 代码块里，按整段切分；搬过来改成按行、带跨行状态，和编辑器用同一套

use crate::lex::{
    is_ident_continue, is_ident_start, is_pascal_type, next_non_space, push_span, scan_block_comment_in_line, scan_number, scan_quoted_single_line,
    scan_template_string_in_line, step_utf8,
};
use crate::{HighlightSpan, LexerState, TokenKind};

type Line = (Vec<HighlightSpan>, LexerState);

/// 从 `i` 起连续的空白
fn whitespace(bytes: &[u8], mut i: usize) -> usize {
    while i < bytes.len() && bytes[i].is_ascii_whitespace() {
        i += 1;
    }
    i
}

// ---- YAML ----

pub(crate) fn lex_yaml_line(line: &str) -> Line {
    let bytes = line.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() && matches!(bytes[i], b' ' | b'\t') {
        i += 1;
    }
    push_span(&mut out, 0..i, TokenKind::Plain);
    if bytes.get(i) == Some(&b'#') {
        push_span(&mut out, i..bytes.len(), TokenKind::Comment);
        return (out, LexerState::Normal);
    }
    // 列表项的 `- `
    if bytes.get(i) == Some(&b'-') && bytes.get(i + 1).is_none_or(|&c| matches!(c, b' ' | b'\t')) {
        push_span(&mut out, i..i + 1, TokenKind::Punctuation);
        let end = whitespace(bytes, i + 1);
        push_span(&mut out, i + 1..end, TokenKind::Plain);
        i = end;
    }
    if let Some(colon) = find_yaml_colon(bytes, i) {
        push_span(&mut out, i..colon, TokenKind::Property);
        push_span(&mut out, colon..colon + 1, TokenKind::Punctuation);
        i = colon + 1;
    }
    yaml_value(line, i, &mut out);
    (out, LexerState::Normal)
}

/// 键后面的 `:`（后面是空白或行尾，不在引号里）
fn find_yaml_colon(bytes: &[u8], start: usize) -> Option<usize> {
    let mut i = start;
    while i < bytes.len() {
        match bytes[i] {
            b'"' | b'\'' => i = scan_quoted_single_line(bytes, i, bytes[i]),
            b'#' => return None,
            b':' if bytes.get(i + 1).is_none_or(|&c| matches!(c, b' ' | b'\t')) => return (i > start).then_some(i),
            _ => i += 1,
        }
    }
    None
}

/// 值：字符串、数字、`true` 这类常量、行尾注释
fn yaml_value(line: &str, mut i: usize, out: &mut Vec<HighlightSpan>) {
    let bytes = line.as_bytes();
    while i < bytes.len() {
        let b = bytes[i];
        if b.is_ascii_whitespace() {
            let end = whitespace(bytes, i);
            push_span(out, i..end, TokenKind::Plain);
            i = end;
        } else if b == b'#' && (i == 0 || bytes[i - 1].is_ascii_whitespace()) {
            push_span(out, i..bytes.len(), TokenKind::Comment);
            return;
        } else if b == b'"' || b == b'\'' {
            let end = scan_quoted_single_line(bytes, i, b);
            push_span(out, i..end, TokenKind::String);
            i = end;
        } else if b.is_ascii_digit() || (b == b'-' && bytes.get(i + 1).is_some_and(u8::is_ascii_digit)) {
            let end = scan_number(bytes, i + usize::from(b == b'-'));
            push_span(out, i..end, TokenKind::Number);
            i = end;
        } else if b.is_ascii_alphabetic() {
            let start = i;
            while i < bytes.len() && !bytes[i].is_ascii_whitespace() && !matches!(bytes[i], b',' | b']' | b'}' | b'#') {
                i += 1;
            }
            let word = &line[start..i];
            let kind = if matches!(word, "true" | "false" | "null" | "yes" | "no" | "on" | "off" | "~") { TokenKind::Constant } else { TokenKind::Plain };
            push_span(out, start..i, kind);
        } else if b.is_ascii_punctuation() {
            push_span(out, i..i + 1, TokenKind::Punctuation);
            i += 1;
        } else {
            let next = step_utf8(line, i);
            push_span(out, i..next, TokenKind::Plain);
            i = next;
        }
    }
}

// ---- Shell ----

pub(crate) fn lex_shell_line(line: &str) -> Line {
    // 只在命令的位置才算关键字：`cli export` 里的子命令不染
    const CONTROL: &[&str] = &["if", "else", "elif", "fi", "for", "while", "until", "case", "esac", "return"];
    const DECLARE: &[&str] = &["export", "local", "function", "set", "unset", "readonly"];
    const CLAUSE: &[&str] = &["then", "in", "do", "done"];
    let bytes = line.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    let mut expect_cmd = true;
    while i < bytes.len() {
        let b = bytes[i];
        if b.is_ascii_whitespace() {
            let end = whitespace(bytes, i);
            push_span(&mut out, i..end, TokenKind::Plain);
            i = end;
        } else if b == b'#' {
            push_span(&mut out, i..bytes.len(), TokenKind::Comment);
            break;
        } else if b == b'"' || b == b'\'' {
            let end = scan_quoted_single_line(bytes, i, b);
            push_span(&mut out, i..end, TokenKind::String);
            expect_cmd = false;
            i = end;
        } else if b == b'$' {
            let start = i;
            i += 1;
            if bytes.get(i) == Some(&b'{') {
                while i < bytes.len() && bytes[i] != b'}' {
                    i += 1;
                }
                i = (i + 1).min(bytes.len());
            } else {
                while i < bytes.len() && is_ident_continue(bytes[i]) {
                    i += 1;
                }
            }
            push_span(&mut out, start..i, TokenKind::Macro);
            expect_cmd = false;
        } else if matches!(b, b'|' | b';' | b'&') {
            let start = i;
            while i < bytes.len() && bytes[i] == b {
                i += 1;
            }
            push_span(&mut out, start..i, TokenKind::Operator);
            expect_cmd = true;
        } else if b == b'-' && bytes.get(i + 1).is_some_and(|c| c.is_ascii_alphanumeric() || *c == b'-') {
            let start = i;
            i += 1;
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || matches!(bytes[i], b'-' | b'_')) {
                i += 1;
            }
            push_span(&mut out, start..i, TokenKind::Property);
            expect_cmd = false;
        } else if b.is_ascii_digit() && !expect_cmd {
            let end = scan_number(bytes, i);
            push_span(&mut out, i..end, TokenKind::Number);
            i = end;
        } else {
            let start = i;
            while i < bytes.len() && !bytes[i].is_ascii_whitespace() && !matches!(bytes[i], b'|' | b';' | b'&' | b'"' | b'\'' | b'#' | b'$') {
                i += 1;
            }
            if i == start {
                let next = step_utf8(line, i);
                push_span(&mut out, i..next, TokenKind::Plain);
                i = next;
                continue;
            }
            let word = &line[start..i];
            let kind = if CLAUSE.contains(&word) {
                expect_cmd = matches!(word, "then" | "do");
                TokenKind::ControlKeyword
            } else if expect_cmd && CONTROL.contains(&word) {
                expect_cmd = matches!(word, "if" | "elif" | "else" | "while" | "until");
                TokenKind::ControlKeyword
            } else if expect_cmd && DECLARE.contains(&word) {
                TokenKind::Keyword
            } else if expect_cmd {
                // `KEY=value`：设环境变量
                if let Some(eq) = word.find('=') {
                    push_span(&mut out, start..start + eq, TokenKind::Property);
                    push_span(&mut out, start + eq..start + eq + 1, TokenKind::Operator);
                    push_span(&mut out, start + eq + 1..i, TokenKind::String);
                    continue;
                }
                expect_cmd = false;
                TokenKind::Function
            } else {
                TokenKind::Plain
            };
            push_span(&mut out, start..i, kind);
        }
    }
    (out, LexerState::Normal)
}

// ---- 标记（XML、SVG） ----

pub(crate) fn lex_markup_line(line: &str, start_state: LexerState) -> Line {
    let bytes = line.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    if start_state == LexerState::MarkupComment {
        match line.find("-->") {
            Some(end) => {
                push_span(&mut out, 0..end + 3, TokenKind::Comment);
                i = end + 3;
            }
            None => return (vec![HighlightSpan { range: 0..bytes.len(), kind: TokenKind::Comment }], LexerState::MarkupComment),
        }
    }
    while i < bytes.len() {
        if bytes[i..].starts_with(b"<!--") {
            match line[i + 4..].find("-->") {
                Some(p) => {
                    push_span(&mut out, i..i + 4 + p + 3, TokenKind::Comment);
                    i += 4 + p + 3;
                }
                None => {
                    push_span(&mut out, i..bytes.len(), TokenKind::Comment);
                    return (out, LexerState::MarkupComment);
                }
            }
        } else if bytes[i] == b'<' {
            let start = i;
            i += 1;
            if matches!(bytes.get(i), Some(b'/' | b'?' | b'!')) {
                i += 1;
            }
            push_span(&mut out, start..i, TokenKind::Punctuation);
            let name = i;
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || matches!(bytes[i], b'-' | b'_' | b':')) {
                i += 1;
            }
            push_span(&mut out, name..i, TokenKind::Section);
            i = markup_attributes(line, i, &mut out);
        } else {
            let next = step_utf8(line, i);
            push_span(&mut out, i..next, TokenKind::Plain);
            i = next;
        }
    }
    (out, LexerState::Normal)
}

/// 标签里的属性，到 `>` 为止（标签跨行时下一行的属性按普通文字）
fn markup_attributes(line: &str, mut i: usize, out: &mut Vec<HighlightSpan>) -> usize {
    let bytes = line.as_bytes();
    while i < bytes.len() && bytes[i] != b'>' {
        let b = bytes[i];
        if b.is_ascii_whitespace() {
            let end = whitespace(bytes, i);
            push_span(out, i..end, TokenKind::Plain);
            i = end;
        } else if b == b'"' || b == b'\'' {
            let end = scan_quoted_single_line(bytes, i, b);
            push_span(out, i..end, TokenKind::String);
            i = end;
        } else if matches!(b, b'/' | b'=' | b'?') {
            push_span(out, i..i + 1, TokenKind::Punctuation);
            i += 1;
        } else if b.is_ascii_alphabetic() || b == b'_' {
            let start = i;
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || matches!(bytes[i], b'-' | b'_' | b':')) {
                i += 1;
            }
            push_span(out, start..i, TokenKind::Property);
        } else {
            let next = step_utf8(line, i);
            push_span(out, i..next, TokenKind::Plain);
            i = next;
        }
    }
    if i < bytes.len() {
        push_span(out, i..i + 1, TokenKind::Punctuation);
        i += 1;
    }
    i
}

// ---- 样式表 ----

pub(crate) fn lex_style_line(line: &str, start_state: LexerState) -> Line {
    let bytes = line.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    if let LexerState::BlockComment { depth } = start_state {
        let (end, next) = scan_block_comment_in_line(bytes, 0, depth, false);
        push_span(&mut out, 0..end, TokenKind::Comment);
        if next != LexerState::Normal {
            return (out, next);
        }
        i = end;
    }
    while i < bytes.len() {
        let b = bytes[i];
        if b.is_ascii_whitespace() {
            let end = whitespace(bytes, i);
            push_span(&mut out, i..end, TokenKind::Plain);
            i = end;
        } else if b == b'/' && bytes.get(i + 1) == Some(&b'*') {
            let (end, next) = scan_block_comment_in_line(bytes, i + 2, 1, false);
            push_span(&mut out, i..end, TokenKind::Comment);
            if next != LexerState::Normal {
                return (out, next);
            }
            i = end;
        } else if b == b'"' || b == b'\'' {
            let end = scan_quoted_single_line(bytes, i, b);
            push_span(&mut out, i..end, TokenKind::String);
            i = end;
        } else if b == b'@' || b == b'$' {
            // `@media` 这类规则是关键字，`$accent` 这类变量当宏染
            let start = i;
            i += 1;
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || matches!(bytes[i], b'-' | b'_')) {
                i += 1;
            }
            push_span(&mut out, start..i, if b == b'@' { TokenKind::Keyword } else { TokenKind::Macro });
        } else if b == b'#' && bytes.get(i + 1).is_some_and(u8::is_ascii_hexdigit) {
            let start = i;
            i += 1;
            while i < bytes.len() && bytes[i].is_ascii_hexdigit() {
                i += 1;
            }
            push_span(&mut out, start..i, TokenKind::Number);
        } else if b.is_ascii_digit() {
            let mut end = scan_number(bytes, i);
            while end < bytes.len() && (bytes[end].is_ascii_alphabetic() || bytes[end] == b'%') {
                end += 1;
            }
            push_span(&mut out, i..end, TokenKind::Number);
            i = end;
        } else if b.is_ascii_alphabetic() || b == b'-' || b == b'_' {
            let start = i;
            i += 1;
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || matches!(bytes[i], b'-' | b'_')) {
                i += 1;
            }
            let kind = match next_non_space(bytes, i) {
                Some(b':') => TokenKind::Property,
                Some(b'(') => TokenKind::Function,
                _ => TokenKind::Plain,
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
    (out, LexerState::Normal)
}

// ---- 差异 ----

pub(crate) fn lex_diff_line(line: &str) -> Line {
    let kind = if line.starts_with("@@") {
        TokenKind::Section
    } else if line.starts_with("+++") || line.starts_with("---") || line.starts_with("diff ") || line.starts_with("index ") {
        TokenKind::Comment
    } else if line.starts_with('+') {
        TokenKind::Added
    } else if line.starts_with('-') {
        TokenKind::Removed
    } else {
        TokenKind::Plain
    };
    (vec![HighlightSpan { range: 0..line.len(), kind }], LexerState::Normal)
}

// ---- 通用的类 C 语言 ----

pub(crate) fn lex_generic_line(line: &str, start_state: LexerState) -> Line {
    const CONTROL: &[&str] = &[
        "await", "break", "case", "catch", "continue", "default", "do", "elif", "else", "finally", "for", "goto", "if", "match", "return", "switch", "throw", "try", "when",
        "while", "yield",
    ];
    const DECLARE: &[&str] = &[
        "as", "async", "class", "const", "def", "enum", "export", "extends", "extern", "final", "fn", "from", "fun", "func", "function", "impl", "import", "in", "interface",
        "is", "let", "module", "mut", "new", "package", "private", "protected", "pub", "public", "static", "struct", "super", "this", "self", "trait", "type", "typedef",
        "union", "using", "val", "var", "void", "where",
    ];
    const CONSTANTS: &[&str] = &["true", "false", "True", "False", "null", "nil", "none", "None", "nullptr", "undefined"];
    let bytes = line.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    match start_state {
        LexerState::BlockComment { depth } => {
            let (end, next) = scan_block_comment_in_line(bytes, 0, depth, false);
            push_span(&mut out, 0..end, TokenKind::Comment);
            if next != LexerState::Normal {
                return (out, next);
            }
            i = end;
        }
        LexerState::TemplateString => {
            let (end, next) = scan_template_string_in_line(bytes, 0);
            push_span(&mut out, 0..end, TokenKind::String);
            if next != LexerState::Normal {
                return (out, next);
            }
            i = end;
        }
        _ => {}
    }
    while i < bytes.len() {
        let b = bytes[i];
        if b.is_ascii_whitespace() {
            let end = whitespace(bytes, i);
            push_span(&mut out, i..end, TokenKind::Plain);
            i = end;
        } else if b == b'/' && bytes.get(i + 1) == Some(&b'/') {
            push_span(&mut out, i..bytes.len(), TokenKind::Comment);
            break;
        } else if b == b'/' && bytes.get(i + 1) == Some(&b'*') {
            let (end, next) = scan_block_comment_in_line(bytes, i + 2, 1, false);
            push_span(&mut out, i..end, TokenKind::Comment);
            if next != LexerState::Normal {
                return (out, next);
            }
            i = end;
        } else if b == b'#' {
            push_span(&mut out, i..bytes.len(), TokenKind::Comment);
            break;
        } else if b == b'`' {
            let (end, next) = scan_template_string_in_line(bytes, i + 1);
            push_span(&mut out, i..end, TokenKind::String);
            if next != LexerState::Normal {
                return (out, next);
            }
            i = end;
        } else if b == b'"' || b == b'\'' {
            let end = scan_quoted_single_line(bytes, i, b);
            push_span(&mut out, i..end, TokenKind::String);
            i = end;
        } else if b == b'@' && bytes.get(i + 1).is_some_and(|&c| is_ident_start(c)) {
            let start = i;
            i += 2;
            while i < bytes.len() && is_ident_continue(bytes[i]) {
                i += 1;
            }
            push_span(&mut out, start..i, TokenKind::Macro);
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
            let word = &line[start..i];
            let kind = if CONTROL.contains(&word) {
                TokenKind::ControlKeyword
            } else if DECLARE.contains(&word) {
                TokenKind::Keyword
            } else if CONSTANTS.contains(&word) {
                TokenKind::Constant
            } else if next_non_space(bytes, i) == Some(b'(') {
                // 后面跟括号的先当调用：`fmt.Println(..)` 首字母大写也是函数
                TokenKind::Function
            } else if is_pascal_type(word) {
                TokenKind::Type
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
    (out, LexerState::Normal)
}
