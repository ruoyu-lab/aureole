//! 每条轨道只保留最小长度、可分配权重与两条边。行列使用相同的分配与对齐规则。
use super::*;
use crate::calc::{CalcEnv, resolve_handle};
use crate::layout::grid::{Part, Repeat};
use crate::layout::{Length, Track as Spec, Tracks as Template};

#[derive(Clone, Copy, Default)]
pub(super) struct Track {
    pub size: f32,
    pub start: f32,
    pub end: f32,
    pub auto: bool,
    pub intrinsic_min: bool,
    pub max_content: bool,
    pub limit: f32,
    pub fraction: f32,
    fit: bool,
    collapsed: bool,
}

pub(super) type Tracks = InlineVec<Track, 8>;

fn spec(track: Spec, space: Option<f32>, env: CalcEnv) -> Option<Track> {
    use Length::*;
    let resolve = |value: Length| match value {
        Pct(p) => space.map_or(Auto, |size| Px((p / 100.) * size)),
        _ => value.calc_handle().map_or(value, |h| Px(resolve_handle(h, CalcEnv { basis: space.unwrap_or_default(), ..env }))),
    };
    let mut t = Track::default();
    let (min, max) = (resolve(track.min), resolve(track.max));
    match min {
        Px(n) => t.size = n.max(0.),
        Auto | MinContent | MaxContent => {
            t.intrinsic_min = true;
            t.max_content = min == MaxContent;
        }
        _ => return None,
    }
    match max {
        Px(n) if n.is_finite() => {
            if n > t.size { t.limit = n; }
        }
        Fr(weight) if weight > 0. && weight.is_finite() => {
            t.intrinsic_min |= space.is_none();
            t.fraction = weight;
        }
        Auto => t.auto = true,
        MinContent | MaxContent => {
            t.intrinsic_min = true;
            t.max_content = max == MaxContent;
        }
        _ => return None,
    }
    t.size.is_finite().then_some(t)
}

pub(super) fn template(list: &Template, space: Option<f32>, gap: f32, env: CalcEnv) -> Option<(Tracks, bool)> {
    let mut out = Tracks::new();
    let fit = fill(&mut out, list, space, gap, env)?;
    Some((out, fit))
}

pub(super) fn fill(out: &mut Tracks, list: &Template, space: Option<f32>, gap: f32, env: CalcEnv) -> Option<bool> {
    out.clear();
    let mut repeat = None;
    for part in &list.0 {
        match part {
            Part::Line(_) | Part::Subgrid => {}
            Part::Single(track) => out.push(spec(*track, space, env)?),
            Part::Repeat(kind, pattern) => {
                let start = out.len();
                let fit = *kind == Repeat::AutoFit;
                for &track in pattern {
                    out.push(Track { fit, ..spec(track, space, env)? });
                }
                if let Repeat::Count(n) = kind {
                    if *n as usize > (MAX_COLUMNS - start) / pattern.len() { return None }
                    for i in pattern.len()..pattern.len() * *n as usize {
                        out.push(out[start + i % pattern.len()]);
                    }
                } else if repeat.replace((start, pattern.len(), fit)).is_some() {
                    return None;
                }
            }
        }
        if out.len() > MAX_COLUMNS { return None }
    }
    let Some((start, len, fit)) = repeat else { return Some(false) };
    // 先给整份模板（含首轮重复组）预留尺寸。后续每轮连同组前的间距一起计算。
    if let Some(available) = space {
        let reserve = |t: &Track| t.limit.max(t.size);
        let occupied = out.iter().map(reserve).sum::<f32>() + gap * out.len().saturating_sub(1) as f32;
        let stride = out[start..start + len].iter().map(|t| reserve(t).max(1.) + gap).sum::<f32>();
        let count = (((available - occupied) / stride).floor() as usize).min((MAX_COLUMNS - out.len()) / len);
        let old = out.len();
        out.resize(old + count * len, Track::default());
        out.copy_within(start + len..old, start + (count + 1) * len);
        for i in 0..count * len {
            out[start + len + i] = out[start + i % len];
        }
    }
    Some(fit)
}

pub(super) fn extend(out: &mut Tracks, implicit: &Template, len: usize, space: Option<f32>, env: CalcEnv) -> Option<()> {
    if out.len() >= len { return Some(()) }
    if len > MAX_COLUMNS { return None }
    if implicit.is_empty() {
        out.resize(len, Track { auto: true, intrinsic_min: true, ..Default::default() });
    } else if let [Part::Single(track)] = implicit.0.as_slice() {
        out.resize(len, spec(*track, space, env)?);
    } else {
        let (pattern, _) = template(implicit, space, 0., env)?;
        if pattern.is_empty() { return None }
        let start = out.len();
        for i in start..len {
            out.push(pattern[(i - start) % pattern.len()]);
        }
    }
    Some(())
}

pub(super) fn collapse(tracks: &mut [Track], cells: &[placement::Cell], rows: bool) {
    // 保留原始线号。只折叠自动重复组，不能把后面的固定轨道挪成组内的尺寸。
    for cell in cells {
        let (start, len) = if rows { (cell.y, cell.height) } else { (cell.x, cell.width) };
        for track in &mut tracks[start..start + len] { track.fit = false; }
    }
    for t in tracks.iter_mut().filter(|t| t.fit) {
        *t = Track { collapsed: true, ..Track::default() };
    }
}

pub(super) fn total(tracks: &[Track], gap: f32) -> f32 {
    let mut used = 0.;
    let mut first = true;
    for t in tracks.iter().filter(|t| !t.collapsed) {
        if !first { used += gap; }
        used += t.size;
        first = false;
    }
    used
}

// 父级查询固有尺寸时还没有可分配的剩余空间。每条弹性轨道先保留内容贡献，
// 再以满足所有下限的单位长度还原比例，避免把同一行的项目重复累加。
pub(super) fn intrinsic_fractions(tracks: &mut [Track]) {
    let unit = tracks
        .iter()
        .filter(|t| t.fraction > 0.)
        .map(|t| t.size / t.fraction.max(1.))
        .fold(0.0_f32, f32::max);
    for t in tracks.iter_mut().filter(|t| t.fraction > 0.) {
        t.size = t.size.max(unit * t.fraction);
        t.fraction = 0.;
    }
}

pub(super) fn resolve(
    tracks: &mut [Track],
    origin: f32,
    space: Option<f32>,
    gap: f32,
    align: crate::layout_types::JustifyContent,
) -> Option<f32> {
    // 超过按比例分配值的下限先固定，余下轨道按剩余空间重新分配。
    let space = space.unwrap_or_else(|| {
        intrinsic_fractions(tracks);
        total(tracks, gap)
    });
    loop {
        let (mut fixed, mut weights) = (0., 0.);
        for (i, t) in tracks.iter().filter(|t| !t.collapsed).enumerate() {
            if i > 0 {
                fixed += gap;
            }
            if t.fraction == 0. {
                fixed += t.size;
            } else {
                weights += t.fraction;
            }
        }
        if weights == 0. {
            break;
        }
        let unit = (space - fixed) / f32::max(weights, 1.);
        let mut clamped = false;
        for t in &mut *tracks {
            if t.fraction > 0. && t.size > unit * t.fraction {
                t.fraction = 0.;
                clamped = true;
            }
        }
        if !clamped {
            for t in &mut *tracks {
                if t.fraction > 0. {
                    t.size = unit * t.fraction;
                }
            }
            break;
        }
    }
    let n = tracks.iter().filter(|t| t.auto).count();
    if n > 0
        && matches!(
            align,
            crate::layout_types::JustifyContent::STRETCH
                | crate::layout_types::JustifyContent::NORMAL
        )
    {
        let extra = (space - total(tracks, gap)).max(0.) / n as f32;
        for t in &mut *tracks {
            if t.auto {
                t.size += extra;
            }
        }
    }
    let used = total(tracks, gap);
    if !used.is_finite() {
        return None;
    }
    let count = tracks.iter().filter(|t| !t.collapsed).count();
    let (first, between) = super::super::linear::spacing(align, count, space - used, 0.)?;
    let mut edge = origin + first;
    let mut has_track = false;
    for t in tracks.iter_mut() {
        if !t.collapsed && has_track { edge += gap + between; }
        t.start = edge;
        t.end = edge + t.size;
        edge = t.end;
        has_track |= !t.collapsed;
    }
    Some(used)
}

// 同一跨度的项目共享本轮轨道尺寸。每条轨道只应用本组最大的增量，
// 避免重叠的跨行项重复撑高同一行。先处理短跨度，再处理长跨度。
#[derive(Default)]
pub(super) struct Contributions(InlineVec<(usize, usize, f32), 2>);

impl Contributions {
    pub fn add(&mut self, start: usize, len: usize, required: f32) {
        self.0.push((len, start, required));
    }

    pub fn apply(&mut self, tracks: &mut [Track], gap: f32) {
        if self.0.is_empty() {
            return;
        }
        self.0.sort_unstable_by_key(|&(len, _, _)| len);
        let mut growth = InlineVec::<f32, 8>::new();
        growth.resize(tracks.len(), 0.);
        for group in self.0.chunk_by(|a, b| a.0 == b.0) {
            for &(len, start, required) in group {
                let range = start..start + len;
                let part = &tracks[range.clone()];
                // 固定轨道和间距已经占据空间，只有自动轨道接收缺口。
                let count = part.iter().filter(|t| t.auto).count();
                if count == 0 {
                    continue;
                }
                let extra = (required - total(part, gap)).max(0.) / count as f32;
                for (track, g) in part.iter().zip(&mut growth[range]) {
                    if track.auto {
                        *g = g.max(extra);
                    }
                }
            }
            for (t, g) in tracks.iter_mut().zip(&mut growth) {
                t.size += *g;
                *g = 0.;
            }
        }
    }
}

// 从每列的最小贡献出发均分剩余宽度。已经达到首选宽度的列不再增长。
pub(super) fn fit_content(columns: &mut [Track], minima: &mut [Track], width: f32, gap: f32) {
    let mut free = width - total(minima, gap);
    while free > 0. {
        let count = columns
            .iter()
            .zip(minima.iter())
            .filter(|(t, m)| t.size > m.size)
            .count();
        if count == 0 {
            break;
        }
        let share = free / count as f32;
        let mut capped = false;
        for (t, m) in columns.iter().zip(minima.iter_mut()) {
            if m.size < t.size {
                let target = m.size + share;
                capped |= target >= t.size;
                let next = target.min(t.size);
                free -= next - m.size;
                m.size = next;
            }
        }
        if !capped {
            break;
        }
    }
    for (t, m) in columns.iter_mut().zip(minima.iter()) {
        t.size = m.size;
    }
}
