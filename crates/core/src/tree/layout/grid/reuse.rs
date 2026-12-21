//! 对固定轨道和可分开测量的单元格，复用行列占位。单元格坐标采用轨道下标，不保留浮点坐标、
//! 节点引用或样式副本。缩放仍重新解析百分比和 fr，取整由整棵树统一完成。
use super::super::linear::Children;
use super::*;

// 占位和模板按原有失效规则管理。隐式定高行还取决于容器高度、
// 顶部起点、纵向间距与对齐方式，横向拖动不改变这些输入。
#[derive(Clone, Copy, PartialEq)]
pub(super) struct RowKey {
    pub top: f32,
    pub height: Option<f32>,
    pub gap: f32,
    pub align: crate::layout_types::JustifyContent,
}

pub(super) struct FixedRows {
    pub key: RowKey,
    pub used: f32,
    pub tracks: tracks::Tracks,
}

pub(in crate::tree::layout) struct Cache {
    pub(super) rows: Option<Box<FixedRows>>,
    pub(super) explicit: (usize, usize),
    pub(super) used: (usize, usize),
    first: usize,
    // 顺序网格按序号计算坐标。非顺序网格每个项目只占 8 字节。
    positions: Box<[[u16; 4]]>,
    // 只为跨格和隐式扩列网格保留正式放置的轨道边界，测量阶段不覆盖。
    edges: Box<[[f32; 2]]>,
    pub(in crate::tree::layout) empty_tiles: bool,
    // 定高项目不拉伸，保留其高度和垂直对齐因子。
    fixed: Box<[(usize, f32, f32)]>,
    pub(super) intrinsic: bool,
    pub(super) variable_rows: bool,
    pub(in crate::tree::layout) placed: bool,
    pub(super) automatic: Option<Box<automatic::Automatic>>,
    previous: Option<(super::super::cache::Key, LayoutOutput)>,
    changed: Option<NodeId>,
}

impl Cache {
    pub(in crate::tree::layout) fn invalidate(&mut self) {
        self.changed = None;
        self.previous = None;
    }

    // 仅叶子内容变化时，确定的轨道和占位仍然有效。多项变化要重算合并溢出。
    pub(in crate::tree::layout) fn content_changed(&mut self, child: NodeId, order: usize) {
        if let Some(auto) = &mut self.automatic {
            auto.dirty(order);
        }
        if self.changed.is_some() && self.changed != Some(child) {
            self.invalidate();
        } else {
            self.changed = Some(child);
        }
    }

    fn single(
        &self,
        view: &mut TreeView<'_, '_>,
        id: NodeId,
        input: LayoutInput,
    ) -> Option<LayoutOutput> {
        let changed = self.changed?;
        let (key, output) = self.previous?;
        if self.intrinsic || key != super::super::cache::key(&input) {
            return None;
        }
        let child = view.node(changed);
        let old = child.unrounded_layout;
        if old.order as usize == self.first
            || !child.children.is_empty()
            || !child.style.size.height.is_auto()
            || view.node(id).children.get(old.order as usize) != Some(&changed)
        {
            return None;
        }
        let result = view.compute_child(changed, child_input(old.size, old.size, Rect::ZERO));
        if result.size != old.size {
            return None;
        }
        let contribution = |r: Rect<f32>| {
            (
                r.left,
                r.top,
                r.right.max(old.size.width),
                r.bottom.max(old.size.height),
            )
        };
        if contribution(result.scrollable_overflow_rect.rect())
            != contribution(old.scrollable_overflow_rect.rect())
        {
            return None;
        }
        view.node_mut(changed).place(Layout {
            scrollable_overflow_rect: result.scrollable_overflow_rect,
            ..old
        });
        Some(output)
    }
}

pub(super) fn compile(
    view: &TreeView<'_, '_>,
    cells: &[placement::Cell],
    explicit: (usize, usize),
    used: (usize, usize),
    intrinsic: bool,
    mut automatic: bool,
    variable_rows: bool,
) -> Option<Cache> {
    let mut first = 0;
    let mut sequential = true;
    let mut empty_tiles = true;
    let mut fixed = Vec::new();
    for (i, c) in cells.iter().enumerate() {
        let n = view.node(c.id);
        empty_tiles &= n.context.is_none() && n.children.is_empty();
        let t = &n.style;
        if subgrid::receives(t) || !allowed(t)
            || !simple_box(t)
            || t.padding != DEFAULT.padding
            || t.margin != DEFAULT.margin
            || !t.size.width.is_auto()
            || t.justify_self.is_some()
            || (intrinsic && !n.children.is_empty())
        {
            return None;
        }
        automatic |= intrinsic && n.context.is_some();
        if !t.size.height.is_auto() {
            let height = t.size.height.into_option()?;
            if intrinsic || height < 0. || !height.is_finite() {
                return None;
            }
            // 表格常在每行混入定高进度条。首次命中再按实际行数预留，
            // 避免建树时逐级扩容，也不为全拉伸网格付费。
            if fixed.is_empty() {
                fixed.reserve_exact(used.1.min(cells.len()));
            }
            fixed.push((
                i,
                height,
                alignment(t.align_self.unwrap_or(AlignItems::NORMAL))?,
            ));
        } else if t.align_self.is_some() {
            return None;
        }
        if c.y < cells[first].y {
            first = i;
        }
        sequential &= c.width == 1 && c.height == 1 && c.y * used.0 + c.x == i;
    }
    let automatic = if automatic {
        if !sequential {
            return None;
        }
        Some(Box::new(automatic::Automatic::new(
            used.0,
            if variable_rows { used.1 } else { 0 },
        )))
    } else {
        None
    };
    let positions = if sequential {
        Box::default()
    } else {
        cells
            .iter()
            .map(|c| [c.x as u16, c.y as u16, c.width as u16, c.height as u16])
            .collect()
    };
    Some(Cache {
        rows: None,
        explicit,
        used,
        first,
        edges: Box::default(),
        // fr 的默认下限是 auto。全空叶子对它的内容贡献恒为零，也可分轴复用。
        empty_tiles: empty_tiles && fixed.is_empty() && !sequential,
        positions,
        fixed: fixed.into_boxed_slice(),
        intrinsic,
        variable_rows,
        placed: false,
        automatic,
        previous: None,
        changed: None,
    })
}

pub(super) fn take(
    view: &mut TreeView<'_, '_>,
    id: NodeId,
    explicit: (usize, usize),
) -> Option<Box<Cache>> {
    let record = &mut view.node_mut(id).linear_children;
    if !matches!(record, Children::Grid(_)) {
        return None;
    }
    let Children::Grid(c) = std::mem::replace(record, Children::Unknown) else {
        unreachable!()
    };
    (c.explicit == explicit).then_some(c)
}

// 约束未变且只有一个非基线叶子更新时，无需重新展开轨道或遍历其余兄弟。
pub(super) fn try_single(
    view: &mut TreeView<'_, '_>,
    id: NodeId,
    input: LayoutInput,
) -> Option<LayoutOutput> {
    let slot = &mut view.node_mut(id).linear_children;
    if !matches!(slot,Children::Grid(c) if c.changed.is_some()) {
        return None;
    }
    let Children::Grid(mut cache) = std::mem::replace(slot, Children::Unknown) else {
        unreachable!()
    };
    let result = cache.single(view, id, input);
    // 单项未能独立更新时，即使轨道边界未动也要重算溢出与基线。
    if result.is_none() {
        cache.previous = None;
    }
    cache.changed = None;
    view.node_mut(id).linear_children = Children::Grid(cache);
    result
}

pub(super) fn place_cached(
    view: &mut TreeView<'_, '_>,
    id: NodeId,
    input: LayoutInput,
    mut cache: Box<Cache>,
    columns: &[tracks::Track],
    rows: &[tracks::Track],
    size: Size<f32>,
) -> LayoutOutput {
    let rows = cache
        .rows
        .as_ref()
        .map_or(rows, |saved| saved.tracks.as_slice());
    let mut same_x = false;
    let mut same_y = false;
    if cache.empty_tiles
        || (!cache.intrinsic && (!cache.positions.is_empty() || cache.used.0 > cache.explicit.0))
    {
        // 显式行可能多于项目实际使用的行数。必须使用展开后的完整轨道数。
        let count = columns.len() + rows.len();
        if cache.edges.len() != count {
            cache.edges = vec![[0.; 2]; count].into_boxed_slice();
        }
        let (x, y) = cache.edges.split_at_mut(columns.len());
        same_x = track_edges(columns, x) && cache.previous.is_some();
        same_y = track_edges(rows, y) && cache.previous.is_some();
    }
    let result = if same_x && same_y {
        view.tree.reused_grid_cells += view.node(id).children.len();
        LayoutOutput {
            size,
            ..cache.previous.expect("已放置").1
        }
    } else if cache.empty_tiles {
        tiles(view, id, &cache, columns, rows, size, same_x, same_y)
    } else {
        let mut pending = cache.fixed.iter().peekable();
        let plan = (0..view.node(id).children.len()).map(|i| {
            let [x, y, w, h] = if cache.positions.is_empty() {
                [i % columns.len(), i / columns.len(), 1, 1]
            } else {
                cache.positions[i].map(usize::from)
            };
            let area = Size {
                width: span(columns, x, w),
                height: span(rows, y, h),
            };
            let mut target = area;
            let mut top = rows[y].start;
            if let Some(&&(index, height, align)) = pending.peek()
                && index == i
            {
                top += (area.height - height) * align;
                target.height = height;
                pending.next();
            }
            Plan {
                order: i as u32,
                size: target,
                area,
                location: Point {
                    x: columns[x].start,
                    y: top,
                },
                padding: Rect::ZERO,
                margin: Rect::ZERO,
            }
        });
        place::<true>(view, id, plan, cache.first, size, InlineVec::new())
    };
    cache.changed = None;
    cache.placed = true;
    cache.previous = Some((super::super::cache::key(&input), result));
    view.node_mut(id).linear_children = Children::Grid(cache);
    result
}

// 比较原始浮点边界，不能从取整后的位置判断子项可否复用。
fn track_edges(tracks: &[tracks::Track], last: &mut [[f32; 2]]) -> bool {
    debug_assert_eq!(tracks.len(), last.len());
    let mut same = true;
    for (track, old) in tracks.iter().zip(last) {
        let next = [track.start, track.end];
        same &= *old == next;
        *old = next;
    }
    same
}

// 无内容、无子项、双轴拉伸的跨格面板。端点从占位记录直接得到，一轴未变
// 时沿用该轴的原始位置和尺寸。没有文字或嵌套容器的测量与溢出副作用。
fn tiles(
    view: &mut TreeView<'_, '_>,
    id: NodeId,
    cache: &Cache,
    columns: &[tracks::Track],
    rows: &[tracks::Track],
    size: Size<f32>,
    same_x: bool,
    same_y: bool,
) -> LayoutOutput {
    let mut output = LayoutOutput::from_outer_size(size);
    let mut overflow = Rect::ZERO;
    let mut hits = 0;
    for (order, coords) in cache.positions.iter().enumerate() {
        let [x, y, w, h] = coords.map(usize::from);
        let child = view.node(id).children[order];
        let node = view.node_mut(child);
        let old = &node.unrounded_layout;
        let (left, width) = if same_x {
            (old.location.x, old.size.width)
        } else {
            (columns[x].start, span(columns, x, w))
        };
        let (top, height) = if same_y {
            (old.location.y, old.size.height)
        } else {
            (rows[y].start, span(rows, y, h))
        };
        let target = Size { width, height };
        let location = Point { x: left, y: top };
        if cache.placed && !node.cache.is_empty() {
            if old.size == target && old.location == location {
                hits += 1;
            } else {
                // 只有两个轴的位置和尺寸能动，节点的顺序、内外边距与空溢出不变。
                node.unrounded_layout.location = location;
                node.unrounded_layout.size = target;
                node.rounded_at = None;
            }
        } else {
            node.cache.place(
                &child_input(target, target, Rect::ZERO),
                LayoutOutput::from_outer_size(target),
            );
            node.place(Layout {
                location,
                size: target,
                ..Layout::with_order(order as u32)
            });
        }
        if order == cache.first {
            output.baselines = Baselines::from_first(Some(top + height));
        }
        if width > 0. && height > 0. {
            overflow = overflow.union(Rect {
                left,
                top,
                right: left + width,
                bottom: top + height,
            });
        }
    }
    view.tree.reused_grid_cells += hits;
    flex::finish(view, id, output, overflow, InlineVec::new())
}
