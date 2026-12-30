//! 标准 LSP 3.17 JSON-RPC 2.0 协议传输与请求调度器。
//!
//! [`Server`] 同时支持两种运行方式：
//! - 作为独立 `aureole-lsp` 进程通过 `stdio` 服务任意 LSP 客户端（[`Server::run_io`]）；
//! - 以纯内存库形式嵌入桌面工作台，通过 [`Server::handle_message`] 零 IPC 开销直接调用。

use std::io::{self, BufRead, Write};

use serde_json::{Value, json};

use crate::analysis::{self, LspColor, TextEdit};
use crate::diagnostics::{self, LspDiagnostic};
use crate::format::{self, SEMANTIC_TOKEN_TYPES};
use crate::position::{Position, Range, TextIndex, uri_to_path};
use crate::rename;
use crate::workspace::{DocKind, Workspace};

/// LSP JSON-RPC 调度服务器。
pub struct Server {
    workspace: Workspace,
    snippets: bool,
    shutdown_requested: bool,
    exit_code: Option<i32>,
}

impl Default for Server {
    fn default() -> Self {
        Self::new()
    }
}

impl Server {
    /// 创建全新的语言服务器实例。
    pub fn new() -> Self {
        Self {
            workspace: Workspace::new(),
            snippets: false,
            shutdown_requested: false,
            exit_code: None,
        }
    }

    /// 取得内部工作区的只读引用（供内嵌调用方与测试使用）。
    pub fn workspace(&self) -> &Workspace {
        &self.workspace
    }

    /// 取得内部工作区的可变引用。
    pub fn workspace_mut(&mut self) -> &mut Workspace {
        &mut self.workspace
    }

    /// 是否已收到 `exit` 通知（`Some(0)` 正常退出，`Some(1)` 未经 `shutdown` 强制退出）。
    pub fn exit_code(&self) -> Option<i32> {
        self.exit_code
    }

    /// 在给定读写流上运行标准 LSP `Content-Length` 消息循环，直至 `exit` 或 EOF。
    pub fn run_io<R: BufRead, W: Write>(&mut self, mut reader: R, mut writer: W) -> io::Result<i32> {
        while let Some(msg) = read_message(&mut reader)? {
            let responses = self.handle_message(msg);
            for resp in responses {
                write_message(&mut writer, &resp)?;
            }
            if let Some(code) = self.exit_code {
                return Ok(code);
            }
        }
        Ok(if self.shutdown_requested { 0 } else { 1 })
    }

    /// 处理一条解码后的 JSON-RPC 消息，返回需要发回客户端的响应与通知列表。
    pub fn handle_message(&mut self, msg: Value) -> Vec<Value> {
        let Some(method) = msg.get("method").and_then(Value::as_str) else {
            // 忽略客户端对服务器请求的回应
            return Vec::new();
        };
        let id = msg.get("id").cloned();
        let params = msg.get("params").cloned().unwrap_or(Value::Null);

        match id {
            Some(req_id) => self.handle_request(req_id, method, params),
            None => self.handle_notification(method, params),
        }
    }

    fn handle_request(&mut self, id: Value, method: &str, params: Value) -> Vec<Value> {
        if self.shutdown_requested && method != "shutdown" {
            return vec![error_response(id, -32600, "服务器已收到 shutdown，不再受理新请求")];
        }
        match method {
            "initialize" => {
                self.snippets = params["capabilities"]["textDocument"]["completion"]["completionItem"]["snippetSupport"] == true;
                self.load_workspace_roots(&params);
                vec![ok_response(id, initialize_result())]
            }
            "shutdown" => {
                self.shutdown_requested = true;
                vec![ok_response(id, Value::Null)]
            }
            "textDocument/diagnostic" => {
                let uri = params["textDocument"]["uri"].as_str().unwrap_or_default();
                match self.workspace.diagnose_tracked(uri) {
                    Some((_, items)) => vec![ok_response(id, json!({"kind":"full","items":items}))],
                    None => vec![error_response(id, -32602, "请先打开需要诊断的文档")],
                }
            }
            "textDocument/completion" => {
                let mut items = self
                    .doc_and_pos(&params)
                    .map(|(uri, kind, text, pos)| analysis::complete(&self.workspace, &uri, kind, &text, pos))
                    .unwrap_or_default();
                if !self.snippets {
                    for item in &mut items {
                        if item.insert_text_format == Some(2) {
                            item.insert_text = None;
                            item.insert_text_format = None;
                        }
                    }
                }
                vec![ok_response(id, json!({ "isIncomplete": false, "items": items }))]
            }
            "textDocument/hover" => {
                let res = self
                    .doc_and_pos(&params)
                    .and_then(|(uri, kind, text, pos)| analysis::hover(&self.workspace, &uri, kind, &text, pos));
                vec![ok_response(id, serde_json::to_value(res).unwrap_or(Value::Null))]
            }
            "textDocument/definition" => {
                let locs = self
                    .doc_and_pos(&params)
                    .map(|(uri, kind, text, pos)| analysis::goto_definition(&self.workspace, &uri, kind, &text, pos))
                    .unwrap_or_default();
                let payload = if locs.is_empty() {
                    Value::Null
                } else {
                    serde_json::to_value(locs).unwrap_or(Value::Null)
                };
                vec![ok_response(id, payload)]
            }
            "textDocument/references" => {
                let declarations = params["context"]["includeDeclaration"].as_bool().unwrap_or(false);
                let found = self.doc_and_pos(&params)
                    .ok_or_else(|| "没有打开这个文件".to_owned())
                    .and_then(|(uri, _, text, pos)| rename::references(&self.workspace, &uri, &text, pos, declarations));
                vec![match found {
                    Ok(locations) => ok_response(id, json!(locations)),
                    Err(why) => error_response(id, -32803, &why),
                }]
            }
            "textDocument/rename" => {
                let new = params.get("newName").and_then(Value::as_str).unwrap_or_default();
                let found = self
                    .doc_and_pos(&params)
                    .ok_or_else(|| "没有打开这个文件".to_owned())
                    .and_then(|(uri, _, text, pos)| rename::rename(&self.workspace, &uri, &text, pos, new));
                vec![match found {
                    Ok(found) => ok_response(id, rename::workspace_edit(&found, new)),
                    // 请求本身没问题，这个名字改不了
                    Err(why) => error_response(id, -32803, &why),
                }]
            }
            "textDocument/documentSymbol" => {
                let syms = self
                    .doc_from_params(&params)
                    .map(|(_, kind, text)| analysis::document_symbols(kind, &text))
                    .unwrap_or_default();
                vec![ok_response(id, serde_json::to_value(syms).unwrap_or(Value::Null))]
            }
            "textDocument/documentColor" => {
                let colors = self
                    .doc_from_params(&params)
                    .map(|(_, kind, text)| analysis::document_colors(kind, &text))
                    .unwrap_or_default();
                vec![ok_response(id, serde_json::to_value(colors).unwrap_or(Value::Null))]
            }
            "textDocument/colorPresentation" => {
                let pres = parse_color_presentation_params(&params)
                    .map(|(color, range)| analysis::color_presentations(color, range))
                    .unwrap_or_default();
                vec![ok_response(id, serde_json::to_value(pres).unwrap_or(Value::Null))]
            }
            "textDocument/codeAction" => {
                let actions = self
                    .doc_from_params(&params)
                    .and_then(|(uri, kind, text)| {
                        let range: Range = serde_json::from_value(params.get("range")?.clone()).ok()?;
                        let diags = diagnostics::diagnose(&self.workspace, &uri, kind, &text);
                        Some(analysis::code_actions(&uri, &text, range, &diags))
                    })
                    .unwrap_or_default();
                vec![ok_response(id, Value::Array(actions))]
            }
            "textDocument/formatting" => {
                let edits = self
                    .doc_from_params(&params)
                    .map(|(_, kind, text)| {
                        let opts = params.get("options");
                        let tab_size = opts.and_then(|o| o.get("tabSize")).and_then(Value::as_u64).unwrap_or(4) as u32;
                        let insert_spaces = opts.and_then(|o| o.get("insertSpaces")).and_then(Value::as_bool).unwrap_or(true);
                        let formatted = format::format_document(kind, &text, tab_size, insert_spaces);
                        if formatted == text {
                            Vec::new()
                        } else {
                            let idx = TextIndex::new(&text);
                            vec![TextEdit {
                                range: idx.full_range(&text),
                                new_text: formatted,
                            }]
                        }
                    })
                    .unwrap_or_default();
                vec![ok_response(id, serde_json::to_value(edits).unwrap_or(Value::Null))]
            }
            "textDocument/semanticTokens/full" => {
                let data = self
                    .doc_from_params(&params)
                    .map(|(_, kind, text)| format::semantic_tokens(kind, &text))
                    .unwrap_or_default();
                vec![ok_response(id, json!({ "data": data }))]
            }
            "textDocument/foldingRange" => {
                let ranges = self
                    .doc_from_params(&params)
                    .map(|(_, kind, text)| format::folding_ranges(kind, &text))
                    .unwrap_or_default();
                vec![ok_response(id, serde_json::to_value(ranges).unwrap_or(Value::Null))]
            }
            _ => vec![error_response(id, -32601, &format!("不支持的 LSP 方法：`{method}`"))],
        }
    }

    fn handle_notification(&mut self, method: &str, params: Value) -> Vec<Value> {
        match method {
            "initialized" | "$/cancelRequest" | "$/setTrace" => Vec::new(),
            "exit" => {
                self.exit_code = Some(if self.shutdown_requested { 0 } else { 1 });
                Vec::new()
            }
            "textDocument/didOpen" => {
                let Some(td) = params.get("textDocument") else {
                    return Vec::new();
                };
                let Some(uri) = td.get("uri").and_then(Value::as_str) else {
                    return Vec::new();
                };
                let lang = td.get("languageId").and_then(Value::as_str);
                let version = td.get("version").and_then(Value::as_i64).unwrap_or(0) as i32;
                let text = td.get("text").and_then(Value::as_str).unwrap_or("").to_owned();
                self.workspace.open(uri.to_owned(), lang, version, text);
                self.publish_for_uri_and_dependents(uri)
            }
            "textDocument/didChange" => {
                let Some(td) = params.get("textDocument") else {
                    return Vec::new();
                };
                let Some(uri) = td.get("uri").and_then(Value::as_str) else {
                    return Vec::new();
                };
                let Some(version) = td.get("version").and_then(Value::as_i64).and_then(|v| i32::try_from(v).ok()) else { return Vec::new() };
                if self.workspace.get(uri).is_none_or(|doc| version <= doc.version) { return Vec::new(); }
                let Some(changes) = params.get("contentChanges").and_then(Value::as_array) else { return Vec::new() };
                // 先验证整批结构，损坏的区间不能退化为覆盖全文。
                let mut edits = Vec::with_capacity(changes.len());
                for ch in changes {
                    let Some(text) = ch.get("text").and_then(Value::as_str) else { return Vec::new() };
                    let range = match ch.get("range") {
                        None => None,
                        Some(value) => match serde_json::from_value::<Range>(value.clone()) {
                            Ok(range) if range.start <= range.end => Some(range),
                            _ => return Vec::new(),
                        },
                    };
                    edits.push((range, text));
                }
                for (range, text) in edits {
                    self.workspace.apply_change(uri, version, range, text);
                }
                self.publish_for_uri_and_dependents(uri)
            }
            "textDocument/didSave" => {
                let Some(uri) = params.get("textDocument").and_then(|t| t.get("uri")).and_then(Value::as_str) else {
                    return Vec::new();
                };
                if let Some(text) = params.get("text").and_then(Value::as_str)
                    && let Some(doc) = self.workspace.get(uri)
                {
                    let ver = doc.version;
                    self.workspace.apply_change(uri, ver, None, text);
                }
                self.publish_for_uri_and_dependents(uri)
            }
            "textDocument/didClose" => {
                let Some(uri) = params.get("textDocument").and_then(|t| t.get("uri")).and_then(Value::as_str) else {
                    return Vec::new();
                };
                self.workspace.close(uri);
                let mut notes = vec![publish_diagnostics_notification(uri, None, Vec::new())];
                notes.extend(self.publish_for_uri_and_dependents(uri));
                notes
            }
            "workspace/didChangeWatchedFiles" => {
                let mut affected = std::collections::BTreeSet::new();
                for change in params["changes"].as_array().into_iter().flatten() {
                    if let Some(uri) = change["uri"].as_str() {
                        affected.extend(self.workspace.affected(uri));
                    }
                }
                affected.into_iter().filter_map(|uri| self.publish_one(&uri)).collect()
            }
            _ => Vec::new(),
        }
    }

    fn load_workspace_roots(&mut self, params: &Value) {
        let mut roots = Vec::new();
        if let Some(folders) = params.get("workspaceFolders").and_then(Value::as_array) {
            for folder in folders {
                if let Some(uri) = folder.get("uri").and_then(Value::as_str)
                    && let Some(p) = uri_to_path(uri)
                {
                    roots.push(p);
                }
            }
        }
        if roots.is_empty()
            && let Some(uri) = params.get("rootUri").and_then(Value::as_str)
            && let Some(p) = uri_to_path(uri)
        {
            roots.push(p);
        }
        self.workspace.set_roots(roots);
    }

    fn doc_from_params(&self, params: &Value) -> Option<(String, DocKind, String)> {
        let uri = params.get("textDocument")?.get("uri")?.as_str()?;
        if let Some(doc) = self.workspace.get(uri) {
            return Some((doc.uri.clone(), doc.kind, doc.text.clone()));
        }
        let text = self.workspace.read_text(uri)?;
        Some((uri.to_owned(), DocKind::detect(uri, None), text))
    }

    fn doc_and_pos(&self, params: &Value) -> Option<(String, DocKind, String, Position)> {
        let (uri, kind, text) = self.doc_from_params(params)?;
        let pos: Position = serde_json::from_value(params.get("position")?.clone()).ok()?;
        Some((uri, kind, text, pos))
    }

    fn publish_one(&mut self, uri: &str) -> Option<Value> {
        let (version, diagnostics) = self.workspace.diagnose_tracked(uri)?;
        Some(publish_diagnostics_notification(uri, Some(version), diagnostics))
    }

    fn publish_for_uri_and_dependents(&mut self, changed_uri: &str) -> Vec<Value> {
        let mut notes = Vec::new();
        if let Some(note) = self.publish_one(changed_uri) { notes.push(note); }
        for uri in self.workspace.affected(changed_uri) {
            if let Some(note) = self.publish_one(&uri) { notes.push(note); }
        }
        notes
    }
}

fn initialize_result() -> Value {
    json!({
        "capabilities": {
            "positionEncoding": "utf-16",
            "textDocumentSync": {
                "openClose": true,
                "change": 2,
                "save": { "includeText": true }
            },
            "diagnosticProvider": {"interFileDependencies":true,"workspaceDiagnostics":false},
            "completionProvider": {
                "resolveProvider": false,
                "triggerCharacters": ["$", ".", ":", "(", "<", "/", "\"", "="]
            },
            "hoverProvider": true,
            "definitionProvider": true,
            "renameProvider": true,
            "referencesProvider": true,
            "documentSymbolProvider": true,
            "colorProvider": true,
            "codeActionProvider": {
                "codeActionKinds": ["quickfix"]
            },
            "documentFormattingProvider": true,
            "foldingRangeProvider": true,
            "semanticTokensProvider": {
                "legend": {
                    "tokenTypes": SEMANTIC_TOKEN_TYPES,
                    "tokenModifiers": []
                },
                "full": true
            }
        },
        "serverInfo": {
            "name": "aureole-lsp",
            "version": env!("CARGO_PKG_VERSION")
        }
    })
}

fn ok_response(id: Value, result: Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": result
    })
}

fn error_response(id: Value, code: i32, message: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {
            "code": code,
            "message": message
        }
    })
}

fn publish_diagnostics_notification(uri: &str, version: Option<i32>, diags: Vec<LspDiagnostic>) -> Value {
    let mut params = json!({
        "uri": uri,
        "diagnostics": diags,
    });
    if let Some(v) = version {
        params["version"] = json!(v);
    }
    json!({
        "jsonrpc": "2.0",
        "method": "textDocument/publishDiagnostics",
        "params": params
    })
}

fn parse_color_presentation_params(params: &Value) -> Option<(LspColor, Range)> {
    let color: LspColor = serde_json::from_value(params.get("color")?.clone()).ok()?;
    let range: Range = serde_json::from_value(params.get("range")?.clone()).ok()?;
    Some((color, range))
}

/// 从 LSP 字节流读取一帧完整的 `Content-Length` JSON-RPC 消息；遇到 EOF 返回 `Ok(None)`。
pub fn read_message<R: BufRead>(reader: &mut R) -> io::Result<Option<Value>> {
    let mut content_length: Option<usize> = None;
    let mut line = String::new();

    loop {
        line.clear();
        let n = reader.read_line(&mut line)?;
        if n == 0 {
            return Ok(None);
        }
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if trimmed.is_empty() {
            if content_length.is_some() {
                break;
            }
            continue;
        }
        if let Some((name, val)) = trimmed.split_once(':')
            && name.trim().eq_ignore_ascii_case("Content-Length")
        {
            content_length = val.trim().parse::<usize>().ok();
        }
    }

    let len = content_length.ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "缺少有效的 Content-Length 头"))?;
    let mut body = vec![0u8; len];
    reader.read_exact(&mut body)?;
    let msg: Value = serde_json::from_slice(&body)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, format!("LSP JSON 解码失败：{e}")))?;
    Ok(Some(msg))
}

/// 按 LSP 标准 `Content-Length` 帧头写出一条 JSON-RPC 消息并立即刷新。
pub fn write_message<W: Write>(writer: &mut W, msg: &Value) -> io::Result<()> {
    let body = serde_json::to_vec(msg)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, format!("LSP JSON 编码失败：{e}")))?;
    write!(writer, "Content-Length: {}\r\n\r\n", body.len())?;
    writer.write_all(&body)?;
    writer.flush()
}
