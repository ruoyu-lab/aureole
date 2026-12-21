//! 无跨格、顺序填充的叶子网格只缓存每条轨道的贡献，不保存逐单元格的测量矩阵。
//! 内容变化时重算它所在的列与行。最宽项目缩短时也会找出新的最大贡献。
use super::{
    tracks::{self, Track, Tracks},
    *,
};

#[derive(Default, Clone)]
struct Column {
    preferred: Option<f32>,
    minimum: Option<f32>,
    last_width: f32,
}

pub(super) struct Automatic {
    columns: Box<[Column]>,
    heights: Box<[Option<f32>]>,
}

impl Automatic {
    pub(super) fn new(count: usize, rows: usize) -> Self {
        Self {
            columns: vec![Column::default(); count].into_boxed_slice(),
            heights: vec![None; rows].into_boxed_slice(),
        }
    }
    pub(super) fn dirty(&mut self, order: usize) {
        let count = self.columns.len();
        let c = &mut self.columns[order % count];
        c.preferred = None;
        c.minimum = None;
        if let Some(h) = self.heights.get_mut(order / count) {
            *h = None;
        }
    }
    fn measure(
        &mut self,
        view: &mut TreeView<'_, '_>,
        id: NodeId,
        columns: &mut [Track],
        preferred: bool,
    ) -> Option<()> {
        let count = columns.len();
        let children = view.node(id).children.len();
        for (x, t) in columns
            .iter_mut()
            .enumerate()
            .filter(|(_, t)| t.intrinsic_min)
        {
            let prefer = t.max_content || (t.auto && preferred);
            let entry = if prefer {
                &mut self.columns[x].preferred
            } else {
                &mut self.columns[x].minimum
            };
            if entry.is_none() {
                let mut width = 0.0_f32;
                for i in (x..children).step_by(count) {
                    let child = view.node(id).children[i];
                    width = width.max(contribution(view, child, prefer)?);
                }
                *entry = Some(width);
                view.tree.grid_track_measures += 1;
            }
            t.size = t.size.max((*entry)?);
        }
        Some(())
    }
    pub(super) fn columns(
        &mut self,
        view: &mut TreeView<'_, '_>,
        id: NodeId,
        cols: &mut Tracks,
        width: f32,
        gap: f32,
    ) -> Option<()> {
        self.measure(view, id, cols, true)?;
        if cols.iter().any(|t| t.auto)
            && cols.iter().map(|c| c.size).sum::<f32>() + gap * (cols.len() - 1) as f32 > width
        {
            let mut minima = cols.clone();
            for t in &mut minima {
                if t.auto {
                    t.size = 0.;
                }
            }
            self.measure(view, id, &mut minima, false)?;
            tracks::fit_content(cols, &mut minima, width, gap);
        }
        Some(())
    }
    pub(super) fn rows(
        &mut self,
        view: &mut TreeView<'_, '_>,
        id: NodeId,
        columns: &[Track],
        rows: &mut [Track],
    ) {
        if self.heights.is_empty() {
            return;
        }
        let mut reflow = false;
        for (c, t) in self.columns.iter_mut().zip(columns) {
            let width = t.end - t.start;
            reflow |= width != c.last_width;
            c.last_width = width;
        }
        let count = view.node(id).children.len();
        for (y, (saved, t)) in self.heights.iter_mut().zip(rows).enumerate() {
            if !t.intrinsic_min {
                continue;
            }
            if reflow || saved.is_none() {
                let mut height = 0.0_f32;
                let start = y * columns.len();
                for i in start..count.min(start + columns.len()) {
                    let child = view.node(id).children[i];
                    let width = self.columns[i - start].last_width;
                    height = height.max(measure_height(view, child, width, width, width));
                }
                *saved = Some(height);
                view.tree.grid_track_measures += 1;
            }
            t.size = t.size.max(saved.unwrap());
        }
    }
}
