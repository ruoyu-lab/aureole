//! `.aurs` 完整样式表解析器：支持元素、通配 `*`、类名、7 种交互状态、嵌套规则、`&` 父引用、
//! 关系组合子（空格、`>`、`+`）、主题令牌 `$token`、顶层局部变量与混合单位 `calc(...)`。

use std::collections::HashMap;

use crate::ir::{
    CombinatorIr, CompoundSelectorIr, DeclIr, MediaCondIr, RuleIr, SelectorIr, SheetIr, StateIr,
    StyleUse, VarDeclIr,
};
use crate::lexer::{is_class_char, is_ident_continue, is_ident_start};
use crate::span::{Diagnostic, Span};

/// 解析一份 `.aurs` 源码为展平后的 [`SheetIr`]。
pub fn parse_aurs(src: &str) -> Result<SheetIr, Diagnostic> {
    parse_aurs_with_vars(src, &HashMap::new())
}

/// 带跨文件继承 `$var` 变量表解析一份 `.aurs` 源码（供 `@import` 链传递局部变量）。
pub fn parse_aurs_with_vars(src: &str, inherited_vars: &HashMap<String, String>) -> Result<SheetIr, Diagnostic> {
    let mut p = SheetParser {
        src,
        pos: 0,
        imports: Vec::new(),
        vars: Vec::new(),
        var_map: inherited_vars.clone(),
        rules: Vec::new(),
    };
    p.parse_root()?;
    Ok(SheetIr { imports: p.imports, vars: p.vars, rules: p.rules })
}

/// 扫描 `.aurs` 顶层的全部 `@import "..."` 声明，供调用方在展开 `$var` 前先递归加载依赖文件。
pub fn scan_aurs_imports(src: &str) -> Result<Vec<StyleUse>, Diagnostic> {
    let mut p = SheetParser {
        src,
        pos: 0,
        imports: Vec::new(),
        vars: Vec::new(),
        var_map: HashMap::new(),
        rules: Vec::new(),
    };
    loop {
        p.skip_ws_and_comments()?;
        if p.pos >= p.src.len() {
            break;
        }
        if p.rest().starts_with("@import")
            && p.rest()[7..].chars().next().is_none_or(|c| !is_ident_continue(c))
        {
            p.parse_import()?;
        } else {
            break;
        }
    }
    Ok(p.imports)
}

struct SheetParser<'a> {
    src: &'a str,
    pos: usize,
    imports: Vec<StyleUse>,
    vars: Vec<VarDeclIr>,
    var_map: HashMap<String, String>,
    rules: Vec<RuleIr>,
}

impl<'a> SheetParser<'a> {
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

    fn parse_root(&mut self) -> Result<(), Diagnostic> {
        loop {
            self.skip_ws_and_comments()?;
            if self.pos >= self.src.len() {
                break;
            }
            if self.peek() == Some('$') {
                self.parse_var_decl()?;
            } else if self.rest().starts_with("@import")
                && self.rest()[7..].chars().next().is_none_or(|c| !is_ident_continue(c))
            {
                self.parse_import()?;
            } else if self.rest().starts_with("@media")
                && self.rest()[6..].chars().next().is_none_or(|c| !is_ident_continue(c))
            {
                self.parse_media(None, &[])?;
            } else if self.peek() == Some('@') {
                let start = self.pos;
                let end = self.src[start..]
                    .find(|c: char| c.is_whitespace() || c == '{' || c == ';')
                    .map_or(self.src.len(), |i| start + i);
                let kw = &self.src[start..end];
                return Err(Diagnostic::new(
                    format!("未知的样式表指令 `{kw}`"),
                    Span::new(start, end),
                )
                .with_hint("支持的样式表指令有 `@import \"./tokens.aurs\";` 与 `@media (...) { ... }`"));
            } else {
                self.parse_rule(None, &[])?;
            }
        }
        Ok(())
    }

    fn parse_import(&mut self) -> Result<(), Diagnostic> {
        let start = self.pos;
        self.pos += "@import".len();
        self.skip_ws_and_comments()?;
        let Some(quote) = self.peek().filter(|&c| c == '"' || c == '\'') else {
            return Err(Diagnostic::new(
                "`@import` 后需要路径字符串，例如 `@import \"./tokens.aurs\";`",
                Span::new(start, (self.pos + 1).min(self.src.len())),
            ));
        };
        self.bump();
        let mut path = String::new();
        let mut closed = false;
        while let Some(c) = self.bump() {
            if c == '\\' {
                if let Some(esc) = self.bump() {
                    path.push(esc);
                }
            } else if c == quote {
                closed = true;
                break;
            } else {
                path.push(c);
            }
        }
        if !closed {
            return Err(Diagnostic::new("`@import` 路径字符串未闭合", Span::new(start, self.pos)));
        }
        self.skip_ws_and_comments()?;
        if self.peek() == Some(';') {
            self.bump();
        }
        if path.is_empty() {
            return Err(Diagnostic::new("`@import` 路径不能为空", Span::new(start, self.pos)));
        }
        self.imports.push(StyleUse { path, scoped: false, span: Span::new(start, self.pos) });
        Ok(())
    }

    fn parse_media(&mut self, parents: Option<&[SelectorIr]>, outer_media: &[MediaCondIr]) -> Result<(), Diagnostic> {
        let start = self.pos;
        self.pos += "@media".len();
        self.skip_ws_and_comments()?;
        let header_end = self.find_rule_brace()?;
        let cond_str = self.src[self.pos..header_end].trim();
        let mut conds = outer_media.to_vec();
        let parsed = parse_media_query(cond_str, self.pos)?;
        conds.extend(parsed);
        self.pos = header_end + 1; // 跳过 `{`

        if let Some(parent_sels) = parents {
            let mut decls = Vec::new();
            let mut own_emitted = false;
            loop {
                self.skip_ws_and_comments()?;
                if self.pos >= self.src.len() {
                    return Err(Diagnostic::new("`@media` 块缺少闭合的 `}`", Span::new(start, self.pos)));
                }
                if self.peek() == Some('}') {
                    self.bump();
                    break;
                }
                if self.rest().starts_with("@media")
                    && self.rest()[6..].chars().next().is_none_or(|c| !is_ident_continue(c))
                {
                    if !own_emitted && !decls.is_empty() {
                        own_emitted = true;
                        self.rules.push(RuleIr {
                            selectors: parent_sels.to_vec(),
                            media: conds.clone(),
                            decls: std::mem::take(&mut decls),
                            span: Span::new(start, self.pos),
                        });
                    }
                    self.parse_media(Some(parent_sels), &conds)?;
                } else if self.looks_like_nested_rule()? {
                    if !own_emitted && !decls.is_empty() {
                        own_emitted = true;
                        self.rules.push(RuleIr {
                            selectors: parent_sels.to_vec(),
                            media: conds.clone(),
                            decls: std::mem::take(&mut decls),
                            span: Span::new(start, self.pos),
                        });
                    }
                    self.parse_rule(Some(parent_sels), &conds)?;
                } else {
                    let decl = self.parse_decl()?;
                    if own_emitted {
                        self.rules.push(RuleIr {
                            selectors: parent_sels.to_vec(),
                            media: conds.clone(),
                            decls: vec![decl],
                            span: Span::new(start, self.pos),
                        });
                    } else {
                        decls.push(decl);
                    }
                }
            }
            if !decls.is_empty() {
                self.rules.push(RuleIr {
                    selectors: parent_sels.to_vec(),
                    media: conds,
                    decls,
                    span: Span::new(start, self.pos),
                });
            }
            return Ok(());
        }

        loop {
            self.skip_ws_and_comments()?;
            if self.pos >= self.src.len() {
                return Err(Diagnostic::new("`@media` 块缺少闭合的 `}`", Span::new(start, self.pos)));
            }
            if self.peek() == Some('}') {
                self.bump();
                break;
            }
            if self.rest().starts_with("@media")
                && self.rest()[6..].chars().next().is_none_or(|c| !is_ident_continue(c))
            {
                self.parse_media(None, &conds)?;
            } else {
                self.parse_rule(None, &conds)?;
            }
        }
        Ok(())
    }

    fn parse_var_decl(&mut self) -> Result<(), Diagnostic> {
        let start = self.pos;
        self.bump(); // `$`
        let name_start = self.pos;
        while let Some(c) = self.peek() {
            if is_ident_continue(c) {
                self.bump();
            } else {
                break;
            }
        }
        let name = self.src[name_start..self.pos].to_owned();
        if name.is_empty() {
            return Err(Diagnostic::new("`$` 后缺少变量名", Span::new(start, self.pos)));
        }
        self.skip_ws_and_comments()?;
        if self.bump() != Some(':') {
            return Err(Diagnostic::new(format!("变量 `${name}` 声明缺少 `:`"), Span::new(start, self.pos)));
        }
        let raw_value = self.read_value_until(&[';', '}'])?;
        if self.peek() == Some(';') {
            self.bump();
        }
        let expanded = self.expand_local_vars(raw_value.trim());
        let span = Span::new(start, self.pos);
        self.var_map.insert(name.clone(), expanded.clone());
        self.vars.push(VarDeclIr { name, value: expanded, span });
        Ok(())
    }

    fn parse_rule(&mut self, parents: Option<&[SelectorIr]>, media: &[MediaCondIr]) -> Result<(), Diagnostic> {
        self.skip_ws_and_comments()?;
        let rule_start = self.pos;
        let header_end = self.find_rule_brace()?;
        let header = self.src[rule_start..header_end].trim();
        if header.is_empty() {
            return Err(Diagnostic::new("规则缺少选择器", Span::new(rule_start, header_end + 1)));
        }
        let selectors = parse_selector_list(header, rule_start, parents)?;
        self.pos = header_end + 1; // 跳过 `{`

        let mut decls = Vec::new();
        let mut emitted_own_rule = false;

        loop {
            self.skip_ws_and_comments()?;
            if self.pos >= self.src.len() {
                return Err(Diagnostic::new("样式规则缺少闭合的 `}`", Span::new(rule_start, self.pos)));
            }
            if self.peek() == Some('}') {
                self.bump();
                break;
            }

            if self.rest().starts_with("@media")
                && self.rest()[6..].chars().next().is_none_or(|c| !is_ident_continue(c))
            {
                if !emitted_own_rule && !decls.is_empty() {
                    emitted_own_rule = true;
                    self.rules.push(RuleIr {
                        selectors: selectors.clone(),
                        media: media.to_vec(),
                        decls: std::mem::take(&mut decls),
                        span: Span::new(rule_start, self.pos),
                    });
                }
                self.parse_media(Some(&selectors), media)?;
            } else if self.looks_like_nested_rule()? {
                // 先在当前书写顺序处把父规则自己的声明落位，确保父规则声明排在嵌套子规则之前
                if !emitted_own_rule && !decls.is_empty() {
                    emitted_own_rule = true;
                    self.rules.push(RuleIr {
                        selectors: selectors.clone(),
                        media: media.to_vec(),
                        decls: std::mem::take(&mut decls),
                        span: Span::new(rule_start, self.pos),
                    });
                }
                self.parse_rule(Some(&selectors), media)?;
            } else {
                let decl = self.parse_decl()?;
                if emitted_own_rule {
                    // 若父规则声明写在嵌套块之后，另起一条以保持严格书写顺序
                    self.rules.push(RuleIr {
                        selectors: selectors.clone(),
                        media: media.to_vec(),
                        decls: vec![decl],
                        span: Span::new(rule_start, self.pos),
                    });
                } else {
                    decls.push(decl);
                }
            }
        }

        if !decls.is_empty() {
            self.rules.push(RuleIr {
                selectors,
                media: media.to_vec(),
                decls,
                span: Span::new(rule_start, self.pos),
            });
        }
        Ok(())
    }

    fn find_rule_brace(&self) -> Result<usize, Diagnostic> {
        let mut i = self.pos;
        let bytes = self.src.as_bytes();
        let mut in_quote: Option<u8> = None;
        while i < bytes.len() {
            let b = bytes[i];
            if let Some(q) = in_quote {
                if b == b'\\' && i + 1 < bytes.len() {
                    i += 2;
                    continue;
                }
                if b == q {
                    in_quote = None;
                }
                i += 1;
                continue;
            }
            if bytes[i..].starts_with(b"//") {
                while i < bytes.len() && bytes[i] != b'\n' {
                    i += 1;
                }
                continue;
            }
            if bytes[i..].starts_with(b"/*") {
                let Some(end) = self.src[i + 2..].find("*/") else {
                    return Err(Diagnostic::new("块注释未闭合", Span::new(i, self.src.len())));
                };
                i += 2 + end + 2;
                continue;
            }
            match b {
                b'"' | b'\'' => in_quote = Some(b),
                b'{' => return Ok(i),
                b'}' | b';' => {
                    return Err(Diagnostic::new(
                        "规则选择器后缺少 `{`",
                        Span::new(self.pos, i + 1),
                    ));
                }
                _ => {}
            }
            i += 1;
        }
        Err(Diagnostic::new("规则选择器后缺少 `{`", Span::new(self.pos, self.src.len())))
    }

    /// 向前扫到 `;`、`{` 或 `}`，判断当前位置是否是嵌套规则而非属性声明。
    fn looks_like_nested_rule(&self) -> Result<bool, Diagnostic> {
        let rest = self.rest();
        if rest.starts_with('&')
            || rest.starts_with('.')
            || rest.starts_with('>')
            || rest.starts_with('+')
            || rest.starts_with('*')
            || rest.starts_with(':')
        {
            return Ok(true);
        }
        let mut i = self.pos;
        let bytes = self.src.as_bytes();
        let mut paren_depth = 0usize;
        let mut in_quote: Option<u8> = None;
        while i < bytes.len() {
            let b = bytes[i];
            if let Some(q) = in_quote {
                if b == b'\\' && i + 1 < bytes.len() {
                    i += 2;
                    continue;
                }
                if b == q {
                    in_quote = None;
                }
                i += 1;
                continue;
            }
            if bytes[i..].starts_with(b"//") {
                while i < bytes.len() && bytes[i] != b'\n' {
                    i += 1;
                }
                continue;
            }
            if bytes[i..].starts_with(b"/*") {
                let Some(end) = self.src[i + 2..].find("*/") else {
                    return Err(Diagnostic::new("块注释未闭合", Span::new(i, self.src.len())));
                };
                i += 2 + end + 2;
                continue;
            }
            match b {
                b'"' | b'\'' => in_quote = Some(b),
                b'(' => paren_depth += 1,
                b')' => paren_depth = paren_depth.saturating_sub(1),
                b'{' if paren_depth == 0 => return Ok(true),
                b';' | b'}' if paren_depth == 0 => return Ok(false),
                _ => {}
            }
            i += 1;
        }
        Ok(false)
    }

    fn parse_decl(&mut self) -> Result<DeclIr, Diagnostic> {
        let start = self.pos;
        let name_start = self.pos;
        while let Some(c) = self.peek() {
            if is_ident_continue(c) || c == '-' {
                self.bump();
            } else {
                break;
            }
        }
        let prop = self.src[name_start..self.pos].to_owned();
        if prop.is_empty() {
            return Err(Diagnostic::new("期望属性名", Span::new(start, (start + 1).min(self.src.len()))));
        }
        self.skip_ws_and_comments()?;
        if self.bump() != Some(':') {
            return Err(Diagnostic::new(format!("属性 `{prop}` 后缺少 `:`"), Span::new(start, self.pos)));
        }
        let raw_value = self.read_value_until(&[';', '}'])?;
        if self.peek() == Some(';') {
            self.bump();
        }
        let value = self.expand_local_vars(raw_value.trim());
        if value.is_empty() {
            return Err(Diagnostic::new(format!("属性 `{prop}` 缺少值"), Span::new(start, self.pos)));
        }
        Ok(DeclIr { prop, value, span: Span::new(start, self.pos) })
    }

    fn read_value_until(&mut self, stops: &[char]) -> Result<String, Diagnostic> {
        let start = self.pos;
        let mut out = String::new();
        let mut paren_depth = 0usize;
        let mut in_quote: Option<char> = None;
        while let Some(c) = self.peek() {
            if let Some(q) = in_quote {
                self.bump();
                out.push(c);
                if c == '\\' {
                    if let Some(next) = self.bump() {
                        out.push(next);
                    }
                } else if c == q {
                    in_quote = None;
                }
                continue;
            }
            if self.rest().starts_with("//") {
                while let Some(ch) = self.bump() {
                    if ch == '\n' {
                        break;
                    }
                }
                out.push(' ');
                continue;
            }
            if self.rest().starts_with("/*") {
                let cstart = self.pos;
                self.pos += 2;
                let Some(idx) = self.rest().find("*/") else {
                    return Err(Diagnostic::new("块注释未闭合", Span::new(cstart, self.src.len())));
                };
                self.pos += idx + 2;
                out.push(' ');
                continue;
            }
            if paren_depth == 0 && stops.contains(&c) {
                return Ok(out);
            }
            match c {
                '"' | '\'' => in_quote = Some(c),
                '(' => paren_depth += 1,
                ')' => {
                    if paren_depth == 0 {
                        return Err(Diagnostic::new("属性值中出现多余的 `)`", Span::new(self.pos, self.pos + 1)));
                    }
                    paren_depth -= 1;
                }
                _ => {}
            }
            self.bump();
            out.push(c);
        }
        if paren_depth > 0 {
            return Err(Diagnostic::new("属性值中括号未闭合", Span::new(start, self.pos)));
        }
        Ok(out)
    }

    /// 展开文件中声明的局部 `$var` 变量，同时原样保留内置主题令牌 `$surface`、`$accent` 等。
    fn expand_local_vars(&self, input: &str) -> String {
        let mut out = String::with_capacity(input.len());
        let bytes = input.as_bytes();
        let mut i = 0;
        let mut in_quote: Option<u8> = None;
        while i < bytes.len() {
            let b = bytes[i];
            if let Some(q) = in_quote {
                out.push(b as char);
                if b == b'\\' && i + 1 < bytes.len() {
                    i += 1;
                    out.push(bytes[i] as char);
                } else if b == q {
                    in_quote = None;
                }
                i += 1;
                continue;
            }
            if b == b'"' || b == b'\'' {
                in_quote = Some(b);
                out.push(b as char);
                i += 1;
                continue;
            }
            if b == b'$' {
                let start = i + 1;
                let mut end = start;
                while end < bytes.len() {
                    let ch = input[end..].chars().next().unwrap();
                    if is_ident_continue(ch) {
                        end += ch.len_utf8();
                    } else {
                        break;
                    }
                }
                let name = &input[start..end];
                if let Some(val) = self.var_map.get(name) {
                    out.push_str(val);
                } else {
                    out.push('$');
                    out.push_str(name);
                }
                i = end;
                continue;
            }
            let ch = input[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
        }
        out
    }
}

// =========================================================================
// `@media` 条件解析
// =========================================================================

fn parse_media_query(raw: &str, base_offset: usize) -> Result<Vec<MediaCondIr>, Diagnostic> {
    let mut out = Vec::new();
    let mut pos = 0usize;
    let bytes = raw.as_bytes();

    while pos < bytes.len() {
        while pos < bytes.len() && raw[pos..].chars().next().is_some_and(char::is_whitespace) {
            pos += 1;
        }
        if pos >= bytes.len() {
            break;
        }
        if !out.is_empty() {
            // 允许用 `and` 连接多个条件
            if raw[pos..].starts_with("and")
                && raw[pos + 3..].chars().next().is_none_or(|c| !is_ident_continue(c))
            {
                pos += 3;
                while pos < bytes.len() && raw[pos..].chars().next().is_some_and(char::is_whitespace) {
                    pos += 1;
                }
            } else {
                return Err(Diagnostic::new(
                    "多个 `@media` 条件之间请用 `and` 连接，例如 `@media (min_width: 800px) and (dark)`",
                    Span::new(base_offset + pos, base_offset + raw.len()),
                ));
            }
        }
        if raw[pos..].starts_with('(') {
            let open = pos;
            pos += 1;
            let Some(rel_close) = raw[pos..].find(')') else {
                return Err(Diagnostic::new("`@media` 条件缺少闭合的 `)`", Span::new(base_offset + open, base_offset + raw.len())));
            };
            let inner = raw[pos..pos + rel_close].trim();
            out.push(parse_media_atom(inner, Span::new(base_offset + open, base_offset + pos + rel_close + 1))?);
            pos += rel_close + 1;
        } else {
            let start = pos;
            while pos < bytes.len() && raw[pos..].chars().next().is_some_and(|c| is_ident_continue(c) || c == '-') {
                pos += raw[pos..].chars().next().unwrap().len_utf8();
            }
            let word = &raw[start..pos];
            if word.is_empty() {
                return Err(Diagnostic::new(
                    "`@media` 条件语法无效",
                    Span::new(base_offset + start, base_offset + (start + 1).min(raw.len())),
                ));
            }
            out.push(parse_media_atom(word, Span::new(base_offset + start, base_offset + pos))?);
        }
    }

    if out.is_empty() {
        return Err(Diagnostic::new(
            "`@media` 缺少条件，例如 `@media (min_width: 800px)` 或 `@media (dark)`",
            Span::new(base_offset, base_offset + raw.len().max(1)),
        ));
    }
    Ok(out)
}

fn parse_media_atom(atom: &str, span: Span) -> Result<MediaCondIr, Diagnostic> {
    if let Some((key, val)) = atom.split_once(':') {
        let k = key.trim();
        let v_str = val.trim().strip_suffix("px").unwrap_or(val.trim()).trim();
        let num = v_str.parse::<f32>().map_err(|_| {
            Diagnostic::new(format!("`@media` 条件 `{k}` 需要像素数值，实际为 `{}`", val.trim()), span)
        })?;
        return match k {
            "min_width" | "min-width" => Ok(MediaCondIr::MinWidth(num)),
            "max_width" | "max-width" => Ok(MediaCondIr::MaxWidth(num)),
            "min_height" | "min-height" => Ok(MediaCondIr::MinHeight(num)),
            "max_height" | "max-height" => Ok(MediaCondIr::MaxHeight(num)),
            _ => Err(Diagnostic::new(format!("不支持的 `@media` 条件 `{k}`"), span)
                .with_hint("支持 min_width、max_width、min_height、max_height、compact、medium、expanded、dark、light、reduced_motion")),
        };
    }
    match atom.trim() {
        "compact" => Ok(MediaCondIr::Compact),
        "regular" | "medium" => Ok(MediaCondIr::Regular),
        "wide" | "expanded" => Ok(MediaCondIr::Wide),
        "dark" => Ok(MediaCondIr::Dark),
        "light" => Ok(MediaCondIr::Light),
        "reduced_motion" | "reduced-motion" => Ok(MediaCondIr::ReducedMotion),
        other => Err(Diagnostic::new(format!("未知的 `@media` 条件 `{other}`"), span)
            .with_hint("支持 min_width、max_width、min_height、max_height、compact、regular、wide、dark、light、reduced_motion")),
    }
}

// =========================================================================
// 选择器解析与嵌套展平
// =========================================================================

fn parse_selector_list(
    header: &str,
    base_offset: usize,
    parents: Option<&[SelectorIr]>,
) -> Result<Vec<SelectorIr>, Diagnostic> {
    let mut out = Vec::new();
    let mut part_start = 0usize;
    for (idx, ch) in header.char_indices() {
        if ch == ',' {
            let piece = header[part_start..idx].trim();
            let piece_offset = base_offset + part_start;
            append_flattened_selector(piece, piece_offset, parents, &mut out)?;
            part_start = idx + 1;
        }
    }
    let last = header[part_start..].trim();
    if !last.is_empty() {
        append_flattened_selector(last, base_offset + part_start, parents, &mut out)?;
    }
    if out.is_empty() {
        return Err(Diagnostic::new("选择器列表为空", Span::new(base_offset, base_offset + header.len())));
    }
    Ok(out)
}

fn append_flattened_selector(
    raw: &str,
    offset: usize,
    parents: Option<&[SelectorIr]>,
    out: &mut Vec<SelectorIr>,
) -> Result<(), Diagnostic> {
    let parsed = parse_nested_selector(raw, offset)?;
    let Some(parents) = parents else {
        if parsed.starts_with_amp || parsed.leading_combinator.is_some() {
            return Err(Diagnostic::new(
                "顶层选择器不能以 `&`、`>` 或 `+` 开头",
                Span::new(offset, offset + raw.len()),
            ));
        }
        out.push(parsed.selector);
        return Ok(());
    };

    for parent in parents {
        let mut combined = parent.clone();
        if parsed.starts_with_amp {
            // `&` 紧跟类/状态（如 `&:hover`、`&.active`）合并到父最右段
            combined.target_mut().merge_from(&parsed.selector.head);
            combined.rest.extend(parsed.selector.rest.iter().cloned());
        } else {
            let lead = parsed.leading_combinator.unwrap_or(CombinatorIr::Descendant);
            combined.rest.push((lead, parsed.selector.head.clone()));
            combined.rest.extend(parsed.selector.rest.iter().cloned());
        }
        out.push(combined);
    }
    Ok(())
}

struct ParsedSelector {
    starts_with_amp: bool,
    leading_combinator: Option<CombinatorIr>,
    selector: SelectorIr,
}

fn parse_nested_selector(raw: &str, offset: usize) -> Result<ParsedSelector, Diagnostic> {
    let mut s = raw.trim();
    let mut cur_off = offset;
    let mut starts_with_amp = false;
    let mut leading_combinator = None;

    if let Some(after) = s.strip_prefix('&') {
        starts_with_amp = true;
        s = after;
        cur_off += 1;
        // `&:hover` 或 `&.active` 直接附加到当前复合段；`& > .title` 或 `& .title` 则有组合子
        let trimmed = s.trim_start();
        let had_ws = trimmed.len() != s.len();
        if trimmed.is_empty() {
            return Ok(ParsedSelector {
                starts_with_amp: true,
                leading_combinator: None,
                selector: SelectorIr::simple(CompoundSelectorIr::default()),
            });
        }
        if let Some(after_comb) = trimmed.strip_prefix('>') {
            let rest_sel = parse_selector_chain(after_comb.trim_start(), cur_off + 1)?;
            let mut full = SelectorIr::simple(CompoundSelectorIr::default());
            full.rest.push((CombinatorIr::Child, rest_sel.head));
            full.rest.extend(rest_sel.rest);
            return Ok(ParsedSelector { starts_with_amp: true, leading_combinator: None, selector: full });
        }
        if let Some(after_comb) = trimmed.strip_prefix('+') {
            let rest_sel = parse_selector_chain(after_comb.trim_start(), cur_off + 1)?;
            let mut full = SelectorIr::simple(CompoundSelectorIr::default());
            full.rest.push((CombinatorIr::NextSibling, rest_sel.head));
            full.rest.extend(rest_sel.rest);
            return Ok(ParsedSelector { starts_with_amp: true, leading_combinator: None, selector: full });
        }
        if had_ws {
            let rest_sel = parse_selector_chain(trimmed, cur_off)?;
            let mut full = SelectorIr::simple(CompoundSelectorIr::default());
            full.rest.push((CombinatorIr::Descendant, rest_sel.head));
            full.rest.extend(rest_sel.rest);
            return Ok(ParsedSelector { starts_with_amp: true, leading_combinator: None, selector: full });
        }
        if trimmed.starts_with("::") {
            let rest_sel = parse_selector_chain(trimmed, cur_off)?;
            let mut full = SelectorIr::simple(CompoundSelectorIr::default());
            full.rest.push((CombinatorIr::Descendant, rest_sel.head));
            full.rest.extend(rest_sel.rest);
            return Ok(ParsedSelector { starts_with_amp: true, leading_combinator: None, selector: full });
        }
    } else if let Some(after) = s.strip_prefix('>') {
        leading_combinator = Some(CombinatorIr::Child);
        s = after.trim_start();
        cur_off += 1;
    } else if let Some(after) = s.strip_prefix('+') {
        leading_combinator = Some(CombinatorIr::NextSibling);
        s = after.trim_start();
        cur_off += 1;
    }

    let selector = parse_selector_chain(s, cur_off)?;
    Ok(ParsedSelector { starts_with_amp, leading_combinator, selector })
}

fn parse_selector_chain(s: &str, base_offset: usize) -> Result<SelectorIr, Diagnostic> {
    let mut pos = 0usize;
    let first = parse_compound_segments(s, &mut pos, base_offset)?;
    let mut iter = first.into_iter();
    let head = iter.next().expect("parse_compound_segments 至少返回一段");
    let mut rest: Vec<(CombinatorIr, CompoundSelectorIr)> =
        iter.map(|seg| (CombinatorIr::Descendant, seg)).collect();

    while pos < s.len() {
        let ws_start = pos;
        while pos < s.len() && s[pos..].chars().next().is_some_and(char::is_whitespace) {
            pos += s[pos..].chars().next().unwrap().len_utf8();
        }
        if pos >= s.len() {
            break;
        }
        let comb = if s[pos..].starts_with('>') {
            pos += 1;
            while pos < s.len() && s[pos..].chars().next().is_some_and(char::is_whitespace) {
                pos += s[pos..].chars().next().unwrap().len_utf8();
            }
            CombinatorIr::Child
        } else if s[pos..].starts_with('+') {
            pos += 1;
            while pos < s.len() && s[pos..].chars().next().is_some_and(char::is_whitespace) {
                pos += s[pos..].chars().next().unwrap().len_utf8();
            }
            CombinatorIr::NextSibling
        } else if pos > ws_start {
            CombinatorIr::Descendant
        } else {
            return Err(Diagnostic::new(
                format!("选择器中出现无法识别的字符 `{}`", &s[pos..pos + 1]),
                Span::new(base_offset + pos, base_offset + pos + 1),
            ));
        };
        let next_segs = parse_compound_segments(s, &mut pos, base_offset)?;
        let mut next_iter = next_segs.into_iter();
        if let Some(first_next) = next_iter.next() {
            rest.push((comb, first_next));
            for part_seg in next_iter {
                rest.push((CombinatorIr::Descendant, part_seg));
            }
        }
    }

    Ok(SelectorIr { head, rest })
}

/// 解析连续的一组复合段：支持普通复合选择器以及带 `::part` 的部位链（如 `slider:disabled::thumb:hover`、
/// `my_card::header`、`::thumb`），遇到 `::part` 时自动拆分为后代部位段。
fn parse_compound_segments(s: &str, pos: &mut usize, base_offset: usize) -> Result<Vec<CompoundSelectorIr>, Diagnostic> {
    let start = *pos;
    let mut segments: Vec<CompoundSelectorIr> = Vec::new();
    let mut compound = CompoundSelectorIr::default();
    let mut matched_any = false;

    // 可选通配 `*` 或元素名
    if s[*pos..].starts_with('*') {
        *pos += 1;
        matched_any = true;
    } else if s[*pos..].chars().next().is_some_and(is_ident_start) {
        let tstart = *pos;
        while *pos < s.len() && s[*pos..].chars().next().is_some_and(is_ident_continue) {
            *pos += s[*pos..].chars().next().unwrap().len_utf8();
        }
        compound.tag = Some(s[tstart..*pos].to_owned());
        matched_any = true;
    }

    // 紧跟任意个 `.class`、`::part` 与 `:state`
    loop {
        if s[*pos..].starts_with('.') {
            *pos += 1;
            let cstart = *pos;
            while *pos < s.len() && s[*pos..].chars().next().is_some_and(is_class_char) {
                *pos += s[*pos..].chars().next().unwrap().len_utf8();
            }
            let cls = &s[cstart..*pos];
            if cls.is_empty() {
                return Err(Diagnostic::new("`.` 后缺少样式类名", Span::new(base_offset + cstart, base_offset + cstart + 1)));
            }
            if !compound.classes.iter().any(|c| c == cls) {
                compound.classes.push(cls.to_owned());
            }
            matched_any = true;
        } else if s[*pos..].starts_with("::") {
            let pcolon = *pos;
            *pos += 2;
            let pstart = *pos;
            while *pos < s.len() && s[*pos..].chars().next().is_some_and(is_ident_continue) {
                *pos += s[*pos..].chars().next().unwrap().len_utf8();
            }
            let part_name = &s[pstart..*pos];
            if part_name.is_empty() {
                return Err(Diagnostic::new(
                    "`::` 后缺少部位名（如 `slider::thumb`）",
                    Span::new(base_offset + pcolon, base_offset + (*pos + 1).min(s.len())),
                ));
            }
            // 若当前段已经有元素/部位/类名/状态，把 `::part` 拆成后代部位段（例如 `slider:disabled::thumb`）
            if matched_any {
                segments.push(std::mem::take(&mut compound));
            }
            compound.part = Some(part_name.to_owned());
            matched_any = true;
        } else if s[*pos..].starts_with(':') {
            *pos += 1;
            let sstart = *pos;
            while *pos < s.len() && s[*pos..].chars().next().is_some_and(is_ident_continue) {
                *pos += s[*pos..].chars().next().unwrap().len_utf8();
            }
            let st_name = &s[sstart..*pos];
            let Some(state) = StateIr::from_name(st_name) else {
                return Err(Diagnostic::new(
                    format!("未知的状态选择器 `:{st_name}`"),
                    Span::new(base_offset + sstart.saturating_sub(1), base_offset + *pos),
                )
                .with_hint("支持的状态有 :hover、:focused、:pressed、:selected、:checked、:open、:disabled；部位选择器请用双冒号 `::部位名`"));
            };
            if !compound.states.contains(&state) {
                compound.states.push(state);
            }
            matched_any = true;
        } else {
            break;
        }
    }

    if !matched_any {
        return Err(Diagnostic::new(
            "期望选择器（元素名、`*`、`.类名`、`::部位` 或 `:状态`）",
            Span::new(base_offset + start, base_offset + (*pos + 1).min(s.len())),
        ));
    }
    segments.push(compound);
    Ok(segments)
}
