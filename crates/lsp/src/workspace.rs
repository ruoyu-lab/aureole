//! 工作区文档缓存与跨文件符号索引。
//!
//! 统一管理编辑器内存中的未保存文档与磁盘文件回退，并自动关联：
//! - `.aur` <-> 引入的 `.aurs`（类名、变量与文件跳转）；
//! - `.aurs` <-> 递归 `@import` 链（跨文件 `$var` 定义与循环引用检测）；
//! - `.aur` <-> 同目录关联 `.rs`（`struct` 字段与 `#[view_methods]` 方法补全与跳转定义）；
//! - `.aurs` <-> 同目录 `.aur`（收集已用类名与自定义 `part: "..."`）。

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use markup_syntax::{
    ComponentImport, NodeIr, SheetIr, Span, StyleUse, ViewIr, parse_aur, parse_aurs_in,
    scan_aurs_imports,
};

use crate::position::{Location, Position, Range, TextIndex, path_to_uri, resolve_relative_path, uri_to_path};

/// 受支持的语言文档类型。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DocKind {
    /// `.aur` 声明式视图文件
    Aur,
    /// `.aurs` 声明式样式表文件
    Aurs,
    /// 其他文件
    Other,
}

impl DocKind {
    /// 按 URI 或扩展名与可选 languageId 判定文档类型。
    pub fn detect(uri: &str, language_id: Option<&str>) -> Self {
        if let Some(id) = language_id {
            match id {
                "aur" => return Self::Aur,
                "aurs" => return Self::Aurs,
                _ => {}
            }
        }
        let lower = uri.to_ascii_lowercase();
        if lower.ends_with(".aurs") {
            Self::Aurs
        } else if lower.ends_with(".aur") {
            Self::Aur
        } else {
            Self::Other
        }
    }
}

/// 内存中打开的一份文档快照。
#[derive(Clone, Debug)]
pub struct OpenDoc {
    /// 文档 URI
    pub uri: String,
    /// 文档类型
    pub kind: DocKind,
    /// 客户端文档版本号
    pub version: i32,
    /// 最新全文
    pub text: String,
}

/// 一处符号定义（类名、样式变量、Rust 字段或方法）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SymbolDef {
    /// 符号名
    pub name: String,
    /// 简短签名或展开值（用于补全详情与悬停预览）
    pub detail: String,
    /// 种类标签（如 `"field"` / `"method"` / `"var"` / `"class"`）
    pub kind: &'static str,
    /// 定义位置
    pub location: Location,
}

/// 递归解析 `@import` 链的结果。
#[derive(Clone, Debug, Default)]
pub struct ResolvedImports {
    /// 从所有前置 `@import` 继承下来的 `$var` 键值表（供 `parse_aurs_in` 使用）
    pub inherited_vars: markup_syntax::StyleScope,
    /// 全部 `$var` 定义位置（包含被引入文件，按名称索引，后声明覆盖先声明）
    pub var_defs: HashMap<String, SymbolDef>,
    /// 全部 `.class` 定义位置（供跳转与补全）
    pub class_defs: HashMap<String, Vec<SymbolDef>>,
    /// 缺失文件或循环 `@import` 错误：`(原文件内 Span, 错误信息)`
    pub errors: Vec<(Span, String)>,
}

/// 工作区内存文档仓与跨文件读取器。
#[derive(Default)]
pub struct Workspace {
    docs: HashMap<String, OpenDoc>,
    indices: HashMap<String, TextIndex>,
    // 诊断期间实际访问的路径，包括未找到的文件和磁盘上未打开的中间层。
    tracking: Option<std::sync::Mutex<HashSet<PathBuf>>>,
    dependencies: HashMap<String, HashSet<PathBuf>>,
    /// 工作区根目录列表（来自 `initialize`）
    roots: Vec<PathBuf>,
}

impl Workspace {
    /// 创建空工作区。
    pub fn new() -> Self {
        Self::default()
    }

    /// 设置工作区根目录列表。
    pub fn set_roots(&mut self, roots: Vec<PathBuf>) {
        self.roots = roots;
    }

    /// 工作区根目录列表。
    pub fn roots(&self) -> &[PathBuf] {
        &self.roots
    }

    /// 打开文档。
    pub fn open(&mut self, uri: String, language_id: Option<&str>, version: i32, text: String) {
        let kind = DocKind::detect(&uri, language_id);
        self.dependencies.remove(&uri);
        self.indices.insert(uri.clone(), TextIndex::new(&text));
        self.docs.insert(uri.clone(), OpenDoc { uri, kind, version, text });
    }

    /// 关闭文档。
    pub fn close(&mut self, uri: &str) {
        self.docs.remove(uri);
        self.indices.remove(uri);
        self.dependencies.remove(uri);
    }

    /// 更新文档全文（或增量变更）。
    pub fn apply_change(
        &mut self,
        uri: &str,
        version: i32,
        range: Option<Range>,
        new_text: &str,
    ) -> bool {
        let Some(doc) = self.docs.get_mut(uri) else {
            return false;
        };
        if version < doc.version { return false; }
        let idx = self.indices.get_mut(uri).expect("打开的文档有行索引");
        match range {
            None => {
                *idx = TextIndex::new(new_text);
                doc.text = new_text.to_owned();
            }
            Some(r) => {
                if r.end < r.start { return false; }
                let start = idx.offset_at(&doc.text, r.start);
                let end = idx.offset_at(&doc.text, r.end);
                if end < start { return false; }
                idx.replace(start, end, new_text);
                doc.text.replace_range(start..end, new_text);
            }
        }
        doc.version = version;
        self.dependencies.remove(uri);
        true
    }

    /// 取得打开中的文档。
    pub fn get(&self, uri: &str) -> Option<&OpenDoc> {
        self.docs.get(uri)
    }

    /// 列出全部已打开文档的 URI。
    pub fn open_uris(&self) -> Vec<String> {
        self.docs.keys().cloned().collect()
    }

    pub(crate) fn diagnose_tracked(&mut self, uri: &str) -> Option<(i32, Vec<crate::diagnostics::LspDiagnostic>)> {
        let doc = self.docs.get(uri)?;
        self.tracking = Some(Default::default());
        let diagnostics = crate::diagnostics::diagnose(self, uri, doc.kind, &doc.text);
        let used = self.tracking.take().unwrap().into_inner().unwrap();
        self.dependencies.insert(uri.to_owned(), used);
        Some((doc.version, diagnostics))
    }

    pub(crate) fn affected(&self, changed: &str) -> Vec<String> {
        let path = uri_to_path(changed);
        self.docs.values()
            .filter(|doc| doc.uri != changed && doc.kind != DocKind::Other)
            .filter(|doc| self.dependencies.get(&doc.uri).is_none_or(|used|
                path.as_ref().is_none_or(|p| used.contains(p))))
            .map(|doc| doc.uri.clone()).collect()
    }

    /// 读取指定 URI 对应的文本（优先取内存已打开缓冲，其次回退磁盘文件）。
    pub fn read_text(&self, uri: &str) -> Option<String> {
        if let Some(doc) = self.docs.get(uri) {
            return Some(doc.text.clone());
        }
        let path = uri_to_path(uri)?;
        std::fs::read_to_string(path).ok()
    }

    /// 读取指定路径对应的文本（优先匹配内存中打开的同一文件，再读磁盘）。
    pub fn read_path(&self, path: &Path) -> Option<(String, String)> {
        if let Some(tracking) = &self.tracking {
            tracking.lock().unwrap().insert(path.to_path_buf());
        }
        let uri = path_to_uri(path);
        if let Some(doc) = self.docs.get(&uri) {
            return Some((uri, doc.text.clone()));
        }
        // 也按路径匹配（防止大小写或编码差异）
        for doc in self.docs.values() {
            if uri_to_path(&doc.uri).as_deref() == Some(path) {
                return Some((doc.uri.clone(), doc.text.clone()));
            }
        }
        let text = std::fs::read_to_string(path).ok()?;
        Some((uri, text))
    }

    /// 判断某相对引用路径是否存在（内存已打开或磁盘存在）。
    pub fn resolve_target(&self, base_uri: &str, rel_path: &str) -> Option<(PathBuf, String, Option<String>)> {
        let base_path = uri_to_path(base_uri)?;
        let target_path = resolve_relative_path(&base_path, rel_path);
        if let Some((uri, text)) = self.read_path(&target_path) {
            Some((target_path, uri, Some(text)))
        } else {
            let uri = path_to_uri(&target_path);
            Some((target_path, uri, None))
        }
    }

    /// 递归解析一份 `.aurs` 文件的 `@import` 链（收集继承 `$var`、类名与错误）。
    pub fn resolve_aurs_imports(&self, uri: &str, src: &str) -> ResolvedImports {
        let mut out = ResolvedImports::default();
        let Ok(imports) = scan_aurs_imports(src) else {
            return out;
        };
        let mut visiting = Vec::new();
        if let Some(base_path) = uri_to_path(uri) {
            visiting.push(canonical_or_raw(&base_path));
        }
        for imp in imports {
            self.load_imported_sheet(uri, &imp, &mut visiting, &mut out, true);
        }
        out
    }

    fn load_imported_sheet(
        &self,
        parent_uri: &str,
        imp: &StyleUse,
        visiting: &mut Vec<PathBuf>,
        out: &mut ResolvedImports,
        is_direct: bool,
    ) {
        let Some((target_path, target_uri, text_opt)) = self.resolve_target(parent_uri, &imp.path) else {
            return;
        };
        let key = canonical_or_raw(&target_path);
        if visiting.contains(&key) {
            if is_direct {
                out.errors.push((imp.span, format!("检测到循环 `@import`：`{}`", imp.path)));
            }
            return;
        }
        let Some(text) = text_opt else {
            if is_direct {
                out.errors.push((imp.span, format!("找不到引入的样式表文件 `{}`", imp.path)));
            }
            return;
        };

        visiting.push(key);
        if let Ok(nested) = scan_aurs_imports(&text) {
            for child in nested {
                self.load_imported_sheet(&target_uri, &child, visiting, out, false);
            }
        }
        if let Ok(sheet) = parse_aurs_in(&text, &out.inherited_vars) {
            collect_sheet_symbols(&target_uri, &text, &sheet, &mut out.inherited_vars, &mut out.var_defs, &mut out.class_defs);
        }
        visiting.pop();
    }

    /// 收集一份 `.aur` 文件所引入的全部外部 `.aurs` 样式表以及同文件内联 `<style>` 中的类名与变量定义。
    pub fn collect_linked_sheet_symbols(&self, aur_uri: &str, aur_src: &str) -> ResolvedImports {
        let mut out = ResolvedImports::default();
        let styles = extract_aur_style_uses(aur_src);
        let mut visiting = Vec::new();
        for style_use in styles {
            self.load_imported_sheet(aur_uri, &style_use, &mut visiting, &mut out, true);
        }
        // 同步收集同文件内联样式块（`<style>` / `style { ... }`）内的 `@import`、`$var` 与 `.class`
        for (content_start, content_end, _) in find_all_inline_styles(aur_src) {
            let body = &aur_src[content_start..content_end];
            if let Ok(imports) = scan_aurs_imports(body) {
                for mut imp in imports {
                    imp.span = imp.span.offset(content_start);
                    self.load_imported_sheet(aur_uri, &imp, &mut visiting, &mut out, true);
                }
            }
            if let Ok(sheet) = parse_aurs_in(body, &out.inherited_vars) {
                collect_sheet_symbols_shifted(
                    aur_uri,
                    aur_src,
                    &sheet,
                    content_start,
                    &mut out.inherited_vars,
                    &mut out.var_defs,
                    &mut out.class_defs,
                );
            }
        }
        out
    }

    /// 递归校验 `.aur` 文件顶部 `<import>` / `import` 引入的声明式 `.aur` 组件文件是否存在且无循环引用。
    pub fn validate_aur_component_imports(&self, aur_uri: &str, ir: &ViewIr) -> Vec<(Span, String)> {
        let mut errors = Vec::new();
        let mut visiting = Vec::new();
        if let Some(base_path) = uri_to_path(aur_uri) {
            visiting.push(canonical_or_raw(&base_path));
        }
        for imp in &ir.imports {
            if imp.is_aur {
                self.check_aur_import_recursive(aur_uri, imp, &mut visiting, &mut errors, Some(ir));
            }
        }
        errors
    }

    fn check_aur_import_recursive(
        &self,
        parent_uri: &str,
        imp: &ComponentImport,
        visiting: &mut Vec<PathBuf>,
        errors: &mut Vec<(Span, String)>,
        direct: Option<&ViewIr>,
    ) {
        let Some((target_path, target_uri, text_opt)) = self.resolve_target(parent_uri, &imp.source) else {
            return;
        };
        let key = canonical_or_raw(&target_path);
        if visiting.contains(&key) {
            if direct.is_some() {
                errors.push((imp.source_span, format!("检测到循环组件引入：`{}`", imp.source)));
            }
            return;
        }
        let Some(text) = text_opt else {
            if direct.is_some() {
                errors.push((imp.source_span, format!("找不到引入的组件文件 `{}`", imp.source)));
            }
            return;
        };
        visiting.push(key);
        if let Ok(child_ir) = parse_aur(&text) {
            if let Some(view) = direct {
                errors.extend(markup_syntax::slots::validate_import(view, &imp.alias, &child_ir)
                    .into_iter().map(|d| (d.span, d.message)));
            }
            for child_imp in &child_ir.imports {
                if child_imp.is_aur {
                    self.check_aur_import_recursive(&target_uri, child_imp, visiting, errors, None);
                }
            }
        }
        visiting.pop();
    }

    /// 收集同目录下所有 `.aurs` 文件的相对路径建议（如 `./tokens.aurs`）。
    pub fn sibling_aurs_files(&self, uri: &str) -> Vec<String> {
        self.sibling_files_with_ext(uri, "aurs", DocKind::Aurs)
    }

    /// 收集同目录下所有 `.aur` 组件文件的相对路径建议（如 `./card.aur`）。
    pub fn sibling_aur_files(&self, uri: &str) -> Vec<String> {
        self.sibling_files_with_ext(uri, "aur", DocKind::Aur)
    }

    fn sibling_files_with_ext(&self, uri: &str, ext: &str, doc_kind: DocKind) -> Vec<String> {
        let Some(path) = uri_to_path(uri) else {
            return Vec::new();
        };
        let Some(dir) = path.parent() else {
            return Vec::new();
        };
        let self_name = path.file_name().and_then(|s| s.to_str());
        let mut names = HashSet::new();

        if let Ok(entries) = std::fs::read_dir(dir) {
            for entry in entries.flatten() {
                let p = entry.path();
                if p.extension().and_then(|e| e.to_str()) == Some(ext)
                    && let Some(fname) = p.file_name().and_then(|s| s.to_str())
                    && Some(fname) != self_name
                {
                    names.insert(format!("./{fname}"));
                }
            }
        }
        for doc in self.docs.values() {
            if doc.kind == doc_kind
                && let Some(dp) = uri_to_path(&doc.uri)
                && dp.parent() == Some(dir)
                && let Some(fname) = dp.file_name().and_then(|s| s.to_str())
                && Some(fname) != self_name
            {
                names.insert(format!("./{fname}"));
            }
        }
        let mut sorted: Vec<String> = names.into_iter().collect();
        sorted.sort();
        sorted
    }

    /// 扫描同目录 `.aur` 文件中出现过的类名与自定义 `part: "..."`，供 `.aurs` 补全使用。
    pub fn sibling_aur_classes_and_parts(&self, aurs_uri: &str) -> (Vec<String>, Vec<String>) {
        let mut classes = HashSet::new();
        let mut parts = HashSet::new();
        let Some(aurs_path) = uri_to_path(aurs_uri) else {
            return (Vec::new(), Vec::new());
        };
        let Some(dir) = aurs_path.parent() else {
            return (Vec::new(), Vec::new());
        };

        let mut scanned = HashSet::new();
        for doc in self.docs.values() {
            if doc.kind == DocKind::Aur
                && let Some(p) = uri_to_path(&doc.uri)
                && p.parent() == Some(dir)
            {
                scanned.insert(p);
                collect_aur_classes_and_parts(&doc.text, &mut classes, &mut parts);
            }
        }
        if let Ok(entries) = std::fs::read_dir(dir) {
            for entry in entries.flatten() {
                let p = entry.path();
                if p.extension().and_then(|e| e.to_str()) == Some("aur")
                    && !scanned.contains(&p)
                    && let Ok(text) = std::fs::read_to_string(&p)
                {
                    collect_aur_classes_and_parts(&text, &mut classes, &mut parts);
                }
            }
        }
        let mut cls_list: Vec<String> = classes.into_iter().collect();
        cls_list.sort();
        let mut part_list: Vec<String> = parts.into_iter().collect();
        part_list.sort();
        (cls_list, part_list)
    }

    /// 扫描与 `.aur` 同目录同名（或显式引用本 `.aur`）的 `.rs` 文件，提取绑定的字段与方法符号。
    pub fn linked_rust_bindings(&self, aur_uri: &str) -> Vec<SymbolDef> {
        let Some(aur_path) = uri_to_path(aur_uri) else {
            return Vec::new();
        };
        let Some(dir) = aur_path.parent() else {
            return Vec::new();
        };
        let Some(stem) = aur_path.file_stem().and_then(|s| s.to_str()) else {
            return Vec::new();
        };
        let aur_file_name = aur_path.file_name().and_then(|s| s.to_str()).unwrap_or("");

        // 优先查找同目录同名 `.rs`
        let sibling_rs = dir.join(format!("{stem}.rs"));
        if let Some((rs_uri, rs_text)) = self.read_path(&sibling_rs) {
            let syms = extract_rust_bindings(&rs_uri, &rs_text, Some(aur_file_name));
            if !syms.is_empty() {
                return syms;
            }
        }

        // 若没有同名 `.rs`，再扫描同目录中引用了该 `.aur` 文件名的 `.rs`（例如 `main.rs` 里的 `aur!("./inspector.aur", { ... })`）
        let mut fallback = Vec::new();
        if let Ok(entries) = std::fs::read_dir(dir) {
            for entry in entries.flatten() {
                let p = entry.path();
                if p.extension().and_then(|e| e.to_str()) == Some("rs")
                    && p != sibling_rs
                    && let Some((rs_uri, rs_text)) = self.read_path(&p)
                    && !aur_file_name.is_empty()
                    && rs_text.contains(aur_file_name)
                {
                    fallback.extend(extract_rust_bindings(&rs_uri, &rs_text, Some(aur_file_name)));
                }
            }
        }
        fallback
    }
}

fn canonical_or_raw(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

/// 收集已解析 `SheetIr` 中的 `$var` 与 `.class` 精确定义位置。
pub fn collect_sheet_symbols(
    uri: &str,
    src: &str,
    sheet: &SheetIr,
    inherited_vars: &mut markup_syntax::StyleScope,
    var_defs: &mut HashMap<String, SymbolDef>,
    class_defs: &mut HashMap<String, Vec<SymbolDef>>,
) {
    collect_sheet_symbols_shifted(uri, src, sheet, 0, inherited_vars, var_defs, class_defs);
}

/// 同 [`collect_sheet_symbols`]，但将 `SheetIr` 内部字节范围平移 `delta` 后在宿主文档 `src` 中计算行列。
pub fn collect_sheet_symbols_shifted(
    uri: &str,
    src: &str,
    sheet: &SheetIr,
    delta: usize,
    inherited_vars: &mut markup_syntax::StyleScope,
    var_defs: &mut HashMap<String, SymbolDef>,
    class_defs: &mut HashMap<String, Vec<SymbolDef>>,
) {
    let idx = TextIndex::new(src);
    inherited_vars.extend(sheet.scope.clone());
    for v in &sheet.vars {
        var_defs.insert(
            v.name.clone(),
            SymbolDef {
                name: v.name.clone(),
                detail: v.value.clone(),
                kind: "var",
                location: Location {
                    uri: uri.to_owned(),
                    range: idx.span_to_range(src, v.span.offset(delta)),
                },
            },
        );
    }

    for rule in &sheet.rules {
        let range = idx.span_to_range(src, rule.span.offset(delta));
        let mut seen_in_rule = HashSet::new();
        for sel in &rule.selectors {
            for comp in std::iter::once(&sel.head).chain(sel.rest.iter().map(|(_, c)| c)) {
                comp.visit(&mut |branch| {
                    for cls in &branch.classes {
                        if seen_in_rule.insert(cls.clone()) {
                            class_defs.entry(cls.clone()).or_default().push(SymbolDef {
                                name: cls.clone(),
                                detail: format_selector(sel),
                                kind: "class",
                                location: Location { uri: uri.to_owned(), range },
                            });
                        }
                    }
                });
            }
        }
    }
}

/// 将展平的选择器还原为人类可读文本（供大纲与悬停显示）。
pub fn format_selector(sel: &markup_syntax::SelectorIr) -> String {
    let mut out = String::new();
    write_compound(&sel.head, &mut out);
    for (comb, next) in &sel.rest {
        match comb {
            markup_syntax::CombinatorIr::Descendant => out.push(' '),
            markup_syntax::CombinatorIr::Child => out.push_str(" > "),
            markup_syntax::CombinatorIr::NextSibling => out.push_str(" + "),
            markup_syntax::CombinatorIr::FollowingSibling => out.push_str(" ~ "),
        }
        write_compound(next, &mut out);
    }
    out
}

fn write_compound(c: &markup_syntax::CompoundSelectorIr, out: &mut String) {
    if let Some(tag) = &c.tag {
        out.push_str(tag);
    }
    if let Some(part) = &c.part {
        out.push_str("::");
        out.push_str(part);
    }
    for cls in &c.classes {
        out.push('.');
        out.push_str(cls);
    }
    for pos in &c.positions {
        out.push(':');
        out.push_str(&pos.to_string());
    }
    for st in &c.states {
        out.push(':');
        out.push_str(st.name());
    }
    for group in &c.groups {
        out.push(':');
        out.push_str(group.name());
        out.push('(');
        for (i, branch) in group.branches().iter().enumerate() {
            if i > 0 { out.push_str(", "); }
            write_compound(branch, out);
        }
        out.push(')');
    }
    if c.tag.is_none() && c.part.is_none() && c.classes.is_empty() && c.states.is_empty() && c.positions.is_empty() && c.groups.is_empty() {
        out.push('*');
    }
}

/// 从 `.aur` 源码中容错提取全部 `use ...` / `<style ... />` 样式表引用（即使文件下方正在输入有语法错也能工作）。
pub fn extract_aur_style_uses(src: &str) -> Vec<StyleUse> {
    if let Ok(ir) = parse_aur(src) {
        return ir.styles;
    }
    // 解析失败时容错扫描顶部的 `use` / `<style` 行
    let mut out = Vec::new();
    let mut offset = 0usize;
    for line in src.split_inclusive('\n') {
        let trimmed = line.trim();
        let line_indent = line.len() - line.trim_start().len();
        if trimmed.starts_with("use ") {
            let scoped = trimmed.contains(" scoped ");
            if let Some((path, s, e)) = find_first_quoted(line) {
                out.push(StyleUse { path, scoped, span: Span::new(offset + s, offset + e) });
            }
        } else if trimmed.starts_with("<style") {
            let scoped = trimmed.contains(" scoped");
            if let Some(src_pos) = line.find("src")
                && let Some((path, s, e)) = find_first_quoted(&line[src_pos..])
            {
                out.push(StyleUse {
                    path,
                    scoped,
                    span: Span::new(offset + src_pos + s, offset + src_pos + e),
                });
            }
        } else if !trimmed.is_empty() && !trimmed.starts_with("//") && !trimmed.starts_with("/*") && line_indent == 0 && !out.is_empty() {
            break;
        }
        offset += line.len();
    }
    out
}

fn find_first_quoted(s: &str) -> Option<(String, usize, usize)> {
    let start = s.find('"')?;
    let rest = &s[start + 1..];
    let rel_end = rest.find('"')?;
    Some((rest[..rel_end].to_owned(), start, start + 1 + rel_end + 1))
}

/// 容错查找 `.aur` 源码中全部内联样式正文区间：`(body_start, body_end, scoped)`。
/// 即使文档处于半成品输入状态也能精准识别光标是否落在 `<style>` 或 `style { ... }` 内。
pub fn find_all_inline_styles(src: &str) -> Vec<(usize, usize, bool)> {
    if let Ok(ir) = parse_aur(src) {
        return ir
            .inline_styles
            .into_iter()
            .map(|s| (s.content_span.start, s.content_span.end, s.scoped))
            .collect();
    }
    let mut out = Vec::new();
    let bytes = src.as_bytes();
    let mut i = 0usize;
    let mut brace_depth = 0usize;
    let mut paren_depth = 0usize;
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
        if b == b'/' && bytes.get(i + 1) == Some(&b'/') {
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if b == b'/' && bytes.get(i + 1) == Some(&b'*') {
            i = src[i + 2..].find("*/").map_or(bytes.len(), |k| i + 2 + k + 2);
            continue;
        }
        if src[i..].starts_with("<!--") {
            i = src[i + 4..].find("-->").map_or(bytes.len(), |k| i + 4 + k + 3);
            continue;
        }
        // 标签表面 `<style [scoped]>...</style>`
        if src[i..].starts_with("<style")
            && !bytes.get(i + 6).is_some_and(|c| c.is_ascii_alphanumeric() || *c == b'_')
            && let Some(gt_rel) = src[i..].find('>')
        {
            let open_end = i + gt_rel + 1;
            let header = &src[i..open_end];
            let self_close = header.ends_with("/>");
            let has_src = header.contains("src=");
            if !self_close && !has_src {
                let scoped = header.contains("scoped");
                let body_start = open_end;
                let body_end = src[body_start..].find("</style").map_or(src.len(), |k| body_start + k);
                out.push((body_start, body_end, scoped));
                i = if body_end < src.len() {
                    src[body_end..].find('>').map_or(src.len(), |k| body_end + k + 1)
                } else {
                    src.len()
                };
                continue;
            }
            i = open_end;
            continue;
        }
        // 块表面顶层 `style [scoped] { ... }`
        if brace_depth == 0
            && paren_depth == 0
            && src[i..].starts_with("style")
            && (i == 0 || !(bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'_' || bytes[i - 1] == b'.'))
            && !bytes.get(i + 5).is_some_and(|c| c.is_ascii_alphanumeric() || *c == b'_')
        {
            let mut k = i + 5;
            while k < bytes.len() && bytes[k].is_ascii_whitespace() {
                k += 1;
            }
            let scoped = if src[k..].starts_with("scoped")
                && !bytes.get(k + 6).is_some_and(|c| c.is_ascii_alphanumeric() || *c == b'_')
            {
                k += 6;
                while k < bytes.len() && bytes[k].is_ascii_whitespace() {
                    k += 1;
                }
                true
            } else {
                false
            };
            if bytes.get(k) == Some(&b'{') {
                let body_start = k + 1;
                let mut j = body_start;
                let mut d = 1usize;
                let mut q2: Option<u8> = None;
                while j < bytes.len() && d > 0 {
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
                    if c == b'"' || c == b'\'' {
                        q2 = Some(c);
                    } else if c == b'/' && bytes.get(j + 1) == Some(&b'/') {
                        while j < bytes.len() && bytes[j] != b'\n' {
                            j += 1;
                        }
                        continue;
                    } else if c == b'/' && bytes.get(j + 1) == Some(&b'*') {
                        j = src[j + 2..].find("*/").map_or(bytes.len(), |m| j + 2 + m + 2);
                        continue;
                    } else if c == b'{' {
                        d += 1;
                    } else if c == b'}' {
                        d -= 1;
                        if d == 0 {
                            break;
                        }
                    }
                    j += 1;
                }
                let body_end = j.min(src.len());
                out.push((body_start, body_end, scoped));
                i = (j + 1).min(src.len());
                continue;
            }
        }
        if b == b'"' || b == b'\'' {
            quote = Some(b);
        } else if b == b'{' {
            brace_depth += 1;
        } else if b == b'}' {
            brace_depth = brace_depth.saturating_sub(1);
        } else if b == b'(' {
            paren_depth += 1;
        } else if b == b')' {
            paren_depth = paren_depth.saturating_sub(1);
        }
        i += 1;
    }
    out
}

/// 查找光标字节偏移是否位于某内联样式块正文区间内，返回 `(body_start, body_end, scoped)`。
pub fn find_inline_style_at(src: &str, offset: usize) -> Option<(usize, usize, bool)> {
    find_all_inline_styles(src)
        .into_iter()
        .find(|&(start, end, _)| offset >= start && offset <= end)
}

/// 容错提取 `.aur` 顶部全部 `<import>` / `import` 组件声明（文档正在编辑时仍可提供补全与跳转）。
pub fn extract_aur_component_imports(src: &str) -> Vec<ComponentImport> {
    if let Ok(ir) = parse_aur(src) {
        return ir.imports;
    }
    let mut out = Vec::new();
    let mut offset = 0usize;
    for line in src.split_inclusive('\n') {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("import ") {
            if let Some((source, s, e)) = find_first_quoted(line) {
                let before_quote = line[..s].trim();
                let alias = if let Some(after_imp) = before_quote.strip_prefix("import ") {
                    let candidate = after_imp.trim().strip_suffix("from").unwrap_or("").trim();
                    if !candidate.is_empty() {
                        candidate.to_owned()
                    } else {
                        derive_alias_fallback(&source)
                    }
                } else {
                    derive_alias_fallback(&source)
                };
                if !alias.is_empty() {
                    let is_aur = source.ends_with(".aur");
                    out.push(ComponentImport {
                        alias,
                        source,
                        is_aur,
                        span: Span::new(offset, offset + line.len()),
                        source_span: Span::new(offset + s, offset + e),
                        alias_span: Span::new(offset, offset + s),
                    });
                }
            } else if let Some((left, right)) = rest.split_once(" from ") {
                let alias = left.trim().to_owned();
                let source = right.trim().trim_end_matches(';').trim().to_owned();
                if !alias.is_empty() && !source.is_empty() {
                    out.push(ComponentImport {
                        alias,
                        is_aur: source.ends_with(".aur"),
                        source,
                        span: Span::new(offset, offset + line.len()),
                        source_span: Span::new(offset, offset + line.len()),
                        alias_span: Span::new(offset, offset + line.len()),
                    });
                }
            }
        } else if trimmed.starts_with("<import")
            && let Some(from_pos) = line.find("from")
            && let Some((source, s, e)) = find_first_quoted(&line[from_pos..])
        {
            let alias = line
                .find("as")
                .and_then(|p| find_first_quoted(&line[p..]).map(|(a, _, _)| a))
                .unwrap_or_else(|| derive_alias_fallback(&source));
            if !alias.is_empty() {
                let is_aur = source.ends_with(".aur");
                out.push(ComponentImport {
                    alias,
                    source,
                    is_aur,
                    span: Span::new(offset, offset + line.len()),
                    source_span: Span::new(offset + from_pos + s, offset + from_pos + e),
                    alias_span: Span::new(offset, offset + line.len()),
                });
            }
        }
        offset += line.len();
    }
    out
}

fn derive_alias_fallback(source: &str) -> String {
    if let Some(stem) = source.strip_suffix(".aur") {
        let base = stem.rsplit(['/', '\\']).next().unwrap_or(stem);
        let mut out = String::new();
        for seg in base.split(['_', '-', '.', ' ']) {
            let mut chars = seg.chars();
            if let Some(c) = chars.next() {
                out.push(c.to_ascii_uppercase());
                out.extend(chars);
            }
        }
        out
    } else {
        source.rsplit("::").next().unwrap_or(source).trim().to_owned()
    }
}

/// 收集单份 `.aur` 源码内出现过的类名与自定义 `part`，供同文件内联样式块补全使用。
pub fn collect_single_aur_classes_and_parts(src: &str) -> (Vec<String>, Vec<String>) {
    let mut classes = HashSet::new();
    let mut parts = HashSet::new();
    collect_aur_classes_and_parts(src, &mut classes, &mut parts);
    let mut c: Vec<String> = classes.into_iter().collect();
    c.sort();
    let mut p: Vec<String> = parts.into_iter().collect();
    p.sort();
    (c, p)
}

fn collect_aur_classes_and_parts(src: &str, classes: &mut HashSet<String>, parts: &mut HashSet<String>) {
    if let Ok(ir) = parse_aur(src) {
        walk_view_classes_parts(&ir, classes, parts);
        return;
    }
    // 容错回退：简单扫 `part: "..."` / `part="..."`
    for needle in ["part: \"", "part=\""] {
        let mut rest = src;
        while let Some(pos) = rest.find(needle) {
            let after = &rest[pos + needle.len()..];
            if let Some(end) = after.find('"') {
                let name = &after[..end];
                if !name.is_empty() {
                    parts.insert(name.to_owned());
                }
                rest = &after[end + 1..];
            } else {
                break;
            }
        }
    }
}

fn walk_view_classes_parts(view: &ViewIr, classes: &mut HashSet<String>, parts: &mut HashSet<String>) {
    walk_node_classes_parts(&view.root, classes, parts);
}

fn walk_node_classes_parts(node: &NodeIr, classes: &mut HashSet<String>, parts: &mut HashSet<String>) {
    match node {
        NodeIr::Element(el) => {
            for class in &el.classes {
                if let markup_syntax::ClassIr::Static(c) | markup_syntax::ClassIr::When(c, _) = class {
                    classes.insert(c.clone());
                }
            }
            for a in &el.attrs {
                if a.name == "part"
                    && let markup_syntax::ExprIr::Literal(markup_syntax::LiteralIr::Str(p), _) = &a.value
                {
                    parts.insert(p.clone());
                }
            }
            for ch in &el.children {
                walk_node_classes_parts(ch, classes, parts);
            }
        }
        NodeIr::If { then_branch, else_branch, .. } => {
            for n in then_branch {
                walk_node_classes_parts(n, classes, parts);
            }
            for n in else_branch {
                walk_node_classes_parts(n, classes, parts);
            }
        }
        NodeIr::For { body, .. } => {
            for n in body {
                walk_node_classes_parts(n, classes, parts);
            }
        }
    }
}

/// 轻量提取 `.rs` 文件中 `#[aureole::view]` 结构体字段、`#[aureole::view_methods]` 方法以及 `aur!(..., { ... })` 绑定名。
pub fn extract_rust_bindings(rs_uri: &str, src: &str, target_aur_file: Option<&str>) -> Vec<SymbolDef> {
    let idx = TextIndex::new(src);
    let mut out = Vec::new();
    let mut seen = HashSet::new();

    // 1. 扫描 `#[...view...]` 下的 `struct ... { fields }`
    let lines: Vec<&str> = src.lines().collect();
    let mut line_offsets = Vec::with_capacity(lines.len());
    let mut acc = 0usize;
    for chunk in src.split_inclusive('\n') {
        line_offsets.push(acc);
        acc += chunk.len();
    }
    if line_offsets.len() < lines.len() {
        line_offsets.push(acc);
    }

    let mut i = 0usize;
    while i < lines.len() {
        let trimmed = lines[i].trim();
        let is_view_attr = trimmed.starts_with("#[aureole::view") || trimmed.starts_with("#[view");
        let is_methods_attr = trimmed.starts_with("#[aureole::view_methods") || trimmed.starts_with("#[view_methods");

        if is_view_attr && !is_methods_attr {
            // 往下找 `struct Name {`
            let mut j = i + 1;
            while j < lines.len() && !lines[j].contains("struct ") {
                j += 1;
            }
            if j < lines.len() {
                let mut depth = 0i32;
                let mut entered = false;
                let mut k = j;
                while k < lines.len() {
                    let l = lines[k];
                    for ch in l.chars() {
                        if ch == '{' {
                            depth += 1;
                            entered = true;
                        } else if ch == '}' {
                            depth -= 1;
                        }
                    }
                    if entered
                        && k > j
                        && depth >= 1
                        && let Some((name, ty, col_start)) = parse_rust_struct_field(l)
                        && seen.insert(name.clone())
                    {
                        let byte_off = line_offsets[k] + col_start;
                        let start = idx.position_at(src, byte_off);
                        let end = idx.position_at(src, byte_off + name.len());
                        out.push(SymbolDef {
                            name,
                            detail: format!("字段: `{ty}`"),
                            kind: "field",
                            location: Location { uri: rs_uri.to_owned(), range: Range::new(start, end) },
                        });
                    }
                    if entered && depth <= 0 {
                        i = k;
                        break;
                    }
                    k += 1;
                }
            }
        } else if is_methods_attr {
            let mut j = i + 1;
            while j < lines.len() && !lines[j].contains("impl ") {
                j += 1;
            }
            if j < lines.len() {
                let mut depth = 0i32;
                let mut entered = false;
                let mut k = j;
                while k < lines.len() {
                    let l = lines[k];
                    let prev_depth = depth;
                    for ch in l.chars() {
                        if ch == '{' {
                            depth += 1;
                            entered = true;
                        } else if ch == '}' {
                            depth -= 1;
                        }
                    }
                    if entered
                        && prev_depth == 1
                        && let Some((name, sig, col_start)) = parse_rust_fn_signature(l)
                        && seen.insert(name.clone())
                    {
                        let byte_off = line_offsets[k] + col_start;
                        let start = idx.position_at(src, byte_off);
                        let end = idx.position_at(src, byte_off + name.len());
                        out.push(SymbolDef {
                            name,
                            detail: format!("方法: `{sig}`"),
                            kind: "method",
                            location: Location { uri: rs_uri.to_owned(), range: Range::new(start, end) },
                        });
                    }
                    if entered && depth <= 0 {
                        i = k;
                        break;
                    }
                    k += 1;
                }
            }
        }
        i += 1;
    }

    // 2. 扫描 `aur!("./foo.aur", { a, b, c })` 局部宏绑定
    if let Some(target_name) = target_aur_file {
        let mut search_from = 0usize;
        while let Some(rel) = src[search_from..].find(target_name) {
            let hit = search_from + rel + target_name.len();
            search_from = hit;
            let after = &src[hit..];
            if let Some(brace_rel) = after.find('{')
                && brace_rel < 64
                && let Some(close_rel) = after[brace_rel + 1..].find('}')
            {
                let inner_start = hit + brace_rel + 1;
                let inner = &after[brace_rel + 1..brace_rel + 1 + close_rel];
                let mut cur = 0usize;
                for piece in inner.split(',') {
                    let trimmed = piece.trim();
                    let name_part = trimmed.split(':').next().unwrap_or("").trim();
                    if is_rust_ident(name_part) && seen.insert(name_part.to_owned()) {
                        let local_off = piece.find(name_part).unwrap_or(0);
                        let byte_off = inner_start + cur + local_off;
                        let start = idx.position_at(src, byte_off);
                        let end = idx.position_at(src, byte_off + name_part.len());
                        out.push(SymbolDef {
                            name: name_part.to_owned(),
                            detail: "局部宏 `aur!` 传入绑定".to_owned(),
                            kind: "field",
                            location: Location { uri: rs_uri.to_owned(), range: Range::new(start, end) },
                        });
                    }
                    cur += piece.len() + 1;
                }
            }
        }
    }

    out
}

fn parse_rust_struct_field(line: &str) -> Option<(String, String, usize)> {
    let trimmed = line.trim();
    if trimmed.is_empty() || trimmed.starts_with("//") || trimmed.starts_with('#') || trimmed.starts_with('}') {
        return None;
    }
    let without_vis = trimmed
        .strip_prefix("pub(crate) ")
        .or_else(|| trimmed.strip_prefix("pub(super) "))
        .or_else(|| trimmed.strip_prefix("pub "))
        .unwrap_or(trimmed);
    let (name, rest) = without_vis.split_once(':')?;
    let name = name.trim();
    if !is_rust_ident(name) {
        return None;
    }
    let ty = rest.split("//").next().unwrap_or("").trim().trim_end_matches(',').trim();
    if ty.is_empty() {
        return None;
    }
    let col_start = line.find(name)?;
    Some((name.to_owned(), ty.to_owned(), col_start))
}

fn parse_rust_fn_signature(line: &str) -> Option<(String, String, usize)> {
    let trimmed = line.trim();
    if trimmed.starts_with("//") || trimmed.starts_with('#') {
        return None;
    }
    let fn_pos = trimmed.find("fn ")?;
    let before = trimmed[..fn_pos].trim();
    if !before.is_empty()
        && !matches!(before, "pub" | "pub(crate)" | "pub(super)" | "async" | "pub async" | "const" | "pub const")
    {
        return None;
    }
    let after_fn = trimmed[fn_pos + 3..].trim_start();
    let paren = after_fn.find('(')?;
    let name = after_fn[..paren].trim();
    if !is_rust_ident(name) {
        return None;
    }
    let sig = trimmed[fn_pos..].trim_end_matches('{').trim().to_owned();
    let col_start = line.find(&format!("fn {name}")).map(|p| p + 3)?;
    Some((name.to_owned(), sig, col_start))
}

fn is_rust_ident(s: &str) -> bool {
    let mut chars = s.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// 构造 `Position::new(0, 0)` 到文件首行的定位（供文件级跳转定义）。
pub fn file_start_location(uri: String) -> Location {
    Location {
        uri,
        range: Range::new(Position::new(0, 0), Position::new(0, 0)),
    }
}
