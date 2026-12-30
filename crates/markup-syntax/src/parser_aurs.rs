//! `.aurs` 完整样式表解析器：支持元素、通配 `*`、类名、7 种交互状态、嵌套规则、`&` 父引用、
//! 关系组合子（空格、`>`、`+`、`~`）、主题令牌 `$token`、词法作用域变量与混合单位 `calc(...)`。

use std::collections::HashMap;

use crate::ir::{
    ChildPositionIr, CombinatorIr, CompoundSelectorIr, ContainerIr, DeclIr, MediaCondIr, RuleIr, SelectorGroupIr, SelectorIr, SheetIr, StateIr,
    StyleUse, VarDeclIr,
};
use crate::lexer::{is_class_char, is_ident_continue, is_ident_start};
use crate::span::{Diagnostic, Span};

/// 同一条导入链上可复用的样式定义。不同入口各自拥有作用域。
#[derive(Default, Clone, Debug, PartialEq)]
pub struct StyleScope {
    /// 已经展开的词法变量。
    pub vars: HashMap<String, String>,
    mixins: HashMap<String, std::sync::Arc<Mixin>>,
    keyframes: HashMap<String, std::sync::Arc<[crate::values::FrameTrack]>>,
}

impl StyleScope {
    /// 按导入顺序合并定义。
    pub fn extend(&mut self, other: Self) {
        self.vars.extend(other.vars);
        self.mixins.extend(other.mixins);
        self.keyframes.extend(other.keyframes);
    }

    /// 可用于编辑器补全的样式组合与形式参数。
    pub fn mixins(&self) -> impl Iterator<Item = (&str, &[String])> {
        self.mixins.iter().map(|(k,v)| (k.as_str(), v.params.as_slice()))
    }

    /// 可用的关键帧名。
    pub fn animations(&self) -> impl Iterator<Item = &str> { self.keyframes.keys().map(String::as_str) }
}

#[derive(Clone, Debug, PartialEq)]
struct Mixin {
    params: Vec<String>,
    decls: Vec<DeclIr>,
}

fn invocation(raw: &str, span: Span) -> Result<(&str, Vec<&str>), Diagnostic> {
    let (name, args) = raw.strip_suffix(')').and_then(|s| s.split_once('('))
        .ok_or_else(|| Diagnostic::new("需要组合名和括号，例如 panel($pad)", span))?;
    if !valid_name(name.trim()) { return Err(Diagnostic::new("无效的样式组合名", span)); }
    let parts = crate::values::motion_segments(args).collect::<Vec<_>>();
    if args.trim().starts_with(',') || args.trim().ends_with(',') || args.contains(",,") {
        return Err(Diagnostic::new("样式组合不能包含空参数", span));
    }
    Ok((name.trim(), parts))
}

/// 解析一份 `.aurs` 源码为展平后的 [`SheetIr`]。
pub fn parse_aurs(src: &str) -> Result<SheetIr, Diagnostic> {
    parse_aurs_in(src, &StyleScope::default())
}

/// 在给定作用域内解析一份样式表，跨文件继承变量、样式组合与关键帧。
pub fn parse_aurs_in(src: &str, inherited: &StyleScope) -> Result<SheetIr, Diagnostic> {
    let mut p = SheetParser { src, var_map: inherited.vars.clone(), mixins: inherited.mixins.clone(),
        keyframes: inherited.keyframes.clone(), ..Default::default() };
    p.parse_root()?;
    for decl in p.rules.iter_mut().flat_map(|r| &mut r.decls) {
        if decl.prop == "animation" && decl.value != "none" {
            let spec = crate::values::AnimationIr::link(&decl.value, &p.keyframes).map_err(|msg| Diagnostic::new(msg, decl.span))?;
            decl.animation = Some(Box::new(spec));
        }
    }
    let scope = StyleScope { vars: p.var_map, mixins: p.mixins, keyframes: p.keyframes };
    Ok(SheetIr { scope, imports: p.imports, vars: p.vars, rules: p.rules })
}

/// 扫描 `.aurs` 顶层的全部 `@import "..."` 声明，供调用方在展开 `$var` 前先递归加载依赖文件。
pub fn scan_aurs_imports(src: &str) -> Result<Vec<StyleUse>, Diagnostic> {
    let mut p = SheetParser { src, ..Default::default() };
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

/// 编辑器光标前仍可见的变量。允许最后一条声明和外层块尚未写完。
pub fn visible_variables(prefix: &str) -> HashMap<String, VarDeclIr> {
    let mut p = SheetParser { src: prefix, ..Default::default() };
    let mut visible = HashMap::new();
    let mut undo = Vec::new();
    let mut scopes = Vec::new();
    while p.skip_ws_and_comments().is_ok() {
        if p.peek() == Some('$') {
            let Ok(var) = p.parse_var_decl() else { break };
            if !prefix[..p.pos].ends_with(';') {
                break;
            }
            let name = var.name.clone();
            p.var_map.insert(name.clone(), var.value.clone());
            let previous = visible.insert(name.clone(), var);
            undo.push((name, previous));
            continue;
        }
        if p.read_value_until(&['{', ';', '}']).is_err() {
            break;
        }
        match p.bump() {
            Some('{') => scopes.push(undo.len()),
            Some('}') => {
                let Some(start) = scopes.pop() else { continue };
                for (name, old) in undo.drain(start..).rev() {
                    if let Some(var) = old {
                        p.var_map.insert(name.clone(), var.value.clone());
                        visible.insert(name, var);
                    } else {
                        p.var_map.remove(&name);
                        visible.remove(&name);
                    }
                }
            }
            None => break,
            _ => {}
        }
    }
    visible
}

/// 行内 style 只包含声明，和规则内部共用分词、变量与值解析。
pub(crate) fn parse_declarations(src: &str, offset: usize) -> Result<Vec<DeclIr>, Diagnostic> {
    let mut p = SheetParser { src, ..Default::default() };
    let mut decls = Vec::new();
    loop {
        p.skip_ws_and_comments().map_err(|e| e.shift(offset))?;
        match p.peek() {
            None => return Ok(decls),
            Some('$') => {
                let var = p.parse_var_decl().map_err(|e| e.shift(offset))?;
                p.var_map.insert(var.name, var.value);
            }
            Some(';') => { p.bump(); }
            _ => {
                let mut decl = p.parse_decl().map_err(|e| e.shift(offset))?;
                decl.span = decl.span.offset(offset);
                decls.push(decl);
            }
        }
    }
}

#[derive(Default)]
struct SheetParser<'a> {
    src: &'a str,
    pos: usize,
    imports: Vec<StyleUse>,
    vars: Vec<VarDeclIr>,
    var_map: HashMap<String, String>,
    mixins: HashMap<String, std::sync::Arc<Mixin>>,
    rules: Vec<RuleIr>,
    containers: Vec<ContainerIr>,
    keyframes: HashMap<String, std::sync::Arc<[crate::values::FrameTrack]>>,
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
        let mut imports_open = true;
        loop {
            self.skip_ws_and_comments()?;
            if self.pos >= self.src.len() {
                break;
            }
            if self.peek() == Some('$') {
                imports_open = false;
                let var = self.parse_var_decl()?;
                self.var_map.insert(var.name.clone(), var.value.clone());
                self.vars.push(var);
            } else if self.rest().starts_with("@import")
                && self.rest()[7..].chars().next().is_none_or(|c| !is_ident_continue(c))
            {
                if !imports_open {
                    return Err(Diagnostic::new("`@import` 请写在变量和样式规则之前", Span::new(self.pos, self.pos + 7)));
                }
                self.parse_import()?;
            } else if self.directive("@mixin") {
                imports_open = false;
                self.parse_mixin()?;
            } else if self.directive("@keyframes") {
                imports_open = false;
                self.parse_keyframes()?;
            } else if self.is_query() {
                imports_open = false;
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
                .with_hint("支持的样式表指令有 `@import \"./tokens.aurs\";` 、`@media`、`@container`、`@mixin` 和 `@keyframes`"));
            } else {
                imports_open = false;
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

    fn parse_mixin(&mut self) -> Result<(), Diagnostic> {
        let start = self.pos;
        self.pos += "@mixin".len();
        let brace = self.find_rule_brace()?;
        let span = Span::new(start, brace);
        let (name, args) = invocation(self.src[self.pos..brace].trim(), span)?;
        if self.mixins.contains_key(name) {
            return Err(Diagnostic::new(format!("重复定义样式组合 `{name}`"), span));
        }
        let mut params = Vec::new();
        let mut captured = self.var_map.clone();
        for param in args {
            let Some(key) = param.strip_prefix('$').filter(|s| valid_name(s)) else {
                return Err(Diagnostic::new("样式组合参数请写为 $name", span));
            };
            if params.iter().any(|k| k == key) {
                return Err(Diagnostic::new(format!("重复参数 `{param}`"), span));
            }
            params.push(key.to_owned());
            captured.remove(key);
        }
        self.pos = brace + 1;
        let outer = std::mem::replace(&mut self.var_map, captured);
        let mut decls = Vec::new();
        loop {
            self.skip_ws_and_comments()?;
            if self.peek() == Some('}') { self.bump(); break; }
            if self.peek().is_none() { return Err(Diagnostic::new("样式组合缺少闭合的 }", span)); }
            if self.directive("@include") {
                self.include(&mut decls)?;
            } else {
                let decl = self.parse_decl()?;
                if !crate::schema::is_style_prop(&decl.prop) {
                    return Err(Diagnostic::new(format!("未知样式属性 `{}`", decl.prop), decl.span));
                }
                decls.push(decl);
            }
        }
        self.var_map = outer;
        self.mixins.insert(name.to_owned(), std::sync::Arc::new(Mixin { params, decls }));
        Ok(())
    }

    fn include(&mut self, target: &mut Vec<DeclIr>) -> Result<(), Diagnostic> {
        let start = self.pos;
        self.pos += "@include".len();
        let raw = self.read_value_until(&[';', '}'])?;
        if self.peek() == Some(';') { self.bump(); }
        let span = Span::new(start, self.pos);
        let (name, args) = invocation(raw.trim(), span)?;
        let Some(group) = self.mixins.get(name) else {
            return Err(Diagnostic::new(format!("未定义样式组合 `{name}`，请先声明或引入"), span));
        };
        if args.len() != group.params.len() {
            return Err(Diagnostic::new(format!("`{name}` 需要 {} 个参数，实际有 {} 个", group.params.len(), args.len()), span));
        }
        if target.len() + group.decls.len() > 4096 {
            return Err(Diagnostic::new("单个样式块展开后超过 4096 条声明", span));
        }
        let values = args.into_iter().map(|a| self.expand_local_vars(a)).collect::<Vec<_>>();
        for decl in &group.decls {
            let mut value = String::new();
            let mut last = 0;
            for (range, key) in crate::values::tokens(&decl.value) {
                if value.len() > 1_048_576 { return Err(Diagnostic::new("样式组合的单个值展开后过长", span)); }
                value.push_str(&decl.value[last..range.start]);
                if let Some(index) = group.params.iter().position(|p| p == key) {
                    value.push_str(&values[index]);
                } else {
                    value.push_str(&decl.value[range.clone()]);
                }
                last = range.end;
            }
            value.push_str(&decl.value[last..]);
            target.push(DeclIr { value, span, ..decl.clone() });
        }
        Ok(())
    }

    fn parse_keyframes(&mut self) -> Result<(), Diagnostic> {
        use crate::values::{FrameTrack, check_frame_value, expand_text};
        let start = self.pos;
        self.pos += "@keyframes".len();
        self.skip_ws_and_comments()?;
        let end = self.find_rule_brace()?;
        let name = self.src[self.pos..end].trim();
        if !valid_name(name) || name == "none" || self.keyframes.contains_key(name) {
            return Err(Diagnostic::new("关键帧需要唯一的标识符，不能叫 none", Span::new(start, end)));
        }
        self.pos = end + 1;
        let mut tracks = Vec::<FrameTrack>::new();
        loop {
            self.skip_ws_and_comments()?;
            if self.peek() == Some('}') { self.bump(); break; }
            let brace = self.find_rule_brace()?;
            let at = self.src[self.pos..brace].trim().strip_suffix('%').and_then(|v| v.parse::<f32>().ok())
                .filter(|n| (0.0..=100.0).contains(n))
                .ok_or_else(|| Diagnostic::new("关键帧位置需要 0% 到 100%", Span::new(self.pos, brace)))? / 100.0;
            self.pos = brace + 1;
            let mut empty = true;
            loop {
                self.skip_ws_and_comments()?;
                if self.peek() == Some('}') {
                    if empty { return Err(Diagnostic::new("关键帧需要至少一个属性", Span::new(brace, self.pos + 1))); }
                    self.bump();
                    break;
                }
                empty = false;
                let decl = self.parse_decl()?;
                let error = |msg| Diagnostic::new(msg, decl.span);
                let mut add = |field: &str, value: &str| -> Result<(), Diagnostic> {
                    check_frame_value(field, value).map_err(error)?;
                    if let Some(track) = tracks.iter_mut().find(|t| t.property == field) {
                        if track.keys.last().is_some_and(|(prev, _)| *prev >= at) {
                            return Err(error(format!("`{field}` 的关键帧位置需要严格递增")));
                        }
                        track.keys.push((at, value.to_owned()));
                    } else {
                        tracks.push(FrameTrack { property: field.to_owned(), keys: vec![(at, value.to_owned())] });
                    }
                    Ok(())
                };
                let fields = expand_text(&decl.prop, &decl.value).map_err(error)?;
                if fields.is_empty() { add(&decl.prop, &decl.value)?; }
                for (field, value) in fields { add(field, value)?; }
            }
        }
        if tracks.is_empty() || tracks.iter().any(|t| t.keys[0].0 != 0.0 || t.keys.last().unwrap().0 != 1.0) {
            return Err(Diagnostic::new("每条属性轨道都需要 0% 与 100% 两端的值", Span::new(start, self.pos)));
        }
        self.keyframes.insert(name.to_owned(), tracks.into());
        Ok(())
    }

    fn directive(&self, keyword: &str) -> bool {
        self.rest().strip_prefix(keyword).is_some_and(|s| s.chars().next().is_none_or(|c| !is_ident_continue(c)))
    }

    fn is_query(&self) -> bool {
        self.directive("@media") || self.directive("@container")
    }

    fn parse_media(&mut self, parents: Option<&[SelectorIr]>, media: &[MediaCondIr]) -> Result<(), Diagnostic> {
        let start = self.pos;
        let container = self.directive("@container");
        self.pos += if container { "@container" } else { "@media" }.len();
        self.skip_ws_and_comments()?;
        let end = self.find_rule_brace()?;
        let header = self.expand_local_vars(self.src[self.pos..end].trim());
        let offset = self.pos;
        self.pos = end + 1;
        if !container {
            let mut conditions = media.to_vec();
            conditions.extend(parse_media_query(&header, offset)?);
            return self.parse_body(parents, &conditions, start);
        }
        let span = Span::new(start, end);
        let open = header.find('(').ok_or_else(|| Diagnostic::new("容器查询需要括号条件", span))?;
        let name = header[..open].trim();
        if !name.is_empty() && !valid_name(name) {
            return Err(Diagnostic::new("容器名需要一个标识符", span));
        }
        let conditions = parse_media_query(&header[open..], offset + open)?;
        use MediaCondIr::*;
        if conditions.iter().any(|c| matches!(c, Dark | Light | ReducedMotion | MinScale(_) | MaxScale(_))) {
            return Err(Diagnostic::new("容器只支持尺寸、方向和宽高比条件，窗口条件可在外层用 `@media`", span));
        }
        self.containers.push(ContainerIr { name: name.to_owned(), conditions });
        let result = self.parse_body(parents, media, start);
        self.containers.pop();
        result
    }

    fn parse_var_decl(&mut self) -> Result<VarDeclIr, Diagnostic> {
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
        if expanded.is_empty() {
            return Err(Diagnostic::new(format!("变量 `${name}` 缺少值"), span));
        }
        Ok(VarDeclIr { name, value: expanded, span })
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

        self.parse_body(Some(&selectors), media, rule_start)
    }

    /// 普通选择器与媒体查询使用同一套块规则。遇到嵌套块先提交前面的声明，
    /// 离开块时只撤销本层改过的变量，子规则和相邻规则不会互相污染。
    fn parse_body(&mut self, parents: Option<&[SelectorIr]>, media: &[MediaCondIr], start: usize) -> Result<(), Diagnostic> {
        let mut locals = Vec::new();
        let mut decls = Vec::new();
        loop {
            self.skip_ws_and_comments()?;
            if self.pos >= self.src.len() {
                let block = if self.src[start..].starts_with("@media") { "`@media` 块" } else { "样式规则" };
                return Err(Diagnostic::new(format!("{block}缺少闭合的 `}}`"), Span::new(start, self.pos)));
            }
            if self.peek() == Some('$') {
                let var = self.parse_var_decl()?;
                let old = self.var_map.insert(var.name.clone(), var.value);
                locals.push((var.name, old));
                continue;
            }
            let end = self.peek() == Some('}');
            if parents.is_some() && self.directive("@include") {
                self.include(&mut decls)?;
                continue;
            }
            let nested_media = self.is_query();
            if !end && !nested_media && parents.is_some() && !self.looks_like_nested_rule()? {
                decls.push(self.parse_decl()?);
                continue;
            }
            if !decls.is_empty() {
                self.rules.push(RuleIr {
                    selectors: parents.expect("声明必须在选择器内").to_vec(),
                    media: media.to_vec(),
                    containers: self.containers.clone(),
                    decls: std::mem::take(&mut decls),
                    span: Span::new(start, self.pos + usize::from(end)),
                });
            }
            if end {
                self.bump();
                break;
            }
            if nested_media {
                self.parse_media(parents, media)?;
            } else {
                self.parse_rule(parents, media)?;
            }
        }
        for (name, old) in locals.into_iter().rev() {
            match old {
                Some(value) => { self.var_map.insert(name, value); }
                None => { self.var_map.remove(&name); }
            }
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
            || rest.starts_with('~')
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
        Ok(DeclIr { animation: None, prop, value, span: Span::new(start, self.pos) })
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
            if paren_depth == 0 && c == ':' && stops.contains(&';') {
                let last = out.split_whitespace().next_back().unwrap_or_default();
                if crate::schema::is_style_prop(last) && out.trim_start().len() > last.len() {
                    let head = self.src[..self.pos].trim_end();
                    let at = head.strip_suffix(last).map_or(self.pos, str::len);
                    return Err(Diagnostic::new(format!("属性 `{last}` 前缺少声明分隔符"), Span::new(at, self.pos + 1))
                        .with_hint("在上一条声明末尾补上分号 `;`，然后再写下一项属性"));
                }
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
        if in_quote.is_some() {
            return Err(Diagnostic::new("属性值的引号未闭合", Span::new(start, self.pos)));
        }
        if paren_depth > 0 {
            return Err(Diagnostic::new("属性值中括号未闭合", Span::new(start, self.pos)));
        }
        Ok(out)
    }

    /// 展开文件中声明的局部 `$var` 变量，同时原样保留内置主题令牌 `$surface`、`$accent` 等。
    fn expand_local_vars(&self, input: &str) -> String {
        if !input.contains('$') {
            return input.to_owned();
        }
        let mut start = 0;
        let mut out = String::with_capacity(input.len());
        for (range, name) in crate::values::tokens(input) {
            out.push_str(&input[start..range.start]);
            start = range.end;
            out.push_str(self.var_map.get(name).map_or(&input[range], String::as_str));
        }
        out.push_str(&input[start..]);
        out
    }
}

// =========================================================================
// `@media` 条件解析
// =========================================================================

fn valid_name(s: &str) -> bool {
    let mut chars = s.chars();
    chars.next().is_some_and(is_ident_start) && chars.all(is_ident_continue)
}

fn parse_media_query(raw: &str, base_offset: usize) -> Result<Vec<MediaCondIr>, Diagnostic> {
    let mut out = Vec::new();
    let mut pos = 0usize;
    let bytes = raw.as_bytes();

    while pos < bytes.len() {
        while pos < bytes.len() && raw[pos..].chars().next().is_some_and(char::is_whitespace) {
            pos += raw[pos..].chars().next().unwrap().len_utf8();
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
                    pos += raw[pos..].chars().next().unwrap().len_utf8();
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
        if matches!(k, "min_aspect_ratio" | "max_aspect_ratio" | "min_scale" | "max_scale") {
            let positive = |s: &str| s.trim().parse::<f32>().ok().filter(|x| x.is_finite() && *x > 0.0);
            let number = match val.split_once('/') {
                Some((w, h)) if k.ends_with("aspect_ratio") => positive(w).zip(positive(h)).map(|(w, h)| w / h),
                _ => positive(val),
            };
            let n = number.filter(|n| n.is_finite() && *n > 0.0)
                .ok_or_else(|| Diagnostic::new(format!("`{k}` 需要正数，宽高比也可写为 16/9"), span))?;
            return Ok(match k {
                "min_scale" => MediaCondIr::MinScale(n),
                "max_scale" => MediaCondIr::MaxScale(n),
                "min_aspect_ratio" => MediaCondIr::MinAspectRatio(n),
                _ => MediaCondIr::MaxAspectRatio(n),
            });
        }
        let v_str = val.trim().strip_suffix("px").unwrap_or(val.trim()).trim();
        let num = v_str.parse::<f32>().map_err(|_| {
            Diagnostic::new(format!("`@media` 条件 `{k}` 需要像素数值，实际为 `{}`", val.trim()), span)
        })?;
        if !num.is_finite() || num < 0.0 {
            return Err(Diagnostic::new("媒体查询尺寸需要非负有限值", span));
        }
        return match k {
            "min_width" => Ok(MediaCondIr::MinWidth(num)),
            "max_width" => Ok(MediaCondIr::MaxWidth(num)),
            "min_height" => Ok(MediaCondIr::MinHeight(num)),
            "max_height" => Ok(MediaCondIr::MaxHeight(num)),
            _ => Err(Diagnostic::new(format!("不支持的 `@media` 条件 `{k}`"), span)
                .with_hint("支持 min_width、max_width、min_height、max_height、compact、regular、wide、dark、light、reduced_motion")),
        };
    }
    match atom.trim() {
        "compact" => Ok(MediaCondIr::Compact),
        "regular" => Ok(MediaCondIr::Regular),
        "wide" => Ok(MediaCondIr::Wide),
        "short" => Ok(MediaCondIr::Short),
        "medium_height" => Ok(MediaCondIr::MediumHeight),
        "tall" => Ok(MediaCondIr::Tall),
        "portrait" => Ok(MediaCondIr::Portrait),
        "square" => Ok(MediaCondIr::Square),
        "landscape" => Ok(MediaCondIr::Landscape),
        "dark" => Ok(MediaCondIr::Dark),
        "light" => Ok(MediaCondIr::Light),
        "reduced_motion" => Ok(MediaCondIr::ReducedMotion),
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
    let mut start = 0;
    let mut depth = 0;
    // 组内的逗号分隔复合分支，只有最外层逗号才创建独立选择器。
    for (end, ch) in header.char_indices().chain(std::iter::once((header.len(), ','))) {
        match ch {
            '(' => depth += 1,
            ')' if depth == 0 => return Err(Diagnostic::new("选择器中多余的右括号", Span::new(base_offset + end, base_offset + end + 1))),
            ')' => depth -= 1,
            ',' if depth == 0 => {
                let segment = &header[start..end];
                let piece = segment.trim();
                let offset = base_offset + end - segment.trim_start().len();
                if piece.is_empty() {
                    return Err(Diagnostic::new("逗号前后必须有选择器", Span::new(offset, offset)));
                }
                append_flattened_selector(piece, offset, parents, &mut out)?;
                start = end + 1;
            }
            _ => {}
        }
    }
    if depth != 0 {
        return Err(Diagnostic::new("选择器缺少右括号", Span::new(base_offset + start, base_offset + header.len())));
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
                "顶层选择器不能以 `&`、`>`、`+` 或 `~` 开头",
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
    let amp = raw.starts_with('&');
    let after = raw.strip_prefix('&').unwrap_or(raw);
    let trimmed = after.trim_start();
    if amp && trimmed.is_empty() {
        return Ok(ParsedSelector {
            starts_with_amp: true,
            leading_combinator: None,
            selector: SelectorIr::simple(CompoundSelectorIr::default()),
        });
    }
    let explicit = combinator(trimmed);
    let detached = trimmed.len() != after.len() || trimmed.starts_with("::") || explicit.is_some();
    let merge = amp && !detached;
    let body = if explicit.is_some() { trimmed[1..].trim_start() } else { trimmed };
    let cur_off = offset + raw.len() - body.len();
    if merge && !body.starts_with(['.', ':']) {
        return Err(Diagnostic::new("`&` 后应接类名、伪类或关系组合子", Span::new(cur_off, offset + raw.len())));
    }
    let selector = parse_selector_chain(body, cur_off)?;
    Ok(ParsedSelector {
        starts_with_amp: merge,
        leading_combinator: explicit.or_else(|| (amp && detached).then_some(CombinatorIr::Descendant)),
        selector,
    })
}

fn combinator(s: &str) -> Option<CombinatorIr> {
    match s.as_bytes().first()? {
        b'>' => Some(CombinatorIr::Child),
        b'+' => Some(CombinatorIr::NextSibling),
        b'~' => Some(CombinatorIr::FollowingSibling),
        _ => None,
    }
}

fn parse_formula(raw: &str) -> Option<(i32, i32)> {
    let raw = raw.trim();
    match raw {
        "odd" => return Some((2, 1)),
        "even" => return Some((2, 0)),
        _ => {}
    }
    let Some((a, b)) = raw.split_once('n') else { return Some((0, raw.parse().ok()?)) };
    let step = match a {
        "" | "+" => 1,
        "-" => -1,
        _ => a.parse().ok()?,
    };
    let b = b.trim_start();
    let offset = if b.is_empty() {
        0
    } else {
        if !b.starts_with(['+', '-']) {
            return None;
        }
        let digits = b[1..].trim_start();
        if !digits.bytes().all(|c| c.is_ascii_digit()) {
            return None;
        }
        format!("{}{digits}", &b[..1]).parse().ok()?
    };
    Some((step, offset))
}

fn parse_position(name: &str, s: &str, pos: &mut usize, base: usize) -> Result<Option<ChildPositionIr>, Diagnostic> {
    Ok(Some(match name {
        "first_child" => ChildPositionIr::First,
        "last_child" => ChildPositionIr::Last,
        "only_child" => ChildPositionIr::Only,
        "nth_child" | "nth_last_child" => {
            let error = || Diagnostic::new(
                format!("`:{name}` 需要序号、odd、even 或 An+B 公式，例如 `:{name}(2n + 1)`"),
                Span::new(base + *pos - name.len() - 1, base + s.len()),
            );
            let args = s[*pos..].strip_prefix('(').ok_or_else(error)?;
            let (raw, _) = args.split_once(')').ok_or_else(error)?;
            let (step, offset) = parse_formula(raw).ok_or_else(error)?;
            *pos += raw.len() + 2;
            if name == "nth_child" {
                ChildPositionIr::Nth { step, offset }
            } else {
                ChildPositionIr::NthLast { step, offset }
            }
        }
        _ => return Ok(None),
    }))
}

fn parse_selector_chain(s: &str, base_offset: usize) -> Result<SelectorIr, Diagnostic> {
    let mut pos = 0usize;
    let first = parse_compound_segments(s, &mut pos, base_offset, 0)?;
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
        let comb = if let Some(comb) = combinator(&s[pos..]) {
            pos += 1;
            pos = s.len() - s[pos..].trim_start().len();
            comb
        } else if pos > ws_start {
            CombinatorIr::Descendant
        } else {
            return Err(Diagnostic::new(
                format!("选择器中出现无法识别的字符 `{}`", s[pos..].chars().next().unwrap()),
                Span::new(base_offset + pos, base_offset + pos + 1),
            ));
        };
        let next_segs = parse_compound_segments(s, &mut pos, base_offset, 0)?;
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
fn parse_compound_segments(s: &str, pos: &mut usize, base_offset: usize, depth: u8) -> Result<Vec<CompoundSelectorIr>, Diagnostic> {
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
            if matches!(st_name, "is" | "where" | "not") {
                compound.groups.push(parse_group(st_name, s, pos, base_offset, depth)?);
                matched_any = true;
                continue;
            }
            if let Some(position) = parse_position(st_name, s, pos, base_offset)? {
                if !compound.positions.contains(&position) {
                    compound.positions.push(position);
                }
                matched_any = true;
                continue;
            }
            let Some(state) = StateIr::from_name(st_name) else {
                return Err(Diagnostic::new(
                    format!("未知的状态选择器 `:{st_name}`"),
                    Span::new(base_offset + sstart.saturating_sub(1), base_offset + *pos),
                )
                .with_hint("支持的状态有 :hover、:focus、:pressed、:selected、:checked、:open、:disabled、:is(...)、:where(...)、:not(...) 和 :first_child、:last_child、:only_child、:nth_child、:nth_last_child。部位选择器请用双冒号 `::部位名`"));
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

fn parse_group(name: &str, s: &str, pos: &mut usize, base: usize, depth: u8) -> Result<SelectorGroupIr, Diagnostic> {
    let start = *pos - name.len() - 1;
    let error = |end| Span::new(base + start, base + end);
    if depth >= 16 {
        return Err(Diagnostic::new("选择器组嵌套超过 16 层", error(*pos)));
    }
    if !s[*pos..].starts_with('(') {
        return Err(Diagnostic::new(format!("请使用 `:{name}(.primary, :disabled)`"), error(*pos)));
    }
    *pos += 1;
    let mut branches = Vec::new();
    loop {
        *pos = s.len() - s[*pos..].trim_start().len();
        let from = *pos;
        if *pos == s.len() || s[*pos..].starts_with([',', ')']) {
            return Err(Diagnostic::new(format!("`:{name}` 中缺少选择器"), error((*pos + 1).min(s.len()))));
        }
        let mut segments = parse_compound_segments(s, pos, base, depth + 1)?;
        *pos = s.len() - s[*pos..].trim_start().len();
        if segments.len() != 1 || !s[*pos..].starts_with([',', ')']) {
            return Err(Diagnostic::new(format!("`:{name}` 的每一项只匹配同一元素，不能使用关系组合子"),
                Span::new(base + from, base + *pos + s[*pos..].chars().next().map_or(0, char::len_utf8))));
        }
        branches.push(segments.pop().expect("恰好一段"));
        *pos += 1;
        if s.as_bytes()[*pos - 1] == b')' { break; }
    }
    Ok(match name {
        "is" => SelectorGroupIr::Is(branches),
        "where" => SelectorGroupIr::Where(branches),
        _ => SelectorGroupIr::Not(branches),
    })
}
