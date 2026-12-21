//! 先占用指定行列，再排锁定行的项目，最后按文档顺序放置其余项目。
//! 稀疏模式保留游标，密集模式从第一行寻找空位。用连续位图记录占位。
use super::*;
use crate::layout::grid::{Edge, Part, Repeat};
use crate::layout::{GridFlow, Place};

#[derive(Clone, Copy)]
struct Span {
    start: Option<usize>,
    len: usize,
}

pub(super) fn named_line(grid: &Style, axis: usize, explicit: usize, name: &str) -> Option<usize> {
    let list = if axis == 0 { &grid.grid_template_columns } else { &grid.grid_template_rows };
    let mut n = 0;
    for (i, part) in list.0.iter().enumerate() {
        match part {
            Part::Line(id) if name == id.as_ref() => return Some(n),
            Part::Line(_) | Part::Subgrid => {}
            Part::Single(_) => n += 1,
            Part::Repeat(Repeat::Count(count), pattern) => n += *count as usize * pattern.len(),
            Part::Repeat(_, _) => {
                let after: usize = list.0[i + 1..].iter().map(|part| match part {
                    Part::Single(_) => 1,
                    Part::Repeat(Repeat::Count(count), pattern) => *count as usize * pattern.len(),
                    _ => 0,
                }).sum();
                n = explicit.saturating_sub(after);
            }
        }
    }
    None
}

fn span(edges: &Place, grid: &Style, axis: usize, explicit: usize) -> Span {
    if let (Edge::Named(name), Edge::Auto) = (&edges.start, &edges.end)
        && let Some((first, len)) = grid.grid_areas.range(name, axis)
    {
        return Span { start: Some(first), len };
    }
    let index = |edge: &Edge| match edge {
        Edge::Named(name) => named_line(grid, axis, explicit, name),
        Edge::Line(n) => {
            let n = i32::from(*n);
            usize::try_from(if n > 0 { n - 1 } else { explicit as i32 + 1 + n }).ok()
        }
        _ => None,
    };
    let len = match (&edges.start, &edges.end) {
        (Edge::Span(n), _) | (_, Edge::Span(n)) => *n as usize,
        _ => 1,
    };
    match (index(&edges.start), index(&edges.end)) {
        (Some(a), Some(b)) => Span { start: Some(a.min(b)), len: a.abs_diff(b).max(1) },
        (Some(a), None) => Span { start: Some(a), len },
        (None, Some(b)) => Span { start: Some(b.saturating_sub(len)), len },
        (None, None) => Span { start: None, len },
    }
}

pub(super) struct Cell {
    pub id: NodeId,
    pub order: u32,
    pub x: usize,
    pub y: usize,
    pub width: usize,
    pub height: usize,
}

// 按最终列数分配行宽，隐式列同样参与。完全顺序放置时无须建立位图。
struct Occupancy {
    words: InlineVec<u64, 16>,
    stride: usize,
}

fn masks(x: usize, width: usize) -> impl Iterator<Item = (usize, u64)> {
    let end = x + width;
    (x / 64..end.div_ceil(64)).map(move |n| {
        let start = x.saturating_sub(n * 64);
        let stop = (end - n * 64).min(64);
        (n, (u64::MAX >> (64 - stop)) & (u64::MAX << start))
    })
}

impl Occupancy {
    // 锁定行的项目可在末端开辟隐式列。跨过 64 的倍数才需要重排位图。
    fn grow(&mut self, width: usize) {
        let stride = width.div_ceil(64);
        if stride <= self.stride { return }
        let rows = self.words.len() / self.stride;
        self.words.resize(stride * rows, 0);
        for row in (0..rows).rev() {
            self.words.copy_within(row * self.stride..(row + 1) * self.stride, row * stride);
            self.words[row * stride + self.stride..(row + 1) * stride].fill(0);
        }
        self.stride = stride;
    }

    fn vacant(&self, x: usize, y: usize, cell: &Cell) -> bool {
        let rows = self.words.len() / self.stride;
        if self.stride == 1 {
            let mask = (u64::MAX >> (64 - cell.width)) << x;
            return (y..rows.min(y + cell.height)).all(|row| self.words[row] & mask == 0);
        }
        (y..rows.min(y + cell.height)).all(|row| {
            masks(x, cell.width)
                .all(|(word, mask)| self.words[row * self.stride + word] & mask == 0)
        })
    }
    fn occupy(&mut self, cell: &Cell) -> Option<()> {
        let bottom = cell.y + cell.height;
        if bottom > MAX_ROWS {
            return None;
        }
        if self.words.len() < bottom * self.stride {
            self.words.resize(bottom * self.stride, 0);
        }
        if self.stride == 1 {
            let mask = (u64::MAX >> (64 - cell.width)) << cell.x;
            for word in &mut self.words[cell.y..bottom] {
                *word |= mask;
            }
            return Some(());
        }
        for row in cell.y..bottom {
            for (word, mask) in masks(cell.x, cell.width) {
                self.words[row * self.stride + word] |= mask;
            }
        }
        Some(())
    }
}

pub(super) fn assign(
    view: &TreeView<'_, '_>,
    id: NodeId,
    explicit_columns: usize,
    explicit_rows: usize,
    anchors: &mut InlineVec<(NodeId, u32), 2>,
) -> Option<(InlineVec<Cell, 8>, usize, usize)> {
    let flow = view.node(id).style.grid_flow;
    let vertical = matches!(flow, GridFlow::Column | GridFlow::ColumnDense);
    let dense = matches!(flow, GridFlow::RowDense | GridFlow::ColumnDense);
    let grid = &view.node(id).style;
    let children = &view.node(id).children;
    let mut columns = if vertical { explicit_rows } else { explicit_columns }.max(1);
    let mut cells = InlineVec::<Cell, 8>::with_capacity(children.len());
    let mut simple = true;
    let mut sequential = !dense;
    for (order, &child) in children.iter().enumerate() {
        let s = &view.node(child).style;
        // 先记下原始顺序。流外项不占格子，轨道定下来后才知道包含块。
        if s.position == Position::Absolute {
            anchors.push((child, order as u32));
            continue;
        }
        let col = span(&s.grid_column, grid, 0, explicit_columns);
        let row = span(&s.grid_row, grid, 1, explicit_rows);
        let (col, row) = if vertical { (row, col) } else { (col, row) };
        let auto = col.start.is_none() && row.start.is_none() && col.len == 1 && row.len == 1;
        columns = columns.max(col.start.unwrap_or(0) + col.len);
        if columns > MAX_COLUMNS {
            return None;
        }
        simple &= auto;
        sequential &= row.start.is_none() && row.len == 1;
        let cell = Cell {
            id: child,
            order: order as u32,
            x: col.start.unwrap_or(usize::MAX),
            y: row.start.unwrap_or(usize::MAX),
            width: col.len,
            height: row.len,
        };
        cells.push(cell);
    }
    let finish = |mut cells: InlineVec<Cell, 8>, rows: usize, columns: usize| {
        if rows > MAX_ROWS { return None }
        if vertical {
            for cell in &mut cells {
                std::mem::swap(&mut cell.x, &mut cell.y);
                std::mem::swap(&mut cell.width, &mut cell.height);
            }
            Some((cells, columns, rows))
        } else {
            Some((cells, rows, columns))
        }
    };
    let count = cells.len();
    if count > MAX_ROWS * MAX_COLUMNS {
        return None;
    }
    if simple {
        for (i, cell) in cells.iter_mut().enumerate() {
            cell.x = i % columns;
            cell.y = i / columns;
        }
        return finish(cells, count.div_ceil(columns), columns);
    }
    // 没有锁定行、跨行或回填时，游标只会前进。显式列只需判断是否另起一行。
    if sequential {
        let (mut x, mut y) = (0, 0);
        for c in &mut cells {
            if c.x == usize::MAX {
                if x + c.width > columns {
                    y += 1;
                    x = 0;
                }
                c.x = x;
            } else if c.x < x {
                y += 1;
            }
            if y >= MAX_ROWS {
                return None;
            }
            c.y = y;
            x = c.x + c.width;
        }
        return finish(cells, y + 1, columns);
    }
    let mut occupied = Occupancy {
        words: InlineVec::new(),
        stride: columns.div_ceil(64),
    };
    for cell in &cells {
        if cell.x != usize::MAX && cell.y != usize::MAX {
            occupied.occupy(cell)?;
        }
    }
    let mut cursors = InlineVec::<usize, 8>::new();
    for cell in &mut cells {
        if cell.y == usize::MAX || cell.x != usize::MAX {
            continue;
        }
        let bottom = cell.y + cell.height;
        if bottom > MAX_ROWS {
            return None;
        }
        if cursors.len() <= cell.y { cursors.resize(cell.y + 1, 0); }
        let start = if dense { 0 } else { cursors[cell.y] };
        let limit = (columns + cell.width).min(MAX_COLUMNS);
        occupied.grow(limit);
        cell.x = (start..=limit - cell.width).find(|&x| occupied.vacant(x, cell.y, cell))?;
        cursors[cell.y] = cell.x + cell.width;
        columns = columns.max(cursors[cell.y]);
        occupied.occupy(cell)?;
    }
    let (mut x, mut y) = (0, 0);
    for cell in &mut cells {
        if cell.y != usize::MAX {
            continue;
        }
        if dense {
            (x, y) = (0, 0);
        }
        let fixed = cell.x != usize::MAX;
        if fixed {
            if cell.x < x {
                y += 1;
            }
            x = cell.x;
        }
        loop {
            if y + cell.height > MAX_ROWS {
                return None;
            }
            if x + cell.width <= columns && occupied.vacant(x, y, cell) {
                break;
            }
            if !fixed && x + cell.width < columns {
                x += 1;
            } else {
                y += 1;
                if !fixed {
                    x = 0;
                }
            }
        }
        cell.x = x;
        cell.y = y;
        occupied.occupy(cell)?;
        x += cell.width;
    }
    finish(cells, occupied.words.len() / occupied.stride, columns)
}

pub(super) fn anchor_area(
    edges: &Place,
    grid: &Style,
    axis: usize,
    tracks: &[tracks::Track],
    explicit: usize,
    outer: f32,
) -> Option<(f32, f32)> {
    if edges.start == Edge::Auto && edges.end == Edge::Auto {
        return Some((0., outer));
    }
    let lines = span(edges, grid, axis, explicit);
    let Some(first) = lines.start else {
        return Some((0., outer));
    };
    let start = tracks.get(first).map_or(0., |t| t.start);
    let end = tracks.get(first + lines.len - 1).map_or(outer, |t| t.end);
    Some((start, (end - start).max(0.)))
}
