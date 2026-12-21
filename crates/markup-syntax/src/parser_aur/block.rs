//! `.aur` 花括号块写法解析器（`column.card(gap: 12) { ... }`）。

use crate::ir::{ClassIr, ComponentImport, ElementIr, InlineStyle, NodeIr, StyleUse, SyntaxDialect, ViewIr};
use crate::lexer::{TokenKind, lex_aur_block};
use crate::span::{Diagnostic, Span};

use super::expr::{ExprParser, describe_token};
use super::{derive_component_alias, is_valid_component_alias, mixed_dialect_error, node_span, push_attr_or_event};

pub(super) fn parse_block_aur(src: &str) -> Result<ViewIr, Diagnostic> {
    let tokens = lex_aur_block(src)?;
    let mut p = BlockParser { ep: ExprParser::new(&tokens) };
    let mut styles = Vec::new();
    let mut inline_styles = Vec::new();
    let mut imports = Vec::new();
    loop {
        match &p.ep.peek().kind {
            TokenKind::Ident(s) if s == "use" => styles.push(p.parse_use()?),
            TokenKind::Ident(s) if s == "import" => imports.push(p.parse_import()?),
            TokenKind::InlineStyleBlock { .. } => inline_styles.push(p.parse_inline_style()?),
            _ => break,
        }
    }
    if matches!(p.ep.peek().kind, TokenKind::Lt) {
        return Err(mixed_dialect_error(SyntaxDialect::Block, p.ep.peek().span));
    }
    let root = p.parse_node()?;
    while matches!(p.ep.peek().kind, TokenKind::InlineStyleBlock { .. }) {
        inline_styles.push(p.parse_inline_style()?);
    }
    if !p.ep.is_eof() {
        if matches!(p.ep.peek().kind, TokenKind::Lt) {
            return Err(mixed_dialect_error(SyntaxDialect::Block, p.ep.peek().span));
        }
        return Err(Diagnostic::new(
            "`.aur` 文件只能有一个根节点",
            p.ep.peek().span,
        )
        .with_hint("请用 `column { ... }` 或 `row { ... }` 包裹多个并列节点（样式块可写在根节点之前或之后）"));
    }
    Ok(ViewIr { dialect: SyntaxDialect::Block, styles, inline_styles, imports, root })
}

struct BlockParser<'a> {
    ep: ExprParser<'a>,
}

impl<'a> BlockParser<'a> {
    fn parse_use(&mut self) -> Result<StyleUse, Diagnostic> {
        let start = self.ep.bump().span; // `use`
        let scoped = if matches!(&self.ep.peek().kind, TokenKind::Ident(s) if s == "scoped") {
            self.ep.bump();
            true
        } else {
            false
        };
        let tok = self.ep.bump();
        let TokenKind::Str(path) = &tok.kind else {
            return Err(Diagnostic::new(
                "`use` 后需要样式表路径字符串，例如 `use \"./panel.aurs\"` 或 `use scoped \"./card.aurs\"`",
                tok.span,
            ));
        };
        let mut end = tok.span;
        if let TokenKind::Semi = self.ep.peek().kind {
            end = self.ep.bump().span;
        }
        Ok(StyleUse { path: path.clone(), scoped, span: start.merge(end) })
    }

    fn parse_inline_style(&mut self) -> Result<InlineStyle, Diagnostic> {
        let tok = self.ep.bump();
        let TokenKind::InlineStyleBlock { scoped, content, content_span } = &tok.kind else {
            return Err(Diagnostic::new("期望内联样式块 `style { ... }`", tok.span));
        };
        Ok(InlineStyle {
            source: content.clone(),
            scoped: *scoped,
            span: tok.span,
            content_span: *content_span,
        })
    }

    fn parse_import(&mut self) -> Result<ComponentImport, Diagnostic> {
        let start = self.ep.bump().span; // `import`
        let (alias, alias_span, source, source_span, mut end) = match &self.ep.peek().kind {
            // 简写：`import "./card.aur"` 或 `import "./card.aur" as Card`
            TokenKind::Str(_) => {
                let path_tok = self.ep.bump();
                let TokenKind::Str(path) = &path_tok.kind else { unreachable!() };
                let src_span = path_tok.span;
                let mut end = src_span;
                let (alias, a_span) = if matches!(&self.ep.peek().kind, TokenKind::Ident(s) if s == "as") {
                    self.ep.bump();
                    let alias_tok = self.ep.bump();
                    let TokenKind::Ident(a) = &alias_tok.kind else {
                        return Err(Diagnostic::new("`as` 后需要组件别名（大写开头，例如 `Card`）", alias_tok.span));
                    };
                    end = alias_tok.span;
                    (a.clone(), alias_tok.span)
                } else {
                    let Some(derived) = derive_component_alias(path) else {
                        return Err(Diagnostic::new(
                            format!("无法从 `{path}` 推导组件名，请显式指定别名"),
                            src_span,
                        )
                        .with_hint("例如：`import Card from \"./card.aur\"` 或 `import \"./card.aur\" as Card`"));
                    };
                    (derived, src_span)
                };
                (alias, a_span, path.clone(), src_span, end)
            }
            // 标准：`import Card from "./card.aur"` 或 `import Badge from crate::widgets::Badge`
            TokenKind::Ident(_) => {
                let alias_tok = self.ep.bump();
                let TokenKind::Ident(alias) = &alias_tok.kind else { unreachable!() };
                let a_span = alias_tok.span;
                let from_tok = self.ep.bump();
                if !matches!(&from_tok.kind, TokenKind::Ident(s) if s == "from") {
                    return Err(Diagnostic::new(
                        "`import` 声明缺少 `from` 关键字",
                        from_tok.span,
                    )
                    .with_hint("例如：`import Card from \"./card.aur\"` 或 `import Badge from crate::widgets::Badge`"));
                }
                match &self.ep.peek().kind {
                    TokenKind::Str(_) => {
                        let path_tok = self.ep.bump();
                        let TokenKind::Str(path) = &path_tok.kind else { unreachable!() };
                        (alias.clone(), a_span, path.clone(), path_tok.span, path_tok.span)
                    }
                    TokenKind::Ident(_) => {
                        let first = self.ep.bump();
                        let TokenKind::Ident(seg0) = &first.kind else { unreachable!() };
                        let mut full = seg0.clone();
                        let mut s_end = first.span;
                        while matches!(self.ep.peek().kind, TokenKind::Colon)
                            && matches!(self.ep.peek_at(1).map(|t| &t.kind), Some(TokenKind::Colon))
                        {
                            self.ep.bump();
                            self.ep.bump();
                            let seg_tok = self.ep.bump();
                            let TokenKind::Ident(seg) = &seg_tok.kind else {
                                return Err(Diagnostic::new("`::` 后需要路径段标识符", seg_tok.span));
                            };
                            full.push_str("::");
                            full.push_str(seg);
                            s_end = seg_tok.span;
                        }
                        let src_span = first.span.merge(s_end);
                        (alias.clone(), a_span, full, src_span, s_end)
                    }
                    _ => {
                        return Err(Diagnostic::new(
                            "`from` 后需要 `.aur` 文件路径字符串或 Rust 组件路径",
                            self.ep.peek().span,
                        )
                        .with_hint("例如：`import Card from \"./card.aur\"` 或 `import Badge from crate::widgets::Badge`"));
                    }
                }
            }
            _ => {
                return Err(Diagnostic::new(
                    "`import` 后需要组件别名或文件路径，例如 `import Card from \"./card.aur\"`",
                    self.ep.peek().span,
                ));
            }
        };

        if let TokenKind::Semi = self.ep.peek().kind {
            end = self.ep.bump().span;
        }
        if !is_valid_component_alias(&alias) {
            return Err(Diagnostic::new(
                format!("组件别名 `{alias}` 必须以大写英文字母开头，且仅含字母、数字与下划线"),
                alias_span,
            )
            .with_hint("例如：`import UserCard from \"./user_card.aur\"`"));
        }
        let is_aur = source.ends_with(".aur");
        Ok(ComponentImport {
            alias,
            source,
            is_aur,
            span: start.merge(end),
            source_span,
            alias_span,
        })
    }

    fn parse_node(&mut self) -> Result<NodeIr, Diagnostic> {
        if matches!(self.ep.peek().kind, TokenKind::Lt) {
            return Err(mixed_dialect_error(SyntaxDialect::Block, self.ep.peek().span));
        }
        match &self.ep.peek().kind {
            TokenKind::Ident(s) if s == "if" => self.parse_if(),
            TokenKind::Ident(s) if s == "for" => self.parse_for(),
            TokenKind::Ident(s) if s == "import" => Err(Diagnostic::new(
                "`import` 声明必须写在文件顶部（根节点之前）",
                self.ep.peek().span,
            )),
            TokenKind::InlineStyleBlock { .. } => Err(Diagnostic::new(
                "`style { ... }` 内联样式块必须写在文件顶层（根节点之前或之后）",
                self.ep.peek().span,
            )),
            TokenKind::Ident(_) => self.parse_element().map(NodeIr::Element),
            _ => Err(Diagnostic::new(
                format!("期望节点名、`if` 或 `for`，实际遇到 `{}`", describe_token(self.ep.peek())),
                self.ep.peek().span,
            )),
        }
    }

    fn parse_if(&mut self) -> Result<NodeIr, Diagnostic> {
        let start = self.ep.bump().span; // `if`
        let cond = self.ep.parse_expr()?;
        let (then_branch, mut end) = self.parse_block_children()?;
        let mut else_branch = Vec::new();
        if matches!(&self.ep.peek().kind, TokenKind::Ident(s) if s == "else") {
            self.ep.bump();
            if matches!(&self.ep.peek().kind, TokenKind::Ident(s) if s == "if") {
                let nested = self.parse_if()?;
                end = node_span(&nested);
                else_branch.push(nested);
            } else {
                let (eb, e_end) = self.parse_block_children()?;
                else_branch = eb;
                end = e_end;
            }
        }
        Ok(NodeIr::If { cond, then_branch, else_branch, span: start.merge(end) })
    }

    fn parse_for(&mut self) -> Result<NodeIr, Diagnostic> {
        let start = self.ep.bump().span; // `for`
        let item_tok = self.ep.bump();
        let TokenKind::Ident(item) = &item_tok.kind else {
            return Err(Diagnostic::new("`for` 后需要循环项变量名", item_tok.span));
        };
        let in_tok = self.ep.bump();
        if !matches!(&in_tok.kind, TokenKind::Ident(s) if s == "in") {
            return Err(Diagnostic::new("`for` 循环缺少 `in` 关键字", in_tok.span));
        }
        let iter = self.ep.parse_expr()?;
        let key = if matches!(&self.ep.peek().kind, TokenKind::Ident(s) if s == "key") {
            self.ep.bump();
            Some(self.ep.parse_expr()?)
        } else {
            None
        };
        let (body, end) = self.parse_block_children()?;
        Ok(NodeIr::For { item: item.clone(), key, iter, body, span: start.merge(end) })
    }

    fn parse_element(&mut self) -> Result<ElementIr, Diagnostic> {
        let tag_tok = self.ep.bump();
        let TokenKind::Ident(tag) = &tag_tok.kind else {
            return Err(Diagnostic::new("期望元素名", tag_tok.span));
        };
        let mut tag = tag.clone();
        let start = tag_tok.span;
        let mut end = start;
        // 支持路径限定的自定义/第三方组件，如 `kit::badge`、`self::user_card`
        while matches!(self.ep.peek().kind, TokenKind::Colon)
            && matches!(self.ep.peek_at(1).map(|t| &t.kind), Some(TokenKind::Colon))
        {
            self.ep.bump();
            self.ep.bump();
            let seg_tok = self.ep.bump();
            let TokenKind::Ident(seg) = &seg_tok.kind else {
                return Err(Diagnostic::new("`::` 后期望组件名", seg_tok.span));
            };
            tag.push_str("::");
            tag.push_str(seg);
            end = seg_tok.span;
        }
        let mut classes = Vec::new();
        let mut style = Vec::new();
        let mut args = Vec::new();
        let mut attrs = Vec::new();
        let mut events = Vec::new();
        let mut children = Vec::new();

        // 紧跟在元素名后的 `.class1.class-two` 类名简写
        while matches!(self.ep.peek().kind, TokenKind::Dot) {
            self.ep.bump();
            let (cls, cls_end) = self.parse_class_ident()?;
            classes.push(ClassIr::Static(cls));
            end = cls_end;
        }

        // 可选参数/属性列表 `(arg1, key: value, class.active: cond, on_click: handler)`
        if self.ep.eat(&TokenKind::LParen) {
            if !matches!(self.ep.peek().kind, TokenKind::RParen) {
                loop {
                    if self.is_dynamic_class_entry() {
                        let variant = matches!(&self.ep.bump().kind, TokenKind::Ident(s) if s == "variant");
                        self.ep.bump(); // `.`
                        let (cls, _) = self.parse_class_ident()?;
                        self.ep.expect(&TokenKind::Colon, ":")?;
                        let cond = self.ep.parse_expr()?;
                        classes.push(if variant { ClassIr::Variant(cls, cond) } else { ClassIr::When(cls, cond) });
                    } else if self.is_named_attr() {
                        let name_tok = self.ep.bump();
                        let TokenKind::Ident(name) = &name_tok.kind else { unreachable!() };
                        let name = name.clone();
                        self.ep.expect(&TokenKind::Colon, ":")?;
                        let value = self.ep.parse_expr()?;
                        let span = name_tok.span.merge(value.span());
                        push_attr_or_event(&name, value, span, &mut classes, &mut style, &mut attrs, &mut events)?;
                    } else {
                        args.push(self.ep.parse_expr()?);
                    }
                    if !self.ep.eat(&TokenKind::Comma) {
                        break;
                    }
                    if matches!(self.ep.peek().kind, TokenKind::RParen) {
                        break;
                    }
                }
            }
            end = self.ep.expect(&TokenKind::RParen, ")")?;
        }

        // 可选子节点块 `{ ... }`
        if matches!(self.ep.peek().kind, TokenKind::LBrace) {
            let (ch, b_end) = self.parse_block_children()?;
            children = ch;
            end = b_end;
        }

        Ok(ElementIr {
            tag,
            classes,
            style,
            args,
            attrs,
            events,
            children,
            span: start.merge(end),
        })
    }

    fn parse_class_ident(&mut self) -> Result<(String, Span), Diagnostic> {
        let first = self.ep.bump();
        let TokenKind::Ident(mut name) = first.kind.clone() else {
            return Err(Diagnostic::new("`.` 后需要样式类名", first.span));
        };
        let mut end = first.span;
        // 允许紧连的 `-ident`（例如 `.btn-primary`）
        while matches!(self.ep.peek().kind, TokenKind::Minus) && self.ep.peek().span.start == end.end {
            let minus = self.ep.bump();
            let next = self.ep.bump();
            if next.span.start != minus.span.end {
                return Err(Diagnostic::new("类名中的 `-` 前后不能有空白", minus.span));
            }
            match &next.kind {
                TokenKind::Ident(seg) => {
                    name.push('-');
                    name.push_str(seg);
                    end = next.span;
                }
                TokenKind::Int(n) => {
                    name.push('-');
                    name.push_str(&n.to_string());
                    end = next.span;
                }
                _ => return Err(Diagnostic::new("`-` 后期望类名片段", next.span)),
            }
        }
        Ok((name, end))
    }

    fn is_named_attr(&self) -> bool {
        matches!(self.ep.peek().kind, TokenKind::Ident(_))
            && matches!(self.ep.peek_at(1).map(|t| &t.kind), Some(TokenKind::Colon))
    }

    fn is_dynamic_class_entry(&self) -> bool {
        matches!(&self.ep.peek().kind, TokenKind::Ident(s) if matches!(s.as_str(), "class" | "variant"))
            && matches!(self.ep.peek_at(1).map(|t| &t.kind), Some(TokenKind::Dot))
    }

    fn parse_block_children(&mut self) -> Result<(Vec<NodeIr>, Span), Diagnostic> {
        self.ep.expect(&TokenKind::LBrace, "{")?;
        let mut nodes = Vec::new();
        while !matches!(self.ep.peek().kind, TokenKind::RBrace | TokenKind::Eof) {
            if matches!(self.ep.peek().kind, TokenKind::Lt) {
                return Err(mixed_dialect_error(SyntaxDialect::Block, self.ep.peek().span));
            }
            nodes.push(self.parse_node()?);
        }
        let end = self.ep.expect(&TokenKind::RBrace, "}")?;
        Ok((nodes, end))
    }
}
