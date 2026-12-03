//! 嵌套的值拆成一项一项：焦点环、描边、几层投影、曲线、无障碍的数值、网格的位置和轨道。应用发来的是一行文字
//! （核心的写法，`2 #2563eb offset 2`），检查器展开时按项列出来，改了一项再拼回一行发回去。
//!
//! 每一项的值也是文字，按种类认：数（可以有下限）、可以没有的数（没有时写一句话）、颜色、几种写法选一个、两个数、
//! 时长（`400ms`）、随便写的（网格线、轨道，应用那边再认）、开关（投影的 `inset`）。

use crate::color::{ColorFormat, Rgba};

/// 一项是哪一种
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Kind {
    /// 数，`min` 是下限
    Number {
        /// 下限
        min: Option<f32>,
    },
    /// 可以没有的数：没有时显示 `none`
    Optional {
        /// 没有时写的
        none: &'static str,
    },
    /// 颜色
    Color,
    /// 几种写法选一个
    Choice(&'static [&'static str]),
    /// 两个数（虚线的一段多长、空多长）
    Pair,
    /// 时长：`400ms`
    Duration,
    /// 随便写的（应用那边再认）
    Text,
    /// 开关：开着时写这个词（`inset`）
    Flag(&'static str),
}

/// 一项
#[derive(Clone, Debug, PartialEq)]
pub struct Field {
    /// 名字（代码里的字段名）
    pub name: &'static str,
    /// 种类
    pub kind: Kind,
    /// 值（文字）
    pub value: String,
}

impl Field {
    fn new(name: &'static str, kind: Kind, value: impl Into<String>) -> Self {
        Self { name, kind, value: value.into() }
    }
}

/// 拆开的样子
#[derive(Clone, Debug, PartialEq)]
pub enum Shape {
    /// 一个结构：`FocusRing { color, width, … }`
    Struct {
        /// 类型名
        type_name: &'static str,
        /// 各项
        fields: Vec<Field>,
    },
    /// 一串：几层投影、几条轨道，每一个是几项
    List {
        /// 每一个的类型名（`Shadow`、`Track`）
        item: &'static str,
        /// 各个
        items: Vec<Vec<Field>>,
    },
}

/// 这种值能展开
pub fn expandable(value_type: &str) -> bool {
    matches!(value_type, "FocusRing" | "Stroke" | "Shadows" | "RangeValue" | "Curve" | "Tracks" | "Place")
}

const CAPS: &[&str] = &["butt", "round", "square"];
const JOINS: &[&str] = &["miter", "round", "bevel"];
const EASINGS: &[&str] = &["linear", "ease", "ease_in", "ease_out", "ease_in_out"];
const REPEATS: &[&str] = &["once", "forever", "alternate"];

/// 一个数写成文字：最多三位小数
fn num(v: f32) -> String {
    let rounded = (v * 1000.0).round() / 1000.0;
    if rounded == 0.0 { "0".to_owned() } else { format!("{rounded}") }
}

/// 拆开：值的类型（`PropInfo::value_type`）和应用发来的那一行
pub fn parse(value_type: &str, text: &str) -> Option<Shape> {
    let t = text.trim();
    match value_type {
        "FocusRing" => {
            let (width, color, offset, radius) = if t == "none" {
                ("0".to_owned(), "#000000".to_owned(), "0".to_owned(), None)
            } else {
                let (color, before, after) = find_color(t)?;
                let mut offset = "0".to_owned();
                let mut radius = None;
                let words: Vec<&str> = after.split_whitespace().collect();
                for pair in words.chunks(2) {
                    match pair {
                        ["offset", v] => offset = (*v).to_owned(),
                        ["radius", v] => radius = Some((*v).to_owned()),
                        _ => return None,
                    }
                }
                (before.trim().to_owned(), color.to_owned(), offset, radius)
            };
            Some(Shape::Struct {
                type_name: "FocusRing",
                fields: vec![
                    Field::new("color", Kind::Color, color),
                    Field::new("width", Kind::Number { min: Some(0.0) }, width),
                    Field::new("offset", Kind::Number { min: None }, offset),
                    Field::new("radius", Kind::Optional { none: "跟着元素" }, radius.unwrap_or_default()),
                ],
            })
        }
        "Stroke" => {
            let mut words = t.split_whitespace();
            let width = words.next()?.to_owned();
            let (mut cap, mut join, mut dash, mut dash_offset) = ("butt".to_owned(), "miter".to_owned(), "0 0".to_owned(), "0".to_owned());
            while let Some(word) = words.next() {
                match word {
                    "cap" => cap = words.next()?.to_owned(),
                    "join" => join = words.next()?.to_owned(),
                    "dash" => dash = format!("{} {}", words.next()?, words.next()?),
                    "dash_offset" => dash_offset = words.next()?.to_owned(),
                    _ => return None,
                }
            }
            Some(Shape::Struct {
                type_name: "Stroke",
                fields: vec![
                    Field::new("width", Kind::Number { min: Some(0.0) }, width),
                    Field::new("cap", Kind::Choice(CAPS), cap),
                    Field::new("join", Kind::Choice(JOINS), join),
                    Field::new("dash", Kind::Pair, dash),
                    Field::new("dash_offset", Kind::Number { min: None }, dash_offset),
                ],
            })
        }
        "Shadows" => {
            let items = if t == "none" { Vec::new() } else { split_top(t).into_iter().map(shadow_layer).collect::<Option<Vec<_>>>()? };
            Some(Shape::List { item: "Shadow", items })
        }
        "RangeValue" => {
            let words: Vec<&str> = t.split_whitespace().collect();
            let (value, range, step) = match words[..] {
                [v, "in", r] => (v, r, ""),
                [v, "in", r, "step", s] => (v, r, s),
                _ => return None,
            };
            let (min, max) = range.split_once("..")?;
            Some(Shape::Struct {
                type_name: "RangeValue",
                fields: vec![
                    Field::new("value", Kind::Number { min: None }, value),
                    Field::new("min", Kind::Number { min: None }, min),
                    Field::new("max", Kind::Number { min: None }, max),
                    Field::new("step", Kind::Optional { none: "范围的十分之一" }, step),
                ],
            })
        }
        "Curve" => {
            let (name, inner) = t.split_once('(')?;
            let inner = inner.strip_suffix(')')?;
            let parts = split_top(inner);
            match (name.trim(), &parts[..]) {
                ("spring", [response, damping]) => Some(Shape::Struct {
                    type_name: "Spring",
                    fields: vec![Field::new("response", Kind::Duration, *response), Field::new("damping_ratio", Kind::Number { min: Some(0.0) }, *damping)],
                }),
                ("tween", [duration, easing, rest @ ..]) => Some(Shape::Struct {
                    type_name: "Tween",
                    fields: vec![
                        Field::new("duration", Kind::Duration, *duration),
                        // 现成的几种从列表里选，`cubic_bezier(..)` 也能写
                        Field::new("easing", if EASINGS.contains(easing) { Kind::Choice(EASINGS) } else { Kind::Text }, *easing),
                        Field::new("repeat", Kind::Choice(REPEATS), rest.first().copied().unwrap_or("once")),
                    ],
                }),
                _ => None,
            }
        }
        "Tracks" => {
            let items = if t == "none" { Vec::new() } else { split_words(t).into_iter().map(|track| vec![Field::new("track", Kind::Text, track)]).collect() };
            Some(Shape::List { item: "Track", items })
        }
        "Place" => {
            let (start, end) = match t.split_once('/') {
                Some((s, e)) => (s.trim().to_owned(), e.trim().to_owned()),
                None if t.starts_with("span") => ("auto".to_owned(), t.to_owned()),
                None => (t.to_owned(), "auto".to_owned()),
            };
            Some(Shape::Struct { type_name: "Place", fields: vec![Field::new("start", Kind::Text, start), Field::new("end", Kind::Text, end)] })
        }
        _ => None,
    }
}

/// 一层投影：`inset 0 1 2 #ffffff80`、`0 2 8 0 #00000033`
fn shadow_layer(text: &str) -> Option<Vec<Field>> {
    let (color, before, _) = find_color(text)?;
    let mut words: Vec<&str> = before.split_whitespace().collect();
    let inset = words.first() == Some(&"inset");
    if inset {
        words.remove(0);
    }
    let (x, y, blur, spread) = match words[..] {
        [x, y] => (x, y, "0", "0"),
        [x, y, blur] => (x, y, blur, "0"),
        [x, y, blur, spread] => (x, y, blur, spread),
        _ => return None,
    };
    Some(vec![
        Field::new("inset", Kind::Flag("inset"), if inset { "inset" } else { "" }),
        Field::new("x", Kind::Number { min: None }, x),
        Field::new("y", Kind::Number { min: None }, y),
        Field::new("blur", Kind::Number { min: Some(0.0) }, blur),
        Field::new("spread", Kind::Number { min: None }, spread),
        Field::new("color", Kind::Color, color),
    ])
}

/// 加一个时的样子：一层淡淡的投影、一条 `1fr`
pub fn new_item(value_type: &str) -> Option<Vec<Field>> {
    match value_type {
        "Shadows" => shadow_layer("0 4 12 0 #0000001a"),
        "Tracks" => Some(vec![Field::new("track", Kind::Text, "1fr")]),
        _ => None,
    }
}

/// 拼回一行（应用认得的写法）
pub fn compose(value_type: &str, shape: &Shape) -> String {
    let get = |fields: &[Field], name: &str| fields.iter().find(|f| f.name == name).map(|f| f.value.trim().to_owned()).unwrap_or_default();
    match (value_type, shape) {
        ("FocusRing", Shape::Struct { fields, .. }) => {
            let mut out = format!("{} {}", get(fields, "width"), get(fields, "color"));
            let offset = get(fields, "offset");
            if offset.parse::<f32>().is_ok_and(|o| o != 0.0) {
                out.push_str(&format!(" offset {offset}"));
            }
            let radius = get(fields, "radius");
            if !radius.is_empty() {
                out.push_str(&format!(" radius {radius}"));
            }
            out
        }
        ("Stroke", Shape::Struct { fields, .. }) => {
            let mut out = get(fields, "width");
            let cap = get(fields, "cap");
            if cap != "butt" {
                out.push_str(&format!(" cap {cap}"));
            }
            let join = get(fields, "join");
            if join != "miter" {
                out.push_str(&format!(" join {join}"));
            }
            let dash: Vec<f32> = get(fields, "dash").split([' ', ',']).filter_map(|w| w.trim().parse().ok()).collect();
            if let [a, b] = dash[..]
                && a > 0.0
                && b > 0.0
            {
                out.push_str(&format!(" dash {} {}", num(a), num(b)));
            }
            let offset = get(fields, "dash_offset");
            if offset.parse::<f32>().is_ok_and(|o| o != 0.0) {
                out.push_str(&format!(" dash_offset {offset}"));
            }
            out
        }
        ("Shadows", Shape::List { items, .. }) => {
            if items.is_empty() {
                return "none".to_owned();
            }
            items
                .iter()
                .map(|f| {
                    let inset = if get(f, "inset").is_empty() { "" } else { "inset " };
                    // 扩展是 0 时不写（和应用那边写的一样）
                    let spread = get(f, "spread");
                    let spread = if spread.parse::<f32>().is_ok_and(|s| s == 0.0) { String::new() } else { format!(" {spread}") };
                    format!("{inset}{} {} {}{spread} {}", get(f, "x"), get(f, "y"), get(f, "blur"), get(f, "color"))
                })
                .collect::<Vec<_>>()
                .join(", ")
        }
        ("RangeValue", Shape::Struct { fields, .. }) => {
            let mut out = format!("{} in {}..{}", get(fields, "value"), get(fields, "min"), get(fields, "max"));
            let step = get(fields, "step");
            if !step.is_empty() {
                out.push_str(&format!(" step {step}"));
            }
            out
        }
        ("Curve", Shape::Struct { type_name: "Spring", fields }) => format!("spring({}, {})", get(fields, "response"), get(fields, "damping_ratio")),
        ("Curve", Shape::Struct { fields, .. }) => {
            let repeat = get(fields, "repeat");
            let repeat = if repeat == "once" || repeat.is_empty() { String::new() } else { format!(", {repeat}") };
            format!("tween({}, {}{repeat})", get(fields, "duration"), get(fields, "easing"))
        }
        ("Tracks", Shape::List { items, .. }) => {
            if items.is_empty() {
                return "none".to_owned();
            }
            items.iter().map(|f| get(f, "track")).collect::<Vec<_>>().join(" ")
        }
        ("Place", Shape::Struct { fields, .. }) => {
            let (start, end) = (get(fields, "start"), get(fields, "end"));
            match (start.as_str(), end.as_str()) {
                ("auto", "auto") => "auto".to_owned(),
                (s, "auto") => s.to_owned(),
                ("auto", e) if e.starts_with("span") => e.to_owned(),
                (s, e) => format!("{s} / {e}"),
            }
        }
        _ => String::new(),
    }
}

/// 一项打的字对不对（不对时说怎么写）
pub fn check(kind: Kind, text: &str) -> Result<(), &'static str> {
    let t = text.trim();
    let number = |t: &str| t.parse::<f32>().ok().filter(|v| v.is_finite());
    match kind {
        Kind::Number { min } => match number(t) {
            Some(v) if min.is_none_or(|m| v >= m) => Ok(()),
            Some(_) => Err("不能小于 0"),
            None => Err("写一个数"),
        },
        Kind::Optional { .. } if t.is_empty() => Ok(()),
        Kind::Optional { .. } => number(t).map(|_| ()).ok_or("写一个数，空着是没有"),
        Kind::Color => Rgba::parse(t).map(|_| ()).ok_or("颜色写 #2563eb、rgb(…)、rgba(…)"),
        Kind::Choice(list) => if list.contains(&t) { Ok(()) } else { Err("从列表里选") },
        Kind::Pair => {
            let v: Vec<f32> = t.split([' ', ',']).filter(|w| !w.trim().is_empty()).filter_map(|w| number(w.trim())).collect();
            if v.len() == 2 && v.iter().all(|n| *n >= 0.0) && t.split([' ', ',']).filter(|w| !w.trim().is_empty()).count() == 2 { Ok(()) } else { Err("两个数：一段多长、空多长") }
        }
        Kind::Duration => t.strip_suffix("ms").and_then(|v| number(v.trim())).filter(|v| *v >= 0.0).map(|_| ()).ok_or("时长写 400ms"),
        Kind::Text => if t.is_empty() { Err("不能空着") } else { Ok(()) },
        Kind::Flag(_) => Ok(()),
    }
}

/// 一项打的字规整一下再拼（时长没写单位时补上 `ms`、两个数用空格隔开、颜色写成十六进制）
pub fn normalize(kind: Kind, text: &str) -> String {
    let t = text.trim();
    match kind {
        Kind::Duration if !t.ends_with("ms") => format!("{t}ms"),
        Kind::Color => Rgba::parse(t).map_or_else(|| t.to_owned(), |c| c.write(ColorFormat::Hex)),
        Kind::Pair => t.split([' ', ',']).filter(|w| !w.trim().is_empty()).collect::<Vec<_>>().join(" "),
        _ => t.to_owned(),
    }
}

/// 一项在哪：结构里的一项是 `item` 为 `None`，一串里第几个的一项
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Path {
    /// 一串里的第几个
    pub item: Option<usize>,
    /// 项的名字
    pub field: &'static str,
}

impl Path {
    /// 认这一项的字（颜色写法、正在改的按它记）：`color`、`1 blur`
    pub fn key(self) -> String {
        match self.item {
            Some(i) => format!("{i} {}", self.field),
            None => self.field.to_owned(),
        }
    }
}

impl Shape {
    /// 一项
    pub fn field(&self, at: Path) -> Option<&Field> {
        match (self, at.item) {
            (Shape::Struct { fields, .. }, None) => fields.iter().find(|f| f.name == at.field),
            (Shape::List { items, .. }, Some(i)) => items.get(i)?.iter().find(|f| f.name == at.field),
            _ => None,
        }
    }

    fn field_mut(&mut self, at: Path) -> Option<&mut Field> {
        match (self, at.item) {
            (Shape::Struct { fields, .. }, None) => fields.iter_mut().find(|f| f.name == at.field),
            (Shape::List { items, .. }, Some(i)) => items.get_mut(i)?.iter_mut().find(|f| f.name == at.field),
            _ => None,
        }
    }
}

/// 换掉一项（`text` 规整过再拼）：整个值的新写法；拆不开、没有这一项时是 `None`
pub fn set(value_type: &str, value: &str, at: Path, text: &str) -> Option<String> {
    let mut shape = parse(value_type, value)?;
    let field = shape.field_mut(at)?;
    field.value = normalize(field.kind, text);
    Some(compose(value_type, &shape))
}

/// 一串里加一个（在最后）或者删掉第几个
pub fn add_or_remove(value_type: &str, value: &str, remove: Option<usize>) -> Option<String> {
    let mut shape = parse(value_type, value)?;
    let Shape::List { items, .. } = &mut shape else { return None };
    match remove {
        Some(i) if i < items.len() => {
            items.remove(i);
        }
        Some(_) => return None,
        None => items.push(new_item(value_type)?),
    }
    Some(compose(value_type, &shape))
}

/// 上下键：数加减一步（`big` 时十步），不小于下限
pub fn step(kind: Kind, text: &str, up: bool, big: bool) -> Option<String> {
    let (number, unit) = match kind {
        Kind::Number { .. } | Kind::Optional { .. } => (text.trim(), ""),
        Kind::Duration => (text.trim().trim_end_matches("ms").trim(), "ms"),
        _ => return None,
    };
    let v: f32 = number.parse().ok()?;
    let fraction = number.split_once('.').map_or(0, |(_, f)| f.len().min(3));
    let base = if unit == "ms" { 10.0 } else if fraction > 0 { 0.1 } else { 1.0 };
    let size = if big { base * 10.0 } else { base };
    let mut next = if up { v + size } else { v - size };
    if let Kind::Number { min: Some(m) } = kind {
        next = next.max(m);
    }
    Some(format!("{}{unit}", num(next)))
}

/// 一段文字里的颜色（`#…` 一个词，或者 `rgb(…)`、`rgba(…)` 连同括号）和它前面、后面的部分
fn find_color(text: &str) -> Option<(&str, &str, &str)> {
    if let Some(start) = text.to_ascii_lowercase().find("rgb") {
        let end = start + text[start..].find(')')? + 1;
        return Some((&text[start..end], &text[..start], &text[end..]));
    }
    let start = text.find('#')?;
    let end = text[start..].find(char::is_whitespace).map_or(text.len(), |e| start + e);
    Some((&text[start..end], &text[..start], &text[end..]))
}

/// 按最外层的逗号分开（括号里的不算）
fn split_top(text: &str) -> Vec<&str> {
    split_at(text, |c| c == ',')
}

/// 按最外层的空白分开（括号里的不算）
fn split_words(text: &str) -> Vec<&str> {
    split_at(text, char::is_whitespace)
}

fn split_at(text: &str, at: impl Fn(char) -> bool) -> Vec<&str> {
    let mut parts = Vec::new();
    let (mut depth, mut start) = (0i32, 0);
    for (i, c) in text.char_indices() {
        match c {
            '(' => depth += 1,
            ')' => depth -= 1,
            c if at(c) && depth == 0 => {
                parts.push(text[start..i].trim());
                start = i + c.len_utf8();
            }
            _ => {}
        }
    }
    parts.push(text[start..].trim());
    parts.retain(|p| !p.is_empty());
    parts
}
