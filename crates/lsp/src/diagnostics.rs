//! 实时诊断引擎：统一汇报 `.aur` 与 `.aurs` 的词法、语法、静态校验、跨文件引用与真实属性值解析错误。
//!
//! 每条诊断均携带精准 UTF-16 [`Range`] 以及可选的结构化修复建议，供编辑器红线标示与一键快速修复（Code Action）。

use markup_syntax::{
    DeclIr, Diagnostic as SyntaxDiagnostic, Span, parse_aur, parse_aurs_in,
    validate_sheet, validate_view_structure,
};
use serde::{Deserialize, Serialize};

use crate::position::{Range, TextIndex};
use crate::workspace::{DocKind, Workspace};

/// LSP 诊断严重程度。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Severity {
    /// 错误（LSP = 1）
    Error = 1,
    /// 警告（LSP = 2）
    Warning = 2,
    /// 信息（LSP = 3）
    Info = 3,
}

/// 一条 LSP 诊断记录（含可选一键修复数据）。
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct LspDiagnostic {
    /// 出错区间
    pub range: Range,
    /// 严重程度（1=Error, 2=Warning, 3=Info）
    pub severity: u8,
    /// 来源标识（固定为 `"aureole-lsp"`）
    pub source: &'static str,
    /// 诊断说明
    pub message: String,
    /// 附带给 Code Action 的结构化建议（如拼写替换词）
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<QuickFixData>,
}

/// 挂在诊断 `data` 上的轻量快速修复载荷。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuickFixData {
    /// 修复标题（如 `替换为 \`column\``）
    pub title: String,
    /// 建议替换成的标识符或令牌文本
    pub replacement: String,
}

/// 校验一份文档并返回全部诊断（支持 `.aur` 与 `.aurs`）。
pub fn diagnose(ws: &Workspace, uri: &str, kind: DocKind, text: &str) -> Vec<LspDiagnostic> {
    let mut out = match kind {
        DocKind::Aur => diagnose_aur(ws, uri, text),
        DocKind::Aurs => diagnose_aurs(ws, uri, text),
        DocKind::Other => Vec::new(),
    };
    // 按在文件里的位置排：先查结构、再编译值，两轮报出来的交错在一起
    out.sort_by_key(|d| (d.range.start.line, d.range.start.character));
    out
}

fn diagnose_aur(ws: &Workspace, uri: &str, text: &str) -> Vec<LspDiagnostic> {
    let idx = TextIndex::new(text);
    let mut out = Vec::new();

    match parse_aur(text) {
        Err(err) => {
            out.push(from_syntax_diag(&idx, text, err, Severity::Error));
        }
        Ok(view) => {
            // 1. 校验顶部引入的 `.aurs` 样式表文件是否存在，并收集外部样式导出的 `$var`
            let mut ext_vars = markup_syntax::StyleScope::default();
            for style_use in &view.styles {
                match ws.resolve_target(uri, &style_use.path) {
                    Some((_, _, None)) => {
                        out.push(LspDiagnostic {
                            range: idx.span_to_range(text, style_use.span),
                            severity: Severity::Warning as u8,
                            source: "aureole-lsp",
                            message: format!("找不到引入的样式表文件 `{}`", style_use.path),
                            data: None,
                        });
                    }
                    Some((_, target_uri, Some(sheet_src))) => {
                        let sub = ws.resolve_aurs_imports(&target_uri, &sheet_src);
                        ext_vars.extend(sub.inherited_vars);
                        if let Ok(sheet) = parse_aurs_in(&sheet_src, &ext_vars) {
                            ext_vars = sheet.scope;
                        }
                    }
                    None => {}
                }
            }

            // 2. 静态架构校验（元素、属性、事件、令牌、子节点限制、重复组件别名与内联样式语法/属性）
            let view_errs = validate_view_structure(&view);
            let mut flagged_spans = std::collections::HashSet::new();
            for err in view_errs {
                flagged_spans.insert(err.span);
                out.push(from_syntax_diag(&idx, text, err, Severity::Error));
            }

            view.root.visit_elements(&mut |el| {
                check_declarations(&idx, text, &el.style, 0, &flagged_spans, &mut out);
            });

            // 3. 校验顶部 `<import>` / `import` 引入的 `.aur` 组件文件是否存在与是否存在循环引入
            for (span, msg) in ws.validate_aur_component_imports(uri, &view) {
                out.push(LspDiagnostic {
                    range: idx.span_to_range(text, span),
                    severity: Severity::Error as u8,
                    source: "aureole-lsp",
                    message: msg,
                    data: None,
                });
            }

            // 4. 逐条用真实 `.aurs` 编译器验证同文件内联 `<style>` / `style { ... }` 的真实属性值（颜色、calc、transition、枚举）
            let mut acc_vars = ext_vars;
            for inline in &view.inline_styles {
                let delta = inline.content_span.start;
                let imports = ws.resolve_aurs_imports(uri, &inline.source);
                for (span, message) in imports.errors {
                    let diag = SyntaxDiagnostic::new(message, span.offset(delta));
                    out.push(from_syntax_diag(&idx, text, diag, Severity::Error));
                }
                acc_vars.extend(imports.inherited_vars);
                let sheet = match parse_aurs_in(&inline.source, &acc_vars) {
                    Ok(sheet) => sheet,
                    Err(error) => {
                        out.push(from_syntax_diag(&idx, text, error.shift(delta), Severity::Error));
                        continue;
                    }
                };
                for err in validate_sheet(&sheet) {
                    let err = err.shift(delta);
                    flagged_spans.insert(err.span);
                    out.push(from_syntax_diag(&idx, text, err, Severity::Error));
                }
                acc_vars = sheet.scope.clone();
                for rule in &sheet.rules {
                    check_declarations(&idx, text, &rule.decls, delta, &flagged_spans, &mut out);
                }
            }
        }
    }

    out
}

fn diagnose_aurs(ws: &Workspace, uri: &str, text: &str) -> Vec<LspDiagnostic> {
    let idx = TextIndex::new(text);
    let mut out = Vec::new();

    // 1. 先解析跨文件 `@import` 链（检查缺失与循环引用，并收集继承的 `$var`）
    let resolved = ws.resolve_aurs_imports(uri, text);
    for (span, msg) in resolved.errors {
        out.push(LspDiagnostic {
            range: idx.span_to_range(text, span),
            severity: Severity::Error as u8,
            source: "aureole-lsp",
            message: msg,
            data: None,
        });
    }

    // 2. 解析当前样式表
    let sheet = match parse_aurs_in(text, &resolved.inherited_vars) {
        Err(err) => {
            out.push(from_syntax_diag(&idx, text, err, Severity::Error));
            return out;
        }
        Ok(s) => s,
    };

    // 3. 静态架构校验（未知属性、非样式属性、未知元素选择器、未知 `$token`）
    let mut flagged_decl_spans = std::collections::HashSet::new();
    for err in validate_sheet(&sheet) {
        flagged_decl_spans.insert(err.span);
        out.push(from_syntax_diag(&idx, text, err, Severity::Error));
    }

    // 4. 逐条用真实 `.aurs` 编译器验证属性值（颜色、calc、transition、枚举等，与运行时 100% 同步）
    for rule in &sheet.rules {
        check_declarations(&idx, text, &rule.decls, 0, &flagged_decl_spans, &mut out);
    }
    out
}

fn check_declarations(
    idx: &TextIndex,
    text: &str,
    declarations: &[DeclIr],
    delta: usize,
    flagged: &std::collections::HashSet<Span>,
    out: &mut Vec<LspDiagnostic>,
) {
    // 只比较同一声明块里的普通属性。嵌套、伪类和媒体查询有各自独立的作用范围。
    let mut later = std::collections::HashMap::new();
    for decl in declarations.iter().rev() {
        if flagged.contains(&decl.span.offset(delta)) { continue; }
        if let Err(err) = markup::compile_style_ir(std::slice::from_ref(decl)) {
            out.push(from_syntax_diag(idx, text, err.shift(delta), Severity::Error));
            continue;
        }
        if matches!(decl.prop.as_str(), "transition" | "animation") { continue; }
        let start = decl.span.start + delta;
        if let Some(&next) = later.get(decl.prop.as_str()) {
            let at = idx.position_at(text, next);
            let issue = SyntaxDiagnostic::new(
                format!("`{}` 已被同一声明块第 {} 行的同名属性覆盖，删除或合并重复声明", decl.prop, at.line + 1),
                Span::new(start, start + decl.prop.len()),
            );
            out.push(from_syntax_diag(idx, text, issue, Severity::Warning));
        } else {
            later.insert(decl.prop.as_str(), start);
        }
    }
}

fn from_syntax_diag(idx: &TextIndex, text: &str, diag: SyntaxDiagnostic, severity: Severity) -> LspDiagnostic {
    let data = diag.hint.as_deref().and_then(extract_suggestion).map(|rep| QuickFixData {
        title: format!("替换为 `{rep}`"),
        replacement: rep,
    });
    let mut message = diag.message;
    if let Some(hint) = diag.hint {
        message.push_str(&format!("（提示：{hint}）"));
    }
    let span = adjust_non_empty_span(text, diag.span);
    LspDiagnostic {
        range: idx.span_to_range(text, span),
        severity: severity as u8,
        source: "aureole-lsp",
        message,
        data,
    }
}

fn adjust_non_empty_span(text: &str, span: Span) -> Span {
    if span.end > span.start {
        return span;
    }
    let start = span.start.min(text.len());
    let next = text.get(start..).and_then(|s| s.chars().next()).map_or(0, char::len_utf8);
    Span::new(start, (start + next).min(text.len()))
}

/// 从 `你是不是想写 \`column\`？` 这类中文建议里提取推荐词。
fn extract_suggestion(hint: &str) -> Option<String> {
    let marker = "你是不是想写 `";
    let start = hint.find(marker)? + marker.len();
    let rest = &hint[start..];
    let end = rest.find('`')?;
    let candidate = &rest[..end];
    (!candidate.is_empty()).then(|| candidate.to_owned())
}
