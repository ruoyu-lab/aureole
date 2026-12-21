//! 按内容区长度换行。每一行独立分配主轴余量，所有行确定行高后再对齐。
use super::{Item, distribute, spacing};
use crate::layout_types::JustifyContent;
use aureole_inline::InlineVec;
use std::ops::Range;

pub(super) struct Line {
    pub items: Range<usize>,
    pub extent: f32,
    pub first: f32,
    pub between: f32,
}

pub(super) fn break_lines(
    items: &mut [Item],
    wrap: bool,
    space: f32,
    gap: f32,
    justify: JustifyContent,
    row: bool,
) -> Option<InlineVec<Line, 1>> {
    let mut lines = InlineVec::new();
    let mut start = 0;
    while start < items.len() {
        let mut end = items.len();
        if wrap {
            end = start + 1;
            let mut used = items[start].main + items[start].main_margin;
            while end < items.len() {
                used += items[end].main + items[end].main_margin + gap;
                if used > space {
                    break;
                }
                end += 1;
            }
        }
        let count = end - start;
        let line = &mut items[start..end];
        let mut free = distribute(line, space, gap * (count - 1) as f32)?;
        // 伸缩及上下限确定后，正余量先分给本行的自动外边距。
        if free > 0. {
            let edges = line.iter().map(|i| i.auto_edges(row)).sum::<usize>();
            if edges > 0 {
                let share = free / edges as f32;
                for i in line {
                    let a = i.auto_margin;
                    if row && a.left {
                        i.margin.left = share;
                    }
                    if row && a.right {
                        i.margin.right = share;
                    }
                    if !row && a.top {
                        i.margin.top = share;
                    }
                    if !row && a.bottom {
                        i.margin.bottom = share;
                    }
                    i.main_margin += share * i.auto_edges(row) as f32;
                }
                free = 0.;
            }
        }
        let (first, between) = spacing(justify, count, free, gap)?;
        lines.push(Line {
            items: start..end,
            extent: 0.,
            first,
            between,
        });
        start = end;
    }
    Some(lines)
}

pub(super) fn align(
    lines: &mut [Line],
    cross: Option<f32>,
    gap: f32,
    mode: JustifyContent,
) -> Option<(f32, f32, f32)> {
    if lines.is_empty() {
        return Some((0., 0., 0.));
    }
    let gaps = gap * (lines.len() - 1) as f32;
    let mut sum = lines.iter().map(|l| l.extent).sum::<f32>();
    let area = cross.unwrap_or(sum + gaps);
    if matches!(mode, JustifyContent::NORMAL | JustifyContent::STRETCH) && area > sum + gaps {
        let extra = (area - (sum + gaps)) / lines.len() as f32;
        sum = 0.;
        for line in lines.iter_mut() {
            line.extent += extra;
            sum += line.extent;
        }
    }
    let (first, between) = spacing(mode, lines.len(), area - sum - gaps, gap)?;
    Some((sum + gaps, first, between))
}
