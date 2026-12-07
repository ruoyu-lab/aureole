//! `.aur` 视图与表达式词法扫描器（零外部依赖）。

use crate::span::{Diagnostic, Span};

/// 词法记号种类。
#[derive(Clone, Debug, PartialEq)]
pub enum TokenKind {
    /// 标识符（ASCII / Unicode 字母与下划线）
    Ident(String),
    /// 字符串字面量（已解码转义，未展开 `{expr}` 插值）
    Str(String),
    /// 整数
    Int(i64),
    /// 浮点数
    Float(f64),
    /// 带单位数值，如 `12px`、`50%`、`180ms`
    Dimension(f64, String),
    /// 十六进制颜色，如 `#2563eb`、`#fff`、`#2563eb80`
    Color(String),
    /// 主题令牌或变量引用，如 `$surface`、`$accent`（不含 `$`）
    Token(String),
    /// `{`
    LBrace,
    /// `}`
    RBrace,
    /// `(`
    LParen,
    /// `)`
    RParen,
    /// `[`
    LBracket,
    /// `]`
    RBracket,
    /// `<`
    Lt,
    /// `>`
    Gt,
    /// `<=`
    Le,
    /// `>=`
    Ge,
    /// `==`
    EqEq,
    /// `!=`
    Ne,
    /// `=`
    Eq,
    /// `&&`
    AndAnd,
    /// `||`
    OrOr,
    /// `!`
    Bang,
    /// `+`
    Plus,
    /// `-`
    Minus,
    /// `*`
    Star,
    /// `/`
    Slash,
    /// `%`
    Percent,
    /// `:`
    Colon,
    /// `;`
    Semi,
    /// `,`
    Comma,
    /// `.`
    Dot,
    /// `?`
    Question,
    /// `&`
    Amp,
    /// 块表面顶层内联样式块（`style { ... }` / `style scoped { ... }`）
    InlineStyleBlock {
        /// 是否带 `scoped` 修饰
        scoped: bool,
        /// 原始 `.aurs` 样式正文
        content: String,
        /// 正文在原 `.aur` 中的字节范围
        content_span: Span,
    },
    /// 文件结束
    Eof,
}

/// 带源码范围的词法记号。
#[derive(Clone, Debug, PartialEq)]
pub struct Token {
    /// 记号种类
    pub kind: TokenKind,
    /// 字节范围
    pub span: Span,
}

/// 扫描一段表达式或块表面源码为记号流。
pub fn lex(src: &str) -> Result<Vec<Token>, Diagnostic> {
    let mut lexer = Lexer::new(src, 0);
    let mut out = Vec::new();
    loop {
        let tok = lexer.next_token()?;
        let done = matches!(tok.kind, TokenKind::Eof);
        out.push(tok);
        if done {
            break;
        }
    }
    Ok(out)
}

/// 带起始字节偏移的词法扫描（供插值子表达式或标签属性 `{expr}` 复用，保持诊断行列精准）。
pub fn lex_with_offset(src: &str, base_offset: usize) -> Result<Vec<Token>, Diagnostic> {
    let mut lexer = Lexer::new(src, base_offset);
    let mut out = Vec::new();
    loop {
        let tok = lexer.next_token()?;
        let done = matches!(tok.kind, TokenKind::Eof);
        out.push(tok);
        if done {
            break;
        }
    }
    Ok(out)
}

/// 扫描整份块表面 `.aur` 源码：在顶层（括号深度全为 0）遇到 `style [scoped] { ... }` 时，
/// 将花括号内 `.aurs` 正文完整切出为 [`TokenKind::InlineStyleBlock`]，保留原始字节偏移与全部样式语法。
pub fn lex_aur_block(src: &str) -> Result<Vec<Token>, Diagnostic> {
    let mut lexer = Lexer::new(src, 0);
    let mut out = Vec::new();
    let mut brace_depth = 0usize;
    let mut paren_depth = 0usize;
    let mut bracket_depth = 0usize;
    let mut prev_blocks_style = false;

    loop {
        let tok = lexer.next_token()?;
        if brace_depth == 0
            && paren_depth == 0
            && bracket_depth == 0
            && !prev_blocks_style
            && matches!(&tok.kind, TokenKind::Ident(s) if s == "style")
            && let Some(style_tok) = lexer.try_lex_inline_style(tok.span.start)?
        {
            out.push(style_tok);
            prev_blocks_style = false;
            continue;
        }
        let done = matches!(tok.kind, TokenKind::Eof);
        match tok.kind {
            TokenKind::LBrace => brace_depth += 1,
            TokenKind::RBrace => brace_depth = brace_depth.saturating_sub(1),
            TokenKind::LParen => paren_depth += 1,
            TokenKind::RParen => paren_depth = paren_depth.saturating_sub(1),
            TokenKind::LBracket => bracket_depth += 1,
            TokenKind::RBracket => bracket_depth = bracket_depth.saturating_sub(1),
            _ => {}
        }
        prev_blocks_style = matches!(
            tok.kind,
            TokenKind::Dot | TokenKind::Colon | TokenKind::Eq | TokenKind::Comma | TokenKind::LParen
        );
        out.push(tok);
        if done {
            break;
        }
    }
    Ok(out)
}

/// 判断字符是否可作标识符首字符。
pub fn is_ident_start(ch: char) -> bool {
    ch == '_' || ch.is_alphabetic()
}

/// 判断字符是否可作标识符后续字符。
pub fn is_ident_continue(ch: char) -> bool {
    ch == '_' || ch.is_alphanumeric()
}

/// 判断字符是否可作样式类名字符（支持连字符，如 `nav-item`）。
pub fn is_class_char(ch: char) -> bool {
    ch == '_' || ch == '-' || ch.is_alphanumeric()
}

/// 判断已知的长度/角度/时间/网格单位。
pub fn is_unit(s: &str) -> bool {
    matches!(s, "px" | "%" | "vw" | "vh" | "em" | "rem" | "fr" | "deg" | "rad" | "turn" | "ms" | "s")
}

struct Lexer<'a> {
    src: &'a str,
    pos: usize,
    base: usize,
}

impl<'a> Lexer<'a> {
    fn new(src: &'a str, base: usize) -> Self {
        Self { src, pos: 0, base }
    }

    fn rest(&self) -> &'a str {
        &self.src[self.pos..]
    }

    fn peek(&self) -> Option<char> {
        self.rest().chars().next()
    }

    fn bump(&mut self) -> Option<char> {
        let ch = self.peek()?;
        self.pos += ch.len_utf8();
        Some(ch)
    }

    fn span(&self, start: usize) -> Span {
        Span::new(self.base + start, self.base + self.pos)
    }

    fn skip_ws_and_comments(&mut self) -> Result<(), Diagnostic> {
        loop {
            while let Some(c) = self.peek() {
                if c.is_whitespace() {
                    self.bump();
                } else {
                    break;
                }
            }
            if self.rest().starts_with("//") {
                while let Some(c) = self.bump() {
                    if c == '\n' {
                        break;
                    }
                }
                continue;
            }
            if self.rest().starts_with("/*") {
                let start = self.pos;
                self.pos += 2;
                let mut closed = false;
                while self.pos < self.src.len() {
                    if self.rest().starts_with("*/") {
                        self.pos += 2;
                        closed = true;
                        break;
                    }
                    self.bump();
                }
                if !closed {
                    return Err(Diagnostic::new("块注释未闭合（缺少 `*/`）", self.span(start)));
                }
                continue;
            }
            break;
        }
        Ok(())
    }

    fn next_token(&mut self) -> Result<Token, Diagnostic> {
        self.skip_ws_and_comments()?;
        let start = self.pos;
        let Some(ch) = self.peek() else {
            return Ok(Token { kind: TokenKind::Eof, span: self.span(start) });
        };

        // 字符串字面量
        if ch == '"' || ch == '\'' {
            let s = self.lex_string(ch)?;
            return Ok(Token { kind: TokenKind::Str(s), span: self.span(start) });
        }

        // 十六进制颜色 #rgb / #rrggbb / #rrggbbaa
        if ch == '#' {
            self.bump();
            let hex_start = self.pos;
            while let Some(c) = self.peek() {
                if c.is_ascii_hexdigit() {
                    self.bump();
                } else {
                    break;
                }
            }
            let hex = &self.src[hex_start..self.pos];
            if !matches!(hex.len(), 3 | 4 | 6 | 8) {
                return Err(Diagnostic::new(
                    format!("无效的十六进制颜色 `#{hex}`"),
                    self.span(start),
                )
                .with_hint("颜色支持 3、4、6 或 8 位十六进制，例如 `#2563eb` 或 `#2563ebcc`"));
            }
            return Ok(Token { kind: TokenKind::Color(format!("#{hex}")), span: self.span(start) });
        }

        // 主题令牌或变量 $ident
        if ch == '$' {
            self.bump();
            let name_start = self.pos;
            while let Some(c) = self.peek() {
                if is_ident_continue(c) {
                    self.bump();
                } else {
                    break;
                }
            }
            let name = &self.src[name_start..self.pos];
            if name.is_empty() {
                return Err(Diagnostic::new("`$` 后缺少主题令牌或变量名", self.span(start)));
            }
            return Ok(Token { kind: TokenKind::Token(name.to_owned()), span: self.span(start) });
        }

        // 数字或带单位数值
        if ch.is_ascii_digit() {
            return self.lex_number(start);
        }

        // 标识符
        if is_ident_start(ch) {
            self.bump();
            while let Some(c) = self.peek() {
                if is_ident_continue(c) {
                    self.bump();
                } else {
                    break;
                }
            }
            let ident = self.src[start..self.pos].to_owned();
            return Ok(Token { kind: TokenKind::Ident(ident), span: self.span(start) });
        }

        // 两字符运算符
        let two = self.rest().get(..2);
        let kind = match two {
            Some("<=") => {
                self.pos += 2;
                Some(TokenKind::Le)
            }
            Some(">=") => {
                self.pos += 2;
                Some(TokenKind::Ge)
            }
            Some("==") => {
                self.pos += 2;
                Some(TokenKind::EqEq)
            }
            Some("!=") => {
                self.pos += 2;
                Some(TokenKind::Ne)
            }
            Some("&&") => {
                self.pos += 2;
                Some(TokenKind::AndAnd)
            }
            Some("||") => {
                self.pos += 2;
                Some(TokenKind::OrOr)
            }
            _ => None,
        };
        if let Some(kind) = kind {
            return Ok(Token { kind, span: self.span(start) });
        }

        // 单字符符号
        self.bump();
        let kind = match ch {
            '{' => TokenKind::LBrace,
            '}' => TokenKind::RBrace,
            '(' => TokenKind::LParen,
            ')' => TokenKind::RParen,
            '[' => TokenKind::LBracket,
            ']' => TokenKind::RBracket,
            '<' => TokenKind::Lt,
            '>' => TokenKind::Gt,
            '=' => TokenKind::Eq,
            '!' => TokenKind::Bang,
            '+' => TokenKind::Plus,
            '-' => TokenKind::Minus,
            '*' => TokenKind::Star,
            '/' => TokenKind::Slash,
            '%' => TokenKind::Percent,
            ':' => TokenKind::Colon,
            ';' => TokenKind::Semi,
            ',' => TokenKind::Comma,
            '.' => TokenKind::Dot,
            '?' => TokenKind::Question,
            '&' => TokenKind::Amp,
            _ => {
                return Err(Diagnostic::new(format!("无法识别的字符 `{ch}`"), self.span(start)));
            }
        };
        Ok(Token { kind, span: self.span(start) })
    }

    fn try_lex_inline_style(&mut self, style_start: usize) -> Result<Option<Token>, Diagnostic> {
        let saved = self.pos;
        self.skip_ws_and_comments()?;
        let scoped = if let Some(after_scoped) = self.rest().strip_prefix("scoped")
            && !after_scoped.chars().next().is_some_and(is_ident_continue)
        {
            self.pos += "scoped".len();
            self.skip_ws_and_comments()?;
            true
        } else {
            false
        };
        if self.peek() != Some('{') {
            self.pos = saved;
            return Ok(None);
        }
        self.bump(); // `{`
        let content_start = self.pos;
        let mut depth = 1usize;
        while let Some(c) = self.peek() {
            if c == '"' || c == '\'' {
                let q = c;
                self.bump();
                while let Some(sc) = self.bump() {
                    if sc == '\\' {
                        let _ = self.bump();
                    } else if sc == q {
                        break;
                    }
                }
                continue;
            }
            if self.rest().starts_with("//") {
                while let Some(cc) = self.bump() {
                    if cc == '\n' {
                        break;
                    }
                }
                continue;
            }
            if self.rest().starts_with("/*") {
                let c_start = self.pos;
                self.pos += 2;
                let mut closed = false;
                while self.pos < self.src.len() {
                    if self.rest().starts_with("*/") {
                        self.pos += 2;
                        closed = true;
                        break;
                    }
                    self.bump();
                }
                if !closed {
                    return Err(Diagnostic::new("内联样式中的块注释未闭合（缺少 `*/`）", self.span(c_start)));
                }
                continue;
            }
            self.bump();
            if c == '{' {
                depth += 1;
            } else if c == '}' {
                depth -= 1;
                if depth == 0 {
                    let content_end = self.pos - 1;
                    let content = self.src[content_start..content_end].to_owned();
                    let content_span = Span::new(self.base + content_start, self.base + content_end);
                    return Ok(Some(Token {
                        kind: TokenKind::InlineStyleBlock { scoped, content, content_span },
                        span: Span::new(self.base + style_start, self.base + self.pos),
                    }));
                }
            }
        }
        Err(Diagnostic::new(
            "内联样式块 `style { ... }` 未闭合（缺少 `}`）",
            Span::new(self.base + style_start, self.base + self.pos),
        ))
    }

    fn lex_string(&mut self, quote: char) -> Result<String, Diagnostic> {
        let start = self.pos;
        self.bump(); // opening quote
        let mut out = String::new();
        while let Some(c) = self.bump() {
            if c == quote {
                return Ok(out);
            }
            if c == '\\' {
                let Some(esc) = self.bump() else {
                    return Err(Diagnostic::new("字符串转义未结束", self.span(start)));
                };
                match esc {
                    'n' => out.push('\n'),
                    'r' => out.push('\r'),
                    't' => out.push('\t'),
                    '\\' => out.push('\\'),
                    '"' => out.push('"'),
                    '\'' => out.push('\''),
                    // 保留 `\{` 与 `\}` 供插值切分器按字面量花括号还原
                    '{' => out.push_str("\\{"),
                    '}' => out.push_str("\\}"),
                    other => {
                        return Err(Diagnostic::new(format!("不支持的转义字符 `\\{other}`"), self.span(start)));
                    }
                }
            } else {
                out.push(c);
            }
        }
        Err(Diagnostic::new("字符串字面量未闭合", self.span(start)))
    }

    fn lex_number(&mut self, start: usize) -> Result<Token, Diagnostic> {
        while let Some(c) = self.peek() {
            if c.is_ascii_digit() {
                self.bump();
            } else {
                break;
            }
        }
        let mut is_float = false;
        if self.peek() == Some('.') {
            // 仅当 `.` 后紧跟数字才视作小数点（避免吞掉方法调用）
            let mut chars = self.rest().chars();
            let _ = chars.next();
            if chars.next().is_some_and(|c| c.is_ascii_digit()) {
                is_float = true;
                self.bump();
                while let Some(c) = self.peek() {
                    if c.is_ascii_digit() {
                        self.bump();
                    } else {
                        break;
                    }
                }
            }
        }
        let num_str = &self.src[start..self.pos];

        // 检查紧随其后的单位（`%` 或字母后缀）
        if self.peek() == Some('%') {
            self.bump();
            let v: f64 = num_str.parse().map_err(|_| Diagnostic::new("无效的数字", self.span(start)))?;
            return Ok(Token { kind: TokenKind::Dimension(v, "%".to_owned()), span: self.span(start) });
        }
        if self.peek().is_some_and(|c| c.is_ascii_alphabetic()) {
            let unit_start = self.pos;
            while let Some(c) = self.peek() {
                if c.is_ascii_alphabetic() {
                    self.bump();
                } else {
                    break;
                }
            }
            let unit = &self.src[unit_start..self.pos];
            if !is_unit(unit) {
                return Err(Diagnostic::new(format!("未知的数值单位 `{unit}`"), self.span(unit_start))
                    .with_hint("支持的单位有 px、%、vw、vh、em、rem、fr、deg、rad、turn、ms、s"));
            }
            let v: f64 = num_str.parse().map_err(|_| Diagnostic::new("无效的数字", self.span(start)))?;
            return Ok(Token { kind: TokenKind::Dimension(v, unit.to_owned()), span: self.span(start) });
        }

        if is_float {
            let v: f64 = num_str.parse().map_err(|_| Diagnostic::new("无效的浮点数", self.span(start)))?;
            Ok(Token { kind: TokenKind::Float(v), span: self.span(start) })
        } else {
            let v: i64 = num_str.parse().map_err(|_| Diagnostic::new("无效的整数", self.span(start)))?;
            Ok(Token { kind: TokenKind::Int(v), span: self.span(start) })
        }
    }
}
