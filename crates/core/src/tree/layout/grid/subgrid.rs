//! 子网格继承自身跨越的父轨道。将父线裁成局部模板，保持原始声明供响应式更新和检查器读取。
use super::*;
use crate::layout::{Tracks, grid::Part, px};
use crate::layout_types::LengthPercentage;

#[derive(PartialEq)]
pub(in crate::tree::layout) struct Inherited {
    parent: NodeId,
    template: Tracks,
    gap: f32,
}

pub(super) fn receives(s: &Style) -> bool {
    s.display == Display::Grid && (s.grid_template_columns.inherited() || s.grid_template_rows.inherited())
}

fn track_slice(tracks: &[tracks::Track], start: usize, len: usize) -> Option<&[tracks::Track]> {
    start.checked_add(len).and_then(|end| tracks.get(start..end))
}

pub(super) fn supply(
    view: &mut TreeView<'_, '_>,
    parent: NodeId,
    cells: &[placement::Cell],
    tracks: &[tracks::Track],
    axis: usize,
) {
    for c in cells {
        let child = &view.node(c.id).style;
        if !receives(child)
            || !(if axis == 0 { child.grid_template_columns.inherited() } else { child.grid_template_rows.inherited() })
        {
            continue;
        }
        let (start, len) = if axis == 0 { (c.x, c.width) } else { (c.y, c.height) };
        let Some(slice) = track_slice(tracks, start, len) else {
            continue;
        };
        let gap = if len > 1 { (slice[1].start - slice[0].end).max(0.) } else { 0. };
        let parent_style = &view.node(parent).style;
        let source = if axis == 0 { &parent_style.grid_template_columns } else { &parent_style.grid_template_rows };
        let mut names = vec![Vec::new(); len + 1];
        for part in &source.0 {
            if let Part::Line(name) = part
                && let Some(n) = placement::named_line(parent_style, axis, tracks.len(), name)
                && (start..=start + len).contains(&n)
            {
                names[n - start].push(part.clone());
            }
        }
        let mut parts = Vec::with_capacity(len);
        for (i, t) in slice.iter().enumerate() {
            parts.append(&mut names[i]);
            parts.push(Part::Single(px(t.end - t.start).into()));
        }
        parts.append(&mut names[len]);
        let v = Some(Inherited { parent, template: Tracks(parts), gap });
        let prev = &mut view.tree.subgrids.entry(c.id).or_default()[axis];
        if *prev != v {
            *prev = v;
            let node = view.node_mut(c.id);
            node.cache.clear();
            node.linear_children = super::super::linear::Children::Unknown;
        }
    }
}

pub(in crate::tree::layout) fn solve(view: &mut TreeView<'_, '_>, id: NodeId, input: LayoutInput) -> Option<LayoutOutput> {
    let node = view.node(id);
    if !receives(&node.style) {
        return super::solve(view, id, input);
    }
    let Some(inherited) = view.tree.subgrids.get(&id) else { return super::solve(view, id, input) };
    let original = node.style.share();
    let mut effective = original.share();
    for (axis, entry) in inherited.iter().enumerate() {
        let Some(data) = entry.as_ref().filter(|d| Some(d.parent) == node.parent) else { continue };
        let (target, first, last) = if axis == 0 {
            if !effective.grid_template_columns.inherited() {
                continue;
            }
            let pad = effective.padding;
            effective.gap.width = LengthPercentage::length(data.gap);
            (&mut effective.grid_template_columns, pad.left, pad.right)
        } else {
            if !effective.grid_template_rows.inherited() {
                continue;
            }
            let pad = effective.padding;
            effective.gap.height = LengthPercentage::length(data.gap);
            (&mut effective.grid_template_rows, pad.top, pad.bottom)
        };
        *target = data.template.clone();
        let basis = input.parent_size.width;
        for (edge, end) in [(first, false), (last, true)] {
            let amount = edge.resolve_or_zero(basis, |h, b| view.resolve_calc(h, b));
            if amount == 0. {
                continue;
            }
            let mut iter = target.0.iter_mut().filter_map(|p| if let Part::Single(t) = p { Some(t) } else { None });
            if let Some(track) = if end { iter.next_back() } else { iter.next() }
                && let crate::Length::Px(n) = track.min
            {
                *track = px((n - amount).max(0.)).into();
            }
        }
    }
    view.node_mut(id).style = effective;
    let result = super::solve(view, id, input);
    view.node_mut(id).style = original;
    result
}
