//! 打印出来的值读回结构。Rust 打印时值就写成了字，但调试格式（`{:?}`、`{:#?}`、`dbg!`）的写法是固定的：
//! 结构 `Task { id: 6, title: "买菜" }`、元组 `Some(3)`、列表 `[1, 2]`、表 `{"a": 1}`、集合 `{1, 2}`，里面是字、数、词。
//! 控制台里收成一行，展开一项一行（和样式页嵌套的值一个写法）。
//!
//! 一行打印里可能夹着值（`读到设置 Settings { .. }`）：[`split`] 找出里面的值，别的照原样。

/// 读回来的值
#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    /// 字、数、词，原样的写法
    Atom(String, Atom),
    /// 结构：名字和各项；`more` 是写了 `..`（没列全）
    Struct {
        /// 名字
        name: String,
        /// 各项
        fields: Vec<(String, Value)>,
        /// 写了 `..`
        more: bool,
    },
    /// 元组、带名字的元组（`Some(3)`、`(1, 2)`）
    Tuple {
        /// 名字（没有是空的）
        name: String,
        /// 各个
        items: Vec<Value>,
    },
    /// 列表
    List(Vec<Value>),
    /// 表
    Map(Vec<(Value, Value)>),
    /// 集合
    Set(Vec<Value>),
}

/// 字、数、词的种类（上色用）
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Atom {
    /// 带引号的字
    Text,
    /// 数（可以带单位：`1.5s`）
    Number,
    /// 词：`true`、`None`、`Dark`
    Word,
    /// `..`：没列全
    More,
}

/// 收成一行时的一段：字和它的颜色
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Segment {
    /// 字
    pub text: String,
    /// 颜色
    pub tone: Tone,
}

/// 一段的颜色
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    /// 括号、逗号、名字
    Plain,
    /// 淡的：`..`、`…`、冒号
    Faint,
    /// 类型名、词
    Name,
    /// 数
    Number,
    /// 带引号的字
    Text,
    /// 几项（`5 项`）
    Count,
}

impl Value {
    /// 有里面的（能展开）
    pub fn is_open_able(&self) -> bool {
        match self {
            Value::Atom(..) => false,
            Value::Tuple { items, .. } => !items.iter().all(|v| matches!(v, Value::Atom(..))),
            Value::Struct { fields, .. } => !fields.is_empty(),
            Value::List(v) | Value::Set(v) => !v.is_empty(),
            Value::Map(v) => !v.is_empty(),
        }
    }

    /// 展开时的各项：名字（列表是第几个，表是键）和值
    pub fn children(&self) -> Vec<(String, &Value)> {
        match self {
            Value::Atom(..) => Vec::new(),
            Value::Struct { fields, .. } => fields.iter().map(|(k, v)| (k.clone(), v)).collect(),
            Value::Tuple { items, .. } if items.len() == 1 => vec![(String::new(), &items[0])],
            Value::Tuple { items, .. } | Value::List(items) => items.iter().enumerate().map(|(i, v)| (i.to_string(), v)).collect(),
            Value::Set(items) => items.iter().map(|v| (String::new(), v)).collect(),
            Value::Map(pairs) => pairs.iter().map(|(k, v)| (plain(&summary(k, 1)), v)).collect(),
        }
    }

    /// 展开时开头、结尾的写法：`Task {` 和 `}`
    pub fn ends(&self) -> (String, &'static str) {
        match self {
            Value::Atom(text, _) => (text.clone(), ""),
            Value::Struct { name, .. } => (format!("{name} {{"), "}"),
            Value::Tuple { name, .. } => (format!("{name}("), ")"),
            Value::List(_) => ("[".to_owned(), "]"),
            Value::Map(_) | Value::Set(_) => ("{".to_owned(), "}"),
        }
    }

    /// 类型名（结构、带名字的元组）
    pub fn name(&self) -> Option<&str> {
        match self {
            Value::Struct { name, .. } | Value::Tuple { name, .. } if !name.is_empty() => Some(name),
            _ => None,
        }
    }

    /// 有几项（列表、表、集合）
    pub fn count(&self) -> Option<usize> {
        match self {
            Value::List(v) | Value::Set(v) => Some(v.len()),
            Value::Map(v) => Some(v.len()),
            _ => None,
        }
    }
}

/// 一整段字读成一个值；不是一个值（或者后面还有别的）时是 `None`
pub fn parse(text: &str) -> Option<Value> {
    let mut p = Parser { s: text.as_bytes(), text, i: 0 };
    let v = p.value()?;
    p.ws();
    (p.i == p.s.len()).then_some(v)
}

/// 一行打印拆开：夹在里面的值（结构、元组、列表、表）单独拿出来，别的照原样
#[derive(Clone, Debug, PartialEq)]
pub enum Piece {
    /// 字
    Text(String),
    /// 值和它原来的写法
    Value(Value, String),
}

/// 太长的不找（一次打印几百 KB 的字）
const MAX_SPLIT: usize = 256 * 1024;

/// 找出一行打印里的值：在开头或者空白后面、以名字或括号开头、一直读到合上的；短的（`Some(3)`、`[1, 2]`）照原样当字
pub fn split(text: &str) -> Vec<Piece> {
    let mut out = Vec::new();
    if text.len() > MAX_SPLIT {
        out.push(Piece::Text(text.to_owned()));
        return out;
    }
    let bytes = text.as_bytes();
    let (mut start, mut i) = (0, 0);
    while i < bytes.len() {
        // 前面不是名字里的字（中文的标点后面也算）
        let boundary = i == 0 || !(bytes[i - 1].is_ascii_alphanumeric() || matches!(bytes[i - 1], b'_' | b'"' | b'\'' | b'.'));
        let opener = bytes[i].is_ascii_uppercase() || matches!(bytes[i], b'[' | b'{' | b'(');
        if boundary && opener {
            let mut p = Parser { s: bytes, text, i };
            if let Some(v) = p.value() {
                let end = p.i;
                let after_ok = end == bytes.len() || bytes[end].is_ascii_whitespace() || matches!(bytes[end], b',' | b'.' | b';' | b')' | b']'| b'}') || !bytes[end].is_ascii();
                let raw = &text[i..end];
                if after_ok && substantial(&v, raw) {
                    if start < i {
                        out.push(Piece::Text(text[start..i].to_owned()));
                    }
                    out.push(Piece::Value(v, raw.to_owned()));
                    start = end;
                    i = end;
                    continue;
                }
            }
        }
        i += 1;
        while i < bytes.len() && !text.is_char_boundary(i) {
            i += 1;
        }
    }
    if start < text.len() {
        out.push(Piece::Text(text[start..].to_owned()));
    }
    out
}

/// 值得展开看的：有里面的，写出来不太短（或者有好几行）
fn substantial(v: &Value, raw: &str) -> bool {
    v.is_open_able() && (raw.contains('\n') || raw.chars().count() >= 16 || matches!(v, Value::Struct { .. }))
}

struct Parser<'a> {
    s: &'a [u8],
    text: &'a str,
    i: usize,
}

impl Parser<'_> {
    fn ws(&mut self) {
        while self.i < self.s.len() && self.s[self.i].is_ascii_whitespace() {
            self.i += 1;
        }
    }

    fn peek(&self) -> Option<u8> {
        self.s.get(self.i).copied()
    }

    fn eat(&mut self, b: u8) -> bool {
        if self.peek() == Some(b) {
            self.i += 1;
            true
        } else {
            false
        }
    }

    fn ident(&mut self) -> Option<String> {
        let start = self.i;
        if !self.peek().is_some_and(|b| b.is_ascii_alphabetic() || b == b'_') {
            return None;
        }
        while self.i < self.s.len() {
            let b = self.s[self.i];
            if b.is_ascii_alphanumeric() || b == b'_' {
                self.i += 1;
            } else if b == b':' && self.s.get(self.i + 1) == Some(&b':') && self.s.get(self.i + 2).is_some_and(|c| c.is_ascii_alphabetic() || *c == b'_') {
                self.i += 2;
            } else {
                break;
            }
        }
        Some(self.text[start..self.i].to_owned())
    }

    fn quoted(&mut self) -> Option<Value> {
        let quote = self.s[self.i];
        let start = self.i;
        self.i += 1;
        while self.i < self.s.len() {
            match self.s[self.i] {
                b'\\' => self.i += 2,
                b if b == quote => {
                    self.i += 1;
                    return Some(Value::Atom(self.text.get(start..self.i)?.to_owned(), Atom::Text));
                }
                _ => self.i += 1,
            }
        }
        None
    }

    fn value(&mut self) -> Option<Value> {
        self.ws();
        let b = self.peek()?;
        match b {
            b'"' | b'\'' => self.quoted(),
            b'[' => {
                self.i += 1;
                Some(Value::List(self.items(b']')?))
            }
            b'(' => {
                self.i += 1;
                Some(Value::Tuple { name: String::new(), items: self.items(b')')? })
            }
            b'{' => {
                self.i += 1;
                self.braces()
            }
            b'.' if self.s.get(self.i + 1) == Some(&b'.') => {
                self.i += 2;
                Some(Value::Atom("..".to_owned(), Atom::More))
            }
            b if b.is_ascii_digit() || (b == b'-' && self.s.get(self.i + 1).is_some_and(u8::is_ascii_digit)) => {
                let start = self.i;
                self.i += 1;
                while self.i < self.s.len() && (self.s[self.i].is_ascii_alphanumeric() || matches!(self.s[self.i], b'.' | b'_' | b'+' | b'-') && !(self.s[self.i] == b'.' && self.s.get(self.i + 1) == Some(&b'.'))) {
                    // `1e-3`：减号只跟在 e 后面
                    if matches!(self.s[self.i], b'+' | b'-') && !matches!(self.s[self.i - 1], b'e' | b'E') {
                        break;
                    }
                    self.i += 1;
                }
                Some(Value::Atom(self.text[start..self.i].to_owned(), Atom::Number))
            }
            _ => {
                let name = self.ident()?;
                let save = self.i;
                self.ws();
                match self.peek() {
                    Some(b'{') => {
                        self.i += 1;
                        self.structure(name)
                    }
                    Some(b'(') => {
                        self.i += 1;
                        Some(Value::Tuple { name, items: self.items(b')')? })
                    }
                    _ => {
                        self.i = save;
                        Some(Value::Atom(name, Atom::Word))
                    }
                }
            }
        }
    }

    /// 逗号隔开的一串，到 `close` 为止
    fn items(&mut self, close: u8) -> Option<Vec<Value>> {
        let mut items = Vec::new();
        loop {
            self.ws();
            if self.eat(close) {
                return Some(items);
            }
            items.push(self.value()?);
            self.ws();
            if !self.eat(b',') {
                self.ws();
                return self.eat(close).then_some(items);
            }
        }
    }

    fn structure(&mut self, name: String) -> Option<Value> {
        let (mut fields, mut more) = (Vec::new(), false);
        loop {
            self.ws();
            if self.eat(b'}') {
                return Some(Value::Struct { name, fields, more });
            }
            if self.s.get(self.i..self.i + 2) == Some(b"..") {
                self.i += 2;
                more = true;
            } else {
                let key = self.ident().or_else(|| {
                    // 元组结构的项是数（很少见）
                    let start = self.i;
                    while self.peek().is_some_and(|b| b.is_ascii_digit()) {
                        self.i += 1;
                    }
                    (self.i > start).then(|| self.text[start..self.i].to_owned())
                })?;
                self.ws();
                if !self.eat(b':') {
                    return None;
                }
                fields.push((key, self.value()?));
            }
            self.ws();
            if !self.eat(b',') {
                self.ws();
                return self.eat(b'}').then_some(Value::Struct { name, fields, more });
            }
        }
    }

    /// 没名字的大括号：表（`k: v`）或者集合
    fn braces(&mut self) -> Option<Value> {
        let (mut pairs, mut items) = (Vec::new(), Vec::new());
        loop {
            self.ws();
            if self.eat(b'}') {
                break;
            }
            let first = self.value()?;
            self.ws();
            if self.eat(b':') {
                pairs.push((first, self.value()?));
            } else {
                items.push(first);
            }
            self.ws();
            if !self.eat(b',') {
                self.ws();
                if !self.eat(b'}') {
                    return None;
                }
                break;
            }
        }
        match (pairs.is_empty(), items.is_empty()) {
            (false, true) => Some(Value::Map(pairs)),
            (true, _) => Some(Value::Set(items)),
            (false, false) => None,
        }
    }
}

/// 收成一行：外面一层写出几项，里面的写成 `{…}`、`[…]`；`depth` 是第几层（0 是最外面）
pub fn summary(v: &Value, depth: usize) -> Vec<Segment> {
    let mut out = Vec::new();
    push_summary(&mut out, v, depth);
    out
}

fn seg(out: &mut Vec<Segment>, text: impl Into<String>, tone: Tone) {
    let text = text.into();
    if let Some(last) = out.last_mut()
        && last.tone == tone
    {
        last.text.push_str(&text);
        return;
    }
    out.push(Segment { text, tone });
}

fn push_summary(out: &mut Vec<Segment>, v: &Value, depth: usize) {
    match v {
        Value::Atom(text, atom) => {
            let tone = match atom {
                Atom::Text => Tone::Text,
                Atom::Number => Tone::Number,
                Atom::Word => Tone::Name,
                Atom::More => Tone::Faint,
            };
            seg(out, text.clone(), tone);
        }
        Value::Tuple { name, items } => {
            seg(out, name.clone(), Tone::Name);
            seg(out, "(", Tone::Plain);
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    seg(out, ", ", Tone::Plain);
                }
                push_summary(out, item, depth);
            }
            seg(out, ")", Tone::Plain);
        }
        Value::Struct { name, fields, more } => {
            seg(out, name.clone(), Tone::Name);
            if depth > 0 {
                seg(out, " {…}", Tone::Plain);
                return;
            }
            seg(out, " { ", Tone::Plain);
            for (i, (k, value)) in fields.iter().take(4).enumerate() {
                if i > 0 {
                    seg(out, ", ", Tone::Plain);
                }
                seg(out, k.clone(), Tone::Plain);
                seg(out, ": ", Tone::Faint);
                push_summary(out, value, depth + 1);
            }
            if fields.len() > 4 || *more {
                seg(out, ", …", Tone::Faint);
            }
            seg(out, " }", Tone::Plain);
        }
        Value::List(items) | Value::Set(items) => {
            let (open, close) = if matches!(v, Value::List(_)) { ("[", "]") } else { ("{", "}") };
            if depth > 0 {
                seg(out, format!("{open}…{close}"), Tone::Plain);
            } else {
                seg(out, open, Tone::Plain);
                for (i, item) in items.iter().take(3).enumerate() {
                    if i > 0 {
                        seg(out, ", ", Tone::Plain);
                    }
                    push_summary(out, item, depth + 1);
                }
                if items.len() > 3 {
                    seg(out, ", …", Tone::Faint);
                }
                seg(out, close, Tone::Plain);
            }
            seg(out, format!(" {} 项", items.len()), Tone::Count);
        }
        Value::Map(pairs) => {
            if depth > 0 {
                seg(out, "{…}", Tone::Plain);
            } else {
                seg(out, "{", Tone::Plain);
                for (i, (k, value)) in pairs.iter().take(3).enumerate() {
                    if i > 0 {
                        seg(out, ", ", Tone::Plain);
                    }
                    push_summary(out, k, depth + 1);
                    seg(out, ": ", Tone::Faint);
                    push_summary(out, value, depth + 1);
                }
                if pairs.len() > 3 {
                    seg(out, ", …", Tone::Faint);
                }
                seg(out, "}", Tone::Plain);
            }
            seg(out, format!(" {} 项", pairs.len()), Tone::Count);
        }
    }
}

/// 几段合成字
pub fn plain(segments: &[Segment]) -> String {
    segments.iter().map(|s| s.text.as_str()).collect()
}
