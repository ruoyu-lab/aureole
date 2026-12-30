//! 高度确定、无增长且无需收缩的横向折行。保留项目尺寸与每行的断点，
//! 宽度落在同一个半开区间时，连分行扫描也可以跳过。
use super::super::Children;
use super::*;
use crate::layout_types::JustifyContent;

#[derive(Clone, Copy)]
struct Metric {
    width: f32,
    height: f32,
    align: f32,
}

struct Band {
    end: usize,
    height: f32,
    width: f32,
}

pub(in crate::tree::layout) struct Cache {
    align: AlignItems,
    metrics: Box<[Metric]>,
    bands: Vec<Band>,
    gap: f32,
    min: f32,
    max: f32,
    dirty: Option<usize>,
    first_baseline: f32,
}

impl Cache {
    pub(in crate::tree::layout) fn mark(&mut self, index: usize) -> bool {
        if index >= self.metrics.len() || self.dirty.is_some_and(|old| old != index) {
            return false;
        }
        self.dirty = Some(index);
        true
    }

    // 与完整分行相同的加法顺序，避免在小数阈值处多放一个项目。
    fn partition(&mut self, space: f32, gap: f32, changed: Option<usize>) -> Option<()> {
        let mut start = 0;
        if self.gap == gap && space >= self.min && space < self.max {
            let Some(index) = changed else {
                return Some(());
            };
            // 行首缩短时可能挤入上一行。保留更早的行及其保守的宽度区间。
            let keep = self.bands.partition_point(|band| band.end < index);
            self.bands.truncate(keep);
            if let Some(last) = self.bands.last() {
                start = last.end;
            }
        }
        if start == 0 {
            self.bands.clear();
            self.gap = gap;
            self.min = 0.;
            self.max = f32::INFINITY;
        }
        while start < self.metrics.len() {
            let first = self.metrics[start];
            if first.width > space {
                return None;
            }
            let mut end = start + 1;
            let mut used = first.width;
            let mut sum = first.width;
            let mut height = first.height;
            while end < self.metrics.len() {
                let next = self.metrics[end];
                let packed = used + (next.width + gap);
                if packed > space {
                    self.max = self.max.min(packed);
                    break;
                }
                used = packed;
                sum += next.width;
                height = height.max(next.height);
                end += 1;
            }
            let width = gap * (end - start - 1) as f32 + sum;
            if width > space {
                return None;
            }
            self.min = self.min.max(used).max(width);
            self.bands.push(Band { end, width, height });
            start = end;
        }
        Some(())
    }
}

fn metric(s: &Style, item: &Item) -> Option<Metric> {
    if item.grow != 0.
        || !s.flex_basis.is_auto()
        || item.main != item.basis
        || s.margin != DEFAULT.margin
        || s.overflow != DEFAULT.overflow
        || s.aspect_ratio.is_some()
        || !matches!(s.size.width.expand(), Dim::Length(_) | Dim::MaxContent)
        || !matches!(s.size.height.expand(), Dim::Length(_))
        || s.min_size != DEFAULT.min_size
        || s.max_size.height != DEFAULT.max_size.height
        // 100% 上限只在单项比整行还宽时生效。已被夹窄的项由 main != basis 排除，
        // 缩放后放不下整项时 partition 会返回 None，交还完整布局。
        || !(s.max_size.width.is_auto() || s.max_size.width == LengthPercentageAuto::percent(1.))
    {
        return None;
    }
    Some(Metric {
        width: item.main,
        height: item.cross?,
        align: item.align,
    })
}

pub(super) fn remember(
    view: &mut TreeView<'_, '_>,
    id: NodeId,
    items: &[Item],
    baseline: Option<f32>,
) {
    if items.len() < 2 || items.len() != view.node(id).children.len() {
        return;
    }
    let Some(baseline) = baseline else {
        return;
    };
    let mut metrics = Vec::new();
    for i in items {
        let node = view.node(i.id);
        let Some(m) = metric(&node.style, i) else {
            return;
        };
        if node.unrounded_layout.size
            != (Size {
                width: m.width,
                height: m.height,
            })
        {
            return;
        }
        if metrics.is_empty() {
            metrics.reserve_exact(items.len());
        }
        metrics.push(m);
    }
    let align = view.node(id).style.align_items;
    view.node_mut(id).linear_children = Children::Wrap(Box::new(Cache {
        align,
        metrics: metrics.into_boxed_slice(),
        bands: Vec::new(),
        min: 0.,
        max: 0.,
        gap: 0.,
        dirty: None,
        first_baseline: baseline,
    }));
}

pub(super) fn solve(
    view: &mut TreeView<'_, '_>,
    id: NodeId,
    known: Size<Option<f32>>,
    pad: Rect<f32>,
    gap: f32,
    cross_gap: f32,
    cross_available: AvailableSpace,
    measuring: bool,
) -> Option<LayoutOutput> {
    let Children::Wrap(mut cache) =
        std::mem::replace(&mut view.node_mut(id).linear_children, Children::General)
    else {
        unreachable!()
    };
    let s = &view.node(id).style;
    let justify = s.justify_content;
    let mode = s.align_content;
    let align = s.align_items;
    let width = known.width?;
    let space = width - pad.horizontal_axis_sum();
    if align != cache.align || !space.is_finite() {
        return None;
    }
    let cross = known.height.map(|v| v - pad.vertical_axis_sum());
    if !matches!(
        mode,
        JustifyContent::NORMAL | JustifyContent::STRETCH | JustifyContent::START
    ) {
        return None;
    }
    // 项目有独立的固定高度，预量时可以没有容器高度，正式放置时再分配行间余量。
    let mut changed = None;
    let mut reflow = None;
    if let Some(index) = cache.dirty {
        let child = view.node(id).children[index];
        let item = item(
            view,
            child,
            Axis { row: true },
            Some(space),
            cross,
            align,
            index as u32,
            true,
            cross_available,
        )?;
        let m = metric(&view.node(child).style, &item)?;
        let old = cache.metrics[index];
        if old.width != m.width || old.height != m.height {
            reflow = Some(index);
        }
        cache.metrics[index] = m;
        changed = Some(item.padding);
    }
    cache.partition(space, gap, reflow)?;
    let heights = cache.bands.iter().map(|l| l.height).sum::<f32>();
    let content = heights + cross_gap * (cache.bands.len() - 1) as f32;
    let extra = if mode != JustifyContent::START && cross.is_some_and(|h| h > content) {
        (cross? - content) / cache.bands.len() as f32
    } else {
        0.
    };
    let size = Size {
        width: space + pad.horizontal_axis_sum(),
        height: known.height.unwrap_or(content + pad.vertical_axis_sum()),
    };
    let mut output = LayoutOutput::from_outer_size(size);
    if !measuring {
        let mut start = 0;
        let mut y = pad.top;
        let mut overflow = Rect::ZERO;
        let dirty = cache.dirty.take();
        for line in &cache.bands {
            let (first, between) = spacing(justify, line.end - start, space - line.width, gap)?;
            let line_gap = if start == 0 { 0. } else { cross_gap };
            let mut cursor = pad.left;
            let height = line.height + extra;
            for i in start..line.end {
                let child = view.node(id).children[i];
                let m = cache.metrics[i];
                let offset = if i == start { first } else { between };
                let location = Point {
                    x: cursor + offset,
                    y: y + (height - m.height) * m.align + line_gap,
                };
                cursor += offset + m.width;
                #[cfg(feature = "inspect")]
                view.tree.trace.record(id, child, m.width, m.width);
                if Some(i) == dirty {
                    let baseline = place(
                        view,
                        &mut output,
                        &mut overflow,
                        child,
                        i as u32,
                        location,
                        changed.expect("已测量"),
                        Rect::ZERO,
                        Size {
                            width: m.width,
                            height: m.height,
                        },
                        Size {
                            width: Some(space),
                            height: cross,
                        },
                        Size {
                            width: true,
                            height: true,
                        },
                        i == 0,
                    );
                    if i == 0 {
                        cache.first_baseline = baseline;
                    }
                } else {
                    if i == 0 {
                        output.baselines =
                            Baselines::from_first(Some(location.y + cache.first_baseline));
                    }
                    reuse::relocate(view, child, location, &mut overflow);
                }
            }
            y += line_gap + height;
            start = line.end;
        }
        output.scrollable_overflow_rect =
            ScrollableOverflow::new(overflow, Point { x: false, y: false });
        view.tree.wrap_cache_hits += 1;
        view.tree.flex_reused_items += cache.metrics.len() - usize::from(dirty.is_some());
        if dirty.is_some() {
            view.tree.flex_local_layouts += 1;
        }
    }
    view.node_mut(id).linear_children = Children::Wrap(cache);
    Some(output)
}
