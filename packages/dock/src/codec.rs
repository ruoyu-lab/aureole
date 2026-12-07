//! 零依赖 JSON 编解码器：实现 [`LayoutState`]、[`ParamValue`] 与 [`Workspaces`] 的严格持久化与旧版本迁移。

use std::collections::BTreeMap;
use std::fmt;

use crate::model::{
    DockRect, FloatingGroup, GroupNode, LAYOUT_VERSION, LayoutNode, LayoutState, PanelState, ParamValue, PopoutWindow, RenderMode, SplitDirection,
    SplitNode, new_id,
};
use crate::ops;
use crate::workspaces::{Workspace, Workspaces};

/// JSON 解析或结构校验错误。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CodecError {
    /// 人类可读的错误说明。
    pub message: String,
    /// 出错字节偏移（结构校验阶段为 `None`）。
    pub offset: Option<usize>,
}

impl CodecError {
    fn syntax(offset: usize, message: impl Into<String>) -> Self {
        Self { message: message.into(), offset: Some(offset) }
    }

    fn schema(message: impl Into<String>) -> Self {
        Self { message: message.into(), offset: None }
    }
}

impl fmt::Display for CodecError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.offset {
            Some(off) => write!(f, "JSON 语法错误（字节 {off}）：{}", self.message),
            None => write!(f, "布局数据错误：{}", self.message),
        }
    }
}

impl std::error::Error for CodecError {}

/// 将任意 [`ParamValue`] 序列化为紧凑 JSON 字符串。
pub fn param_to_json(value: &ParamValue) -> String {
    let mut out = String::new();
    write_json(value, &mut out, None, 0);
    out
}

/// 将任意 [`ParamValue`] 序列化为带缩进的易读 JSON 字符串。
pub fn param_to_json_pretty(value: &ParamValue) -> String {
    let mut out = String::new();
    write_json(value, &mut out, Some(2), 0);
    out
}

/// 从 JSON 字符串解析为 [`ParamValue`]。
pub fn param_from_json(input: &str) -> Result<ParamValue, CodecError> {
    let mut parser = Parser::new(input);
    let value = parser.parse_value()?;
    parser.skip_ws();
    if !parser.is_eof() {
        return Err(CodecError::syntax(parser.pos, "JSON 尾部存在多余字符"));
    }
    Ok(value)
}

/// 将 [`LayoutState`] 编码为紧凑 JSON。
pub fn layout_to_json(layout: &LayoutState) -> String {
    param_to_json(&layout_to_value(layout))
}

/// 将 [`LayoutState`] 编码为带 2 空格缩进的易读 JSON。
pub fn layout_to_json_pretty(layout: &LayoutState) -> String {
    param_to_json_pretty(&layout_to_value(layout))
}

/// 从 JSON 解析并清洗 [`LayoutState`]（默认将保存的弹出窗口恢复为浮动窗口）。
pub fn layout_from_json(input: &str) -> Result<LayoutState, CodecError> {
    layout_from_json_with(input, true, None)
}

/// 从 JSON 解析并清洗 [`LayoutState`]，支持自定义弹出窗口降级策略与旧版本迁移回调。
pub fn layout_from_json_with(
    input: &str,
    popouts_as_floating: bool,
    migrate: Option<&dyn Fn(ParamValue, u32) -> ParamValue>,
) -> Result<LayoutState, CodecError> {
    let raw = param_from_json(input)?;
    layout_from_value(raw, popouts_as_floating, migrate)
}

/// 将 [`Workspaces<ParamValue>`] 编码为带缩进的 JSON。
pub fn workspaces_to_json(workspaces: &Workspaces<ParamValue>) -> String {
    let mut root = BTreeMap::new();
    root.insert("current".to_owned(), ParamValue::String(workspaces.current.clone()));
    let items = workspaces
        .items
        .iter()
        .map(|w| {
            let mut obj = BTreeMap::new();
            obj.insert("id".to_owned(), ParamValue::String(w.id.clone()));
            obj.insert("name".to_owned(), ParamValue::String(w.name.clone()));
            obj.insert("layout".to_owned(), w.layout.as_ref().map_or(ParamValue::Null, layout_to_value));
            if w.extra != ParamValue::Null {
                obj.insert("extra".to_owned(), w.extra.clone());
            }
            ParamValue::Object(obj)
        })
        .collect();
    root.insert("workspaces".to_owned(), ParamValue::Array(items));
    param_to_json_pretty(&ParamValue::Object(root))
}

/// 从 JSON 恢复 [`Workspaces<ParamValue>`]。
pub fn workspaces_from_json(input: &str) -> Result<Workspaces<ParamValue>, CodecError> {
    let raw = param_from_json(input)?;
    let obj = raw.as_object().ok_or_else(|| CodecError::schema("工作区数据必须是 JSON 对象"))?;
    let list = obj
        .get("workspaces")
        .and_then(ParamValue::as_array)
        .ok_or_else(|| CodecError::schema("缺少 workspaces 数组"))?;
    let mut items = Vec::with_capacity(list.len());
    for entry in list {
        let Some(map) = entry.as_object() else { continue };
        let id = map.get("id").and_then(ParamValue::as_str).filter(|s| !s.is_empty()).map(str::to_owned).unwrap_or_else(|| new_id("w"));
        let name = map.get("name").and_then(ParamValue::as_str).unwrap_or("工作区").to_owned();
        let layout = match map.get("layout") {
            Some(ParamValue::Null) | None => None,
            Some(val) => layout_from_value(val.clone(), true, None).ok(),
        };
        let extra = map.get("extra").cloned().unwrap_or(ParamValue::Null);
        items.push(Workspace { id, name, layout, extra });
    }
    if items.is_empty() {
        return Err(CodecError::schema("workspaces 不能为空"));
    }
    let current = obj
        .get("current")
        .and_then(ParamValue::as_str)
        .filter(|id| items.iter().any(|w| w.id == *id))
        .map(str::to_owned)
        .unwrap_or_else(|| items[0].id.clone());
    Ok(Workspaces { items, current })
}

// ── LayoutState <-> ParamValue 转换 ─────────────────────────────────────────

/// 将 [`LayoutState`] 转为结构化 [`ParamValue`]。
pub fn layout_to_value(layout: &LayoutState) -> ParamValue {
    let mut obj = BTreeMap::new();
    obj.insert("version".to_owned(), ParamValue::from(layout.version));
    obj.insert("root".to_owned(), layout.root.as_ref().map_or(ParamValue::Null, node_to_value));
    obj.insert("floating".to_owned(), ParamValue::Array(layout.floating.iter().map(floating_to_value).collect()));
    obj.insert("popouts".to_owned(), ParamValue::Array(layout.popouts.iter().map(popout_to_value).collect()));
    let panels = layout.panels.iter().map(|(k, v)| (k.clone(), panel_to_value(v))).collect();
    obj.insert("panels".to_owned(), ParamValue::Object(panels));
    obj.insert("activeGroup".to_owned(), layout.active_group.as_deref().map_or(ParamValue::Null, ParamValue::from));
    obj.insert("maximized".to_owned(), layout.maximized.as_deref().map_or(ParamValue::Null, ParamValue::from));
    ParamValue::Object(obj)
}

/// 从结构化 [`ParamValue`] 恢复并清洗 [`LayoutState`]。
pub fn layout_from_value(
    mut raw: ParamValue,
    popouts_as_floating: bool,
    migrate: Option<&dyn Fn(ParamValue, u32) -> ParamValue>,
) -> Result<LayoutState, CodecError> {
    let version = raw
        .as_object()
        .and_then(|o| o.get("version"))
        .and_then(ParamValue::as_i64)
        .and_then(|v| u32::try_from(v).ok())
        .ok_or_else(|| CodecError::schema("缺少有效的整数 version 字段"))?;

    if version != LAYOUT_VERSION {
        if let Some(m) = migrate {
            raw = m(raw, version);
        } else {
            return Err(CodecError::schema(format!("不支持的布局版本 {version}（当前版本 {LAYOUT_VERSION}）")));
        }
    }

    let obj = raw.as_object().ok_or_else(|| CodecError::schema("布局根节点必须是 JSON 对象"))?;
    let final_version = obj.get("version").and_then(ParamValue::as_i64).and_then(|v| u32::try_from(v).ok());
    if final_version != Some(LAYOUT_VERSION) {
        return Err(CodecError::schema("迁移后的布局版本不匹配"));
    }

    let mut panels = BTreeMap::new();
    if let Some(map) = obj.get("panels").and_then(ParamValue::as_object) {
        for (key, val) in map {
            if let Some(panel) = panel_from_value(key, val) {
                panels.insert(panel.id.clone(), panel);
            }
        }
    }

    let root = obj.get("root").and_then(node_from_value);
    let floating = obj
        .get("floating")
        .and_then(ParamValue::as_array)
        .map(|arr| arr.iter().filter_map(floating_from_value).collect())
        .unwrap_or_default();
    let popouts = obj
        .get("popouts")
        .and_then(ParamValue::as_array)
        .map(|arr| arr.iter().filter_map(popout_from_value).collect())
        .unwrap_or_default();
    let active_group = obj.get("activeGroup").and_then(ParamValue::as_str).map(str::to_owned);
    let maximized = obj.get("maximized").and_then(ParamValue::as_str).map(str::to_owned);

    let layout = LayoutState { version: LAYOUT_VERSION, root, floating, popouts, panels, active_group, maximized };
    Ok(ops::sanitize(layout, popouts_as_floating))
}

fn panel_to_value(p: &PanelState) -> ParamValue {
    let mut obj = BTreeMap::new();
    obj.insert("id".to_owned(), ParamValue::from(p.id.as_str()));
    obj.insert("component".to_owned(), ParamValue::from(p.component.as_str()));
    obj.insert("title".to_owned(), ParamValue::from(p.title.as_str()));
    if !p.params.is_empty() {
        obj.insert("params".to_owned(), ParamValue::Object(p.params.clone()));
    }
    if !p.closable {
        obj.insert("closable".to_owned(), ParamValue::Bool(false));
    }
    if !p.draggable {
        obj.insert("draggable".to_owned(), ParamValue::Bool(false));
    }
    if !p.floatable {
        obj.insert("floatable".to_owned(), ParamValue::Bool(false));
    }
    if let Some(w) = p.min_width {
        obj.insert("minWidth".to_owned(), ParamValue::from(w));
    }
    if let Some(h) = p.min_height {
        obj.insert("minHeight".to_owned(), ParamValue::from(h));
    }
    if let Some(w) = p.max_width {
        obj.insert("maxWidth".to_owned(), ParamValue::from(w));
    }
    if let Some(h) = p.max_height {
        obj.insert("maxHeight".to_owned(), ParamValue::from(h));
    }
    if p.keeps_size {
        obj.insert("keepSize".to_owned(), ParamValue::Bool(true));
    }
    if let Some(mode) = p.render_mode {
        obj.insert("renderMode".to_owned(), ParamValue::from(match mode { RenderMode::Always => "always", RenderMode::Visible => "visible" }));
    }
    ParamValue::Object(obj)
}

fn panel_from_value(fallback_id: &str, value: &ParamValue) -> Option<PanelState> {
    let obj = value.as_object()?;
    let id = obj.get("id").and_then(ParamValue::as_str).unwrap_or(fallback_id).to_owned();
    let component = obj.get("component").and_then(ParamValue::as_str)?.to_owned();
    let title = obj.get("title").and_then(ParamValue::as_str).unwrap_or(&id).to_owned();
    let params = obj.get("params").and_then(ParamValue::as_object).cloned().unwrap_or_default();
    let closable = obj.get("closable").and_then(ParamValue::as_bool).unwrap_or(true);
    let draggable = obj.get("draggable").and_then(ParamValue::as_bool).unwrap_or(true);
    let floatable = obj.get("floatable").and_then(ParamValue::as_bool).unwrap_or(true);
    let min_width = obj.get("minWidth").and_then(ParamValue::as_f64).map(|v| (v as f32).max(0.0));
    let min_height = obj.get("minHeight").and_then(ParamValue::as_f64).map(|v| (v as f32).max(0.0));
    let max_width = obj.get("maxWidth").and_then(ParamValue::as_f64).map(|v| (v as f32).max(0.0));
    let max_height = obj.get("maxHeight").and_then(ParamValue::as_f64).map(|v| (v as f32).max(0.0));
    let keeps_size = obj.get("keepSize").and_then(ParamValue::as_bool).unwrap_or(false);
    let render_mode = obj.get("renderMode").and_then(ParamValue::as_str).and_then(|s| match s {
        "always" => Some(RenderMode::Always),
        "visible" => Some(RenderMode::Visible),
        _ => None,
    });
    Some(PanelState { id, component, title, params, closable, draggable, floatable, min_width, min_height, max_width, max_height, keeps_size, render_mode })
}

fn group_to_value(g: &GroupNode) -> ParamValue {
    let mut obj = BTreeMap::new();
    obj.insert("type".to_owned(), ParamValue::from("group"));
    obj.insert("id".to_owned(), ParamValue::from(g.id.as_str()));
    obj.insert("panels".to_owned(), ParamValue::Array(g.panels.iter().map(|p| ParamValue::from(p.as_str())).collect()));
    obj.insert("active".to_owned(), g.active.as_deref().map_or(ParamValue::Null, ParamValue::from));
    if g.hidden {
        obj.insert("hidden".to_owned(), ParamValue::Bool(true));
    }
    ParamValue::Object(obj)
}

fn group_from_value(value: &ParamValue) -> Option<GroupNode> {
    let obj = value.as_object()?;
    if obj.get("type").and_then(ParamValue::as_str) != Some("group") {
        return None;
    }
    let id = obj.get("id").and_then(ParamValue::as_str).filter(|s| !s.is_empty()).map(str::to_owned).unwrap_or_else(|| new_id("g"));
    let panels = obj
        .get("panels")
        .and_then(ParamValue::as_array)
        .map(|arr| arr.iter().filter_map(ParamValue::as_str).map(str::to_owned).collect())
        .unwrap_or_default();
    let active = obj.get("active").and_then(ParamValue::as_str).map(str::to_owned);
    let hidden = obj.get("hidden").and_then(ParamValue::as_bool).unwrap_or(false);
    Some(GroupNode { id, panels, active, hidden })
}

fn node_to_value(node: &LayoutNode) -> ParamValue {
    match node {
        LayoutNode::Group(g) => group_to_value(g),
        LayoutNode::Split(s) => {
            let mut obj = BTreeMap::new();
            obj.insert("type".to_owned(), ParamValue::from("split"));
            obj.insert("id".to_owned(), ParamValue::from(s.id.as_str()));
            obj.insert(
                "direction".to_owned(),
                ParamValue::from(match s.direction {
                    SplitDirection::Row => "row",
                    SplitDirection::Column => "column",
                }),
            );
            obj.insert("children".to_owned(), ParamValue::Array(s.children.iter().map(node_to_value).collect()));
            obj.insert("sizes".to_owned(), ParamValue::Array(s.sizes.iter().map(|&v| ParamValue::from(v)).collect()));
            ParamValue::Object(obj)
        }
    }
}

fn node_from_value(value: &ParamValue) -> Option<LayoutNode> {
    let obj = value.as_object()?;
    match obj.get("type").and_then(ParamValue::as_str)? {
        "group" => group_from_value(value).map(LayoutNode::Group),
        "split" => {
            let id = obj.get("id").and_then(ParamValue::as_str).filter(|s| !s.is_empty()).map(str::to_owned).unwrap_or_else(|| new_id("s"));
            let direction = match obj.get("direction").and_then(ParamValue::as_str)? {
                "row" => SplitDirection::Row,
                "column" => SplitDirection::Column,
                _ => return None,
            };
            let children: Vec<LayoutNode> = obj
                .get("children")
                .and_then(ParamValue::as_array)?
                .iter()
                .filter_map(node_from_value)
                .collect();
            let sizes: Vec<f32> = obj
                .get("sizes")
                .and_then(ParamValue::as_array)
                .map(|arr| arr.iter().filter_map(ParamValue::as_f64).map(|v| v as f32).collect())
                .unwrap_or_default();
            Some(LayoutNode::Split(SplitNode { id, direction, children, sizes }))
        }
        _ => None,
    }
}

fn floating_to_value(f: &FloatingGroup) -> ParamValue {
    let mut obj = BTreeMap::new();
    obj.insert("group".to_owned(), group_to_value(&f.group));
    obj.insert("x".to_owned(), ParamValue::from(f.rect.x));
    obj.insert("y".to_owned(), ParamValue::from(f.rect.y));
    obj.insert("width".to_owned(), ParamValue::from(f.rect.width));
    obj.insert("height".to_owned(), ParamValue::from(f.rect.height));
    ParamValue::Object(obj)
}

fn floating_from_value(value: &ParamValue) -> Option<FloatingGroup> {
    let obj = value.as_object()?;
    let group = group_from_value(obj.get("group")?)?;
    let x = obj.get("x").and_then(ParamValue::as_f64).unwrap_or(40.0) as f32;
    let y = obj.get("y").and_then(ParamValue::as_f64).unwrap_or(40.0) as f32;
    let width = obj.get("width").and_then(ParamValue::as_f64).unwrap_or(400.0) as f32;
    let height = obj.get("height").and_then(ParamValue::as_f64).unwrap_or(320.0) as f32;
    Some(FloatingGroup { group, rect: DockRect::new(x, y, width.max(100.0), height.max(80.0)) })
}

fn popout_to_value(w: &PopoutWindow) -> ParamValue {
    let mut obj = BTreeMap::new();
    obj.insert("id".to_owned(), ParamValue::from(w.id.as_str()));
    obj.insert("root".to_owned(), node_to_value(&w.root));
    obj.insert("x".to_owned(), ParamValue::from(w.rect.x));
    obj.insert("y".to_owned(), ParamValue::from(w.rect.y));
    obj.insert("width".to_owned(), ParamValue::from(w.rect.width));
    obj.insert("height".to_owned(), ParamValue::from(w.rect.height));
    ParamValue::Object(obj)
}

fn popout_from_value(value: &ParamValue) -> Option<PopoutWindow> {
    let obj = value.as_object()?;
    let id = obj.get("id").and_then(ParamValue::as_str).filter(|s| !s.is_empty()).map(str::to_owned).unwrap_or_else(|| new_id("w"));
    let root = node_from_value(obj.get("root")?)?;
    let x = obj.get("x").and_then(ParamValue::as_f64).unwrap_or(40.0) as f32;
    let y = obj.get("y").and_then(ParamValue::as_f64).unwrap_or(40.0) as f32;
    let width = obj.get("width").and_then(ParamValue::as_f64).unwrap_or(480.0) as f32;
    let height = obj.get("height").and_then(ParamValue::as_f64).unwrap_or(360.0) as f32;
    Some(PopoutWindow { id, root, rect: DockRect::new(x, y, width.max(160.0), height.max(120.0)) })
}

// ── 零依赖 JSON 写入器 ──────────────────────────────────────────────────────

fn write_json(value: &ParamValue, out: &mut String, indent: Option<usize>, depth: usize) {
    match value {
        ParamValue::Null => out.push_str("null"),
        ParamValue::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        ParamValue::Number(n) => {
            if n.is_finite() {
                if n.fract() == 0.0 && n.abs() < 1e15 {
                    out.push_str(&format!("{}", *n as i64));
                } else {
                    out.push_str(&format!("{n}"));
                }
            } else {
                out.push_str("null");
            }
        }
        ParamValue::String(s) => write_escaped_string(s, out),
        ParamValue::Array(items) => {
            if items.is_empty() {
                out.push_str("[]");
                return;
            }
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                if let Some(step) = indent {
                    out.push('\n');
                    for _ in 0..((depth + 1) * step) {
                        out.push(' ');
                    }
                }
                write_json(item, out, indent, depth + 1);
            }
            if let Some(step) = indent {
                out.push('\n');
                for _ in 0..(depth * step) {
                    out.push(' ');
                }
            }
            out.push(']');
        }
        ParamValue::Object(map) => {
            if map.is_empty() {
                out.push_str("{}");
                return;
            }
            out.push('{');
            for (i, (key, val)) in map.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                if let Some(step) = indent {
                    out.push('\n');
                    for _ in 0..((depth + 1) * step) {
                        out.push(' ');
                    }
                }
                write_escaped_string(key, out);
                out.push(':');
                if indent.is_some() {
                    out.push(' ');
                }
                write_json(val, out, indent, depth + 1);
            }
            if let Some(step) = indent {
                out.push('\n');
                for _ in 0..(depth * step) {
                    out.push(' ');
                }
            }
            out.push('}');
        }
    }
}

fn write_escaped_string(s: &str, out: &mut String) {
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{08}' => out.push_str("\\b"),
            '\u{0C}' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
}

// ── 零依赖递归下降 JSON 解析器 ──────────────────────────────────────────────

struct Parser<'a> {
    src: &'a str,
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> Parser<'a> {
    fn new(src: &'a str) -> Self {
        Self { src, bytes: src.as_bytes(), pos: 0 }
    }

    fn is_eof(&self) -> bool {
        self.pos >= self.bytes.len()
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn skip_ws(&mut self) {
        while let Some(b) = self.peek() {
            if matches!(b, b' ' | b'\n' | b'\r' | b'\t') {
                self.pos += 1;
            } else {
                break;
            }
        }
    }

    fn parse_value(&mut self) -> Result<ParamValue, CodecError> {
        self.skip_ws();
        match self.peek() {
            Some(b'n') => self.parse_literal(b"null", ParamValue::Null),
            Some(b't') => self.parse_literal(b"true", ParamValue::Bool(true)),
            Some(b'f') => self.parse_literal(b"false", ParamValue::Bool(false)),
            Some(b'"') => self.parse_string().map(ParamValue::String),
            Some(b'[') => self.parse_array(),
            Some(b'{') => self.parse_object(),
            Some(b'-' | b'0'..=b'9') => self.parse_number(),
            Some(b) => Err(CodecError::syntax(self.pos, format!("意外的字符 '{}'", b as char))),
            None => Err(CodecError::syntax(self.pos, "意外的输入结束")),
        }
    }

    fn parse_literal(&mut self, expected: &[u8], value: ParamValue) -> Result<ParamValue, CodecError> {
        if self.bytes[self.pos..].starts_with(expected) {
            self.pos += expected.len();
            Ok(value)
        } else {
            Err(CodecError::syntax(self.pos, "无效的字面量"))
        }
    }

    fn parse_string(&mut self) -> Result<String, CodecError> {
        if self.peek() != Some(b'"') {
            return Err(CodecError::syntax(self.pos, "期望双引号开头的字符串"));
        }
        self.pos += 1;
        let mut out = String::new();
        while !self.is_eof() {
            let start = self.pos;
            while let Some(b) = self.peek() {
                if b == b'"' || b == b'\\' || b < 0x20 {
                    break;
                }
                self.pos += 1;
            }
            if self.pos > start {
                out.push_str(&self.src[start..self.pos]);
            }
            match self.peek() {
                Some(b'"') => {
                    self.pos += 1;
                    return Ok(out);
                }
                Some(b'\\') => {
                    self.pos += 1;
                    let esc = self.peek().ok_or_else(|| CodecError::syntax(self.pos, "未闭合的转义序列"))?;
                    self.pos += 1;
                    match esc {
                        b'"' => out.push('"'),
                        b'\\' => out.push('\\'),
                        b'/' => out.push('/'),
                        b'b' => out.push('\u{08}'),
                        b'f' => out.push('\u{0C}'),
                        b'n' => out.push('\n'),
                        b'r' => out.push('\r'),
                        b't' => out.push('\t'),
                        b'u' => {
                            let code = self.parse_hex4()?;
                            if (0xD800..=0xDBFF).contains(&code) {
                                if !self.bytes[self.pos..].starts_with(b"\\u") {
                                    return Err(CodecError::syntax(self.pos, "缺少 UTF-16 低位代理转义"));
                                }
                                self.pos += 2;
                                let low = self.parse_hex4()?;
                                if !(0xDC00..=0xDFFF).contains(&low) {
                                    return Err(CodecError::syntax(self.pos, "无效的 UTF-16 低位代理"));
                                }
                                let cp = 0x10000 + (((u32::from(code) - 0xD800) << 10) | (u32::from(low) - 0xDC00));
                                let ch = char::from_u32(cp).ok_or_else(|| CodecError::syntax(self.pos, "无效的 Unicode 码位"))?;
                                out.push(ch);
                            } else {
                                let ch = char::from_u32(u32::from(code)).ok_or_else(|| CodecError::syntax(self.pos, "无效的 Unicode 码位"))?;
                                out.push(ch);
                            }
                        }
                        _ => return Err(CodecError::syntax(self.pos - 1, "不支持的字符串转义字符")),
                    }
                }
                Some(_) => return Err(CodecError::syntax(self.pos, "字符串内不能包含未转义的控制字符")),
                None => return Err(CodecError::syntax(self.pos, "字符串未闭合")),
            }
        }
        Err(CodecError::syntax(self.pos, "字符串未闭合"))
    }

    fn parse_hex4(&mut self) -> Result<u16, CodecError> {
        if self.pos + 4 > self.bytes.len() {
            return Err(CodecError::syntax(self.pos, "十六进制 Unicode 转义长度不足"));
        }
        let hex = &self.src[self.pos..self.pos + 4];
        self.pos += 4;
        u16::from_str_radix(hex, 16).map_err(|_| CodecError::syntax(self.pos - 4, "无效的十六进制转义"))
    }

    fn parse_number(&mut self) -> Result<ParamValue, CodecError> {
        let start = self.pos;
        if self.peek() == Some(b'-') {
            self.pos += 1;
        }
        match self.peek() {
            Some(b'0') => self.pos += 1,
            Some(b'1'..=b'9') => {
                while matches!(self.peek(), Some(b'0'..=b'9')) {
                    self.pos += 1;
                }
            }
            _ => return Err(CodecError::syntax(self.pos, "无效的数字格式")),
        }
        if self.peek() == Some(b'.') {
            self.pos += 1;
            if !matches!(self.peek(), Some(b'0'..=b'9')) {
                return Err(CodecError::syntax(self.pos, "小数点后缺少数字"));
            }
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.pos += 1;
            }
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            self.pos += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.pos += 1;
            }
            if !matches!(self.peek(), Some(b'0'..=b'9')) {
                return Err(CodecError::syntax(self.pos, "指数部分缺少数字"));
            }
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.pos += 1;
            }
        }
        let slice = &self.src[start..self.pos];
        let num = slice.parse::<f64>().map_err(|_| CodecError::syntax(start, "数字超出范围"))?;
        Ok(ParamValue::Number(num))
    }

    fn parse_array(&mut self) -> Result<ParamValue, CodecError> {
        self.pos += 1;
        self.skip_ws();
        let mut items = Vec::new();
        if self.peek() == Some(b']') {
            self.pos += 1;
            return Ok(ParamValue::Array(items));
        }
        loop {
            items.push(self.parse_value()?);
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b']') => {
                    self.pos += 1;
                    return Ok(ParamValue::Array(items));
                }
                _ => return Err(CodecError::syntax(self.pos, "数组中期望 ',' 或 ']'")),
            }
        }
    }

    fn parse_object(&mut self) -> Result<ParamValue, CodecError> {
        self.pos += 1;
        self.skip_ws();
        let mut map = BTreeMap::new();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            return Ok(ParamValue::Object(map));
        }
        loop {
            self.skip_ws();
            let key = self.parse_string()?;
            self.skip_ws();
            if self.peek() != Some(b':') {
                return Err(CodecError::syntax(self.pos, "对象键名后期望 ':'"));
            }
            self.pos += 1;
            let value = self.parse_value()?;
            map.insert(key, value);
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b'}') => {
                    self.pos += 1;
                    return Ok(ParamValue::Object(map));
                }
                _ => return Err(CodecError::syntax(self.pos, "对象中期望 ',' 或 '}'")),
            }
        }
    }
}
