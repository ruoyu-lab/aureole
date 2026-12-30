//! 布局结果写回信号（[`crate::Element::report_bounds`]）：每次重新布局之后，把登记过的元素在窗口里的布局位置和大小
//! 写进它们的信号，变了才写。在同一帧里交给绑定（`advance` 写回之后界面又变了就再做一遍）。
//! 第一次写入不做动画：绑定在挂载时读到的是默认值，第一次量到的才是真实位置，不应该从 0 滑过去。

use reactive::{Signal, batch};

use super::{NodeId, Tree, TreeRef, without_animation};
use crate::geometry::Rect;

#[cfg(feature = "char-grid")]
type CellSizeSignal = Signal<Option<[f32; 2]>>;

/// 登记了测量的元素
#[derive(Default)]
pub(super) struct Measures {
    list: Vec<Measured>,
    /// 要窗口里实际位置的元素（[`crate::Element::report_window_bounds`]）：滚动、变换都会让它变，每帧都看
    window: Vec<(NodeId, Signal<Rect>, Option<Rect>)>,
    pub(super) cycles: usize,
    #[cfg(feature = "char-grid")]
    char_grids: Vec<MeasuredCell>,
}

impl Measures {
    /// 登记一个元素：之后每次重新布局都把它的位置和大小写进信号
    pub(super) fn add(&mut self, id: NodeId, signal: Signal<Rect>) {
        self.list.push(Measured { id, signal, last: None, prior: None, query: false });
    }

    pub(super) fn add_window(&mut self, id: NodeId, signal: Signal<Rect>) {
        self.window.push((id, signal, None));
    }

    pub(super) fn add_container(&mut self, id: NodeId, signal: Signal<Rect>) {
        self.list.push(Measured { id, signal, last: None, prior: None, query: true });
    }

    pub(super) fn begin_frame(&mut self) {
        self.cycles = 0;
        for item in &mut self.list { item.prior = None; }
    }

    /// 登记一个字符网格元素：每次重新布局后把精确的物理像素对齐格尺寸写回信号
    #[cfg(feature = "char-grid")]
    pub(super) fn add_char_grid(&mut self, id: NodeId, signal: CellSizeSignal) {
        self.char_grids.push(MeasuredCell { id, signal, last: None });
    }
}

/// 一个登记了测量的元素
struct Measured {
    id: NodeId,
    signal: Signal<Rect>,
    /// 上次写进去的值；`None` 表示还没写过
    last: Option<Rect>,
    prior: Option<Rect>,
    query: bool,
}

#[cfg(feature = "char-grid")]
struct MeasuredCell {
    id: NodeId,
    signal: CellSizeSignal,
    last: Option<[f32; 2]>,
}

impl Tree {
    /// 元素在窗口里的布局位置（沿布局树累加，不算变换、滚动偏移）和大小
    pub(super) fn layout_rect(&self, id: NodeId) -> Option<Rect> {
        let node = self.nodes.get(id)?;
        let layout = self.layout.try_get(node.layout)?;
        let (mut x, mut y) = (layout.location.x, layout.location.y);
        let mut current = self.layout.parent(node.layout);
        while let Some(parent) = current {
            if let Some(l) = self.layout.try_get(parent) {
                x += l.location.x;
                y += l.location.y;
            }
            current = self.layout.parent(parent);
        }
        // 富文本里的行内元素（和它的子孙）：布局树到它为止，再加上它在文字里的位置和文字的位置
        if let Some([ax, ay]) = self.inline_origin_in_layout(id) {
            x += ax;
            y += ay;
        }
        Some(Rect { x, y, width: layout.size.width, height: layout.size.height })
    }

    /// 变了的测量结果：(信号, 值, 是不是第一次)；顺便丢掉已经卸载的元素
    fn measure_changes(&mut self) -> Vec<(Signal<Rect>, Rect, bool)> {
        let mut measured = std::mem::take(&mut self.measures.list);
        measured.retain(|m| self.nodes.contains_key(m.id));
        let mut changes = Vec::new();
        for m in &mut measured {
            let Some(rect) = self.layout_rect(m.id) else { continue };
            if m.last != Some(rect) {
                // 只拦截本帧查询容器的 A→B→A 反馈，不阻止正常 resize 或普通 report_bounds。
                if m.query && m.prior == Some(rect) {
                    self.measures.cycles += 1;
                    if self.measures.cycles == 1 {
                        let cold = self.nodes.cold(m.id);
                        let container = cold.and_then(|n| n.sheet.as_deref()?.container_name()).unwrap_or("");
                        let name = self.nodes.name(m.id).unwrap_or("");
                        let tag = cold.and_then(|n| n.tag).unwrap_or("");
                        let previous = m.last.expect("记录了上轮尺寸");
                        let axis = match (previous.width != rect.width, previous.height != rect.height) {
                            (true, true) => "宽高",
                            (true, false) => "宽度",
                            (false, true) => "高度",
                            _ => "位置",
                        };
                        tracing::warn!(container, name, tag, node = m.id.raw(), axis,
                            previous = ?previous, current = ?rect,
                            "容器查询在同一帧反复切换。检查 @container 条件是否改变了被查询的尺寸，给外层容器指定独立的宽度或高度。");
                    }
                    continue;
                }
                m.prior = m.last;
                changes.push((m.signal, rect, m.last.is_none()));
                m.last = Some(rect);
            }
        }
        measured.append(&mut self.measures.list);
        self.measures.list = measured;
        changes
    }

    #[cfg(feature = "char-grid")]
    fn char_grid_cell_changes(&mut self) -> Vec<(CellSizeSignal, [f32; 2])> {
        let mut grids = std::mem::take(&mut self.measures.char_grids);
        grids.retain(|m| self.nodes.contains_key(m.id));
        let mut changes = Vec::new();
        for m in &mut grids {
            let Some(size) = self.nodes.kind::<crate::char_grid::CharGridBlock>(m.id).and_then(|b| b.measured_cell_size()) else {
                continue;
            };
            if m.last != Some(size) {
                changes.push((m.signal, size));
                m.last = Some(size);
            }
        }
        grids.append(&mut self.measures.char_grids);
        self.measures.char_grids = grids;
        changes
    }
}

/// 写回元素在窗口里的实际位置（已释放树的借用），返回有没有写
pub(super) fn flush_window(tree: &TreeRef) -> bool {
    let changes: Vec<(Signal<Rect>, Rect)> = {
        let mut t = tree.borrow_mut();
        if t.measures.window.is_empty() {
            return false;
        }
        let mut list = std::mem::take(&mut t.measures.window);
        list.retain(|(id, ..)| t.nodes.contains_key(*id));
        let mut changes = Vec::new();
        for (id, signal, last) in &mut list {
            let Some(rect) = t.screen_rect(*id) else { continue };
            if *last != Some(rect) {
                *last = Some(rect);
                changes.push((*signal, rect));
            }
        }
        t.measures.window = list;
        changes
    };
    if changes.is_empty() {
        return false;
    }
    without_animation(|| batch(|| changes.iter().for_each(|(signal, rect)| signal.set(*rect))));
    true
}

/// 布局之后（已释放树的借用）写回测量结果，返回有没有写
pub(super) fn flush(tree: &TreeRef) -> bool {
    #[cfg(feature = "char-grid")]
    type CellChange = (CellSizeSignal, [f32; 2]);
    #[cfg(not(feature = "char-grid"))]
    type CellChange = ();

    let (changes, cell_changes): (Vec<_>, Vec<CellChange>) = {
        let mut t = tree.borrow_mut();
        let rect_empty = t.measures.list.is_empty();
        #[cfg(feature = "char-grid")]
        let grid_empty = t.measures.char_grids.is_empty();
        #[cfg(not(feature = "char-grid"))]
        let grid_empty = true;
        if rect_empty && grid_empty {
            return false;
        }
        let rect_changes = if rect_empty { Vec::new() } else { t.measure_changes() };
        #[cfg(feature = "char-grid")]
        let cell_changes = if grid_empty { Vec::new() } else { t.char_grid_cell_changes() };
        #[cfg(not(feature = "char-grid"))]
        let cell_changes = Vec::new();
        (rect_changes, cell_changes)
    };
    if changes.is_empty() && cell_changes.is_empty() {
        return false;
    }
    let (first, later): (Vec<_>, Vec<_>) = changes.into_iter().partition(|(_, _, first)| *first);
    if !first.is_empty() || !cell_changes.is_empty() {
        without_animation(|| {
            batch(|| {
                first.iter().for_each(|(signal, rect, _)| signal.set(*rect));
                #[cfg(feature = "char-grid")]
                cell_changes.iter().for_each(|(signal, size)| signal.set(Some(*size)));
            })
        });
    }
    if !later.is_empty() {
        batch(|| later.iter().for_each(|(signal, rect, _)| signal.set(*rect)));
    }
    true
}
