//! 逻辑选区保存稳定行键和字节位置。屏幕上的两端只用于排版，不是复制的边界。
use super::{End, NodeId, SelectionRoots, Tree};
use crate::virtual_list::{Bookmark, TextRows};
use reactive::untracked;

struct Point {
    row: Bookmark,
    byte: usize,
}

impl Point {
    fn resolve(&self) -> Option<(usize, usize)> {
        Some(((self.row)()?, self.byte))
    }
}

pub(super) struct Logical {
    rows: TextRows,
    ends: Option<(Point, Point)>,
}

impl Logical {
    fn point(&self, index: usize, byte: usize) -> Option<Point> {
        Some(Point { row: (self.rows.locate)(index)?, byte })
    }

    fn clear(&mut self) {
        self.ends = None;
        self.rows.clear_copy();
    }

    pub(super) fn copy(&mut self) -> Option<String> {
        let (a, f) = self.ends.as_ref()?;
        let Some((a, f)) = a.resolve().zip(f.resolve()) else {
            // 保留失效的端点供下一次投影清除屏幕上的高亮。
            self.rows.clear_copy();
            return None;
        };
        self.rows.copy((a.min(f), a.max(f)))
    }
}

impl SelectionRoots {
    pub(in crate::tree) fn attach_rows(&mut self, node: NodeId, rows: TextRows) {
        self.set(node, true);
        let entry = self.list.iter_mut().find(|s| s.node == node).unwrap();
        entry.logical = Some(Box::new(Logical { rows, ends: None }));
    }

    pub(in crate::tree) fn parked(&self, id: NodeId) -> bool {
        self.list.iter().any(|s| s.node == id && s.logical.is_some())
    }
}

impl Tree {
    /// 在路由器清理旧节点前，将键盘和正在进行的拖选交给存活的视口。
    pub(in crate::tree) fn park_text_selection(&mut self) {
        for entry in &self.selection_roots.list {
            if entry.logical.is_none() || !self.nodes.contains_key(entry.node) {
                continue;
            }
            let lost = |id| !self.nodes.contains_key(id) && entry.members.contains(&id);
            if self.router.focused().is_some_and(lost) {
                self.router.set_focused(Some(entry.node));
            }
            if self.router.selecting().is_some_and(lost) {
                self.router.set_selecting(Some(entry.node));
            }
        }
    }

    pub(super) fn remember_ends(&mut self, ri: usize, keep_anchor: bool) {
        let entry = &self.selection_roots.list[ri];
        let Some(logical) = &entry.logical else { return };
        let row = |(id, offset): End| logical.point(self.text_row_index(id)?, offset);
        let Some(focus) = entry.focus.and_then(row) else { return };
        let anchor = if keep_anchor && logical.ends.is_some() { None } else { entry.anchor.and_then(row) };
        let logical = self.selection_roots.list[ri].logical.as_mut().unwrap();
        logical.rows.clear_copy();
        if let Some(anchor) = anchor {
            logical.ends = Some((anchor, focus));
        } else if let Some((_, end)) = &mut logical.ends {
            *end = focus;
        }
    }

    pub(super) fn select_all_rows(&mut self, ri: usize) -> bool {
        let Some(logical) = &mut self.selection_roots.list[ri].logical else { return false };
        let range = || {
            let last = (logical.rows.len)().checked_sub(1)?;
            let end = (logical.rows.read)(last)?.len();
            Some((logical.point(0, 0)?, logical.point(last, end)?))
        };
        logical.ends = untracked(range);
        if logical.ends.is_none() { logical.rows.clear_copy(); }
        self.selection_roots.list[ri].unit = None;
        self.project_rows(ri);
        self.apply_selection_root(ri, true);
        true
    }

    /// 将屏幕外的端点夹到已挂载段落的边缘。键失效时清除选区。
    fn project_rows(&mut self, ri: usize) {
        let entry = &self.selection_roots.list[ri];
        let Some((a, f)) = entry.logical.as_ref().and_then(|s| s.ends.as_ref()) else { return };
        let Some(&first) = entry.members.first() else {
            let entry = &mut self.selection_roots.list[ri];
            if entry.logical.as_ref().is_some_and(|s| (s.rows.len)() == 0) {
                entry.logical.as_mut().unwrap().clear();
            }
            (entry.anchor, entry.focus) = (None, None);
            return;
        };
        let Some(start) = self.text_row_index(first) else { return };
        let project = |point: &Point| {
            let (row, byte) = point.resolve()?;
            let i = row.saturating_sub(start).min(entry.members.len() - 1);
            let id = entry.members[i];
            let text = self.text_block(id)?;
            let offset = if row < start {
                0
            } else if row > start + i {
                text.shown_len()
            } else {
                text.shown_parts().map_or(byte.min(text.shown_len()), |(_, s)| s.floor_char_boundary(byte))
            };
            Some((id, offset))
        };
        let ends = untracked(|| project(a).zip(project(f)));
        let entry = &mut self.selection_roots.list[ri];
        if let Some((anchor, focus)) = ends {
            (entry.anchor, entry.focus) = (Some(anchor), Some(focus));
        } else {
            entry.logical.as_mut().unwrap().clear();
            (entry.anchor, entry.focus, entry.unit) = (None, None, None);
        }
    }

    pub(in crate::tree) fn restore_virtual_selection(&mut self) {
        for i in 0..self.selection_roots.list.len() {
            let entry = &self.selection_roots.list[i];
            if entry.logical.as_ref().is_some_and(|s| s.ends.is_some())
                && (entry.version != self.nodes.structure() || entry.painted_pass != self.layout.passes())
            {
                self.refresh_members(i);
                self.project_rows(i);
                self.apply_selection_root(i, true);
            }
        }
    }
}
