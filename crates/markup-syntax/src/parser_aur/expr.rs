//! `.aur` 通用视图表达式与字符串插值解析器（花括号与尖括号两种写法共用）。

use crate::ir::{BinaryOp, ExprIr, InterpPart, LiteralIr, UnaryOp};
use crate::lexer::{Token, TokenKind, lex_with_offset};
use crate::span::{Diagnostic, Span};

/// 解析单个纯视图表达式（供块写法、标签属性、插值段与单元测试共用）。
pub fn parse_expr(src: &str) -> Result<ExprIr, Diagnostic> {
    parse_expr_with_offset(src, 0)
}

pub(super) fn parse_expr_with_offset(src: &str, base: usize) -> Result<ExprIr, Diagnostic> {
    let tokens = lex_with_offset(src, base)?;
    let mut p = ExprParser::new(&tokens);
    let expr = p.parse_expr()?;
    if !p.is_eof() {
        return Err(Diagnostic::new(
            format!("表达式末尾出现多余记号 `{}`", describe_token(p.peek())),
            p.peek().span,
        ));
    }
    Ok(expr)
}

/// 字符串插值解析：`"你好 {name}，共 {count + 1} 项"`。
pub(super) fn parse_interpolated_string(raw: &str, span: Span, force_interp_on_single_expr: bool) -> Result<ExprIr, Diagnostic> {
    if !raw.contains('{') && !raw.contains("\\{") && !raw.contains("\\}") {
        return Ok(ExprIr::Literal(LiteralIr::Str(raw.to_owned()), span));
    }
    let mut parts: Vec<InterpPart> = Vec::new();
    let mut buf = String::new();
    let bytes = raw.as_bytes();
    let mut i = 0;
    let mut has_expr = false;
    while i < bytes.len() {
        if raw[i..].starts_with("\\{") {
            buf.push('{');
            i += 2;
            continue;
        }
        if raw[i..].starts_with("\\}") {
            buf.push('}');
            i += 2;
            continue;
        }
        if bytes[i] == b'{' {
            if !buf.is_empty() {
                parts.push(InterpPart::Text(std::mem::take(&mut buf)));
            }
            let expr_start = i + 1;
            let mut depth = 1usize;
            let mut j = expr_start;
            let mut in_quote: Option<u8> = None;
            while j < bytes.len() && depth > 0 {
                let b = bytes[j];
                if let Some(q) = in_quote {
                    if b == b'\\' && j + 1 < bytes.len() {
                        j += 2;
                        continue;
                    }
                    if b == q {
                        in_quote = None;
                    }
                } else {
                    match b {
                        b'"' | b'\'' => in_quote = Some(b),
                        b'{' => depth += 1,
                        b'}' => depth -= 1,
                        _ => {}
                    }
                }
                if depth > 0 {
                    j += 1;
                }
            }
            if depth != 0 {
                return Err(Diagnostic::new("字符串插值 `{...}` 缺少闭合的 `}`", span));
            }
            let inner = raw[expr_start..j].trim();
            if inner.is_empty() {
                return Err(Diagnostic::new("字符串插值 `{}` 不能为空", span));
            }
            let inner_expr = parse_expr_with_offset(inner, span.start.saturating_add(1))?;
            parts.push(InterpPart::Expr(inner_expr));
            has_expr = true;
            i = j + 1;
            continue;
        }
        let ch = raw[i..].chars().next().unwrap();
        buf.push(ch);
        i += ch.len_utf8();
    }
    if !buf.is_empty() {
        parts.push(InterpPart::Text(buf));
    }
    if !has_expr {
        let joined: String = parts
            .into_iter()
            .filter_map(|p| match p {
                InterpPart::Text(t) => Some(t),
                InterpPart::Expr(_) => None,
            })
            .collect();
        return Ok(ExprIr::Literal(LiteralIr::Str(joined), span));
    }
    if !force_interp_on_single_expr
        && parts.len() == 1
        && let InterpPart::Expr(e) = parts.remove(0)
    {
        return Ok(e);
    }
    Ok(ExprIr::Interp { parts, span })
}

/// 通用递归下降表达式解析器（按标准运算符优先级）。
pub(super) struct ExprParser<'a> {
    tokens: &'a [Token],
    pos: usize,
}

impl<'a> ExprParser<'a> {
    pub(super) fn new(tokens: &'a [Token]) -> Self {
        Self { tokens, pos: 0 }
    }

    pub(super) fn peek(&self) -> &'a Token {
        self.tokens.get(self.pos).unwrap_or_else(|| self.tokens.last().expect("tokens must end with Eof"))
    }

    pub(super) fn peek_at(&self, offset: usize) -> Option<&'a Token> {
        self.tokens.get(self.pos + offset)
    }

    pub(super) fn is_eof(&self) -> bool {
        matches!(self.peek().kind, TokenKind::Eof)
    }

    pub(super) fn bump(&mut self) -> &'a Token {
        let tok = self.peek();
        if !matches!(tok.kind, TokenKind::Eof) {
            self.pos += 1;
        }
        tok
    }

    pub(super) fn eat(&mut self, expected: &TokenKind) -> bool {
        if &self.peek().kind == expected {
            self.pos += 1;
            true
        } else {
            false
        }
    }

    pub(super) fn expect(&mut self, expected: &TokenKind, label: &str) -> Result<Span, Diagnostic> {
        if &self.peek().kind == expected {
            Ok(self.bump().span)
        } else {
            Err(Diagnostic::new(
                format!("期望 `{label}`，实际遇到 `{}`", describe_token(self.peek())),
                self.peek().span,
            ))
        }
    }

    pub(super) fn parse_expr(&mut self) -> Result<ExprIr, Diagnostic> {
        self.parse_ternary()
    }

    fn parse_ternary(&mut self) -> Result<ExprIr, Diagnostic> {
        let cond = self.parse_or()?;
        if self.eat(&TokenKind::Question) {
            let then_expr = self.parse_expr()?;
            self.expect(&TokenKind::Colon, ":")?;
            let else_expr = self.parse_expr()?;
            let span = cond.span().merge(else_expr.span());
            return Ok(ExprIr::Ternary {
                cond: Box::new(cond),
                then_expr: Box::new(then_expr),
                else_expr: Box::new(else_expr),
                span,
            });
        }
        Ok(cond)
    }

    fn parse_or(&mut self) -> Result<ExprIr, Diagnostic> {
        let mut left = self.parse_and()?;
        while self.eat(&TokenKind::OrOr) {
            let right = self.parse_and()?;
            let span = left.span().merge(right.span());
            left = ExprIr::Binary { op: BinaryOp::Or, left: Box::new(left), right: Box::new(right), span };
        }
        Ok(left)
    }

    fn parse_and(&mut self) -> Result<ExprIr, Diagnostic> {
        let mut left = self.parse_equality()?;
        while self.eat(&TokenKind::AndAnd) {
            let right = self.parse_equality()?;
            let span = left.span().merge(right.span());
            left = ExprIr::Binary { op: BinaryOp::And, left: Box::new(left), right: Box::new(right), span };
        }
        Ok(left)
    }

    fn parse_equality(&mut self) -> Result<ExprIr, Diagnostic> {
        let mut left = self.parse_comparison()?;
        loop {
            let op = match self.peek().kind {
                TokenKind::EqEq => BinaryOp::Eq,
                TokenKind::Ne => BinaryOp::Ne,
                _ => break,
            };
            self.bump();
            let right = self.parse_comparison()?;
            let span = left.span().merge(right.span());
            left = ExprIr::Binary { op, left: Box::new(left), right: Box::new(right), span };
        }
        Ok(left)
    }

    fn parse_comparison(&mut self) -> Result<ExprIr, Diagnostic> {
        let mut left = self.parse_additive()?;
        loop {
            let op = match self.peek().kind {
                TokenKind::Lt => BinaryOp::Lt,
                TokenKind::Le => BinaryOp::Le,
                TokenKind::Gt => BinaryOp::Gt,
                TokenKind::Ge => BinaryOp::Ge,
                _ => break,
            };
            self.bump();
            let right = self.parse_additive()?;
            let span = left.span().merge(right.span());
            left = ExprIr::Binary { op, left: Box::new(left), right: Box::new(right), span };
        }
        Ok(left)
    }

    fn parse_additive(&mut self) -> Result<ExprIr, Diagnostic> {
        let mut left = self.parse_multiplicative()?;
        loop {
            let op = match self.peek().kind {
                TokenKind::Plus => BinaryOp::Add,
                TokenKind::Minus => BinaryOp::Sub,
                _ => break,
            };
            self.bump();
            let right = self.parse_multiplicative()?;
            let span = left.span().merge(right.span());
            left = ExprIr::Binary { op, left: Box::new(left), right: Box::new(right), span };
        }
        Ok(left)
    }

    fn parse_multiplicative(&mut self) -> Result<ExprIr, Diagnostic> {
        let mut left = self.parse_unary()?;
        loop {
            let op = match self.peek().kind {
                TokenKind::Star => BinaryOp::Mul,
                TokenKind::Slash => BinaryOp::Div,
                TokenKind::Percent => BinaryOp::Rem,
                _ => break,
            };
            self.bump();
            let right = self.parse_unary()?;
            let span = left.span().merge(right.span());
            left = ExprIr::Binary { op, left: Box::new(left), right: Box::new(right), span };
        }
        Ok(left)
    }

    fn parse_unary(&mut self) -> Result<ExprIr, Diagnostic> {
        let start = self.peek().span;
        if self.eat(&TokenKind::Bang) {
            let expr = self.parse_unary()?;
            let span = start.merge(expr.span());
            return Ok(ExprIr::Unary { op: UnaryOp::Not, expr: Box::new(expr), span });
        }
        if self.eat(&TokenKind::Minus) {
            let expr = self.parse_unary()?;
            let span = start.merge(expr.span());
            return Ok(ExprIr::Unary { op: UnaryOp::Neg, expr: Box::new(expr), span });
        }
        self.parse_postfix()
    }

    fn parse_postfix(&mut self) -> Result<ExprIr, Diagnostic> {
        let mut expr = self.parse_primary()?;
        loop {
            if self.eat(&TokenKind::Dot) {
                let tok = self.bump();
                let TokenKind::Ident(field) = &tok.kind else {
                    return Err(Diagnostic::new(
                        format!("`.` 后期望字段名，实际遇到 `{}`", describe_token(tok)),
                        tok.span,
                    ));
                };
                let span = expr.span().merge(tok.span);
                expr = ExprIr::Field { base: Box::new(expr), field: field.clone(), span };
            } else if self.eat(&TokenKind::LParen) {
                let mut args = Vec::new();
                if !matches!(self.peek().kind, TokenKind::RParen) {
                    loop {
                        args.push(self.parse_expr()?);
                        if !self.eat(&TokenKind::Comma) {
                            break;
                        }
                        if matches!(self.peek().kind, TokenKind::RParen) {
                            break;
                        }
                    }
                }
                let end = self.expect(&TokenKind::RParen, ")")?;
                let span = expr.span().merge(end);
                expr = ExprIr::Call { callee: Box::new(expr), args, span };
            } else {
                break;
            }
        }
        Ok(expr)
    }

    fn parse_primary(&mut self) -> Result<ExprIr, Diagnostic> {
        let tok = self.peek();
        match &tok.kind {
            TokenKind::Str(s) => {
                let s = s.clone();
                let span = self.bump().span;
                parse_interpolated_string(&s, span, true)
            }
            TokenKind::Int(n) => {
                let n = *n;
                let span = self.bump().span;
                Ok(ExprIr::Literal(LiteralIr::Int(n), span))
            }
            TokenKind::Float(f) => {
                let f = *f;
                let span = self.bump().span;
                Ok(ExprIr::Literal(LiteralIr::Float(f), span))
            }
            TokenKind::Dimension(v, u) => {
                let (v, u) = (*v, u.clone());
                let span = self.bump().span;
                Ok(ExprIr::Literal(LiteralIr::Dimension(v, u), span))
            }
            TokenKind::Color(c) => {
                let c = c.clone();
                let span = self.bump().span;
                Ok(ExprIr::Literal(LiteralIr::Color(c), span))
            }
            TokenKind::Token(name) => {
                let name = name.clone();
                let span = self.bump().span;
                Ok(ExprIr::Token(name, span))
            }
            TokenKind::Ident(s) => {
                let mut s = s.clone();
                let start = self.bump().span;
                let mut end = start;
                // 支持路径枚举常量，如 `Tone::Accent`、`my_mod::Kind::Primary`
                while matches!(self.peek().kind, TokenKind::Colon)
                    && matches!(self.peek_at(1).map(|t| &t.kind), Some(TokenKind::Colon))
                {
                    self.bump();
                    self.bump();
                    let next = self.bump();
                    let TokenKind::Ident(seg) = &next.kind else {
                        return Err(Diagnostic::new("`::` 后期望标识符", next.span));
                    };
                    s.push_str("::");
                    s.push_str(seg);
                    end = next.span;
                }
                let span = start.merge(end);
                match s.as_str() {
                    "true" => Ok(ExprIr::Literal(LiteralIr::Bool(true), span)),
                    "false" => Ok(ExprIr::Literal(LiteralIr::Bool(false), span)),
                    _ => Ok(ExprIr::Ident(s, span)),
                }
            }
            TokenKind::LParen => {
                let start = self.bump().span;
                if matches!(self.peek().kind, TokenKind::RParen) {
                    let end = self.bump().span;
                    return Ok(ExprIr::Tuple(Vec::new(), start.merge(end)));
                }
                let first = self.parse_expr()?;
                if self.eat(&TokenKind::Comma) {
                    let mut items = vec![first];
                    if !matches!(self.peek().kind, TokenKind::RParen) {
                        loop {
                            items.push(self.parse_expr()?);
                            if !self.eat(&TokenKind::Comma) {
                                break;
                            }
                            if matches!(self.peek().kind, TokenKind::RParen) {
                                break;
                            }
                        }
                    }
                    let end = self.expect(&TokenKind::RParen, ")")?;
                    Ok(ExprIr::Tuple(items, start.merge(end)))
                } else {
                    self.expect(&TokenKind::RParen, ")")?;
                    Ok(first)
                }
            }
            TokenKind::LBracket => {
                let start = self.bump().span;
                let mut items = Vec::new();
                if !matches!(self.peek().kind, TokenKind::RBracket) {
                    loop {
                        items.push(self.parse_expr()?);
                        if !self.eat(&TokenKind::Comma) {
                            break;
                        }
                        if matches!(self.peek().kind, TokenKind::RBracket) {
                            break;
                        }
                    }
                }
                let end = self.expect(&TokenKind::RBracket, "]")?;
                Ok(ExprIr::List(items, start.merge(end)))
            }
            _ => Err(Diagnostic::new(
                format!("期望表达式，实际遇到 `{}`", describe_token(tok)),
                tok.span,
            )),
        }
    }
}

pub(super) fn describe_token(tok: &Token) -> String {
    match &tok.kind {
        TokenKind::Ident(s) => s.clone(),
        TokenKind::Str(s) => format!("\"{s}\""),
        TokenKind::Int(n) => n.to_string(),
        TokenKind::Float(f) => f.to_string(),
        TokenKind::Dimension(v, u) => format!("{v}{u}"),
        TokenKind::Color(c) => c.clone(),
        TokenKind::Token(t) => format!("${t}"),
        TokenKind::LBrace => "{".to_owned(),
        TokenKind::RBrace => "}".to_owned(),
        TokenKind::LParen => "(".to_owned(),
        TokenKind::RParen => ")".to_owned(),
        TokenKind::LBracket => "[".to_owned(),
        TokenKind::RBracket => "]".to_owned(),
        TokenKind::Lt => "<".to_owned(),
        TokenKind::Gt => ">".to_owned(),
        TokenKind::Le => "<=".to_owned(),
        TokenKind::Ge => ">=".to_owned(),
        TokenKind::EqEq => "==".to_owned(),
        TokenKind::Ne => "!=".to_owned(),
        TokenKind::Eq => "=".to_owned(),
        TokenKind::AndAnd => "&&".to_owned(),
        TokenKind::OrOr => "||".to_owned(),
        TokenKind::Bang => "!".to_owned(),
        TokenKind::Plus => "+".to_owned(),
        TokenKind::Minus => "-".to_owned(),
        TokenKind::Star => "*".to_owned(),
        TokenKind::Slash => "/".to_owned(),
        TokenKind::Percent => "%".to_owned(),
        TokenKind::Colon => ":".to_owned(),
        TokenKind::Semi => ";".to_owned(),
        TokenKind::Comma => ",".to_owned(),
        TokenKind::Dot => ".".to_owned(),
        TokenKind::Question => "?".to_owned(),
        TokenKind::Amp => "&".to_owned(),
        TokenKind::InlineStyleBlock { scoped: true, .. } => "style scoped { ... }".to_owned(),
        TokenKind::InlineStyleBlock { scoped: false, .. } => "style { ... }".to_owned(),
        TokenKind::Eof => "文件结束".to_owned(),
    }
}
