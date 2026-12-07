//! 代码格式化、语义高亮（Semantic Tokens）与代码折叠范围计算。
//!
//! 全部能力均做到对未闭合/输入中源码宽容，保留用户注释与原始 `.aur` 表面风格。

use markup_syntax::{SyntaxDialect, detect_dialect, schema};
use serde::Serialize;

use crate::position::TextIndex;
use crate::workspace::{DocKind, find_all_inline_styles};

/// LSP 语义记号图例顺序（与 `initialize` 能力声明严格一致）。
pub const SEMANTIC_TOKEN_TYPES: &[&str] = &[
    "keyword",    // 0: use, scoped, if, else, for, in, key, @import, @media, and
    "type",       // 1: 内置元素/控件标签（column, button, slider...）
    "class",      // 2: 样式类名（.card）与自定义组件（MyCard, kit::badge）
    "property",   // 3: 属性名（gap, background...）
    "event",      // 4: 事件名（on_click, on_change...）
    "variable",   // 5: 主题令牌与样式变量（$accent, $card_pad）
    "decorator",  // 6: 状态伪类与开放部位（:hover, ::thumb）
    "string",     // 7: 字符串字面量
    "number",     // 8: 数字与带单位尺寸、十六进制色值
    "comment",    // 9: 行注释与块注释
];

/// LSP 代码折叠区间。
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FoldingRange {
    /// 起始 0 起始行
    pub start_line: u32,
    /// 结束 0 起始行
    pub end_line: u32,
    /// 可选类型（`"comment"` / `"region"`）
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kind: Option<&'static str>,
}

/// 格式化一份 `.aur` 或 `.aurs` 文档，返回规整后的全文。
pub fn format_document(kind: DocKind, text: &str, tab_size: u32, insert_spaces: bool) -> String {
    let unit = if insert_spaces {
        " ".repeat(tab_size.clamp(1, 8) as usize)
    } else {
        "\t".to_owned()
    };
    match kind {
        DocKind::Aurs => format_brace_lines(text, &unit, true),
        DocKind::Aur => match detect_dialect(text).unwrap_or(SyntaxDialect::Block) {
            SyntaxDialect::Tag => format_tag_aur(text, &unit),
            SyntaxDialect::Block => format_brace_lines(text, &unit, false),
        },
        DocKind::Other => text.to_owned(),
    }
}

/// 通用花括号块语言缩进格式化（适用于 `.aurs` 与块表面 `.aur`，完整保留注释与空行节奏）。
fn format_brace_lines(text: &str, unit: &str, normalize_aurs_decl: bool) -> String {
    let mut out = String::with_capacity(text.len() + 32);
    let mut depth = 0usize;
    let mut in_block_comment = false;
    let mut prev_blank = false;

    for raw_line in text.lines() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() {
            if !out.is_empty() && !prev_blank {
                out.push('\n');
                prev_blank = true;
            }
            continue;
        }
        prev_blank = false;

        if in_block_comment {
            for _ in 0..depth {
                out.push_str(unit);
            }
            out.push_str(trimmed);
            out.push('\n');
            if trimmed.contains("*/") {
                in_block_comment = false;
            }
            continue;
        }

        // 先处理行首的闭括号 `}`，使 `}` 与对应的开行对齐
        let leading_closes = trimmed.chars().take_while(|&c| c == '}').count();
        depth = depth.saturating_sub(leading_closes);

        for _ in 0..depth {
            out.push_str(unit);
        }

        let formatted_line = if normalize_aurs_decl {
            normalize_aurs_line(trimmed)
        } else {
            trimmed.to_owned()
        };
        out.push_str(&formatted_line);
        out.push('\n');

        let (opens, closes, opens_comment) = scan_brace_delta(trimmed, leading_closes);
        depth = depth.saturating_add(opens).saturating_sub(closes);
        if opens_comment {
            in_block_comment = true;
        }
    }

    while out.ends_with("\n\n") {
        out.pop();
    }
    out
}

/// 规范单行 `.aurs` 声明（`prop:val;` -> `prop: val;`，`$v:1px;` -> `$v: 1px;`，规则头保留原样）。
fn normalize_aurs_line(trimmed: &str) -> String {
    if trimmed.starts_with("//") || trimmed.starts_with("/*") || trimmed.starts_with('@') || trimmed.ends_with('{') || trimmed.starts_with('}') {
        return trimmed.to_owned();
    }
    // 仅处理形如 `prop: value;` 或 `$var: value;` 的声明行（跳过选择器里含 `:` 的情况）
    if trimmed.ends_with(';')
        && let Some(colon) = trimmed.find(':')
    {
        let left = trimmed[..colon].trim();
        let right = trimmed[colon + 1..].trim();
        let valid_lhs = left
            .strip_prefix('$')
            .unwrap_or(left)
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_');
        if !left.is_empty() && valid_lhs && !right.is_empty() && !right.starts_with(':') {
            return format!("{left}: {right}");
        }
    }
    trimmed.to_owned()
}

fn scan_brace_delta(line: &str, skip_leading_closes: usize) -> (usize, usize, bool) {
    let bytes = line.as_bytes();
    let mut i = skip_leading_closes;
    let mut opens = 0usize;
    let mut closes = 0usize;
    let mut quote: Option<u8> = None;
    let mut in_comment = false;

    while i < bytes.len() {
        let b = bytes[i];
        if in_comment {
            if b == b'*' && bytes.get(i + 1) == Some(&b'/') {
                in_comment = false;
                i += 2;
                continue;
            }
            i += 1;
            continue;
        }
        if let Some(q) = quote {
            if b == b'\\' && i + 1 < bytes.len() {
                i += 2;
                continue;
            }
            if b == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        if b == b'/' && bytes.get(i + 1) == Some(&b'/') {
            break;
        }
        if b == b'/' && bytes.get(i + 1) == Some(&b'*') {
            in_comment = true;
            i += 2;
            continue;
        }
        if b == b'"' || b == b'\'' {
            quote = Some(b);
        } else if b == b'{' {
            opens += 1;
        } else if b == b'}' {
            if opens > 0 {
                opens -= 1;
            } else {
                closes += 1;
            }
        }
        i += 1;
    }
    (opens, closes, in_comment)
}

/// 尖括号标签表面 `.aur` 缩进格式化（内置 `<style [scoped]>...</style>` 正文按 `.aurs` 花括号块规整缩进）。
fn format_tag_aur(text: &str, unit: &str) -> String {
    let mut out = String::with_capacity(text.len() + 32);
    let mut depth = 0usize;
    let mut prev_blank = false;
    let mut in_inline_style = false;
    let mut style_base_depth = 0usize;
    let mut style_buf = String::new();

    for raw_line in text.lines() {
        let trimmed = raw_line.trim();
        if in_inline_style {
            if let Some(close_idx) = trimmed.find("</style") {
                let before = trimmed[..close_idx].trim();
                if !before.is_empty() {
                    style_buf.push_str(before);
                    style_buf.push('\n');
                }
                let formatted_body = format_brace_lines(&style_buf, unit, true);
                for body_line in formatted_body.lines() {
                    if body_line.is_empty() {
                        out.push('\n');
                    } else {
                        for _ in 0..=style_base_depth {
                            out.push_str(unit);
                        }
                        out.push_str(body_line);
                        out.push('\n');
                    }
                }
                style_buf.clear();
                in_inline_style = false;
                depth = style_base_depth;
                for _ in 0..depth {
                    out.push_str(unit);
                }
                out.push_str(&trimmed[close_idx..]);
                out.push('\n');
                prev_blank = false;
            } else {
                style_buf.push_str(raw_line);
                style_buf.push('\n');
            }
            continue;
        }

        if trimmed.is_empty() {
            if !out.is_empty() && !prev_blank {
                out.push('\n');
                prev_blank = true;
            }
            continue;
        }
        prev_blank = false;

        let starts_with_close = trimmed.starts_with("</");
        if starts_with_close {
            depth = depth.saturating_sub(1);
        }

        for _ in 0..depth {
            out.push_str(unit);
        }
        out.push_str(trimmed);
        out.push('\n');

        // 检测多行内联 `<style [scoped]>` 起始行（排除自闭合与单行 `</style>`）
        if trimmed.starts_with("<style")
            && !trimmed.contains("src=")
            && !trimmed.ends_with("/>")
            && !trimmed.contains("</style")
        {
            in_inline_style = true;
            style_base_depth = depth;
            style_buf.clear();
            continue;
        }

        let (opens, closes) = count_tag_line_delta(trimmed);
        let net_closes = if starts_with_close { closes.saturating_sub(1) } else { closes };
        depth = depth.saturating_add(opens).saturating_sub(net_closes);
    }

    if in_inline_style && !style_buf.is_empty() {
        out.push_str(&format_brace_lines(&style_buf, unit, true));
    }

    while out.ends_with("\n\n") {
        out.pop();
    }
    out
}

fn count_tag_line_delta(line: &str) -> (usize, usize) {
    let bytes = line.as_bytes();
    let mut i = 0usize;
    let mut opens = 0usize;
    let mut closes = 0usize;
    let mut brace_depth = 0usize;
    let mut quote: Option<u8> = None;

    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if b == b'\\' && i + 1 < bytes.len() {
                i += 2;
                continue;
            }
            if b == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        if b == b'"' {
            quote = Some(b);
            i += 1;
            continue;
        }
        if b == b'{' {
            brace_depth += 1;
            i += 1;
            continue;
        }
        if b == b'}' {
            brace_depth = brace_depth.saturating_sub(1);
            i += 1;
            continue;
        }
        if brace_depth > 0 {
            i += 1;
            continue;
        }
        if b == b'<' {
            if bytes.get(i + 1) == Some(&b'!') {
                // `<!-- ... -->` 注释不计层级
                if let Some(end) = line[i..].find("-->") {
                    i += end + 3;
                    continue;
                }
                break;
            }
            let is_close = bytes.get(i + 1) == Some(&b'/');
            // 找到匹配的 `>`（跳过属性内的引号与 `{...}`）
            let mut j = i + 1;
            let mut q2: Option<u8> = None;
            let mut bd2 = 0usize;
            while j < bytes.len() {
                let c = bytes[j];
                if let Some(qq) = q2 {
                    if c == b'\\' && j + 1 < bytes.len() {
                        j += 2;
                        continue;
                    }
                    if c == qq {
                        q2 = None;
                    }
                    j += 1;
                    continue;
                }
                if c == b'"' {
                    q2 = Some(c);
                } else if c == b'{' {
                    bd2 += 1;
                } else if c == b'}' {
                    bd2 = bd2.saturating_sub(1);
                } else if c == b'>' && bd2 == 0 {
                    break;
                }
                j += 1;
            }
            if j < bytes.len() {
                let self_close = j > i + 1 && bytes[j - 1] == b'/';
                if is_close {
                    if opens > 0 {
                        opens -= 1;
                    } else {
                        closes += 1;
                    }
                } else if !self_close {
                    opens += 1;
                }
                i = j + 1;
                continue;
            }
        }
        i += 1;
    }

    (opens, closes)
}

/// 计算文档的代码折叠区间（按 `{ ... }` 或 `<tag>...</tag>` 以及多行块注释）。
pub fn folding_ranges(kind: DocKind, text: &str) -> Vec<FoldingRange> {
    match kind {
        DocKind::Aurs => fold_braces(text),
        DocKind::Aur => match detect_dialect(text).unwrap_or(SyntaxDialect::Block) {
            SyntaxDialect::Tag => fold_tags(text),
            SyntaxDialect::Block => fold_braces(text),
        },
        DocKind::Other => Vec::new(),
    }
}

fn fold_braces(text: &str) -> Vec<FoldingRange> {
    let mut ranges = Vec::new();
    let mut stack: Vec<u32> = Vec::new();
    let mut comment_start: Option<u32> = None;

    for (line_idx, line) in text.lines().enumerate() {
        let ln = line_idx as u32;
        let bytes = line.as_bytes();
        let mut i = 0;
        let mut quote: Option<u8> = None;
        while i < bytes.len() {
            let b = bytes[i];
            if let Some(cs) = comment_start {
                if b == b'*' && bytes.get(i + 1) == Some(&b'/') {
                    if ln > cs {
                        ranges.push(FoldingRange { start_line: cs, end_line: ln, kind: Some("comment") });
                    }
                    comment_start = None;
                    i += 2;
                    continue;
                }
                i += 1;
                continue;
            }
            if let Some(q) = quote {
                if b == b'\\' && i + 1 < bytes.len() {
                    i += 2;
                    continue;
                }
                if b == q {
                    quote = None;
                }
                i += 1;
                continue;
            }
            if b == b'/' && bytes.get(i + 1) == Some(&b'/') {
                break;
            }
            if b == b'/' && bytes.get(i + 1) == Some(&b'*') {
                comment_start = Some(ln);
                i += 2;
                continue;
            }
            if b == b'"' || b == b'\'' {
                quote = Some(b);
            } else if b == b'{' {
                stack.push(ln);
            } else if b == b'}'
                && let Some(start) = stack.pop()
                && ln > start
            {
                ranges.push(FoldingRange { start_line: start, end_line: ln, kind: None });
            }
            i += 1;
        }
    }
    ranges
}

fn fold_tags(text: &str) -> Vec<FoldingRange> {
    let mut ranges = Vec::new();
    let mut stack: Vec<u32> = Vec::new();
    for (line_idx, line) in text.lines().enumerate() {
        let ln = line_idx as u32;
        let (opens, closes) = count_tag_line_delta(line.trim());
        for _ in 0..closes {
            if let Some(start) = stack.pop()
                && ln > start
            {
                ranges.push(FoldingRange { start_line: start, end_line: ln, kind: None });
            }
        }
        for _ in 0..opens {
            stack.push(ln);
        }
    }
    ranges
}

/// 单条未编码的语义高亮记号。
#[derive(Clone, Copy, Debug)]
struct RawSemToken {
    line: u32,
    start_char: u32,
    length: u32,
    token_type: u32,
}

/// 生成 LSP 标准增量编码的 `semanticTokens.data`（每 5 个 `u32` 表示一条记号）。
pub fn semantic_tokens(kind: DocKind, text: &str) -> Vec<u32> {
    let idx = TextIndex::new(text);
    let mut raw = match kind {
        DocKind::Aur => scan_aur_semantic_tokens(text, &idx),
        DocKind::Aurs => scan_aurs_semantic_tokens(text, &idx),
        DocKind::Other => Vec::new(),
    };
    raw.sort_by_key(|t| (t.line, t.start_char));

    let mut data = Vec::with_capacity(raw.len() * 5);
    let mut prev_line = 0u32;
    let mut prev_char = 0u32;
    for tok in raw {
        if tok.length == 0 {
            continue;
        }
        let delta_line = tok.line.saturating_sub(prev_line);
        let delta_start = if delta_line == 0 {
            tok.start_char.saturating_sub(prev_char)
        } else {
            tok.start_char
        };
        data.extend_from_slice(&[delta_line, delta_start, tok.length, tok.token_type, 0]);
        prev_line = tok.line;
        prev_char = tok.start_char;
    }
    data
}

fn push_sem_token(out: &mut Vec<RawSemToken>, text: &str, idx: &TextIndex, start: usize, end: usize, token_type: u32) {
    if end <= start || end > text.len() {
        return;
    }
    let slice = &text[start..end];
    // 多行记号按行拆开，满足 LSP 语义高亮单行约束
    let mut cur = start;
    for part in slice.split('\n') {
        if !part.is_empty() {
            let p = idx.position_at(text, cur);
            let len: u32 = part.trim_end_matches('\r').chars().map(|c| c.len_utf16() as u32).sum();
            if len > 0 {
                out.push(RawSemToken { line: p.line, start_char: p.character, length: len, token_type });
            }
        }
        cur += part.len() + 1;
    }
}

fn scan_aur_semantic_tokens(text: &str, idx: &TextIndex) -> Vec<RawSemToken> {
    let mut out = Vec::new();
    let inline_ranges = find_all_inline_styles(text);
    // 先为全部内联样式正文生成完整 `.aurs` 语义高亮（支持 @media、::part、:hover、$var、属性名）
    for &(s, e, _) in &inline_ranges {
        if e > s && e <= text.len() {
            scan_aurs_semantic_tokens_range(text, s, e, idx, &mut out);
        }
    }

    let bytes = text.as_bytes();
    let mut i = 0usize;
    let mut prev_byte = 0u8;

    while i < bytes.len() {
        if let Some(&(_, end, _)) = inline_ranges.iter().find(|&&(s, e, _)| i >= s && i < e) {
            i = end;
            prev_byte = b'}';
            continue;
        }
        let b = bytes[i];
        // 行注释
        if b == b'/' && bytes.get(i + 1) == Some(&b'/') {
            let start = i;
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            push_sem_token(&mut out, text, idx, start, i, 9);
            continue;
        }
        // 块注释
        if b == b'/' && bytes.get(i + 1) == Some(&b'*') {
            let start = i;
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(bytes.len());
            push_sem_token(&mut out, text, idx, start, i, 9);
            continue;
        }
        // 标签注释 `<!-- ... -->`
        if bytes[i..].starts_with(b"<!--") {
            let start = i;
            i = text[i + 4..].find("-->").map_or(bytes.len(), |k| i + 4 + k + 3);
            push_sem_token(&mut out, text, idx, start, i, 9);
            continue;
        }
        // 字符串
        if b == b'"' {
            let start = i;
            i += 1;
            while i < bytes.len() {
                if bytes[i] == b'\\' && i + 1 < bytes.len() {
                    i += 2;
                    continue;
                }
                if bytes[i] == b'"' {
                    i += 1;
                    break;
                }
                i += 1;
            }
            push_sem_token(&mut out, text, idx, start, i, 7);
            prev_byte = b'"';
            continue;
        }
        // 主题令牌 `$accent`
        if b == b'$' {
            let start = i;
            i += 1;
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            if i > start + 1 {
                push_sem_token(&mut out, text, idx, start, i, 5);
            }
            prev_byte = b'$';
            continue;
        }
        // 十六进制颜色 `#2563eb`
        if b == b'#' {
            let start = i;
            i += 1;
            while i < bytes.len() && bytes[i].is_ascii_hexdigit() {
                i += 1;
            }
            if i > start + 1 {
                push_sem_token(&mut out, text, idx, start, i, 8);
            }
            prev_byte = b'#';
            continue;
        }
        // 数字与带单位尺寸
        if b.is_ascii_digit() {
            let start = i;
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'.' || bytes[i] == b'%') {
                i += 1;
            }
            push_sem_token(&mut out, text, idx, start, i, 8);
            prev_byte = b'0';
            continue;
        }
        // 标识符（支持自定义路径 `kit::badge`）
        if b.is_ascii_alphabetic() || b == b'_' {
            let start = i;
            while i < bytes.len()
                && (bytes[i].is_ascii_alphanumeric()
                    || bytes[i] == b'_'
                    || (prev_byte == b'.' && bytes[i] == b'-'))
            {
                i += 1;
            }
            // 检测模块路径 `a::b`
            let mut full_end = i;
            while full_end + 2 < bytes.len() && bytes[full_end] == b':' && bytes[full_end + 1] == b':' {
                let mut k = full_end + 2;
                while k < bytes.len() && (bytes[k].is_ascii_alphanumeric() || bytes[k] == b'_') {
                    k += 1;
                }
                if k > full_end + 2 {
                    full_end = k;
                } else {
                    break;
                }
            }
            let word = &text[start..full_end];
            let next_non_ws = text[full_end..].trim_start().as_bytes().first().copied();
            let tok_type = if prev_byte == b'.' {
                // `.card` 静态类名或 `class.done`
                Some(2)
            } else if matches!(word, "use" | "scoped" | "import" | "from" | "if" | "else" | "for" | "in" | "key" | "true" | "false" | "style" | "when" | "each" | "as" | "class") {
                Some(0)
            } else if schema::is_custom_component(word) {
                Some(2)
            } else if schema::is_event(word) {
                Some(4)
            } else if matches!(next_non_ws, Some(b':' | b'='))
                && (schema::prop_spec(word).is_some()
                    || schema::is_shorthand_prop(word)
                    || schema::is_element_special_attr(word)
                    || matches!(word, "value" | "label" | "min" | "max" | "step" | "options" | "open" | "placement" | "offset" | "of" | "target" | "src" | "d" | "code" | "link" | "checked" | "vertical" | "horizontal"))
            {
                Some(3)
            } else if schema::element_spec(word).is_some() {
                Some(1)
            } else {
                None
            };
            if let Some(tt) = tok_type {
                push_sem_token(&mut out, text, idx, start, full_end, tt);
            }
            i = full_end;
            prev_byte = b'a';
            continue;
        }
        if !b.is_ascii_whitespace() {
            prev_byte = b;
        }
        i += 1;
    }
    out
}

fn scan_aurs_semantic_tokens(text: &str, idx: &TextIndex) -> Vec<RawSemToken> {
    let mut out = Vec::new();
    scan_aurs_semantic_tokens_range(text, 0, text.len(), idx, &mut out);
    out
}

fn scan_aurs_semantic_tokens_range(
    text: &str,
    range_start: usize,
    range_end: usize,
    idx: &TextIndex,
    out: &mut Vec<RawSemToken>,
) {
    let bytes = &text.as_bytes()[..range_end];
    let mut i = range_start;

    while i < bytes.len() {
        let b = bytes[i];
        // 行注释
        if b == b'/' && bytes.get(i + 1) == Some(&b'/') {
            let start = i;
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            push_sem_token(out, text, idx, start, i, 9);
            continue;
        }
        // 块注释
        if b == b'/' && bytes.get(i + 1) == Some(&b'*') {
            let start = i;
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(bytes.len());
            push_sem_token(out, text, idx, start, i, 9);
            continue;
        }
        // 字符串
        if b == b'"' || b == b'\'' {
            let q = b;
            let start = i;
            i += 1;
            while i < bytes.len() {
                if bytes[i] == b'\\' && i + 1 < bytes.len() {
                    i += 2;
                    continue;
                }
                if bytes[i] == q {
                    i += 1;
                    break;
                }
                i += 1;
            }
            push_sem_token(out, text, idx, start, i, 7);
            continue;
        }
        // `@import` / `@media`
        if b == b'@' {
            let start = i;
            i += 1;
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            push_sem_token(out, text, idx, start, i, 0);
            continue;
        }
        // `$token` / `$var`
        if b == b'$' {
            let start = i;
            i += 1;
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            if i > start + 1 {
                push_sem_token(out, text, idx, start, i, 5);
            }
            continue;
        }
        // `::part` 与 `:state`
        if b == b':' {
            let start = i;
            let is_part = bytes.get(i + 1) == Some(&b':');
            let ident_start = if is_part { i + 2 } else { i + 1 };
            let mut end = ident_start;
            while end < bytes.len() && (bytes[end].is_ascii_alphanumeric() || bytes[end] == b'_' || bytes[end] == b'-') {
                end += 1;
            }
            if end > ident_start {
                let name = &text[ident_start..end];
                if is_part || markup_syntax::StateIr::from_name(name).is_some() {
                    push_sem_token(out, text, idx, start, end, 6);
                    i = end;
                    continue;
                }
            }
            i += 1;
            continue;
        }
        // 类选择器 `.card`
        if b == b'.' && bytes.get(i + 1).is_some_and(|c| c.is_ascii_alphabetic() || *c == b'_') {
            let start = i;
            i += 1;
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_' || bytes[i] == b'-') {
                i += 1;
            }
            push_sem_token(out, text, idx, start, i, 2);
            continue;
        }
        // 十六进制颜色
        if b == b'#' {
            let start = i;
            i += 1;
            while i < bytes.len() && bytes[i].is_ascii_hexdigit() {
                i += 1;
            }
            if i > start + 1 {
                push_sem_token(out, text, idx, start, i, 8);
            }
            continue;
        }
        // 数字与带单位尺寸
        if b.is_ascii_digit() {
            let start = i;
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'.' || bytes[i] == b'%') {
                i += 1;
            }
            push_sem_token(out, text, idx, start, i, 8);
            continue;
        }
        // 标识符（属性名 / 标签 / 关键字）
        if b.is_ascii_alphabetic() || b == b'_' {
            let start = i;
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            let word = &text[start..i];
            let next_non_ws = text[i..range_end].trim_start().as_bytes().first().copied();
            let tt = if matches!(word, "and" | "true" | "false" | "transparent" | "auto" | "calc") {
                Some(0)
            } else if next_non_ws == Some(b':') && bytes.get(i).copied() != Some(b':') || (next_non_ws == Some(b':') && schema::is_style_prop(word)) {
                if schema::is_style_prop(word) || matches!(word, "min_width" | "max_width" | "min_height" | "max_height") {
                    Some(3)
                } else if schema::element_spec(word).is_some() {
                    Some(1)
                } else {
                    None
                }
            } else if schema::element_spec(word).is_some() {
                Some(1)
            } else if schema::is_custom_component(word) {
                Some(2)
            } else {
                None
            };
            if let Some(t) = tt {
                push_sem_token(out, text, idx, start, i, t);
            }
            continue;
        }
        i += 1;
    }
}
