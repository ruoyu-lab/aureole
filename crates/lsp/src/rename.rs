//! 改名：类名和 `$变量`，在连得到的视图、样式表里一起改。
//!
//! 从光标所在的文件出发，沿着「用了哪份样式表」「引入了哪份」「放了哪个组件」把连在一起的文件都找出来。
//! `scoped` 的样式只管自己那个视图，里面写了这个类名的视图不和别处连。

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};

use markup_syntax::lexer::is_class_char;
use markup_syntax::{ClassIr, ElementIr, ExprIr, InterpPart, LiteralIr, ViewIr, parse_aur, scan_aurs_imports};

use crate::position::{Position, Range, TextIndex, path_to_uri, resolve_relative_path, uri_to_path};
use crate::workspace::{DocKind, Workspace, find_all_inline_styles};

/// 一次最多看这么多文件
const MOST: usize = 5000;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Symbol {
    Class,
    Var,
}

/// 一份文件和它写着的名字
struct Page {
    uri: String,
    text: String,
    /// 视图才有
    view: Option<ViewIr>,
    /// 连着谁，`true` 是只管自己的样式
    links: Vec<(PathBuf, bool)>,
}

/// 光标所在的名字换成 `new`，返回每个文件要改的地方。改不了时说明原因。
pub fn rename(ws: &Workspace, uri: &str, text: &str, pos: Position, new: &str) -> Result<BTreeMap<String, Vec<Range>>, String> {
    occurrences(ws, uri, text, pos, Some(new), true)
}

/// 复用改名时的作用域图。样式中的选择器和变量声明可按请求排除。
pub(crate) fn references(ws: &Workspace, uri: &str, text: &str, pos: Position, declarations: bool) -> Result<Vec<crate::Location>, String> {
    let pages = occurrences(ws, uri, text, pos, None, declarations)?;
    Ok(pages.into_iter().flat_map(|(uri, spans)| spans.into_iter().map(move |range| crate::Location { uri: uri.clone(), range })).collect())
}

fn occurrences(ws: &Workspace, uri: &str, text: &str, pos: Position, new: Option<&str>, declarations: bool) -> Result<BTreeMap<String, Vec<Range>>, String> {
    let kind = ws.get(uri).map_or_else(|| DocKind::detect(uri, None), |d| d.kind);
    let offset = TextIndex::new(text).offset_at(text, pos);
    let path = uri_to_path(uri).ok_or("这个文件还没存过")?;
    let here = page(uri.to_owned(), &path, kind, text.to_owned()).ok_or("这个文件还有没写对的地方，改好再来")?;
    let (symbol, old) = [Symbol::Class, Symbol::Var]
        .into_iter()
        .find_map(|symbol| names(&here, symbol).into_iter().find(|(s, e)| (*s..=*e).contains(&offset)).map(|(s, e)| (symbol, text[s..e].to_owned())))
        .ok_or("只有类名和 $变量 能改名")?;
    let new = new.map(|s| s.trim().trim_start_matches(if symbol == Symbol::Class { '.' } else { '$' }));
    if let Some(new) = new && (new.is_empty() || !new.chars().all(is_class_char) || new.starts_with(|c: char| c.is_numeric() || c == '-')) {
        return Err("名字只能用字母、数字、下划线和连字符，不能用数字开头".into());
    }
    let mut pages: HashMap<PathBuf, Page> = HashMap::from([(path.clone(), here)]);
    let mut broken = Vec::new();
    let files = ws.markup_files(MOST + 1);
    if files.len() > MOST {
        return Err("项目的视图与样式超过 5000 个，无法生成完整的符号计划".into());
    }
    for file in files {
        if pages.contains_key(&file) {
            continue;
        }
        let Some((uri, text)) = ws.read_path(&file) else { continue };
        let kind = DocKind::detect(&uri, None);
        let has_name = text.contains(&old);
        match page(uri, &file, kind, text) {
            Some(page) => drop(pages.insert(file, page)),
            None if has_name => broken.push((file.clone(), ws.read_path(&file).unwrap_or_default().1)),
            None => {}
        }
    }
    let group = connected(&pages, &path, symbol, &old);
    // 写错了的文件看不出连着谁，悄悄漏掉它会留下旧名字
    let file_name = |p: &Path| p.file_name().unwrap_or_default().to_string_lossy().into_owned();
    let tied = |(file, text): &&(PathBuf, String)| group.iter().any(|p| pages[p].links.iter().any(|(to, _)| to == file) || text.contains(&file_name(p)));
    if new.is_some() && let Some((file, _)) = broken.iter().find(tied) {
        let name = file_name(file);
        return Err(format!("「{name}」里有没写对的地方，改好再来"));
    }
    let mut found = BTreeMap::new();
    let mut defined = new.is_none() || symbol == Symbol::Class;
    for page in group.iter().map(|p| &pages[p]) {
        let idx = TextIndex::new(&page.text);
        let mut ranges = Vec::new();
        for (start, end) in names(page, symbol) {
            let name = &page.text[start..end];
            if let Some(new) = new && name == new && new != old {
                return Err(format!("「{new}」已经有了，换一个"));
            }
            if name == old {
                let declaration = match symbol {
                    Symbol::Var => page.text[end..].trim_start().starts_with(':'),
                    Symbol::Class => page.view.as_ref().is_none_or(|view| view.inline_styles.iter().any(|s| s.content_span.start <= start && end <= s.content_span.end)),
                };
                defined |= declaration;
                if declaration && !declarations {
                    continue;
                }
                ranges.push(idx.span_to_range(&page.text, markup_syntax::Span::new(start, end)));
            }
        }
        if !ranges.is_empty() {
            found.insert(page.uri.clone(), ranges);
        }
    }
    if defined { Ok(found) } else { Err(format!("「${old}」是主题里的，这里改不了")) }
}

fn page(uri: String, path: &Path, kind: DocKind, text: String) -> Option<Page> {
    let to = |rel: &str| resolve_relative_path(path, rel);
    let mut links = Vec::new();
    let view = match kind {
        DocKind::Aurs => {
            links.extend(scan_aurs_imports(&text).ok()?.iter().map(|i| (to(&i.path), false)));
            None
        }
        DocKind::Aur => {
            let view = parse_aur(&text).ok()?;
            links.extend(view.styles.iter().map(|s| (to(&s.path), s.scoped)));
            links.extend(view.imports.iter().filter(|i| i.is_aur).map(|i| (to(&i.source), false)));
            for style in &view.inline_styles {
                let body = &text[style.content_span.start..style.content_span.end];
                links.extend(scan_aurs_imports(body).ok()?.iter().map(|i| (to(&i.path), style.scoped)));
            }
            Some(view)
        }
        DocKind::Other => return None,
    };
    Some(Page { uri, text, view, links })
}

/// 和 `from` 连在一起的文件
fn connected(pages: &HashMap<PathBuf, Page>, from: &Path, symbol: Symbol, name: &str) -> HashSet<PathBuf> {
    // 只管自己的样式里写了这个类名的视图
    let alone = |page: &Page| {
        symbol == Symbol::Class
            && page.view.as_ref().is_some_and(|view| {
                let own = |s: usize, e: usize| sheet_names(&page.text[s..e], Symbol::Class).iter().any(|(a, b)| page.text[s + a..s + b] == *name);
                view.inline_styles.iter().any(|s| s.scoped && own(s.content_span.start, s.content_span.end))
                    || page.links.iter().any(|(to, scoped)| *scoped && pages.get(to).is_some_and(|p| names(p, symbol).iter().any(|(a, b)| p.text[*a..*b] == *name)))
            })
    };
    let mut near: HashMap<&Path, Vec<&Path>> = HashMap::new();
    for (path, page) in pages {
        let only_scoped = alone(page);
        for (to, scoped) in &page.links {
            let Some((to, target)) = pages.get_key_value(to) else { continue };
            // 两头有一头是单独的，就只剩它自己的样式连着
            if (*scoped || !only_scoped) && (target.view.is_none() || !alone(target)) {
                near.entry(path).or_default().push(to);
                near.entry(to).or_default().push(path);
            }
        }
    }
    let mut seen = HashSet::from([from.to_path_buf()]);
    let mut queue = VecDeque::from([from.to_path_buf()]);
    while let Some(at) = queue.pop_front() {
        for to in near.get(at.as_path()).into_iter().flatten() {
            if seen.insert(to.to_path_buf()) {
                queue.push_back(to.to_path_buf());
            }
        }
    }
    seen
}

/// 一份文件里写着的名字，不含前面的点和 `$`
fn names(page: &Page, symbol: Symbol) -> Vec<(usize, usize)> {
    let Some(view) = &page.view else { return sheet_names(&page.text, symbol) };
    let text = &page.text;
    let mut out = Vec::new();
    let mut inside = |start: usize, end: usize| out.extend(sheet_names(&text[start..end], symbol).into_iter().map(|(s, e)| (s + start, e + start)));
    for (start, end, _) in find_all_inline_styles(text) {
        inside(start, end);
    }
    if symbol == Symbol::Var {
        for (start, end) in attr_strings(text, "style") {
            inside(start, end);
        }
    } else {
        for (start, end) in attr_strings(text, "class") {
            words(text, start, end, &mut out);
        }
        conditional_classes(text, &mut out);
        view.root.visit_elements(&mut |el| element_classes(text, el, &mut out));
    }
    out.sort_unstable();
    out.dedup();
    out
}

/// 样式里的名字：注释和引号里的不算
fn sheet_names(text: &str, symbol: Symbol) -> Vec<(usize, usize)> {
    let sign = if symbol == Symbol::Class { b'.' } else { b'$' };
    let bytes = text.as_bytes();
    let (mut out, mut at) = (Vec::new(), 0);
    while at < bytes.len() {
        match bytes[at] {
            b'/' if bytes.get(at + 1) == Some(&b'/') => at += text[at..].find('\n').unwrap_or(text.len() - at),
            b'/' if bytes.get(at + 1) == Some(&b'*') => at = text[at + 2..].find("*/").map_or(text.len(), |i| at + i + 4),
            quote @ (b'"' | b'\'') => {
                at += 1;
                while at < bytes.len() && bytes[at] != quote {
                    at += if bytes[at] == b'\\' { 2 } else { 1 };
                }
                at += 1;
            }
            b if b == sign => {
                let end = word_end(text, at + 1);
                // 小数点后面的数不是类名
                if end > at + 1 && !bytes[at + 1].is_ascii_digit() {
                    out.push((at + 1, end));
                }
                at = end.max(at + 1);
            }
            _ => at += 1,
        }
    }
    out
}

fn word_end(text: &str, start: usize) -> usize {
    text[start..].char_indices().find(|(_, c)| !is_class_char(*c)).map_or(text.len(), |(i, _)| start + i)
}

fn words(text: &str, start: usize, end: usize, out: &mut Vec<(usize, usize)>) {
    let mut at = start;
    for word in text[start..end].split_inclusive(char::is_whitespace) {
        let len = word.trim_end().len();
        if len > 0 {
            out.push((at, at + len));
        }
        at += word.len();
    }
}

/// `class="…"`、`class: "…"` 引号里面的那一段
fn attr_strings(text: &str, name: &str) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    for (at, _) in text.match_indices(name) {
        if text[..at].chars().next_back().is_some_and(|c| is_class_char(c) || c == '.' || c == '"') {
            continue;
        }
        let rest = text[at + name.len()..].trim_start();
        let Some(value) = rest.strip_prefix(['=', ':']).map(str::trim_start) else { continue };
        let Some(quote) = value.chars().next().filter(|c| matches!(c, '"' | '\'')) else { continue };
        let start = text.len() - value.len() + 1;
        if let Some(len) = text[start..].find(quote) {
            out.push((start, start + len));
        }
    }
    out
}

/// `class.active: 条件`、`class:active={条件}`
fn conditional_classes(text: &str, out: &mut Vec<(usize, usize)>) {
    for (at, sign) in text.match_indices("class.").chain(text.match_indices("class:")) {
        if text[..at].chars().next_back().is_some_and(is_class_char) {
            continue;
        }
        let start = at + sign.len();
        let end = word_end(text, start);
        let follow = if sign.ends_with('.') { ':' } else { '=' };
        if end > start && text[end..].trim_start().starts_with(follow) {
            out.push((start, end));
        }
    }
}

fn element_classes(text: &str, el: &ElementIr, out: &mut Vec<(usize, usize)>) {
    // 元素名后面紧跟着的 `.a.b`
    let mut at = text[el.span.start..].char_indices().find(|(_, c)| !is_class_char(*c) && *c != ':').map_or(text.len(), |(i, _)| el.span.start + i);
    while text[at..].starts_with('.') {
        let end = word_end(text, at + 1);
        out.push((at + 1, end));
        at = end;
    }
    for class in &el.classes {
        if let ClassIr::Binding(value) = class {
            literal_classes(text, value, out);
        }
    }
}

/// 算出来的类名里直接写着的那些字
fn literal_classes(text: &str, value: &ExprIr, out: &mut Vec<(usize, usize)>) {
    match value {
        ExprIr::Literal(LiteralIr::Str(_), span) => words(text, span.start + 1, span.end - 1, out),
        ExprIr::Ternary { then_expr, else_expr, .. } => {
            literal_classes(text, then_expr, out);
            literal_classes(text, else_expr, out);
        }
        // 挨着算出来的字的那一段不是整个的类名
        ExprIr::Interp { parts, span } => {
            let source = &text[span.start..span.end];
            let mut from = 0;
            for part in parts {
                let InterpPart::Text(words_here) = part else { continue };
                let Some(found) = source[from..].find(words_here.as_str()) else { continue };
                let start = from + found;
                from = start + words_here.len();
                let mut inner = Vec::new();
                words(text, span.start + start, span.start + from, &mut inner);
                let edge = |at: usize| text[..at].ends_with('}') || text[at..].starts_with('{');
                out.extend(inner.into_iter().filter(|(s, e)| !edge(*s) && !edge(*e)));
            }
        }
        _ => {}
    }
}

/// 把要改的地方写成协议里的样子
pub fn workspace_edit(found: &BTreeMap<String, Vec<Range>>, new: &str) -> serde_json::Value {
    let new = new.trim().trim_start_matches(['.', '$']);
    let changes: serde_json::Map<String, serde_json::Value> = found
        .iter()
        .map(|(uri, ranges)| (uri.clone(), ranges.iter().map(|r| serde_json::json!({ "range": r, "newText": new })).collect()))
        .collect();
    serde_json::json!({ "changes": changes })
}

impl Workspace {
    /// 工作区里的视图和样式表。开着的、没存过的也算
    fn markup_files(&self, most: usize) -> Vec<PathBuf> {
        let mut out: Vec<PathBuf> = self.open_uris().iter().filter(|u| DocKind::detect(u, None) != DocKind::Other).filter_map(|u| uri_to_path(u)).collect();
        let mut dirs: VecDeque<PathBuf> = self.roots().iter().cloned().collect();
        while let Some(dir) = dirs.pop_front() {
            for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
                let (path, name) = (entry.path(), entry.file_name());
                let name = name.to_string_lossy();
                // 链接不跟进去，免得绕圈
                match entry.file_type() {
                    Ok(t) if t.is_dir() && !name.starts_with('.') && !matches!(&*name, "target" | "node_modules") => dirs.push_back(path),
                    Ok(t) if t.is_file() && DocKind::detect(&path_to_uri(&path), None) != DocKind::Other => out.push(path),
                    _ => {}
                }
            }
            if out.len() >= most {
                break;
            }
        }
        out
    }
}
