//! `.aur` 尖括号标签写法解析器（`<column class="card" gap=12>...</column>`）。

use crate::ir::{
    ClassIr, ComponentImport, ElementIr, ExprIr, InlineStyle, InterpPart, LiteralIr, NodeIr, StyleUse,
    SyntaxDialect, ViewIr,
};
use crate::lexer::is_ident_continue;
use crate::schema;
use crate::span::{Diagnostic, Span};

use super::expr::{parse_expr_with_offset, parse_interpolated_string};
use super::{derive_component_alias, is_valid_component_alias, mixed_dialect_error, node_span, push_attr_or_event};

enum ParsedStyleTag {
    External(StyleUse),
    Inline(InlineStyle),
}

pub(super) fn parse_tag_aur(src: &str) -> Result<ViewIr, Diagnostic> {
    let mut p = TagParser { src, pos: 0 };
    let mut styles = Vec::new();
    let mut inline_styles = Vec::new();
    let mut imports = Vec::new();
    p.skip_ws_and_comments()?;
    loop {
        match p.peek_tag_name() {
            Some("style") => match p.parse_style_tag()? {
                ParsedStyleTag::External(u) => styles.push(u),
                ParsedStyleTag::Inline(i) => inline_styles.push(i),
            },
            Some("import") => imports.push(p.parse_import_tag()?),
            _ => break,
        }
        p.skip_ws_and_comments()?;
    }
    if p.pos >= p.src.len() {
        return Err(Diagnostic::new("`.aur` 文件缺少根视图标签", Span::new(p.pos, p.pos)));
    }
    if !p.rest().starts_with('<') {
        return Err(mixed_dialect_error(SyntaxDialect::Tag, p.next_token_span()));
    }
    let root = p.parse_node()?;
    p.skip_ws_and_comments()?;
    while p.peek_tag_name() == Some("style") {
        match p.parse_style_tag()? {
            ParsedStyleTag::External(u) => styles.push(u),
            ParsedStyleTag::Inline(i) => inline_styles.push(i),
        }
        p.skip_ws_and_comments()?;
    }
    if p.pos < p.src.len() {
        if !p.rest().starts_with('<') {
            return Err(mixed_dialect_error(SyntaxDialect::Tag, p.next_token_span()));
        }
        return Err(Diagnostic::new("`.aur` 文件只能有一个根标签", p.next_token_span())
            .with_hint("请用 `<column>...</column>` 或 `<row>...</row>` 包裹多个并列标签（`<style>` 可写在根标签之前或之后）"));
    }
    Ok(ViewIr { dialect: SyntaxDialect::Tag, styles, inline_styles, imports, root })
}

struct TagParser<'a> {
    src: &'a str,
    pos: usize,
}

type OpenTag = (String, Vec<(String, ExprIr, Span)>, bool);

impl<'a> TagParser<'a> {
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

    fn next_token_span(&self) -> Span {
        let start = self.pos;
        let mut end = start;
        for ch in self.rest().chars() {
            if ch.is_whitespace() || ch == '<' || ch == '>' {
                break;
            }
            end += ch.len_utf8();
        }
        Span::new(start, end.max((start + 1).min(self.src.len())))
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
            if self.rest().starts_with("<!--") {
                let start = self.pos;
                self.pos += 4;
                let Some(idx) = self.rest().find("-->") else {
                    return Err(Diagnostic::new("标签注释未闭合（缺少 `-->`）", Span::new(start, self.src.len())));
                };
                self.pos += idx + 3;
                continue;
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
                let Some(idx) = self.rest().find("*/") else {
                    return Err(Diagnostic::new("块注释未闭合（缺少 `*/`）", Span::new(start, self.src.len())));
                };
                self.pos += idx + 2;
                continue;
            }
            break;
        }
        Ok(())
    }

    fn peek_tag_name(&self) -> Option<&'a str> {
        let rest = self.rest().strip_prefix('<')?;
        let end = scan_tag_name_len(rest);
        (end > 0).then_some(&rest[..end])
    }

    fn parse_style_tag(&mut self) -> Result<ParsedStyleTag, Diagnostic> {
        let start = self.pos;
        let (tag, attrs, self_closing) = self.parse_open_tag()?;
        debug_assert_eq!(tag, "style");
        let mut path = None;
        let mut scoped = false;
        for (name, value, span) in attrs {
            if name == "src" {
                match value {
                    ExprIr::Literal(LiteralIr::Str(s), _) => path = Some(s),
                    _ => return Err(Diagnostic::new("`<style src=...>` 需要路径字符串字面量", span)),
                }
            } else if name == "scoped" {
                match value {
                    ExprIr::Literal(LiteralIr::Bool(b), _) => scoped = b,
                    _ => return Err(Diagnostic::new("`<style scoped>` 仅接受布尔值或裸写 `scoped`", span)),
                }
            } else {
                return Err(Diagnostic::new(format!("`<style>` 不支持属性 `{name}`"), span));
            }
        }
        if self_closing {
            let end = self.pos;
            let Some(path) = path else {
                return Err(Diagnostic::new(
                    "自闭合 `<style />` 缺少 `src` 属性",
                    Span::new(start, end),
                )
                .with_hint("引入外部样式表请写 `<style src=\"./panel.aurs\" />`，或写成 `<style scoped>...</style>` 内联样式"));
            };
            return Ok(ParsedStyleTag::External(StyleUse { path, scoped, span: Span::new(start, end) }));
        }

        let body_start = self.pos;
        let body_end = self.scan_until_style_close(start)?;
        let end = self.pos;
        let body = &self.src[body_start..body_end];
        if let Some(path) = path {
            if !body.trim().is_empty() {
                return Err(Diagnostic::new(
                    "`<style>` 不能同时指定 `src` 与内联样式正文",
                    Span::new(start, end),
                ));
            }
            return Ok(ParsedStyleTag::External(StyleUse { path, scoped, span: Span::new(start, end) }));
        }
        Ok(ParsedStyleTag::Inline(InlineStyle {
            source: body.to_owned(),
            scoped,
            span: Span::new(start, end),
            content_span: Span::new(body_start, body_end),
        }))
    }

    /// 扫描 `<style>` 正文直至匹配的 `</style>`（跳过字符串字面量与 `//` / `/* */` 注释），
    /// 返回正文结束偏移并将 `self.pos` 推进到 `</style>` 之后。
    fn scan_until_style_close(&mut self, open_start: usize) -> Result<usize, Diagnostic> {
        while self.pos < self.src.len() {
            let rest = self.rest();
            if let Some(after) = rest.strip_prefix("</style") {
                let trimmed = after.trim_start();
                if let Some(gt_rel) = trimmed.strip_prefix('>') {
                    let body_end = self.pos;
                    let consumed = rest.len() - gt_rel.len();
                    self.pos += consumed;
                    return Ok(body_end);
                }
            }
            if rest.starts_with("//") {
                while let Some(c) = self.bump() {
                    if c == '\n' {
                        break;
                    }
                }
                continue;
            }
            if rest.starts_with("/*") {
                let c_start = self.pos;
                self.pos += 2;
                let Some(idx) = self.rest().find("*/") else {
                    return Err(Diagnostic::new("内联样式中的块注释未闭合（缺少 `*/`）", Span::new(c_start, self.src.len())));
                };
                self.pos += idx + 2;
                continue;
            }
            if let Some(q @ ('"' | '\'')) = self.peek() {
                self.bump();
                while let Some(c) = self.bump() {
                    if c == '\\' {
                        let _ = self.bump();
                    } else if c == q {
                        break;
                    }
                }
                continue;
            }
            self.bump();
        }
        Err(Diagnostic::new(
            "`<style>` 内联样式块未闭合（缺少 `</style>`）",
            Span::new(open_start, self.src.len()),
        ))
    }

    fn parse_import_tag(&mut self) -> Result<ComponentImport, Diagnostic> {
        let start = self.pos;
        let (tag, attrs, self_closing) = self.parse_open_tag()?;
        debug_assert_eq!(tag, "import");
        if !self_closing {
            self.skip_ws_and_comments()?;
            self.parse_close_tag("import")?;
        }
        let end = self.pos;
        let mut source: Option<(String, Span)> = None;
        let mut alias: Option<(String, Span)> = None;
        for (name, value, span) in attrs {
            if name == "from" {
                match value {
                    ExprIr::Literal(LiteralIr::Str(s), v_span) => source = Some((s, v_span)),
                    _ => return Err(Diagnostic::new("`<import from=...>` 需要路径字符串字面量", span)),
                }
            } else if name == "as" {
                match value {
                    ExprIr::Literal(LiteralIr::Str(s), v_span) | ExprIr::Ident(s, v_span) => alias = Some((s, v_span)),
                    _ => return Err(Diagnostic::new("`<import as=...>` 需要组件别名（如 `as=\"Card\"`）", span)),
                }
            } else {
                return Err(Diagnostic::new(format!("`<import>` 不支持属性 `{name}`"), span)
                    .with_hint("支持 `from=\"./card.aur\"` 与可选 `as=\"Card\"`"));
            }
        }
        let Some((source, source_span)) = source else {
            return Err(Diagnostic::new(
                "`<import>` 缺少 `from` 属性，例如 `<import from=\"./card.aur\" as=\"Card\" />`",
                Span::new(start, end),
            ));
        };
        let (alias, alias_span) = match alias {
            Some((a, sp)) => (a, sp),
            None => {
                let Some(derived) = derive_component_alias(&source) else {
                    return Err(Diagnostic::new(
                        format!("无法从 `{source}` 推导组件名，请补充 `as=\"...\"`"),
                        source_span,
                    )
                    .with_hint("例如：`<import from=\"./card.aur\" as=\"Card\" />`"));
                };
                (derived, source_span)
            }
        };
        if !is_valid_component_alias(&alias) {
            return Err(Diagnostic::new(
                format!("组件别名 `{alias}` 必须以大写英文字母开头，且仅含字母、数字与下划线"),
                alias_span,
            )
            .with_hint("例如：`as=\"UserCard\"`"));
        }
        let is_aur = source.ends_with(".aur");
        Ok(ComponentImport {
            alias,
            source,
            is_aur,
            span: Span::new(start, end),
            source_span,
            alias_span,
        })
    }

    fn parse_node(&mut self) -> Result<NodeIr, Diagnostic> {
        self.skip_ws_and_comments()?;
        if !self.rest().starts_with('<') {
            return Err(mixed_dialect_error(SyntaxDialect::Tag, self.next_token_span()));
        }
        if self.rest().starts_with("</") {
            return Err(Diagnostic::new("多余的闭合标签", self.next_token_span()));
        }
        match self.peek_tag_name() {
            Some("if") => self.parse_conditional_tag("if"),
            Some("for") => self.parse_for_tag(),
            Some("else") | Some("else-if") => Err(Diagnostic::new("`<else>` / `<else-if>` 必须紧跟在 `</if>` 之后", self.next_token_span())),
            Some("style") => Err(Diagnostic::new("`<style>` 必须写在文件顶层（根标签之前或之后）", self.next_token_span())),
            Some("import") => Err(Diagnostic::new("`<import>` 必须写在文件顶部（根标签之前）", self.next_token_span())),
            Some(_) => self.parse_element_tag().map(NodeIr::Element),
            None => Err(Diagnostic::new("`<` 后缺少标签名", self.next_token_span())),
        }
    }

    fn parse_conditional_tag(&mut self, tag_name: &str) -> Result<NodeIr, Diagnostic> {
        let start = self.pos;
        let (_tag, attrs, self_closing) = self.parse_open_tag()?;
        let mut cond = None;
        for (name, value, span) in attrs {
            if name == "when" || name == "cond" {
                cond = Some(value);
            } else {
                return Err(Diagnostic::new(format!("`<{tag_name}>` 不支持属性 `{name}`"), span)
                    .with_hint("条件属性请写 `when={expr}`"));
            }
        }
        let Some(cond) = cond else {
            return Err(Diagnostic::new(format!("`<{tag_name}>` 缺少 `when={{...}}` 条件属性"), Span::new(start, self.pos)));
        };
        let then_branch = if self_closing { Vec::new() } else { self.parse_container_children(tag_name)? };
        let mut end = self.pos;
        let mut else_branch = Vec::new();
        self.skip_ws_and_comments()?;
        if self.peek_tag_name() == Some("else-if") {
            let nested = self.parse_conditional_tag("else-if")?;
            end = node_span(&nested).end;
            else_branch.push(nested);
        } else if self.peek_tag_name() == Some("else") {
            let (_, e_attrs, e_self_closing) = self.parse_open_tag()?;
            if let Some((n, _, sp)) = e_attrs.into_iter().next() {
                return Err(Diagnostic::new(format!("`<else>` 不接受属性 `{n}`"), sp));
            }
            if !e_self_closing {
                else_branch = self.parse_container_children("else")?;
            }
            end = self.pos;
        }
        Ok(NodeIr::If { cond, then_branch, else_branch, span: Span::new(start, end) })
    }

    fn parse_for_tag(&mut self) -> Result<NodeIr, Diagnostic> {
        let start = self.pos;
        let (_tag, attrs, self_closing) = self.parse_open_tag()?;
        let mut iter = None;
        let mut item = None;
        let mut key = None;
        for (name, value, span) in attrs {
            match name.as_str() {
                "each" | "in" => iter = Some(value),
                "item" | "as" => match value {
                    ExprIr::Ident(s, _) | ExprIr::Literal(LiteralIr::Str(s), _) => item = Some(s),
                    _ => return Err(Diagnostic::new("`<for item=...>` 需要循环项标识符", span)),
                },
                "key" => key = Some(value),
                _ => {
                    return Err(Diagnostic::new(format!("`<for>` 不支持属性 `{name}`"), span)
                        .with_hint("支持 `each={items}`、`item={x}` 与可选 `key={x.id}`"));
                }
            }
        }
        let Some(iter) = iter else {
            return Err(Diagnostic::new("`<for>` 缺少 `each={...}` 属性", Span::new(start, self.pos)));
        };
        let Some(item) = item else {
            return Err(Diagnostic::new("`<for>` 缺少 `item={...}` 属性", Span::new(start, self.pos)));
        };
        let body = if self_closing { Vec::new() } else { self.parse_container_children("for")? };
        Ok(NodeIr::For { item, key, iter, body, span: Span::new(start, self.pos) })
    }

    fn parse_element_tag(&mut self) -> Result<ElementIr, Diagnostic> {
        let start = self.pos;
        let (tag, raw_attrs, self_closing) = self.parse_open_tag()?;
        let mut classes = Vec::new();
        let mut style = Vec::new();
        let mut args = Vec::new();
        let mut attrs = Vec::new();
        let mut events = Vec::new();

        for (name, value, span) in raw_attrs {
            if let Some(axis) = name.strip_prefix("variant:") {
                if axis.is_empty() || !axis.chars().all(crate::lexer::is_class_char) {
                    return Err(Diagnostic::new("变体缺少名称，例如 variant:tone={tone}", span));
                }
                classes.push(ClassIr::Variant(axis.into(), value));
            } else if let Some(cls) = name.strip_prefix("class:") {
                if cls.is_empty() {
                    return Err(Diagnostic::new("动态类名缺少类名，例如 `class:active={is_active}`", span));
                }
                if !cls.chars().all(crate::lexer::is_class_char) {
                    return Err(Diagnostic::new(format!("无效的样式类名 `{cls}`"), span));
                }
                classes.push(ClassIr::When(cls.to_owned(), value));
            } else if name.starts_with("class.") {
                return Err(Diagnostic::new("标签的条件类名请写 `class:active={条件}`", span));
            } else {
                push_attr_or_event(&name, value, span, &mut classes, &mut style, &mut attrs, &mut events)?;
            }
        }

        let mut children = Vec::new();
        if !self_closing {
            let text_as_arg = schema::element_spec(&tag).is_some_and(|e| e.text_as_arg)
                || schema::is_custom_component(&tag);
            if text_as_arg {
                let (maybe_text, sub_nodes) = self.parse_text_or_children(&tag)?;
                if let Some(expr) = maybe_text {
                    args.insert(0, expr);
                }
                children = sub_nodes;
            } else {
                children = self.parse_container_children(&tag)?;
            }
        }

        Ok(ElementIr {
            tag,
            classes,
            style,
            args,
            attrs,
            events,
            children,
            span: Span::new(start, self.pos),
        })
    }

    fn parse_open_tag(&mut self) -> Result<OpenTag, Diagnostic> {
        let open_start = self.pos;
        if self.bump() != Some('<') {
            return Err(Diagnostic::new("期望 `<`", Span::new(open_start, open_start + 1)));
        }
        let name_len = scan_tag_name_len(self.rest());
        let tag = self.src[self.pos..self.pos + name_len].to_owned();
        self.pos += name_len;
        if tag.is_empty() {
            return Err(Diagnostic::new("`<` 后缺少标签名", Span::new(open_start, self.pos)));
        }

        let mut attrs = Vec::new();
        loop {
            self.skip_ws_and_comments()?;
            if self.rest().starts_with("/>") {
                self.pos += 2;
                return Ok((tag, attrs, true));
            }
            if self.rest().starts_with('>') {
                self.pos += 1;
                return Ok((tag, attrs, false));
            }
            if self.pos >= self.src.len() {
                return Err(Diagnostic::new(format!("标签 `<{tag}>` 未闭合"), Span::new(open_start, self.pos)));
            }
            // 解析属性名（支持 `class:active`、`on_click`）
            let attr_start = self.pos;
            while let Some(c) = self.peek() {
                if is_ident_continue(c) || c == ':' || c == '.' || c == '-' {
                    self.bump();
                } else {
                    break;
                }
            }
            let attr_name = self.src[attr_start..self.pos].to_owned();
            if attr_name.is_empty() {
                return Err(Diagnostic::new(
                    format!("标签 `<{tag}>` 内出现无效字符 `{}`", self.peek().unwrap_or(' ')),
                    Span::new(self.pos, self.pos + 1),
                ));
            }
            self.skip_ws_and_comments()?;
            if self.peek() == Some('=') {
                self.bump();
                self.skip_ws_and_comments()?;
                let value = self.parse_tag_attr_value()?;
                let span = Span::new(attr_start, value.span().end);
                attrs.push((attr_name, value, span));
            } else {
                // 布尔简写：`<button disabled>` -> `disabled = true`
                let span = Span::new(attr_start, self.pos);
                attrs.push((attr_name, ExprIr::Literal(LiteralIr::Bool(true), span), span));
            }
        }
    }

    fn parse_tag_attr_value(&mut self) -> Result<ExprIr, Diagnostic> {
        let start = self.pos;
        match self.peek() {
            Some('{') => {
                self.bump();
                let expr_start = self.pos;
                let expr_end = self.scan_balanced_brace(start)?;
                let inner = &self.src[expr_start..expr_end];
                if inner.trim().is_empty() {
                    return Err(Diagnostic::new("属性表达式 `{}` 不能为空", Span::new(start, self.pos)));
                }
                parse_expr_with_offset(inner, expr_start)
            }
            Some(q @ ('"' | '\'')) => {
                self.bump();
                let mut raw = String::new();
                while let Some(c) = self.bump() {
                    if c == q {
                        let span = Span::new(start, self.pos);
                        return parse_interpolated_string(&raw, span, true);
                    }
                    if c == '\\' {
                        let Some(esc) = self.bump() else {
                            return Err(Diagnostic::new("字符串转义未结束", Span::new(start, self.pos)));
                        };
                        match esc {
                            'n' => raw.push('\n'),
                            'r' => raw.push('\r'),
                            't' => raw.push('\t'),
                            '\\' => raw.push('\\'),
                            '"' => raw.push('"'),
                            '\'' => raw.push('\''),
                            '{' => raw.push_str("\\{"),
                            '}' => raw.push_str("\\}"),
                            other => return Err(Diagnostic::new(format!("不支持的转义字符 `\\{other}`"), Span::new(start, self.pos))),
                        }
                    } else {
                        raw.push(c);
                    }
                }
                Err(Diagnostic::new("属性字符串未闭合", Span::new(start, self.pos)))
            }
            Some(_) => {
                // 无花括号简洁字面量：如 `gap=12`、`width=100%`、`color=#2563eb`、`color=$accent`、`align=center`
                while let Some(c) = self.peek() {
                    if c.is_whitespace() || c == '>' || (c == '/' && self.rest().starts_with("/>")) {
                        break;
                    }
                    self.bump();
                }
                let raw = &self.src[start..self.pos];
                parse_expr_with_offset(raw, start)
            }
            None => Err(Diagnostic::new("`=` 后缺少属性值", Span::new(start, start))),
        }
    }

    fn scan_balanced_brace(&mut self, open_start: usize) -> Result<usize, Diagnostic> {
        let mut depth = 1usize;
        let mut in_quote: Option<char> = None;
        while let Some(c) = self.peek() {
            if let Some(q) = in_quote {
                self.bump();
                if c == '\\' {
                    let _ = self.bump();
                } else if c == q {
                    in_quote = None;
                }
                continue;
            }
            match c {
                '"' | '\'' => {
                    in_quote = Some(c);
                    self.bump();
                }
                '{' => {
                    depth += 1;
                    self.bump();
                }
                '}' => {
                    depth -= 1;
                    let end = self.pos;
                    self.bump();
                    if depth == 0 {
                        return Ok(end);
                    }
                }
                _ => {
                    self.bump();
                }
            }
        }
        Err(Diagnostic::new("属性表达式 `{...}` 缺少闭合的 `}`", Span::new(open_start, self.pos)))
    }

    fn parse_container_children(&mut self, open_tag: &str) -> Result<Vec<NodeIr>, Diagnostic> {
        let mut children = Vec::new();
        loop {
            self.skip_ws_and_comments()?;
            if self.pos >= self.src.len() {
                return Err(Diagnostic::new(
                    format!("标签 `<{open_tag}>` 缺少闭合标签 `</{open_tag}>`"),
                    Span::new(self.pos, self.pos),
                ));
            }
            if self.rest().starts_with("</") {
                self.parse_close_tag(open_tag)?;
                return Ok(children);
            }
            if !self.rest().starts_with('<') {
                return Err(mixed_dialect_error(SyntaxDialect::Tag, self.next_token_span()));
            }
            children.push(self.parse_node()?);
        }
    }

    fn parse_text_or_children(&mut self, open_tag: &str) -> Result<(Option<ExprIr>, Vec<NodeIr>), Diagnostic> {
        let saved = self.pos;
        self.skip_ws_and_comments()?;
        if self.rest().starts_with("</") {
            self.parse_close_tag(open_tag)?;
            return Ok((None, Vec::new()));
        }
        // 如果第一个非空子内容是子标签（如 `<button><row>...</row></button>`），按子元素列表解析
        if self.rest().starts_with('<') {
            let children = self.parse_container_children(open_tag)?;
            return Ok((None, children));
        }

        // 否则按文本与 `{expr}` 插值内容解析直到 `</open_tag>`
        self.pos = saved;
        let text_start = self.pos;
        let mut raw_parts: Vec<InterpPart> = Vec::new();
        let mut buf = String::new();
        let mut has_expr = false;

        while self.pos < self.src.len() {
            if self.rest().starts_with("</") {
                break;
            }
            if self.rest().starts_with("<!--") {
                let cstart = self.pos;
                self.pos += 4;
                let Some(idx) = self.rest().find("-->") else {
                    return Err(Diagnostic::new("标签注释未闭合（缺少 `-->`）", Span::new(cstart, self.src.len())));
                };
                self.pos += idx + 3;
                continue;
            }
            if self.peek() == Some('<') {
                return Err(Diagnostic::new(
                    format!("`<{open_tag}>` 中不能将纯文本与子标签混排"),
                    Span::new(self.pos, self.pos + 1),
                )
                .with_hint("需要混排子元素时，请用 `<row>` 包裹各子标签"));
            }
            if self.peek() == Some('{') {
                if !buf.is_empty() {
                    raw_parts.push(InterpPart::Text(std::mem::take(&mut buf)));
                }
                let brace_start = self.pos;
                self.bump();
                let expr_start = self.pos;
                let expr_end = self.scan_balanced_brace(brace_start)?;
                let inner = &self.src[expr_start..expr_end];
                if inner.trim().is_empty() {
                    return Err(Diagnostic::new("插值 `{}` 不能为空", Span::new(brace_start, self.pos)));
                }
                let expr = parse_expr_with_offset(inner, expr_start)?;
                raw_parts.push(InterpPart::Expr(expr));
                has_expr = true;
                continue;
            }
            if let Some(c) = self.bump() {
                buf.push(c);
            }
        }
        if !buf.is_empty() {
            raw_parts.push(InterpPart::Text(buf));
        }
        let text_end = self.pos;
        self.parse_close_tag(open_tag)?;

        // 裁剪文本首尾多余缩进空白，保持 `<text>\n  你好 {name}\n</text>` 干净整洁
        trim_interp_edges(&mut raw_parts);

        let text_span = Span::new(text_start, text_end);
        if raw_parts.is_empty() {
            return Ok((None, Vec::new()));
        }
        if !has_expr {
            let joined: String = raw_parts
                .into_iter()
                .filter_map(|p| match p {
                    InterpPart::Text(t) => Some(t),
                    InterpPart::Expr(_) => None,
                })
                .collect();
            return Ok((Some(ExprIr::Literal(LiteralIr::Str(joined), text_span)), Vec::new()));
        }
        Ok((Some(ExprIr::Interp { parts: raw_parts, span: text_span }), Vec::new()))
    }

    fn parse_close_tag(&mut self, expected: &str) -> Result<(), Diagnostic> {
        let start = self.pos;
        if !self.rest().starts_with("</") {
            return Err(Diagnostic::new(
                format!("期望闭合标签 `</{expected}>`"),
                Span::new(start, (start + 2).min(self.src.len())),
            ));
        }
        self.pos += 2;
        let name_len = scan_tag_name_len(self.rest());
        let got = &self.src[self.pos..self.pos + name_len];
        self.pos += name_len;
        self.skip_ws_and_comments()?;
        if self.bump() != Some('>') {
            return Err(Diagnostic::new(format!("闭合标签 `</{got}` 缺少 `>`"), Span::new(start, self.pos)));
        }
        if got != expected {
            return Err(Diagnostic::new(
                format!("闭合标签不匹配：期望 `</{expected}>`，实际遇到 `</{got}>`"),
                Span::new(start, self.pos),
            ));
        }
        Ok(())
    }
}

/// 扫描标签名长度（允许 `::` 路径段，如 `kit::badge`、`self::user_card`）。
fn scan_tag_name_len(s: &str) -> usize {
    let mut i = 0;
    let bytes = s.as_bytes();
    while i < bytes.len() {
        if s[i..].starts_with("::") {
            i += 2;
            continue;
        }
        let ch = s[i..].chars().next().unwrap();
        if is_ident_continue(ch) || ch == '-' {
            i += ch.len_utf8();
        } else {
            break;
        }
    }
    i
}

fn trim_interp_edges(parts: &mut Vec<InterpPart>) {
    if let Some(InterpPart::Text(first)) = parts.first_mut() {
        let trimmed = first.trim_start();
        *first = trimmed.to_owned();
    }
    if let Some(InterpPart::Text(last)) = parts.last_mut() {
        let trimmed = last.trim_end();
        *last = trimmed.to_owned();
    }
    parts.retain(|p| !matches!(p, InterpPart::Text(s) if s.is_empty()));
}
