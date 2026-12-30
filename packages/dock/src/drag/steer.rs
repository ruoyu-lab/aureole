//! 拖动中每次指针移动：按跟手的东西推进状态（标签栏里滑动 → 主工作台里找停靠位 ⇄ 独立窗口跟手；浮动窗 ⇄ 独立窗口），
//! 算出落点，并让浮动窗、独立窗口贴着指针走。

use std::collections::BTreeMap;
use std::time::Duration;

use aureole::{every, without_animation};

use crate::drag::surface::{Surface, popout_rect_at};
use crate::controller::Dock;
use crate::drag::{ActiveDrag, Along, DragCarrier, DragSubject, clear_tab_offsets};
use crate::geometry::{index_along, near};
use crate::model::{DockPlacement, DockRect, PanelState};
use crate::ops;
use crate::drag::targets::{self, DropTarget, Probe, Reach};

/// 撕出来的独立窗口的大小（逻辑像素）至少、至多这么大。
const TORN_MIN: [f32; 2] = [360.0, 260.0];
const TORN_MAX: [f32; 2] = [960.0, 720.0];

/// 指针移到了 `surface` 窗口坐标的 `window_pos`。
pub(crate) fn steer_on(dock: &Dock, surface: &Surface, window_pos: [f32; 2]) {
    let Some(mut s) = dock.inner.drag.get_untracked() else {
        return;
    };
    s.screen = dock.cursor_screen(surface, window_pos);
    match s.carrier.clone() {
        DragCarrier::TabStrip => along(dock, &mut s),
        DragCarrier::Ghost => docking(dock, &mut s),
        DragCarrier::Floating { group: gid } => floating(dock, &mut s, &gid),
        DragCarrier::Popout { window: wid, group, .. } => window(dock, &mut s, &wid, &group),
    }
    let ghost = ghost_spot(dock, &s);
    s.ghost = ghost.clone();
    dock.inner.drag.set(Some(s));
    if dock.inner.ghost_pos.with_untracked(|cur| *cur != ghost) {
        without_animation(|| dock.inner.ghost_pos.set(ghost));
    }
}

/// 拖窗口开始时指针下就有的落点所在组（见 [`ActiveDrag::pinned`]）。
pub(crate) fn initial_pin(dock: &Dock, s: &ActiveDrag) -> Option<String> {
    let target = match &s.carrier {
        DragCarrier::Floating { group: gid } => {
            let probe = Probe { source: Some(gid), panel: None, whole: true };
            targets::workbench_target(dock, targets::main_local(dock, s.screen), &probe, Reach::Strong)
        }
        DragCarrier::Popout { window: wid, group: gid, .. } => {
            let probe = Probe { source: Some(gid), panel: None, whole: true };
            let reach = if s.by_tab { Reach::Full } else { Reach::Strong };
            targets::surface_target_at(dock, s.screen, Some(wid), &probe, reach).1
        }
        _ => return None,
    };
    target.group().map(str::to_owned)
}

/// 把当前落点或正在交互的窗口不抢焦点地提到最前面（已是最前时不重复调系统接口）。
fn bring_surface_front(dock: &Dock, s: &mut ActiveDrag, surface: &Surface) {
    if s.raised.as_ref() != Some(surface) || !dock.is_surface_frontmost(surface) {
        dock.raise_surface(surface);
        s.raised = Some(surface.clone());
    }
}

/// `can_drop` 拒绝的落点不算。
pub(crate) fn permitted(dock: &Dock, target: DropTarget, dragged: &[PanelState], source: Option<&str>) -> DropTarget {
    match target.to_placement() {
        Some(placement) if !dock.permits_drop(dragged, source, &placement) => DropTarget::None,
        _ => target,
    }
}

/// 落点过一遍：开始时就在指针下的那个组离开前不算，`can_drop` 拒绝的不算。
fn settle(dock: &Dock, s: &mut ActiveDrag, raw: DropTarget) -> DropTarget {
    if let Some(pin) = &s.pinned {
        if raw.group() == Some(pin.as_str()) {
            return DropTarget::None;
        }
        s.pinned = None;
    }
    permitted(dock, raw, &s.dragged_panels, s.source_group.as_deref())
}

/// 指针（屏幕坐标）出了指定窗口（含系统标题栏）超过 `margin`：撕出新独立窗口、收回撕出的窗口都按它。
/// 主窗口里工作台外面的工具栏、侧栏、状态栏还在窗口里，拖过去不算出窗口（不然一碰就撕出来又收回，来回闪）。
fn outside_surface(dock: &Dock, surface: &Surface, screen: [f32; 2], margin: f32) -> bool {
    dock.outside_surface(surface, screen, margin)
}

/// 能不能变成独立窗口。
fn can_pop(dock: &Dock, s: &ActiveDrag) -> bool {
    dock.inner.options.with_untracked(|o| o.allows_popouts)
        && !matches!(s.subject, DragSubject::External(_))
        && s.dragged_panels.iter().all(|p| p.floatable)
}

/// 被拖内容原来所在组的标题栏，在手势所在窗口的窗口坐标里。
fn source_header(dock: &Dock, s: &ActiveDrag) -> Option<DockRect> {
    let gid = s.source_group.as_deref()?;
    targets::header_rect(dock, gid)
}

/// 标签在原标签栏里：靠近标题栏时滑动重排，拉开了立刻转入当前窗口（主窗口或独立窗口）的自由分屏停靠找位。
fn along(dock: &Dock, s: &mut ActiveDrag) {
    s.pending_popout = None;
    let p = dock.screen_to_surface(&s.gesture, s.screen);
    let tear = dock.inner.options.with_untracked(|o| o.drag.tear_out);
    if matches!(s.subject, DragSubject::Panel(_))
        && source_header(dock, s).is_some_and(|header| near(header, p[0], p[1], tear))
    {
        slide(dock, s, p);
        s.target = DropTarget::Along;
        let gesture = s.gesture.clone();
        bring_surface_front(dock, s, &gesture);
        return;
    }
    // 拉出了标签栏：邻居滑回原位，自动滚动停下
    s.along = None;
    s.strip_scroll = None;
    s.edge_push = 0.0;
    clear_tab_offsets(dock);
    s.carrier = DragCarrier::Ghost;
    docking(dock, s);
}

/// 标签跟着指针在标签栏里沿主轴滑动（水平看 X，竖向看 Y），越过邻居原位置的中点时邻居滑过去让位。
/// 顺序这时不改，松手才改（见 `finish`）：拖动中布局不动，跟手和让位都只是平移
fn slide(dock: &Dock, s: &mut ActiveDrag, pointer: [f32; 2]) {
    let DragSubject::Panel(panel_id) = &s.subject else { return };
    let layout = dock.layout_untracked();
    let Some(group) = ops::group_of_panel(&layout, panel_id) else { return };
    let Some(from) = group.panels.iter().position(|id| id == panel_id) else { return };
    let vertical = dock.inner.options.with_untracked(|o| o.tab_position.is_vertical());
    // 看到的位置：布局位置减去标签条沿主轴滚过的距离（自动滚动时按应当滚到的位置算：滚动请求下一帧才生效）
    let handle = dock.inner.tab_scrolls.borrow().get(&group.id).copied();
    let scroll = s
        .strip_scroll
        .or_else(|| handle.map(|h| if vertical { h.offset_y() } else { h.offset_x() }))
        .unwrap_or(0.0);
    // 标签条看得见的那一段（窗口坐标）：从标题栏起点起，长度是视口沿主轴的长度
    let view = source_header(dock, s).zip(handle).map(|(bar, h)| {
        if vertical {
            (bar.y, bar.y + h.viewport_size()[1])
        } else {
            (bar.x, bar.x + h.viewport_size()[0])
        }
    });
    let rects = dock.inner.tab_rects.borrow();
    let seen = |id: &str| {
        rects.get(id).map(|r| {
            if vertical {
                DockRect::new(r.x, r.y - scroll, r.width, r.height)
            } else {
                DockRect::new(r.x - scroll, r.y, r.width, r.height)
            }
        })
    };
    let Some(me) = seen(panel_id) else { return };
    let others: Vec<(&String, DockRect)> = group.panels.iter().filter(|id| *id != panel_id).filter_map(|id| seen(id).map(|r| (id, r))).collect();
    if others.len() + 1 != group.panels.len() {
        return;
    }
    let axis_start = |r: DockRect| if vertical { r.y } else { r.x };
    let axis_end = |r: DockRect| if vertical { r.bottom() } else { r.right() };
    let axis_len = |r: DockRect| if vertical { r.height } else { r.width };
    // 让一格是被拖的标签连同它后面的分隔线/间距那么长
    let divider = group
        .panels
        .windows(2)
        .find_map(|w| Some(axis_start(seen(&w[1])?) - axis_end(seen(&w[0])?)))
        .unwrap_or(0.0)
        .max(0.0);
    let me_len = axis_len(me);
    let step = me_len + divider;
    // 不滑出这一排标签的两头，也不滑出标签条看得见的那一段（顶到头时由自动滚动把别的标签带进来）
    let mut first = others.first().map_or(axis_start(me), |(_, r)| axis_start(*r).min(axis_start(me)));
    let mut last = others.last().map_or(axis_end(me), |(_, r)| axis_end(*r).max(axis_end(me)));
    if let Some((start, end)) = view
        && end - start > me_len
    {
        first = first.max(start);
        last = last.min(end);
    }
    let pointer_axis = if vertical { pointer[1] } else { pointer[0] };
    let grab_axis = if vertical { s.grab[1] } else { s.grab[0] };
    let lead = (pointer_axis - grab_axis).clamp(first, (last - me_len).max(first));
    let middles: Vec<f32> = others.iter().map(|(_, r)| axis_start(*r) + axis_len(*r) * 0.5).collect();
    let mut to = index_along(&middles, from, lead, lead + me_len);
    if to != from {
        let placement = DockPlacement::Tabs { group: group.id.clone(), index: Some(to) };
        if !dock.permits_drop(&s.dragged_panels, Some(&group.id), &placement) {
            to = s.along.as_ref().map_or(from, |a| a.to);
        }
    }
    // 原来在它前面、现在到了它后面的往后让一格；原来在后面、现在到了前面的往前让一格
    let shifts: BTreeMap<String, f32> = others
        .iter()
        .enumerate()
        .filter_map(|(j, (id, _))| match (j < from, j < to) {
            (true, false) => Some(((*id).clone(), step)),
            (false, true) => Some(((*id).clone(), -step)),
            _ => None,
        })
        .collect();
    let follow = lead - axis_start(me);
    let (panel, group_id) = (panel_id.clone(), group.id.clone());
    drop(rects);
    if dock.inner.tab_shifts.with_untracked(|current| *current != shifts) {
        dock.inner.tab_shifts.set(shifts);
    }
    // 跟手的那个不做动画（让位的照常做动画：两处写入分开，各管各的）
    without_animation(|| dock.inner.tab_follow.set(Some((panel, follow))));
    s.along = Some(Along { group: group_id, from, to });
    // 指针压进标签条两端的边缘区，而那一头还有没露出来的标签：自动滚过去
    let max = handle.map_or(0.0, |h| h.max_offset()[usize::from(vertical)]);
    s.edge_push = match view {
        Some((start, _)) if pointer_axis < start + EDGE_ZONE && scroll > 0.0 => pointer_axis - (start + EDGE_ZONE),
        Some((_, end)) if pointer_axis > end - EDGE_ZONE && scroll < max => pointer_axis - (end - EDGE_ZONE),
        _ => 0.0,
    };
    if s.edge_push != 0.0 {
        start_edge_scroll(dock);
    }
}

/// 标签条两端的边缘区宽度（逻辑像素）：指针压进来就自动滚动
const EDGE_ZONE: f32 = 32.0;
/// 自动滚动每一步的间隔和最快的一步：压得越深越快，最快约每秒 875 像素
const EDGE_TICK: Duration = Duration::from_millis(8);
const EDGE_STEP: f32 = 7.0;

/// 开始自动滚动（已经在滚就不重开）：每一步按压进边缘区的深度滚一段，再按新的滚动位置重算跟手和让位。
/// 指针离开边缘区、滚到头、拉出标签栏或拖动结束时停下
fn start_edge_scroll(dock: &Dock) {
    let running = dock.inner.edge_scroll.get();
    if running.is_some() {
        return;
    }
    let weak = std::rc::Rc::downgrade(&dock.inner);
    let timer = dock.inner.scope.run(|| every(EDGE_TICK, move || {
        let Some(inner) = weak.upgrade() else { return };
        let dock = Dock { inner };
        if !edge_step(&dock) {
            stop_edge_scroll(&dock);
        }
    }));
    dock.inner.edge_scroll.set(Some(timer));
}

/// 停下自动滚动
pub(crate) fn stop_edge_scroll(dock: &Dock) {
    if let Some(timer) = dock.inner.edge_scroll.take() {
        timer.cancel();
    }
}

/// 自动滚动的一步；返回还要不要接着滚
fn edge_step(dock: &Dock) -> bool {
    let Some(mut s) = dock.inner.drag.get_untracked() else { return false };
    if s.carrier != DragCarrier::TabStrip || s.edge_push == 0.0 {
        return false;
    }
    let Some(handle) = s.source_group.as_deref().and_then(|g| dock.inner.tab_scrolls.borrow().get(g).copied()) else { return false };
    let vertical = dock.inner.options.with_untracked(|o| o.tab_position.is_vertical());
    let max = handle.max_offset()[usize::from(vertical)];
    let current = s.strip_scroll.unwrap_or_else(|| if vertical { handle.offset_y() } else { handle.offset_x() });
    let next = (current + (s.edge_push / EDGE_ZONE).clamp(-1.0, 1.0) * EDGE_STEP).clamp(0.0, max);
    if (next - current).abs() < 0.01 {
        return false;
    }
    if vertical {
        handle.jump_to(0.0, next);
    } else {
        handle.jump_to(next, 0.0);
    }
    s.strip_scroll = Some(next);
    // 指针没动、标签条滚了：按新的滚动位置重算（被拖的标签留在指针下，滚进来的标签照常让位）
    let p = dock.screen_to_surface(&s.gesture, s.screen);
    slide(dock, &mut s, p);
    let more = s.edge_push != 0.0;
    dock.inner.drag.set(Some(s));
    more
}

/// 松手改顺序时被拖的标签在布局里挪了多远：从 `from` 挪到 `to`，中间的标签（连同分隔线）每个让出一格
pub(crate) fn landing_shift(dock: &Dock, group: &str, panel_id: &str, from: usize, to: usize) -> f32 {
    let layout = dock.layout_untracked();
    let Some(group) = ops::find_group(&layout, group) else { return 0.0 };
    let vertical = dock.inner.options.with_untracked(|o| o.tab_position.is_vertical());
    let rects = dock.inner.tab_rects.borrow();
    let divider = group
        .panels
        .windows(2)
        .find_map(|w| {
            let a = rects.get(&w[0])?;
            let b = rects.get(&w[1])?;
            Some(if vertical { b.y - a.bottom() } else { b.x - a.right() })
        })
        .unwrap_or(0.0)
        .max(0.0);
    let extents: Vec<f32> = group
        .panels
        .iter()
        .filter(|id| *id != panel_id)
        .map(|id| rects.get(id).map_or(0.0, |r| (if vertical { r.height } else { r.width }) + divider))
        .collect();
    if to > from {
        extents[from..to.min(extents.len())].iter().sum()
    } else {
        -extents[to..from.min(extents.len())].iter().sum::<f32>()
    }
}

/// 计算被拖内容变成独立系统窗口时的目标外框矩形（夹在合理最小/最大尺寸内）。
fn compute_torn_rect(dock: &Dock, s: &ActiveDrag) -> DockRect {
    let current = dock.layout_untracked();
    let opts = dock.inner.options.get_untracked();
    let base = s
        .source_group
        .as_deref()
        .and_then(|g| dock.solution_of_untracked(&s.gesture).group(g).map(|r| r.rect))
        .or_else(|| s.source_group.as_deref().and_then(|g| current.floating.iter().find(|f| f.group.id == g).map(|f| f.rect)))
        .map_or([opts.floating.width, opts.floating.height], |r| [r.width, r.height]);
    let size = [base[0].clamp(TORN_MIN[0], TORN_MAX[0]), base[1].clamp(TORN_MIN[1], TORN_MAX[1])];
    let content = [s.screen[0] - s.grab[0], s.screen[1] - s.grab[1]];
    popout_rect_at(dock, "", content, size)
}

/// 在当前窗口（主工作台或独立窗口）里找停靠位（浮标跟手）；一拖出当前窗口外缘就立刻撕出独立窗口，
/// 若平台不支持跨窗实时跟手（如 Wayland 无全局窗口坐标），改为显示「拖出为独立窗口」提示并在松手时弹出。
fn docking(dock: &Dock, s: &mut ActiveDrag) {
    let margin = dock.inner.options.with_untracked(|o| o.drag.popout_margin);
    if outside_surface(dock, &s.gesture, s.screen, margin) && can_pop(dock, s) {
        if dock.supports_live_popout_drag() {
            s.pending_popout = None;
            tear_out(dock, s);
        } else {
            let rect = compute_torn_rect(dock, s);
            let allowed = dock.permits_drop(&s.dragged_panels, s.source_group.as_deref(), &DockPlacement::Popout(rect));
            s.pending_popout = allowed.then_some(rect);
            s.target = DropTarget::None;
        }
        return;
    }
    s.pending_popout = None;
    let probe = s.probe();
    let (topmost, raw) = if dock.supports_live_popout_drag() {
        targets::surface_target_at(dock, s.screen, None, &probe, Reach::Full)
    } else {
        let hit = match &s.gesture {
            Surface::Main => targets::workbench_target(dock, targets::main_local(dock, s.screen), &probe, Reach::Full),
            Surface::Popout(wid) => targets::single_popout_hit(dock, wid, s.screen, &probe, Reach::Full).unwrap_or(DropTarget::None),
        };
        (Some(s.gesture.clone()), hit)
    };
    s.target = settle(dock, s, raw);
    // 无论是拖到别的窗口，还是从别的窗口拖回自己的来源窗口，都把当前承接交互的窗口提到最前
    let front = s.target.surface().or(topmost).unwrap_or_else(|| s.gesture.clone());
    bring_surface_front(dock, s, &front);
}

/// 被拖的标签（或主网格/分屏独立窗里的整组）立刻变成新的独立窗口，标签停在指针下。
fn tear_out(dock: &Dock, s: &mut ActiveDrag) {
    let current = dock.layout_untracked();
    let rect = compute_torn_rect(dock, s);
    let (next, gid) = match &s.subject {
        DragSubject::Panel(id) => {
            let next = ops::move_panel(&current, id, &DockPlacement::Popout(rect));
            let gid = ops::group_of_panel(&next, id).map(|g| g.id.clone());
            (next, gid)
        }
        DragSubject::Group(g) => (ops::move_group(&current, g, &DockPlacement::Popout(rect)), Some(g.clone())),
        DragSubject::External(_) => return,
    };
    let Some(gid) = gid else { return };
    let Some(wid) = ops::window_of(&next, &gid).map(|w| w.id.clone()) else { return };
    s.torn_from = Some(current);
    s.carrier = DragCarrier::Popout { window: wid.clone(), group: gid.clone(), hidden: false };
    s.window_rect = Some(rect);
    s.target = DropTarget::None;
    s.raised = Some(Surface::Popout(wid.clone()));
    dock.preview_commit(next);
    // 同一次移动里接着找落点：撕出时指针可能已经在别的窗口的落点上
    window(dock, s, &wid, &gid);
}

/// 浮动窗口贴着指针走（碰到强停靠区亮起预览）；拖出主窗口立刻变成独立窗口（不支持实时跟手时松手弹出）。
fn floating(dock: &Dock, s: &mut ActiveDrag, gid: &str) {
    let local = targets::main_local(dock, s.screen);
    let current = dock.layout_untracked();
    let Some(rect) = current.floating.iter().find(|f| f.group.id == gid).map(|f| f.rect) else { return };
    let margin = dock.inner.options.with_untracked(|o| o.drag.popout_margin);
    if outside_surface(dock, &Surface::Main, s.screen, margin) && can_pop(dock, s) {
        let content = [s.screen[0] - s.grab[0], s.screen[1] - s.grab[1]];
        let popped = popout_rect_at(dock, "", content, [rect.width, rect.height]);
        if !dock.supports_live_popout_drag() {
            let allowed = dock.permits_drop(&s.dragged_panels, s.source_group.as_deref(), &DockPlacement::Popout(popped));
            s.pending_popout = allowed.then_some(popped);
            s.target = DropTarget::None;
            return;
        }
        s.pending_popout = None;
        let next = ops::popout_group(&current, gid, popped);
        let Some(wid) = ops::window_of(&next, gid).map(|w| w.id.clone()) else { return };
        s.torn_from = Some(current);
        s.carrier = DragCarrier::Popout { window: wid.clone(), group: gid.to_owned(), hidden: false };
        s.window_rect = Some(popped);
        s.target = DropTarget::None;
        s.raised = Some(Surface::Popout(wid.clone()));
        dock.preview_commit(next);
        window(dock, s, &wid, gid);
        return;
    }
    s.pending_popout = None;
    let root = dock.inner.root_bounds.get_untracked();
    let x = (local[0] - s.grab[0]).clamp((48.0 - rect.width).min(0.0), (root.width - 48.0).max(0.0));
    let y = (local[1] - s.grab[1]).clamp(0.0, (root.height - 28.0).max(0.0));
    let moved = ops::set_detached_rect(&current, gid, DockRect::new(x, y, rect.width, rect.height));
    without_animation(|| dock.preview_commit(moved));
    let probe = Probe { source: Some(gid), panel: None, whole: true };
    let raw = targets::workbench_target(dock, local, &probe, Reach::Strong);
    s.target = settle(dock, s, raw);
    bring_surface_front(dock, s, &Surface::Main);
}

/// 独立窗口贴着指针走；指针停在别的窗口（主工作台或另一个独立窗口）的落点上时它让开、由那个窗口亮起预览。
/// 这次拖动里撕出来（或由浮动窗变来）的窗口，指针回到来处（且来处窗口在指针下未被别的窗口挡住）就还原：
/// 回主窗口变回停靠预览或浮动窗，回原独立窗口变回分屏预览或标签滑行。
fn window(dock: &Dock, s: &mut ActiveDrag, wid: &str, gid: &str) {
    if let Some(from) = s.torn_from.clone()
        && !dock.is_surface_minimized(&s.gesture)
        && targets::topmost_surface_at(dock, s.screen, Some(wid)).as_ref() == Some(&s.gesture)
    {
        match s.gesture.clone() {
            Surface::Main => {
                s.torn_from = None;
                s.window_rect = None;
                dock.preview_commit(from);
                if let DragSubject::Group(g) = &s.subject
                    && dock.inner.state.with_untracked(|l| ops::is_floating(l, g))
                {
                    let g = g.clone();
                    s.carrier = DragCarrier::Floating { group: g.clone() };
                    floating(dock, s, &g);
                } else {
                    s.carrier = DragCarrier::Ghost;
                    docking(dock, s);
                }
                return;
            }
            Surface::Popout(_) => {
                let tear = dock.inner.options.with_untracked(|o| o.drag.tear_out);
                let p = dock.screen_to_surface(&s.gesture, s.screen);
                s.torn_from = None;
                s.window_rect = None;
                dock.preview_commit(from);
                let back_to_bar = matches!(s.subject, DragSubject::Panel(_))
                    && source_header(dock, s).is_some_and(|bar| near(bar, p[0], p[1], tear * 0.5));
                if back_to_bar {
                    s.carrier = DragCarrier::TabStrip;
                    along(dock, s);
                } else {
                    s.carrier = DragCarrier::Ghost;
                    docking(dock, s);
                }
                return;
            }
        }
    }

    let previous = matches!(s.carrier, DragCarrier::Popout { hidden: true, .. }).then(|| s.target.surface()).flatten();
    let probe = Probe { source: Some(gid), panel: None, whole: true };
    let reach = if s.by_tab { Reach::Full } else { Reach::Strong };
    let (_, raw) = targets::surface_target_at(dock, s.screen, Some(wid), &probe, reach);
    s.target = settle(dock, s, raw);

    // 停在落点上：被拖的窗口藏起来（还在原处、照常收到这次拖动的事件），由落点所在的窗口亮起预览和浮标；
    // 离开落点：它重新出现在最前面，接着跟手
    let hidden = s.target != DropTarget::None;
    if hidden {
        if previous.is_none() {
            dock.cloak_popout_window(wid, true);
        }
        if let Some(on) = s.target.surface() {
            bring_surface_front(dock, s, &on);
        }
    } else {
        let content = [s.screen[0] - s.grab[0], s.screen[1] - s.grab[1]];
        let outer = dock.outer_for_content(wid, content);
        dock.move_popout_window(wid, outer);
        if let Some(rect) = &mut s.window_rect {
            rect.x = outer[0];
            rect.y = outer[1];
        }
        if previous.is_some() {
            dock.cloak_popout_window(wid, false);
        }
        bring_surface_front(dock, s, &Surface::Popout(wid.to_owned()));
    }
    s.carrier = DragCarrier::Popout { window: wid.to_owned(), group: gid.to_owned(), hidden };
}

/// 浮标胶囊：在工作台或独立窗口里找停靠位时跟着指针；跟手独立窗口让开时画在落点所在的窗口里；
/// 降级拖出成窗预览时将提示贴在来源窗口最接近指针的可见边缘内，避免移出视口看不见。
fn ghost_spot(dock: &Dock, s: &ActiveDrag) -> Option<(Surface, [f32; 2])> {
    if s.pending_popout.is_some() {
        let p = dock.screen_to_surface(&s.gesture, s.screen);
        let [w, h] = dock.surface_size(&s.gesture);
        let max_x = (w - 180.0).max(12.0);
        let max_y = (h - 44.0).max(12.0);
        return Some((s.gesture.clone(), [p[0].clamp(12.0, max_x), p[1].clamp(12.0, max_y)]));
    }
    let surface = match (&s.carrier, &s.target) {
        (DragCarrier::Ghost, DropTarget::Along) => return None,
        (DragCarrier::Ghost, target) => target.surface().unwrap_or_else(|| s.gesture.clone()),
        (DragCarrier::Popout { hidden: true, .. }, target) => target.surface()?,
        _ => return None,
    };
    let p = dock.screen_to_surface(&surface, s.screen);
    let grab_x = if matches!(s.carrier, DragCarrier::Ghost) { s.grab[0].clamp(8.0, 60.0) } else { 16.0 };
    Some((surface, [p[0] - grab_x, p[1] - 14.0]))
}
