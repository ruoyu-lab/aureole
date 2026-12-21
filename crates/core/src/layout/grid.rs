//! 网格模板保留原始长度、重复组和行线名，布局时才按当前容器尺寸展开。
use super::{IntoProp, Length, Prop};
use std::collections::BTreeMap;
use std::ops::{Range, RangeFrom, RangeFull};
use std::sync::Arc;

pub(crate) const TRACK_LIMIT: usize = 2048;

/// 网格的自动放置方向。密集模式允许后续项目回填空位，不改变文档顺序。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum GridFlow {
    /// 按行。
    #[default]
    Row,
    /// 按行并回填。
    RowDense,
    /// 按列。
    Column,
    /// 按列并回填。
    ColumnDense,
}

/// 一条网格轨道的上下限。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Track {
    pub(crate) min: Length,
    pub(crate) max: Length,
}

impl From<Length> for Track {
    fn from(max: Length) -> Self {
        Self { min: if matches!(max, Length::Fr(_)) { Length::Auto } else { max }, max }
    }
}

impl Track {
    /// 不小于 min、不大于 max。严格等分可用 `Track::min_max(0, fr(1))`。
    pub fn min_max(min: impl Into<Length>, max: impl Into<Length>) -> Self {
        Self { min: min.into(), max: max.into() }
    }

    fn write(self, out: &mut String) {
        use crate::property::registry::length_text;
        if self.min == Track::from(self.max).min {
            out.push_str(&length_text(self.max));
        } else {
            out.push_str(&format!("min_max({}, {})", length_text(self.min), length_text(self.max)));
        }
    }

    fn read(text: &str) -> Result<Self, String> {
        use crate::property::registry::parse_length;
        use crate::property::text::{call, split_top};
        if let Some(("min_max", inner)) = call(text) {
            let args = split_top(inner);
            let [min, max] = args.as_slice() else { return Err("min_max 需要下限和上限".into()) };
            return Ok(Self::min_max(parse_length(min)?, parse_length(max)?));
        }
        parse_length(text).map(Into::into)
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Repeat {
    Count(u16),
    AutoFill,
    AutoFit,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Part {
    Subgrid,
    Line(Arc<str>),
    Single(Track),
    Repeat(Repeat, Vec<Track>),
}

/// 行或列的模板。可组合尺寸、命名线、固定重复组及一个自动重复组。
///
/// ```
/// # use aureole::prelude::*;
/// grid().columns((Tracks::line("start"), px(180), Tracks::repeat(2, [fr(1), fr(2)]), Tracks::line("end")));
/// grid().columns(Tracks::auto_fit(Track::min_max(200, fr(1))));
/// ```
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Tracks(pub(crate) Vec<Part>);

impl Tracks {
    /// 使用当前项目跨越的父网格轨道、命名线和实际间距。可单独用于列或行。
    pub fn subgrid() -> Self { Self(vec![Part::Subgrid]) }

    pub(crate) fn inherited(&self) -> bool { matches!(self.0.as_slice(), [Part::Subgrid]) }

    /// 在相邻轨道之间声明一条命名线。
    pub fn line(name: impl Into<Arc<str>>) -> Self {
        let name = name.into();
        assert!(valid_name(&name), "无效网格线名 {name}");
        Self(vec![Part::Line(name)])
    }

    /// 重复整组轨道 count 次。重复组内只放尺寸，不嵌套其他重复组。
    pub fn repeat(count: u16, tracks: impl Into<Self>) -> Self {
        Self::group(Repeat::Count(count), tracks.into()).expect("重复组需要有效次数和轨道")
    }

    /// 按可用空间放下尽可能多的完整组，保留空轨道。
    pub fn auto_fill(tracks: impl Into<Self>) -> Self {
        Self::group(Repeat::AutoFill, tracks.into()).expect("自动重复组需要轨道尺寸")
    }

    /// 按可用空间重复整组，折叠组内未占用的轨道及相应间距。
    pub fn auto_fit(tracks: impl Into<Self>) -> Self {
        Self::group(Repeat::AutoFit, tracks.into()).expect("自动重复组需要轨道尺寸")
    }

    fn group(repeat: Repeat, items: Self) -> Result<Self, String> {
        let count = if let Repeat::Count(n) = repeat { n as usize } else { 1 };
        if count == 0 || items.0.is_empty() || items.0.len() > TRACK_LIMIT / count {
            return Err(format!("重复组展开后需要 1～{TRACK_LIMIT} 条轨道"));
        }
        let mut pattern = Vec::with_capacity(items.0.len());
        for item in items.0 {
            let Part::Single(track) = item else { return Err("重复组中只能使用轨道尺寸".into()) };
            pattern.push(track);
        }
        Ok(Self(vec![Part::Repeat(repeat, pattern)]))
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub(crate) fn write_text(&self, out: &mut String) {
        if self.0.is_empty() {
            out.push_str("none");
        }
        for (i, part) in self.0.iter().enumerate() {
            if i > 0 {
                out.push(' ');
            }
            match part {
                Part::Subgrid => out.push_str("subgrid"),
                Part::Single(track) => track.write(out),
                Part::Line(name) => out.push_str(&format!("[{name}]")),
                Part::Repeat(kind, pattern) => {
                    match kind {
                        Repeat::Count(n) => out.push_str(&format!("repeat({n}, ")),
                        Repeat::AutoFill => out.push_str("auto_fill("),
                        Repeat::AutoFit => out.push_str("auto_fit("),
                    }
                    for (i, track) in pattern.iter().enumerate() {
                        if i > 0 {
                            out.push(' ');
                        }
                        track.write(out);
                    }
                    out.push(')');
                }
            }
        }
    }

    pub(crate) fn read_text(text: &str) -> Result<Self, String> {
        if text.trim() == "subgrid" { return Ok(Self::subgrid()); }
        Self::parse_list(text.trim(), true)
    }

    fn parse_list(text: &str, groups: bool) -> Result<Self, String> {
        use crate::property::text::{call, split_top};
        if text == "none" && groups {
            return Ok(Self::default());
        }
        let mut parts = Vec::new();
        let (mut depth, mut start) = (0usize, 0);
        let mut automatic = false;
        let mut total = 0;
        for (i, c) in text.char_indices().chain(std::iter::once((text.len(), ' '))) {
            match c {
                '(' => depth += 1,
                ')' => depth = depth.checked_sub(1).ok_or("网格模板多余的右括号")?,
                c if c.is_whitespace() && depth == 0 => {
                    let item = &text[start..i];
                    start = i + c.len_utf8();
                    if item.is_empty() {
                        continue;
                    }
                    if let Some(name) = item.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
                        if !groups || !valid_name(name) {
                            return Err(format!("无效网格线 `{item}`"));
                        }
                        parts.push(Part::Line(name.into()));
                    } else if let Some((kind @ ("repeat" | "auto_fill" | "auto_fit"), body)) = call(item) {
                        if !groups {
                            return Err("网格重复组不能嵌套".into());
                        }
                        let args = split_top(body);
                        let (repeat, list) = match (kind, args.as_slice()) {
                            ("repeat", [n, pattern]) => (Repeat::Count(n.parse().map_err(|_| "repeat 次数需要正整数")?), *pattern),
                            ("auto_fill" | "auto_fit", [pattern]) if !automatic => {
                                automatic = true;
                                (if kind == "auto_fill" { Repeat::AutoFill } else { Repeat::AutoFit }, *pattern)
                            }
                            _ => return Err(format!("无效的重复组 `{item}`，每轴最多一个自动重复组")),
                        };
                        let group = Self::parse_list(list.trim(), false)?;
                        total += group.0.len() * if let Repeat::Count(n) = repeat { n as usize } else { 1 };
                        parts.extend(Self::group(repeat, group)?.0);
                    } else {
                        parts.push(Part::Single(Track::read(item)?));
                        total += 1;
                    }
                    if total > TRACK_LIMIT {
                        return Err("网格轨道过多".into());
                    }
                }
                _ => {}
            }
        }
        if depth != 0 || total == 0 {
            return Err("网格模板缺少轨道或括号未闭合".into());
        }
        Ok(Self(parts))
    }
}

impl From<Length> for Tracks {
    fn from(length: Length) -> Self {
        Track::from(length).into()
    }
}
impl From<Track> for Tracks {
    fn from(track: Track) -> Self {
        Self(vec![Part::Single(track)])
    }
}

// 列表中每个尺寸直接写入最终缓冲区，避免每条轨道各分配一个 Vec。
trait Append {
    fn append(self, parts: &mut Vec<Part>);
}

impl Append for Length {
    fn append(self, parts: &mut Vec<Part>) {
        parts.push(Part::Single(self.into()));
    }
}
impl Append for Track {
    fn append(self, parts: &mut Vec<Part>) {
        parts.push(Part::Single(self));
    }
}
impl Append for Tracks {
    fn append(self, parts: &mut Vec<Part>) {
        parts.extend(self.0);
    }
}

macro_rules! track_list {
    ($ty:ty, $($param:tt)*) => {
        impl<$($param)*> From<$ty> for Tracks {
            fn from(list: $ty) -> Self {
                let mut parts = Vec::with_capacity(list.len());
                for item in list { item.append(&mut parts); }
                Self(parts)
            }
        }
        impl<$($param)*> IntoProp<Tracks> for $ty {
            fn into_prop(self) -> Prop<Tracks> { Prop::Static(self.into()) }
        }
    }
}
track_list!([T; N], T: Append, const N: usize);
track_list!(Vec<T>, T: Append);

macro_rules! track_tuple {
    ($($name:ident),+) => {
        impl<$($name: Append),+> From<($($name,)+)> for Tracks {
            #[allow(non_snake_case)]
            fn from(($($name,)+): ($($name,)+)) -> Self {
                let mut tracks = Vec::with_capacity(4);
                $($name.append(&mut tracks);)+
                Self(tracks)
            }
        }
        impl<$($name: Append),+> IntoProp<Tracks> for ($($name,)+) {
            fn into_prop(self) -> Prop<Tracks> { Prop::Static(self.into()) }
        }
    };
}
track_tuple!(A, B);
track_tuple!(A, B, C);
track_tuple!(A, B, C, D);
track_tuple!(A, B, C, D, E);
track_tuple!(A, B, C, D, E, F);

/// 网格项目在一条轴上的位置。数字线号从 1 开始，负数从末尾倒数。
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Place {
    pub(crate) start: Edge,
    pub(crate) end: Edge,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) enum Edge {
    #[default]
    Auto,
    Line(i16),
    Span(u16),
    Named(Arc<str>),
}

fn valid_name(name: &str) -> bool {
    !matches!(name, "auto" | "span" | "none")
        && name.starts_with(|c: char| c == '_' || c.is_alphabetic())
        && name.chars().all(|c| c == '_' || c == '-' || c.is_alphanumeric())
}

impl Place {
    /// 自动放置，跨 n 条轨道。
    pub fn span(n: u16) -> Self {
        Self { start: Edge::Auto, end: Edge::Span(n.max(1)) }
    }

    /// 从指定线开始跨若干格，负编号从显式网格末端倒数。
    pub fn span_from(start: i32, count: u16) -> Self {
        Self { start: line(start), end: Edge::Span(count.max(1)) }
    }

    /// 向前跨若干格，停在指定线上。
    pub fn span_to(end: i32, count: u16) -> Self {
        Self { start: Edge::Span(count.max(1)), end: line(end) }
    }

    /// 命名区域在当前轴所占的范围，或从一条命名线开始占一格。
    pub fn named(name: impl Into<Arc<str>>) -> Self {
        Self { start: Edge::Named(name.into()), end: Edge::Auto }
    }

    pub(crate) fn write_text(&self, out: &mut String) {
        match (&self.start, &self.end) {
            (Edge::Auto, Edge::Auto) => out.push_str("auto"),
            (start, Edge::Auto) => start.write(out),
            (Edge::Auto, end @ Edge::Span(_)) => end.write(out),
            (start, end) => {
                start.write(out);
                out.push_str(" / ");
                end.write(out);
            }
        }
    }

    pub(crate) fn read_text(text: &str) -> Result<Self, String> {
        let (start, end) = match text.split_once('/') {
            Some((a, b)) => (Edge::read(a)?, Edge::read(b)?),
            None => match Edge::read(text)? {
                span @ Edge::Span(_) => (Edge::Auto, span),
                start => (start, Edge::Auto),
            },
        };
        if matches!((&start, &end), (Edge::Span(_), Edge::Span(_))) {
            return Err("网格位置的两端不能同时为 span".into());
        }
        Ok(Self { start, end })
    }
}

impl Edge {
    fn read(text: &str) -> Result<Self, String> {
        let t = text.trim();
        if t == "auto" {
            return Ok(Self::Auto);
        }
        if valid_name(t) {
            return Ok(Self::Named(t.into()));
        }
        if let Some(n) = t.strip_prefix("span ") {
            return n.trim().parse::<u16>().ok().filter(|n| *n > 0).map(Self::Span).ok_or("span 需要正整数".into());
        }
        t.parse::<i16>().ok().filter(|n| *n != 0).map(Self::Line).ok_or_else(|| format!("无效网格线 `{t}`"))
    }

    fn write(&self, out: &mut String) {
        match self {
            Self::Auto => out.push_str("auto"),
            Self::Line(n) => out.push_str(&n.to_string()),
            Self::Named(name) => out.push_str(name),
            Self::Span(n) => out.push_str(&format!("span {n}")),
        }
    }
}

fn line(n: i32) -> Edge {
    if n == 0 { Edge::Auto } else { Edge::Line(n.clamp(i16::MIN as i32, i16::MAX as i32) as i16) }
}

impl From<Range<i32>> for Place {
    fn from(range: Range<i32>) -> Self {
        Self { start: line(range.start), end: line(range.end) }
    }
}
impl From<RangeFrom<i32>> for Place {
    fn from(range: RangeFrom<i32>) -> Self {
        Self { start: line(range.start), end: Edge::Line(-1) }
    }
}
impl From<RangeFull> for Place {
    fn from(_: RangeFull) -> Self {
        Self { start: line(1), end: line(-1) }
    }
}
impl From<Range<&str>> for Place {
    fn from(range: Range<&str>) -> Self {
        Self { start: Edge::Named(range.start.into()), end: Edge::Named(range.end.into()) }
    }
}

/// 网格的命名区域。每行的单元格用空白分隔，空位用点表示。
#[derive(Clone, Debug, Default, PartialEq)]
pub struct GridAreas {
    pub(crate) size: [usize; 2],
    bounds: BTreeMap<String, [usize; 4]>,
}

impl GridAreas {
    /// 检查等宽行和矩形区域，再建立按名字查找的边界表。
    pub fn new(rows: impl IntoIterator<Item = impl AsRef<str>>) -> Result<Self, String> {
        let mut result = Self::default();
        let mut counts = BTreeMap::new();
        for (y, row) in rows.into_iter().enumerate() {
            let mut width = 0;
            for (x, name) in row.as_ref().split_whitespace().enumerate() {
                if x >= TRACK_LIMIT || y >= TRACK_LIMIT {
                    return Err("网格区域超出轨道上限".into());
                }
                width += 1;
                if name == "." {
                    continue;
                }
                if !valid_name(name) {
                    return Err(format!("无效网格区域名 `{name}`"));
                }
                let b = result.bounds.entry(name.into()).or_insert([x, y, x, y]);
                b[0] = b[0].min(x);
                b[2] = b[2].max(x + 1);
                b[3] = y + 1;
                *counts.entry(name.to_owned()).or_insert(0) += 1;
            }
            if width == 0 || (y != 0 && width != result.size[0]) {
                return Err("网格区域每行必须等宽且非空".into());
            }
            result.size = [width, y + 1];
        }
        if result.size[1] == 0 {
            return Err("网格区域至少需要一行".into());
        }
        for (name, [x, y, right, bottom]) in &result.bounds {
            if (right - x) * (bottom - y) != counts[name] {
                return Err(format!("网格区域 `{name}` 必须是完整矩形"));
            }
        }
        Ok(result)
    }

    pub(crate) fn range(&self, name: &str, axis: usize) -> Option<(usize, usize)> {
        let b = self.bounds.get(name)?;
        Some((b[axis], b[axis + 2] - b[axis]))
    }

    pub(crate) fn read_text(text: &str) -> Result<Self, String> {
        let mut rest = text.trim();
        if rest == "none" {
            return Ok(Self::default());
        }
        let mut rows = Vec::new();
        while !rest.is_empty() {
            let Some(quote @ ('"' | '\'')) = rest.chars().next() else { return Err("每行网格区域须用引号包围".into()) };
            let (row, tail) = rest[1..].split_once(quote).ok_or("网格区域的引号未闭合")?;
            rows.push(row);
            rest = tail.trim_start();
        }
        Self::new(rows)
    }

    pub(crate) fn write_text(&self, out: &mut String) {
        if self.size == [0, 0] {
            out.push_str("none");
        }
        let mut row = vec!["."; self.size[0]];
        for y in 0..self.size[1] {
            if y != 0 {
                out.push(' ');
            }
            row.fill(".");
            for (name, &[left, top, right, bottom]) in &self.bounds {
                if (top..bottom).contains(&y) {
                    row[left..right].fill(name);
                }
            }
            out.push('"');
            for (x, cell) in row.iter().enumerate() {
                if x != 0 {
                    out.push(' ');
                }
                out.push_str(cell);
            }
            out.push('"');
        }
    }
}

macro_rules! props {
    ($to:ty: $($from:ty),+) => {$(
        impl IntoProp<$to> for $from {
            fn into_prop(self) -> Prop<$to> { Prop::Static(self.into()) }
        }
    )+};
}
props!(Place: Place, Range<i32>, RangeFrom<i32>, RangeFull, Range<&str>);
props!(Tracks: Tracks, Track);
props!(GridFlow: GridFlow);
props!(GridAreas: GridAreas);
