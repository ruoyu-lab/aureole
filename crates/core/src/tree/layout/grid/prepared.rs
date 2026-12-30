//! 求解前的准备：展开行列模板、取回可复用的行与占位表，并给子项分配格子。
use super::super::linear::Children;
use super::frame::Frame;
use super::*;

/// 轨道与格子的缓冲。小网格的内容就在栈上，各阶段原地读写，不随返回值搬动。
pub(super) struct Board {
    pub columns: tracks::Tracks,
    pub rows: tracks::Tracks,
    pub cells: InlineVec<placement::Cell, 8>,
    pub anchors: InlineVec<(NodeId, u32), 2>,
}

impl Board {
    #[inline(always)]
    pub fn new() -> Self {
        Self { columns: tracks::Tracks::new(), rows: tracks::Tracks::new(), cells: InlineVec::new(), anchors: InlineVec::new() }
    }
}

pub(super) struct Prepared {
    pub explicit: (usize, usize),
    row_key: reuse::RowKey,
    /// 摘下的行缓冲，求解后放回。
    saved: Option<Box<reuse::FixedRows>>,
    /// 行约束未变时，直接沿用的已用高度。
    resolved: Option<f32>,
    cached: Option<Box<reuse::Cache>>,
    used: (usize, usize),
    fit: bool,
    intrinsic: bool,
    variable_rows: bool,
    capped: bool,
}

impl Prepared {
    #[inline(always)]
    pub fn new(view: &mut TreeView<'_, '_>, id: NodeId, frame: &Frame, board: &mut Board) -> Option<Self> {
        let Board { columns, rows, cells, anchors } = board;
        let Frame { env, w, h, dx, dy, .. } = *frame;
        let s = &view.node(id).style;
        let fit_columns = tracks::fill(columns, &s.grid_template_columns, Some(w), dx, env)?;
        let areas = s.grid_areas.size;
        tracks::extend(columns, &s.grid_auto_columns, areas[0], Some(w), env)?;
        let reuse_height = frame.reuses_height();
        let mut fit_rows = false;
        let row_key = reuse::RowKey { top: frame.pad.top, height: h, gap: dy, align: frame.distribution };
        // 同一模板的显式行和隐式行共用一份已解析的缓冲。横向变化未改变列数
        // 和行约束时直接保留全部行，纵向断点变化时用旧容量重新展开。
        let mut saved = None;
        let mut resolved = None;
        let mut explicit_rows = 0;
        if reuse_height && let Children::Grid(cache) = &mut view.node_mut(id).linear_children
            && cache.explicit.0 == columns.len()
            && let Some(mut old) = cache.rows.take()
        {
            std::mem::swap(&mut old.tracks, rows);
            if old.key == row_key {
                resolved = Some(old.used);
                explicit_rows = cache.explicit.1;
            }
            saved = Some(old);
        }
        if resolved.is_none() {
            let s = &view.node(id).style;
            fit_rows = tracks::fill(rows, &s.grid_template_rows, h, dy, env)?;
            tracks::extend(rows, &s.grid_auto_rows, areas[1], h, env)?;
            explicit_rows = rows.len();
        }
        let explicit = (columns.len(), explicit_rows);
        let cached = if reuse_height { reuse::take(view, id, explicit) } else { None };
        let s = &view.node(id).style;
        let (used_columns, used_rows) = if let Some(c) = cached.as_ref() {
            c.used
        } else {
            let (placed, used_rows, used_columns) = placement::assign(view, id, explicit.0, explicit.1, anchors)?;
            *cells = placed;
            (used_columns, used_rows)
        };
        tracks::extend(columns, &s.grid_auto_columns, used_columns, Some(w), env)?;
        if resolved.is_none() {
            tracks::extend(rows, &s.grid_auto_rows, used_rows, h, env)?;
        }
        if fit_columns { tracks::collapse(columns, cells, false); }
        if fit_rows { tracks::collapse(rows, cells, true); }
        // 同一模板在百分比参照或高度确定性变化后可能需要重新测量。
        let variable_rows = rows.iter().any(|t| t.intrinsic_min);
        let intrinsic = variable_rows || columns.iter().any(|t| t.intrinsic_min);
        let capped = columns.iter().chain(rows.iter()).any(|t| t.limit > 0.);
        Some(Self {
            explicit,
            row_key,
            saved,
            resolved,
            cached,
            used: (used_columns, used_rows),
            fit: fit_columns || fit_rows,
            intrinsic,
            variable_rows,
            capped,
        })
    }

    /// 取回的占位表与现在的轨道对不上（表已摘下，重来一次会从头建立占位）。
    #[inline(always)]
    pub fn outdated(&self) -> bool {
        self.cached.as_ref().is_some_and(|c| {
            self.capped || c.intrinsic != self.intrinsic || c.variable_rows != self.variable_rows
        })
    }

    /// 顺序叶子网格的占位表：取回的或新建的。跨格、上限分配、流外定位仍按完整算法求解。
    #[inline(always)]
    pub fn record(&mut self, view: &TreeView<'_, '_>, frame: &Frame, board: &Board) -> Option<Box<reuse::Cache>> {
        if self.fit
            || !frame.reuses_height()
            || self.capped
            || !board.anchors.is_empty()
            || (self.cached.is_none() && board.cells.is_empty())
            || !frame.stretches()
        {
            return None;
        }
        self.cached.take().or_else(|| {
            let automatic = board.columns.iter().chain(board.rows.iter()).any(|t| t.auto);
            reuse::compile(view, &board.cells, self.explicit, self.used, self.intrinsic, automatic, self.variable_rows)
                .map(Box::new)
        })
    }

    /// 按占位表求解：只分配轨道，单元格坐标由表给出。
    #[inline(always)]
    pub fn solve_recorded(
        self,
        view: &mut TreeView<'_, '_>,
        id: NodeId,
        input: LayoutInput,
        frame: &Frame,
        board: &mut Board,
        mut record: Box<reuse::Cache>,
    ) -> Option<LayoutOutput> {
        let Board { columns, rows, .. } = board;
        let Self { row_key, mut saved, resolved, variable_rows, .. } = self;
        let Frame { pad, w, h, dx, dy, .. } = *frame;
        if let Some(auto) = &mut record.automatic {
            auto.columns(view, id, columns, w, dx)?;
        }
        tracks::resolve(columns, pad.left, Some(w), dx, frame.justification)?;
        let used = if let Some(used) = resolved {
            used
        } else {
            if let Some(auto) = &mut record.automatic {
                auto.rows(view, id, columns, rows);
            }
            tracks::resolve(rows, pad.top, h, dy, frame.distribution)?
        };
        if !variable_rows && rows.is_heap_allocated() {
            let old = saved.get_or_insert_with(|| {
                Box::new(reuse::FixedRows {
                    key: row_key,
                    used,
                    tracks: tracks::Tracks::new(),
                })
            });
            old.key = row_key;
            old.used = used;
            std::mem::swap(&mut old.tracks, rows);
        } else {
            saved = None;
        }
        let size = frame.size(used);
        if input.run_mode == RunMode::ComputeSize {
            // 父级可能先询问自然高度再分配外框。让正式放置接着用本轮测得的贡献。
            record.rows = saved;
            view.node_mut(id).linear_children = Children::Grid(record);
            return Some(LayoutOutput::from_outer_size(size));
        }
        if record.placed {
            view.tree.grid_cache_hits += 1;
        }
        record.rows = saved;
        Some(reuse::place_cached(view, id, input, record, columns, rows, size))
    }
}
