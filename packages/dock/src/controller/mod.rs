//! 工作台响应式控制器（[`Dock`]）以及面向面板与组的句柄（[`PanelHandle`]、[`GroupHandle`]）。

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::rc::Rc;
use std::time::Duration;

use aureole::prelude::*;
use aureole::{FocusHandle, Key, KeyEvent, NamedKey, OwnedScope, ScrollHandle, signal, without_animation};
use aureole_kit::{Menu, menu};

use crate::codec::{self, CodecError};
use crate::constraints;
use crate::options::{
    DockKeyAction, DockOptions, DropContext, TabPosition,
};
use crate::drag::surface::{Surface, popout_rect_at};
use crate::drag::{self, ActiveDrag, DragSubject};
use crate::geometry::share_of;
use crate::history::History;
use crate::interaction::{DragSnapshot, ResizeEdge};
use crate::menus;
use crate::model::{
    DockPlacement, DockRect, Side, DockSize, LayoutNode, LayoutState, PanelPatch, PanelState,
};
use crate::ops;
use crate::solver::{self, GridSolution, SolvedGroup, SolvedSash, SolvedSplit};

mod events;
mod handles;

pub use events::DockListener;
pub use handles::{GroupHandle, PanelHandle};
use events::{CloseGuardFn, DockListeners, PanelHost};

const FLOAT_MARGIN: f32 = 16.0;
const POPOUT_MIN_W: f32 = 320.0;
const POPOUT_MIN_H: f32 = 240.0;

type GlobalCloseGuard = Rc<dyn Fn(&PanelState) -> bool>;
type CanDropFn = Rc<dyn Fn(&DropContext<'_>) -> bool>;

pub(crate) struct DockInner {
    pub(crate) scope: OwnedScope,
    pub(crate) options: Signal<DockOptions>,
    pub(crate) state: Signal<LayoutState>,
    pub(crate) root_bounds: Signal<DockRect>,
    pub(crate) solution: Signal<GridSolution>,
    pub(crate) popout_bounds: RefCell<BTreeMap<String, DockRect>>,
    pub(crate) popout_solutions: Signal<BTreeMap<String, GridSolution>>,
    pub(crate) drag: Signal<Option<ActiveDrag>>,
    /// 跟手浮标胶囊的位置（单独拆信号并在 `without_animation` 里写入，只更新合成层平移，不重建整窗显示列表）
    pub(crate) ghost_pos: Signal<Option<(Surface, [f32; 2])>>,
    pub(crate) pending_drag: RefCell<Option<DragSubject>>,
    sash_drag: RefCell<Option<(LayoutState, SolvedSash)>>,
    floating_resize: RefCell<Option<(String, LayoutState, DockRect)>>,
    history: RefCell<History>,
    history_rev: Signal<u64>,
    next_listener_id: Cell<u64>,
    listeners: RefCell<DockListeners>,
    hosts: RefCell<BTreeMap<String, PanelHost>>,
    prev_splits: RefCell<BTreeMap<String, SolvedSplit>>,
    popout_prev_splits: RefCell<BTreeMap<String, BTreeMap<String, SolvedSplit>>>,
    pub(crate) before_close: RefCell<Option<GlobalCloseGuard>>,
    pub(crate) can_drop: RefCell<Option<CanDropFn>>,
    pub(crate) tab_rects: RefCell<BTreeMap<String, DockRect>>,
    pub(crate) bar_rects: RefCell<BTreeMap<String, DockRect>>,
    pub(crate) tab_scrolls: RefCell<BTreeMap<String, ScrollHandle>>,
    pub(crate) tab_focus: RefCell<BTreeMap<String, FocusHandle>>,
    tab_focus_gen: RefCell<BTreeMap<String, u64>>,
    tab_scroll_gen: RefCell<BTreeMap<String, u64>>,
    pub(crate) tab_menu_open: Signal<Option<(Surface, String, [f32; 2])>>,
    /// 收起、恢复一组时其余组过渡到新位置的时长，视图创建时写入，零表示立即到位
    pub(crate) group_motion: Cell<Duration>,
    pub(crate) reveal: Signal<Option<Reveal>>,
    /// 过渡走到哪了，0 到 1，由视图里的驱动元素逐帧写入
    pub(crate) reveal_progress: Signal<f32>,
    /// 在标签栏里拖着的标签跟手的水平偏移（相对它自己的布局位置）：(面板 ID, 偏移)
    pub(crate) tab_follow: Signal<Option<(String, f32)>>,
    /// 给拖着的标签让位的标签的水平偏移，按面板 ID
    pub(crate) tab_shifts: Signal<BTreeMap<String, f32>>,
    /// 拖到标签栏两端时自动滚动的定时器
    pub(crate) edge_scroll: Cell<Option<aureole::Timer>>,
    pub(crate) main_window: RefCell<Option<WindowHandle>>,
    /// 主工作台所在窗口的内容区大小：判断拖动是不是出了整个窗口（工作台外面可能还有工具栏、侧栏）
    pub(crate) main_size: Cell<[f32; 2]>,
    pub(crate) main_window_origin_override: Cell<Option<[f32; 2]>>,
    /// 独立窗口句柄表，按 `PopoutWindow::id` 索引
    pub(crate) popout_windows: RefCell<BTreeMap<String, WindowHandle>>,
}

/// 收起或恢复主网格的一组时的过渡。那一组垫在下面，由相邻组的边缘盖住或让开
#[derive(Clone, PartialEq)]
pub(crate) struct Reveal {
    pub(crate) group: String,
    /// 起步那一刻画面上的矩形，途中反向时从当前位置接着走
    from: Vec<SolvedGroup>,
    /// 收起前的矩形。布局里已经没有这一组，过渡期间仍按它画
    pub(crate) leaving: Option<SolvedGroup>,
}

impl DockInner {
    fn next_id(&self) -> u64 {
        let id = self.next_listener_id.get().wrapping_add(1);
        self.next_listener_id.set(id);
        id
    }
}

/// 工作台停靠布局的响应式控制器。
///
/// 克隆只增加引用计数，可自由传入工具栏、命令面板、侧栏拖拽源和各个面板内部；
/// 全部状态变更自动驱动 [`DockView`](crate::DockView) 细粒度更新，并维护撤销历史与事件分发。
#[derive(Clone)]
pub struct Dock {
    pub(crate) inner: Rc<DockInner>,
}

impl Dock {
    /// 创建一个空工作台控制器。
    pub fn new(options: DockOptions) -> Self {
        Self::with_layout(LayoutState::empty(), options)
    }

    /// 用初始布局与配置创建工作台控制器（会自动清洗无效引用并规范化分割树）。
    pub fn with_layout(layout: LayoutState, options: DockOptions) -> Self {
        let clean = ops::sanitize(layout, false);
        let history_limit = options.history_limit;
        let scope = OwnedScope::new();
        let (tab_follow, tab_shifts, popout_solutions, ghost_pos) = scope.run(|| {
            (
                signal(None::<(String, f32)>),
                signal(BTreeMap::<String, f32>::new()),
                signal(BTreeMap::<String, GridSolution>::new()),
                signal(None::<(Surface, [f32; 2])>),
            )
        });
        let (options_sig, state_sig, root_bounds, solution, drag, history_rev, tab_menu_open, reveal, reveal_progress) = scope.run(|| {
            (
                signal(options),
                signal(clean),
                signal(DockRect::ZERO),
                signal(GridSolution::default()),
                signal(None::<ActiveDrag>),
                signal(0u64),
                signal(None::<(Surface, String, [f32; 2])>),
                signal(None::<Reveal>),
                signal(0.0f32),
            )
        });
        let dock = Self {
            inner: Rc::new(DockInner {
                scope,
                options: options_sig,
                state: state_sig,
                root_bounds,
                solution,
                popout_bounds: RefCell::new(BTreeMap::new()),
                popout_solutions,
                drag,
                ghost_pos,
                pending_drag: RefCell::new(None),
                sash_drag: RefCell::new(None),
                floating_resize: RefCell::new(None),
                history: RefCell::new(History::new(history_limit)),
                history_rev,
                next_listener_id: Cell::new(0),
                listeners: RefCell::new(DockListeners::default()),
                hosts: RefCell::new(BTreeMap::new()),
                prev_splits: RefCell::new(BTreeMap::new()),
                popout_prev_splits: RefCell::new(BTreeMap::new()),
                before_close: RefCell::new(None),
                can_drop: RefCell::new(None),
                tab_rects: RefCell::new(BTreeMap::new()),
                bar_rects: RefCell::new(BTreeMap::new()),
                tab_scrolls: RefCell::new(BTreeMap::new()),
                tab_focus: RefCell::new(BTreeMap::new()),
                tab_focus_gen: RefCell::new(BTreeMap::new()),
                tab_scroll_gen: RefCell::new(BTreeMap::new()),
                tab_menu_open,
                group_motion: Cell::new(Duration::ZERO),
                reveal,
                reveal_progress,
                tab_follow,
                tab_shifts,
                edge_scroll: Cell::new(None),
                main_window: RefCell::new(None),
                main_size: Cell::new([0.0, 0.0]),
                main_window_origin_override: Cell::new(None),
                popout_windows: RefCell::new(BTreeMap::new()),
            }),
        };
        dock.sync_hosts_initial();
        dock.recompute_solution();
        dock
    }

    // ── 读取与查询（响应式）──────────────────────────────────────────────────

    /// 读取当前完整布局快照（在响应式闭包内调用会自动订阅布局变化）。
    pub fn layout(&self) -> LayoutState {
        self.inner.state.get()
    }

    /// 非订阅地读取当前布局快照。
    pub fn layout_untracked(&self) -> LayoutState {
        self.inner.state.get_untracked()
    }

    /// 读取当前工作台配置（响应式）。
    pub fn options(&self) -> DockOptions {
        self.inner.options.get()
    }

    /// 读取当前主网格像素求解结果（响应式）。
    pub fn grid_solution(&self) -> GridSolution {
        self.inner.solution.get()
    }

    /// 读取指定独立窗口的当前像素求解结果（响应式）。
    pub fn popout_solution(&self, window_id: &str) -> Option<GridSolution> {
        self.inner.popout_solutions.with(|m| m.get(window_id).cloned())
    }

    /// 查询指定组当前所属的独立窗口 ID（在主网格或浮动窗口里时返回 `None`）。
    pub fn window_of_group(&self, group_id: &str) -> Option<String> {
        self.inner.state.with(|s| ops::window_of(s, group_id).map(|w| w.id.clone()))
    }

    /// 为指定容器尺寸离线求解主网格矩形（适合测试或导出计算）。
    pub fn solve_for(&self, size: DockSize) -> GridSolution {
        let layout = self.inner.state.get_untracked();
        let opts = self.inner.options.get_untracked();
        solver::solve_grid_with_tab_width(
            &layout,
            size,
            opts.limits,
            opts.single_tab_header,
            opts.tab_position,
            opts.vertical_tab_width,
            group_border_inset(&opts),
        )
    }

    /// 当前是否没有任何面板（响应式）。
    pub fn is_empty(&self) -> bool {
        self.inner.state.with(|s| s.panels.is_empty())
    }

    /// 指定面板是否存在（响应式）。
    pub fn has_panel(&self, id: &str) -> bool {
        self.inner.state.with(|s| s.panels.contains_key(id))
    }

    /// 当前所有面板 ID 列表（响应式）。
    pub fn panel_ids(&self) -> Vec<String> {
        self.inner.state.with(|s| s.panels.keys().cloned().collect())
    }

    /// 当前活动组的前景面板 ID（响应式）。
    pub fn active_panel(&self) -> Option<String> {
        self.inner.state.with(|s| ops::active_panel_of(s).map(str::to_owned))
    }

    /// 当前活动组 ID（响应式）。
    pub fn active_group(&self) -> Option<String> {
        self.inner.state.with(|s| s.active_group.clone())
    }

    /// 当前最大化的主网格组 ID（响应式）。
    pub fn maximized_group(&self) -> Option<String> {
        self.inner.state.with(|s| s.maximized.clone())
    }

    /// 是否可以撤销（响应式，可直接绑定撤销按钮的 `.disabled(..)`）。
    pub fn can_undo(&self) -> bool {
        let _ = self.inner.history_rev.get();
        self.inner.history.borrow().can_undo()
    }

    /// 是否可以重做（响应式，可直接绑定重做按钮的 `.disabled(..)`）。
    pub fn can_redo(&self) -> bool {
        let _ = self.inner.history_rev.get();
        self.inner.history.borrow().can_redo()
    }

    /// 获取指定面板的操作句柄；面板不存在时返回 `None`。
    pub fn panel(&self, id: &str) -> Option<PanelHandle> {
        self.has_panel(id).then(|| PanelHandle::new(self.clone(), id.to_owned()))
    }

    /// 获取指定组的操作句柄；组不存在时返回 `None`。
    pub fn group(&self, id: &str) -> Option<GroupHandle> {
        self.inner.state.with(|s| ops::find_group(s, id).is_some()).then(|| GroupHandle::new(self.clone(), id.to_owned()))
    }

    /// 列出全部面板组的操作句柄（网格组 → 浮动组 → 弹出窗口组）。
    pub fn all_groups(&self) -> Vec<GroupHandle> {
        self.inner.state.with(|s| {
            ops::all_groups(s)
                .into_iter()
                .map(|g| GroupHandle::new(self.clone(), g.id.clone()))
                .collect()
        })
    }

    /// 查询单个面板在当前工作台中的内容尺寸（逻辑像素）。
    pub fn panel_size(&self, id: &str) -> DockSize {
        self.inner.state.with(|layout| {
            let entry = ops::locate_panel(layout, id)?;
            self.inner.options.with(|opts| {
                let content = |solution: &GridSolution| crate::interaction::located_rect(layout, solution, opts, entry);
                match entry.owner {
                    ops::Owner::Popout(window) => self.inner.popout_solutions.with(|all| {
                        if let Some(solution) = all.get(&window.id) {
                            content(solution)
                        } else {
                            self.inner.solution.with(content)
                        }
                    }),
                    _ => self.inner.solution.with(content),
                }
            })
        }).map_or(DockSize::ZERO, |rect| rect.size())
    }

    // ── 动态修改运行期配置 ───────────────────────────────────────────────────

    /// 动态修改工作台配置（会立即刷新布局求解与视图）。
    pub fn update_options(&self, f: impl FnOnce(&mut DockOptions)) {
        self.inner.options.update(f);
        self.recompute_solution();
    }

    /// 当前是否处于全局布局锁定模式（响应式）。
    pub fn is_locked(&self) -> bool {
        self.inner.options.with(|o| o.locked)
    }

    pub(crate) fn is_locked_untracked(&self) -> bool {
        self.inner.options.with_untracked(|o| o.locked)
    }

    /// 切换全局布局锁定模式（进入锁定时会自动取消进行中的拖拽、分隔条拖动或浮窗缩放手势）。
    pub fn set_locked(&self, locked: bool) {
        if locked {
            self.cancel_drag();
            self.cancel_sash_drag();
            self.cancel_floating_resize();
            *self.inner.pending_drag.borrow_mut() = None;
        }
        self.update_options(|o| o.locked = locked);
    }

    /// 覆盖主窗口内容区左上角在屏幕上的位置（逻辑像素），用于无头测试环境或自定义宿主自行管理窗口坐标的场景；
    /// 跨窗口拖动与独立窗口弹出均据此在屏幕坐标与主工作台坐标之间换算。传 `None` 恢复为向系统窗口句柄实时查询。
    pub fn set_main_window_origin(&self, origin: Option<[f32; 2]>) {
        self.inner.main_window_origin_override.set(origin);
    }

    // ── 布局变更操作 ─────────────────────────────────────────────────────────

    /// 整体替换当前布局（如从持久化恢复或切换工作区），同时清空撤销历史。
    pub fn set_layout(&self, layout: LayoutState) {
        self.set_layout_inner(layout, false);
    }

    /// 整体替换当前布局但不触发 `on_change` 事件，同时清空撤销历史。
    pub fn set_layout_silent(&self, layout: LayoutState) {
        self.set_layout_inner(layout, true);
    }

    fn set_layout_inner(&self, layout: LayoutState, silent: bool) {
        self.clear_history();
        let clean = ops::sanitize(layout, false);
        self.commit(clean, silent, false);
    }

    /// 添加面板（同 ID 已存在则直接激活）。
    pub fn add_panel(&self, panel: PanelState, placement: Option<DockPlacement>) {
        let next = self.inner.state.with_untracked(|layout| ops::add_panel(layout, panel, placement));
        self.commit(next, false, true);
    }

    /// 立即移除面板（跳过关闭守卫）。
    pub fn remove_panel(&self, id: &str) {
        let next = self.inner.state.with_untracked(|layout| ops::remove_panel(layout, id));
        self.commit(next, false, true);
    }

    /// 按用户关闭流程关闭面板：依次询问该面板自身的 `on_before_close` 与全局 `before_close`，
    /// 任一返回 `false` 或工作台处于锁定模式即取消关闭。返回是否实际关闭。
    pub fn close_panel(&self, id: &str) -> bool {
        if self.is_locked_untracked() {
            return false;
        }
        let Some(panel) = self.inner.state.with_untracked(|s| s.panels.get(id).cloned()) else {
            return false;
        };
        let guards: Vec<CloseGuardFn> = self
            .inner
            .hosts
            .borrow()
            .get(id)
            .map(|h| h.guards.values().cloned().collect())
            .unwrap_or_default();
        for guard in guards {
            if !guard() {
                return false;
            }
        }
        let global = self.inner.before_close.borrow().clone();
        if let Some(check) = global
            && !check(&panel)
        {
            return false;
        }
        self.remove_panel(id);
        true
    }

    /// 逐个按关闭流程关闭多个面板，返回是否全部成功关闭。
    pub fn close_panels(&self, ids: &[String]) -> bool {
        let mut all = true;
        for id in ids {
            if !self.close_panel(id) {
                all = false;
            }
        }
        all
    }

    /// 移动单个面板到指定位置。
    pub fn move_panel(&self, id: &str, placement: DockPlacement) {
        let next = self.inner.state.with_untracked(|layout| ops::move_panel(layout, id, &placement));
        self.commit(next, false, true);
    }

    /// 移动整个面板组到指定位置。
    pub fn move_group(&self, id: &str, placement: DockPlacement) {
        let next = self.inner.state.with_untracked(|layout| ops::move_group(layout, id, &placement));
        self.commit(next, false, true);
    }

    /// 局部更新面板属性或自定义参数。
    pub fn update_panel(&self, id: &str, patch: PanelPatch) {
        let next = self.inner.state.with_untracked(|layout| ops::update_panel(layout, id, &patch));
        self.commit(next, false, true);
    }

    /// 激活指定面板（切到组前景并提亮/置顶所在组）。
    pub fn set_active_panel(&self, id: &str) {
        let next = self.inner.state.with_untracked(|layout| {
            if layout.active_group.as_deref().is_some_and(|g| ops::front_group(layout, g)) && ops::active_panel_of(layout) == Some(id) { return None; }
            Some(ops::set_active_panel(layout, id))
        });
        if let Some(next) = next { self.commit(next, false, false); }
    }

    /// 激活指定组（若是浮动组则提至最顶层）。
    pub fn set_active_group(&self, id: &str) {
        let next = self.inner.state.with_untracked(|layout| {
            if ops::front_group(layout, id) { return None; }
            Some(ops::set_active_group(layout, id))
        });
        if let Some(next) = next { self.commit(next, false, false); }
    }

    /// 将整组转为浮动窗口（不传矩形时按当前组位置自动计算）。
    pub fn float_group(&self, id: &str, rect: Option<DockRect>) {
        if !self.can_float_group(id) {
            return;
        }
        let target = rect.unwrap_or_else(|| self.default_float_rect(id));
        let next = self.inner.state.with_untracked(|layout| ops::float_group(layout, id, target));
        self.commit(next, false, true);
    }

    /// 将单个面板单独浮出。
    pub fn float_panel(&self, id: &str, rect: Option<DockRect>) {
        let layout = self.inner.state.get_untracked();
        let Some(panel) = layout.panels.get(id) else { return };
        let Some(group) = ops::group_of_panel(&layout, id) else { return };
        if !panel.floatable {
            return;
        }
        let target = rect.unwrap_or_else(|| self.default_float_rect(&group.id));
        let next = ops::move_panel(&layout, id, &DockPlacement::Float(target));
        self.commit(next, false, true);
    }

    /// 将整组弹出为独立系统窗口。
    pub fn popout_group(&self, id: &str, rect: Option<DockRect>) {
        if !self.inner.options.get_untracked().allows_popouts || !self.can_float_group(id) {
            return;
        }
        let target = rect.unwrap_or_else(|| self.default_popout_rect(id));
        let next = self.inner.state.with_untracked(|layout| ops::popout_group(layout, id, target));
        self.commit(next, false, true);
    }

    /// 将单个面板弹出为独立系统窗口。
    pub fn popout_panel(&self, id: &str, rect: Option<DockRect>) {
        if !self.inner.options.get_untracked().allows_popouts {
            return;
        }
        let layout = self.inner.state.get_untracked();
        let Some(panel) = layout.panels.get(id) else { return };
        let Some(group) = ops::group_of_panel(&layout, id) else { return };
        if !panel.floatable {
            return;
        }
        let target = rect.unwrap_or_else(|| self.default_popout_rect(&group.id));
        let next = ops::move_panel(&layout, id, &DockPlacement::Popout(target));
        self.commit(next, false, true);
    }

    /// 将浮动或弹出窗口中的组停靠回主网格边缘。
    pub fn dock_group(&self, id: &str, side: Side) {
        let root = self.inner.root_bounds.get_untracked();
        let preferred = self.inner.options.get_untracked().dock_size;
        let share = if root.is_empty() { 0.35 } else { share_of(DockRect::new(0.0, 0.0, root.width, root.height), side, preferred) };
        let next = self.inner.state.with_untracked(|layout| ops::dock_group(layout, id, side, Some(share)));
        self.commit(next, false, true);
    }

    /// 将整个独立窗口的分割树完整停靠回主网格边缘（保留该独立窗口内的分屏结构）。
    pub fn dock_window(&self, window_id: &str, side: Side) {
        let root = self.inner.root_bounds.get_untracked();
        let preferred = self.inner.options.get_untracked().dock_size;
        let share = if root.is_empty() { 0.35 } else { share_of(DockRect::new(0.0, 0.0, root.width, root.height), side, preferred) };
        let next = self.inner.state.with_untracked(|layout| ops::dock_window(layout, window_id, side, Some(share)));
        self.commit(next, false, true);
    }

    /// 隐藏或恢复主网格中的组。
    pub fn set_group_hidden(&self, id: &str, hidden: bool) {
        let next = self.inner.state.with_untracked(|layout| ops::set_group_hidden(layout, id, hidden));
        if self.inner.state.with_untracked(|layout| *layout != next) {
            self.begin_reveal(id, hidden, &next);
        }
        self.commit(next, false, true);
    }

    fn begin_reveal(&self, id: &str, hidden: bool, next: &LayoutState) {
        let from = aureole::untracked(|| self.shown_groups());
        // 只有右侧、底部的组能靠相邻组的边缘盖住。其余组的起点也要移动时直接到位，避免内容横着滑过屏幕
        let new = self.solve_grid(next);
        let anchored = from.iter().all(|g| new.group(&g.id).is_none_or(|n| n.rect.x == g.rect.x && n.rect.y == g.rect.y));
        if self.inner.group_motion.get().is_zero() || !anchored || aureole::untracked(aureole::is_motion_reduced) {
            self.inner.reveal.set(None);
            return;
        }
        let leaving = if hidden { from.iter().find(|g| g.id == id).cloned() } else { None };
        self.inner.reveal_progress.set(0.0);
        self.inner.reveal.set(Some(Reveal { group: id.to_owned(), from, leaving }));
    }

    /// 主网格此刻画出来的各组矩形（响应式）。没有过渡时就是求解结果
    pub(crate) fn shown_groups(&self) -> Vec<SolvedGroup> {
        let mut groups = self.inner.solution.with(|s| s.groups.clone());
        self.inner.reveal.with(|r| {
            let Some(r) = r else { return };
            let t = self.inner.reveal_progress.get();
            for g in groups.iter_mut().filter(|g| g.id != r.group) {
                if let Some(old) = r.from.iter().find(|o| o.id == g.id) {
                    let mix = |to: &mut DockRect, from: DockRect| {
                        to.width = from.width + (to.width - from.width) * t;
                        to.height = from.height + (to.height - from.height) * t;
                    };
                    mix(&mut g.rect, old.rect);
                    mix(&mut g.content, old.content);
                    if let (Some(to), Some(from)) = (&mut g.header, old.header) {
                        mix(to, from);
                    }
                }
            }
            groups.extend(r.leaving.clone().filter(|l| !groups.iter().any(|g| g.id == l.id)));
        });
        groups
    }

    /// 最大化主网格组。
    pub fn maximize_group(&self, id: &str) {
        let next = self.inner.state.with_untracked(|layout| ops::set_maximized(layout, Some(id)));
        self.commit(next, false, true);
    }

    /// 还原最大化的主网格组（没有最大化的组时什么也不做）。
    pub fn restore_maximized(&self) {
        let next = self.inner.state.with_untracked(|layout| ops::set_maximized(layout, None));
        self.commit(next, false, true);
    }

    /// 切换指定主网格组的最大化 / 还原。
    pub fn toggle_maximize(&self, id: &str) {
        if self.inner.state.with_untracked(|s| s.maximized.as_deref() == Some(id)) {
            self.restore_maximized();
        } else {
            self.maximize_group(id);
        }
    }

    /// 设置分割节点各子项的比例份额。
    pub fn set_split_sizes(&self, split_id: &str, sizes: &[f32]) {
        let next = self.inner.state.with_untracked(|layout| ops::set_sizes(layout, split_id, sizes));
        self.commit(next, false, true);
    }

    /// 撤销上一步实质性布局改动。
    pub fn undo(&self) -> bool {
        let current = self.inner.state.get_untracked();
        let prev = self.inner.history.borrow_mut().undo(current);
        if let Some(previous) = prev {
            self.bump_history();
            self.commit(previous, false, false);
            true
        } else {
            false
        }
    }

    /// 重做一步已撤销的布局改动。
    pub fn redo(&self) -> bool {
        let current = self.inner.state.get_untracked();
        let next = self.inner.history.borrow_mut().redo(current);
        if let Some(restored) = next {
            self.bump_history();
            self.commit(restored, false, false);
            true
        } else {
            false
        }
    }

    /// 清空撤销 / 重做历史栈。
    pub fn clear_history(&self) {
        self.inner.history.borrow_mut().clear();
        self.bump_history();
    }

    // ── JSON 持久化便捷方法 ──────────────────────────────────────────────────

    /// 将当前布局序列化为易读 JSON 字符串。
    pub fn to_json_pretty(&self) -> String {
        self.inner.state.with_untracked(codec::layout_to_json_pretty)
    }

    /// 将当前布局序列化为紧凑 JSON 字符串。
    pub fn to_json(&self) -> String {
        self.inner.state.with_untracked(codec::layout_to_json)
    }

    /// 从 JSON 字符串解析并应用布局（弹出窗口默认降级为浮动窗口以免重启时突发多个系统窗）。
    pub fn load_json(&self, json: &str) -> Result<(), CodecError> {
        self.load_json_with(json, true)
    }

    /// 从 JSON 解析并应用布局，指定是否将弹出窗口恢复为浮动窗口。
    pub fn load_json_with(&self, json: &str, popouts_as_floating: bool) -> Result<(), CodecError> {
        let layout = codec::layout_from_json_with(json, popouts_as_floating)?;
        self.set_layout(layout);
        Ok(())
    }

    // ── 守卫与钩子登记 ───────────────────────────────────────────────────────

    /// 设置全局关闭前守卫：返回 `false` 时阻止面板关闭。
    pub fn set_before_close(&self, guard: impl Fn(&PanelState) -> bool + 'static) {
        *self.inner.before_close.borrow_mut() = Some(Rc::new(guard));
    }

    /// 设置全局拖放合法性判定回调：返回 `false` 时禁止落在该目标位置。
    pub fn set_can_drop(&self, check: impl Fn(&DropContext<'_>) -> bool + 'static) {
        *self.inner.can_drop.borrow_mut() = Some(Rc::new(check));
    }

    // ── 内部协调方法（供 view / drag / popout 使用）──────────────────────────

    pub(crate) fn can_float_group(&self, group_id: &str) -> bool {
        self.inner.state.with_untracked(|s| {
            let Some(group) = ops::find_group(s, group_id) else {
                return false;
            };
            !group.panels.is_empty() && group.panels.iter().all(|id| s.panels.get(id).is_some_and(|p| p.floatable))
        })
    }

    pub(crate) fn permits_drop(&self, dragged: &[PanelState], source_group: Option<&str>, target: &DockPlacement) -> bool {
        let Some(check) = self.inner.can_drop.borrow().clone() else {
            return true;
        };
        let layout = self.inner.state.get_untracked();
        let ctx = DropContext { panels: dragged, source_group, target, layout: &layout };
        check(&ctx)
    }

    pub(crate) fn commit(&self, next: LayoutState, silent: bool, record: bool) {
        let Some(previous) = self.inner.state.with_untracked(|s| (s != &next).then(|| s.clone())) else { return };
        if record && !ops::same_substance(&previous, &next) {
            self.inner.history.borrow_mut().record(previous.clone());
            self.bump_history();
        }
        self.inner.state.set(next.clone());
        self.recompute_solution();
        self.announce(&previous, &next, silent);
    }

    // ── 无头交互层与宿主绑定（DockView 与自定义工作台共用）──────────────────

    /// 一次完整手势（例如标签栏内拖动重排、分隔线拖动、浮动窗拖动/缩放）结束时，
    /// 一次性记录单条撤销点并分发事件；`committed == false` 时还原布局且不入撤销栈。
    pub fn finish_gesture_commit(&self, before: LayoutState, next: LayoutState, committed: bool) {
        if committed && !ops::same_substance(&before, &next) {
            self.inner.history.borrow_mut().record(before.clone());
            self.bump_history();
        }
        let current = self.inner.state.get_untracked();
        if next != current {
            self.inner.state.set(next.clone());
            self.recompute_solution();
            if committed {
                self.announce(&before, &next, false);
            } else {
                self.sync_panel_host_states(&next);
            }
        } else if committed && next != before {
            self.announce(&before, &next, false);
        }
    }

    /// 手势拖动中的即时预览写入（更新布局与像素求解，但不入撤销栈、不触发 `on_change`）。
    pub fn preview_commit(&self, next: LayoutState) {
        let current = self.inner.state.get_untracked();
        if current == next {
            return;
        }
        self.inner.state.set(next);
        self.recompute_solution();
    }

    /// 回写主工作台根容器在主窗口中的几何矩形（窗口逻辑坐标），驱动布局求解、`keeps_size` 适配与面板 `on_resize`。
    pub fn set_root_bounds(&self, rect: DockRect) {
        let old = self.inner.root_bounds.get_untracked();
        if (old.x - rect.x).abs() < 0.25
            && (old.y - rect.y).abs() < 0.25
            && (old.width - rect.width).abs() < 0.25
            && (old.height - rect.height).abs() < 0.25
        {
            return;
        }
        self.inner.root_bounds.set(rect);
        let opts = self.inner.options.get_untracked();
        let layout = self.inner.state.get_untracked();
        let provisional = solver::solve_grid_with_tab_width(
            &layout,
            rect.size(),
            opts.limits,
            opts.single_tab_header,
            opts.tab_position,
            opts.vertical_tab_width,
            group_border_inset(&opts),
        );

        let prev_splits = self.inner.prev_splits.borrow().clone();
        let adapted = if !prev_splits.is_empty() && !rect.is_empty() {
            solver::adapt_layout_for_resize_for(
                &layout,
                &prev_splits,
                &provisional.splits,
                opts.limits,
                opts.single_tab_header,
                opts.tab_position,
                opts.tab_bar_extent(),
            )
        } else {
            None
        };

        if let Some(next_layout) = adapted {
            self.inner.state.set(next_layout.clone());
            let final_sol = solver::solve_grid_with_tab_width(
                &next_layout,
                rect.size(),
                opts.limits,
                opts.single_tab_header,
                opts.tab_position,
                opts.vertical_tab_width,
                group_border_inset(&opts),
            );
            *self.inner.prev_splits.borrow_mut() = final_sol.splits.clone();
            self.inner.solution.set(final_sol);
            self.emit_panel_sizes(&next_layout);
        } else {
            *self.inner.prev_splits.borrow_mut() = provisional.splits.clone();
            self.inner.solution.set(provisional);
            self.emit_panel_sizes(&layout);
        }
    }

    /// 回写指定独立系统窗口内工作台根容器的几何矩形（窗口逻辑坐标），驱动该独立窗的布局求解与 `keeps_size` 适配。
    pub fn set_popout_bounds(&self, window_id: &str, rect: DockRect) {
        let old = self.inner.popout_bounds.borrow().get(window_id).copied().unwrap_or(DockRect::ZERO);
        if (old.x - rect.x).abs() < 0.25
            && (old.y - rect.y).abs() < 0.25
            && (old.width - rect.width).abs() < 0.25
            && (old.height - rect.height).abs() < 0.25
        {
            return;
        }
        self.inner.popout_bounds.borrow_mut().insert(window_id.to_owned(), rect);
        let opts = self.inner.options.get_untracked();
        let layout = self.inner.state.get_untracked();
        let Some(window) = layout.popouts.iter().find(|w| w.id == window_id) else {
            return;
        };
        let provisional = solver::solve_popout_with_tab_width(
            window,
            rect.size(),
            &layout,
            opts.limits,
            opts.single_tab_header,
            opts.tab_position,
            opts.vertical_tab_width,
            group_border_inset(&opts),
        );
        let prev_splits = self.inner.popout_prev_splits.borrow().get(window_id).cloned().unwrap_or_default();
        let adapted = if !prev_splits.is_empty() && !rect.is_empty() {
            solver::adapt_layout_for_resize_for(
                &layout,
                &prev_splits,
                &provisional.splits,
                opts.limits,
                opts.single_tab_header,
                opts.tab_position,
                opts.tab_bar_extent(),
            )
        } else {
            None
        };
        if let Some(next_layout) = adapted {
            self.inner.state.set(next_layout.clone());
            let final_sol = next_layout
                .popouts
                .iter()
                .find(|w| w.id == window_id)
                .map(|w| {
                    solver::solve_popout_with_tab_width(
                        w,
                        rect.size(),
                        &next_layout,
                        opts.limits,
                        opts.single_tab_header,
                        opts.tab_position,
                        opts.vertical_tab_width,
                        group_border_inset(&opts),
                    )
                })
                .unwrap_or(provisional);
            self.inner.popout_prev_splits.borrow_mut().insert(window_id.to_owned(), final_sol.splits.clone());
            self.inner.popout_solutions.update(|m| {
                m.insert(window_id.to_owned(), final_sol);
            });
            self.emit_panel_sizes(&next_layout);
        } else {
            self.inner.popout_prev_splits.borrow_mut().insert(window_id.to_owned(), provisional.splits.clone());
            self.inner.popout_solutions.update(|m| {
                m.insert(window_id.to_owned(), provisional);
            });
            self.emit_panel_sizes(&layout);
        }
    }

    /// 同步主工作台所在窗口的整体内容区尺寸（逻辑像素），用于区分「指针落在工具栏/侧栏」与「指针已拖出整个主窗口」。
    pub fn set_main_window_size(&self, size: [f32; 2]) {
        self.inner.main_size.set(size);
    }

    /// 上报单个标签在其所在窗口中的布局矩形（窗口逻辑坐标），供标签栏内滑行重排与跨组插入定位使用。
    pub fn report_tab_bounds(&self, _group_id: &str, panel_id: &str, rect: DockRect) {
        if !rect.is_empty() {
            self.inner.tab_rects.borrow_mut().insert(panel_id.to_owned(), rect);
        }
    }

    /// 上报面板组标题栏在其所在窗口中的布局矩形（窗口逻辑坐标），供标签撕出阈值判定与落点命中使用。
    pub fn report_header_bounds(&self, group_id: &str, rect: DockRect) {
        if !rect.is_empty() {
            self.inner.bar_rects.borrow_mut().insert(group_id.to_owned(), rect);
        }
    }

    /// 启动一次统一拖放会话（单标签、整组或外部拖入面板），`pointer` 为 `surface` 窗口坐标。
    ///
    /// 返回是否成功启动（例如面板不可拖动或不存在时返回 `false`）。
    /// 拖动过程中持续调用 [`Self::update_drag`]，松手调用 [`Self::end_drag`]，取消调用 [`Self::cancel_drag`]。
    pub fn begin_drag(&self, subject: DragSubject, surface: Surface, pointer: [f32; 2]) -> bool {
        drag::settle_stale(self, None);
        drag::begin_session(self, surface, subject, pointer, pointer)
    }

    /// 按指针最新位置（`surface` 窗口坐标）推进当前拖放会话，更新标签让位、落点预览、跟手浮标或撕出独立窗口状态。
    pub fn update_drag(&self, surface: &Surface, pointer: [f32; 2]) {
        drag::steer::steer_on(self, surface, pointer);
    }

    /// 结束当前拖放会话并将被拖对象落到当前命中的落点（仅记一条撤销记录）。
    pub fn end_drag(&self) {
        drag::finish(self, true);
    }

    /// 取消当前拖放会话并完整还原拖拽前布局（例如按下 `Escape`）；若当前确有进行中的拖拽则返回 `true`。
    pub fn cancel_drag(&self) -> bool {
        drag::cancel_active_drag(self)
    }

    /// 结算上一次因系统未送达松手事件而残留的拖拽（通常在根容器捕获到新的指针按下时调用）。
    pub fn settle_stale_drag(&self, pressed_in: Option<&Surface>) {
        drag::settle_stale(self, pressed_in);
    }

    /// 读取当前拖拽会话的只读快照（响应式），供自定义界面渲染预览框、插入线、跟手浮标与标签淡化态。
    pub fn drag_state(&self) -> Option<DragSnapshot> {
        self.inner.drag.with(|d| d.as_ref().map(ActiveDrag::to_snapshot))
    }

    /// 当前拖拽是否处于「降级拖出为独立窗口」预览态（例如 Wayland 下拖出窗口外缘、松手后弹出独立窗）。
    pub fn is_pending_popout_drag(&self) -> bool {
        self.inner.drag.with(|d| d.as_ref().is_some_and(|s| s.pending_popout.is_some()))
    }

    /// 读取当前跟手浮标应当渲染的窗口与窗口坐标（响应式，仅追踪高频位置信号，避免重绘整棵视图树）。
    pub fn ghost_position(&self) -> Option<(Surface, [f32; 2])> {
        self.inner.ghost_pos.get()
    }

    /// 读取标签栏内跟手拖动的 `(面板 ID, 水平平移像素)`（响应式）。
    pub fn tab_follow(&self) -> Option<(String, f32)> {
        self.inner.tab_follow.get()
    }

    /// 读取标签栏内为被拖标签让位的各邻居面板水平偏移表（响应式）。
    pub fn tab_shifts(&self) -> BTreeMap<String, f32> {
        self.inner.tab_shifts.get()
    }

    /// 按主轴像素位移一次性调整指定分隔条两侧比例，并记录一条撤销历史。
    pub fn resize_sash(&self, sash_key: &str, delta: f32) -> bool {
        if self.is_locked_untracked() {
            return false;
        }
        let Some(sash) = self.find_sash(sash_key) else {
            return false;
        };
        let layout = self.layout_untracked();
        let Some(sizes) = solver::resize_sash_shares(&layout, &sash, delta) else {
            return false;
        };
        let next = ops::set_sizes(&layout, &sash.split_id, &sizes);
        self.commit(next, false, true);
        true
    }

    /// 开始拖动指定分隔条（记录拖动起点快照，配合 [`Self::update_sash_drag`] / [`Self::end_sash_drag`] 整次手势仅入一次撤销栈）。
    pub fn begin_sash_drag(&self, sash_key: &str) -> bool {
        if self.is_locked_untracked() {
            return false;
        }
        let Some(sash) = self.find_sash(sash_key) else {
            return false;
        };
        let layout = self.layout_untracked();
        *self.inner.sash_drag.borrow_mut() = Some((layout, sash));
        true
    }

    /// 在分隔条拖动过程中按相对手势起点的主轴像素位移即时预览调整比例（不入撤销栈）。
    pub fn update_sash_drag(&self, sash_key: &str, delta: f32) -> bool {
        if self.is_locked_untracked() {
            return false;
        }
        let next = {
            let guard = self.inner.sash_drag.borrow();
            let Some((before, sash)) = guard.as_ref() else {
                return false;
            };
            if sash.key != sash_key {
                return false;
            }
            let Some(sizes) = solver::resize_sash_shares(before, sash, delta) else {
                return false;
            };
            ops::set_sizes(before, &sash.split_id, &sizes)
        };
        without_animation(|| self.preview_commit(next));
        true
    }

    /// 结束分隔条拖动，将本次手势合并为单条撤销记录并触发布局变更通知。
    pub fn end_sash_drag(&self) {
        if let Some((before, _)) = self.inner.sash_drag.borrow_mut().take() {
            let current = self.layout_untracked();
            self.finish_gesture_commit(before, current, true);
        }
    }

    /// 取消分隔条拖动并还原到拖动前布局（不入撤销栈）。
    pub fn cancel_sash_drag(&self) {
        if let Some((before, _)) = self.inner.sash_drag.borrow_mut().take() {
            self.finish_gesture_commit(before.clone(), before, false);
        }
    }

    /// 将指定浮动窗口移动到工作台局部坐标 `position`（自动钳制在容器可见范围内，并记录一条撤销历史）。
    pub fn move_floating(&self, group_id: &str, position: [f32; 2]) -> bool {
        if self.is_locked_untracked() {
            return false;
        }
        let current = self.layout_untracked();
        let Some(rect) = current.floating.iter().find(|f| f.group.id == group_id).map(|f| f.rect) else {
            return false;
        };
        let root = self.inner.root_bounds.get_untracked();
        let (x, y) = if root.is_empty() {
            (position[0], position[1])
        } else {
            (
                position[0].clamp((48.0 - rect.width).min(0.0), (root.width - 48.0).max(0.0)),
                position[1].clamp(0.0, (root.height - 28.0).max(0.0)),
            )
        };
        let next = ops::set_detached_rect(&current, group_id, DockRect::new(x, y, rect.width, rect.height));
        self.commit(next, false, true);
        true
    }

    /// 按指定方向与像素位移一次性缩放浮动窗口（受最小/最大尺寸与容器边界约束，并记录一条撤销历史）。
    pub fn resize_floating(&self, group_id: &str, edge: ResizeEdge, delta: [f32; 2]) -> bool {
        if self.is_locked_untracked() {
            return false;
        }
        let current = self.layout_untracked();
        let Some(origin) = current.floating.iter().find(|f| f.group.id == group_id).map(|f| f.rect) else {
            return false;
        };
        let root = self.inner.root_bounds.get_untracked();
        let opts = self.inner.options.get_untracked();
        let (min_size, max_size) = floating_size_bounds(&current, &opts, group_id);
        let next_rect = crate::interaction::resize_floating_rect_clamped(origin, edge, delta, min_size, max_size, root.size());
        let next = ops::set_detached_rect(&current, group_id, next_rect);
        self.commit(next, false, true);
        true
    }

    /// 开始拖动缩放指定浮动窗口（自动提至顶层并记录起点快照，整次手势仅记一条撤销记录）。
    pub fn begin_floating_resize(&self, group_id: &str) -> bool {
        if self.is_locked_untracked() {
            return false;
        }
        self.set_active_group(group_id);
        let layout = self.layout_untracked();
        let Some(entry) = layout.floating.iter().find(|f| f.group.id == group_id) else {
            return false;
        };
        *self.inner.floating_resize.borrow_mut() = Some((group_id.to_owned(), layout.clone(), entry.rect));
        true
    }

    /// 在浮动窗口缩放拖动过程中，按相对手势起点的 `[dx, dy]` 位移即时预览更新尺寸（不入撤销栈）。
    pub fn update_floating_resize(&self, group_id: &str, edge: ResizeEdge, delta: [f32; 2]) -> bool {
        if self.is_locked_untracked() {
            return false;
        }
        let origin = {
            let guard = self.inner.floating_resize.borrow();
            let Some((gid, _, rect)) = guard.as_ref() else {
                return false;
            };
            if gid != group_id {
                return false;
            }
            *rect
        };
        let root = self.inner.root_bounds.get_untracked();
        let opts = self.inner.options.get_untracked();
        let current = self.layout_untracked();
        let (min_size, max_size) = floating_size_bounds(&current, &opts, group_id);
        let next_rect = crate::interaction::resize_floating_rect_clamped(origin, edge, delta, min_size, max_size, root.size());
        let next = ops::set_detached_rect(&current, group_id, next_rect);
        without_animation(|| self.preview_commit(next));
        true
    }

    /// 结束浮动窗口缩放手势并提交单条撤销记录。
    pub fn end_floating_resize(&self) {
        if let Some((_, before, _)) = self.inner.floating_resize.borrow_mut().take() {
            let current = self.layout_untracked();
            self.finish_gesture_commit(before, current, true);
        }
    }

    /// 取消浮动窗口缩放手势并还原到缩放前布局（不入撤销栈）。
    pub fn cancel_floating_resize(&self) {
        if let Some((_, before, _)) = self.inner.floating_resize.borrow_mut().take() {
            self.finish_gesture_commit(before.clone(), before, false);
        }
    }

    /// 根据当前快捷键配置（[`DockOptions::keys`]）解析键盘事件对应的标签动作；
    /// 在竖向标签栏（[`TabPosition::Left`] / [`TabPosition::Right`]）下同时响应 `ArrowDown`/`ArrowUp` 与 `Ctrl+Shift+ArrowUp/Down`。
    pub fn action_for_key(&self, event: &KeyEvent) -> Option<DockKeyAction> {
        self.inner.options.with_untracked(|o| {
            if let Some(action) = o.keys.action_of(event) {
                return Some(action);
            }
            if o.tab_position.is_vertical() {
                let plain = !event.modifiers.has_control()
                    && !event.modifiers.has_shift()
                    && !event.modifiers.has_alt()
                    && !event.modifiers.has_super();
                let ctrl_shift = event.modifiers.has_control()
                    && event.modifiers.has_shift()
                    && !event.modifiers.has_alt()
                    && !event.modifiers.has_super();
                return match &event.key {
                    Key::Named(NamedKey::ArrowDown) if plain && !o.keys.next.is_empty() => Some(DockKeyAction::Next),
                    Key::Named(NamedKey::ArrowUp) if plain && !o.keys.previous.is_empty() => Some(DockKeyAction::Previous),
                    Key::Named(NamedKey::ArrowUp) if ctrl_shift && !o.keys.move_left.is_empty() => Some(DockKeyAction::MoveLeft),
                    Key::Named(NamedKey::ArrowDown) if ctrl_shift && !o.keys.move_right.is_empty() => Some(DockKeyAction::MoveRight),
                    _ => None,
                };
            }
            None
        })
    }

    /// 在指定组的指定标签上分发键盘事件（支持切换、重排、激活、关闭与唤起上下文菜单）；
    /// 事件命中已配置的快捷键时返回 `true`。
    pub fn dispatch_tab_key(&self, group_id: &str, panel_id: &str, event: &KeyEvent) -> bool {
        let Some(action) = self.action_for_key(event) else {
            return false;
        };
        let layout = self.layout_untracked();
        let Some(group) = ops::find_group(&layout, group_id) else {
            return false;
        };
        let Some(index) = group.panels.iter().position(|id| id == panel_id) else {
            return false;
        };
        let last = group.panels.len().saturating_sub(1);
        let go = |to: usize| {
            if let Some(target) = group.panels.get(to.min(last)) {
                self.set_active_panel(target);
                self.focus_tab(target);
            }
        };

        let locked = self.is_locked_untracked();
        match action {
            DockKeyAction::Next => go((index + 1).min(last)),
            DockKeyAction::Previous => go(index.saturating_sub(1)),
            DockKeyAction::First => go(0),
            DockKeyAction::Last => go(last),
            DockKeyAction::MoveLeft => {
                if !locked && layout.panels.get(panel_id).is_some_and(|p| p.draggable) && index > 0 {
                    self.move_panel(panel_id, DockPlacement::tabs_at(&group.id, index - 1));
                    self.focus_tab(panel_id);
                }
            }
            DockKeyAction::MoveRight => {
                if !locked && layout.panels.get(panel_id).is_some_and(|p| p.draggable) && index < last {
                    self.move_panel(panel_id, DockPlacement::tabs_at(&group.id, index + 1));
                    self.focus_tab(panel_id);
                }
            }
            DockKeyAction::Activate => self.set_active_panel(panel_id),
            DockKeyAction::Close => {
                if !locked && layout.panels.get(panel_id).is_some_and(|p| p.closable) {
                    let next_focus = group
                        .panels
                        .get(index + 1)
                        .or_else(|| index.checked_sub(1).and_then(|i| group.panels.get(i)))
                        .cloned();
                    if self.close_panel(panel_id)
                        && let Some(next_id) = next_focus
                    {
                        self.focus_tab(&next_id);
                    }
                }
            }
            DockKeyAction::Menu => {
                let tab_pos = self.inner.options.with_untracked(|o| o.tab_position);
                let pos = self
                    .inner
                    .tab_rects
                    .borrow()
                    .get(panel_id)
                    .map(|r| match tab_pos {
                        TabPosition::Left => [r.right() + 2.0, r.y],
                        TabPosition::Right | TabPosition::Top | TabPosition::Bottom => [r.x, r.bottom() + 2.0],
                    })
                    .unwrap_or([24.0, 48.0]);
                self.open_tab_menu_at(panel_id, pos);
            }
        }
        true
    }

    /// 构建指定标签的默认上下文菜单（可在自定义工作台中直接使用或追加业务菜单项）。
    pub fn build_tab_menu(&self, group_id: &str, panel_id: &str) -> Menu {
        let belongs = self
            .inner
            .state
            .with_untracked(|s| ops::group_of_panel(s, panel_id).is_some_and(|g| g.id == group_id));
        if !belongs {
            return menu();
        }
        menus::build_tab_menu(self, panel_id, None)
    }

    /// 构建指定面板组标题栏的默认上下文菜单。
    pub fn build_group_menu(&self, group_id: &str) -> Menu {
        menus::build_group_menu(self, group_id, None)
    }

    /// 构建指定面板组的「全部标签」下拉切换菜单（当前前景标签自动带勾选标记）。
    pub fn build_overflow_menu(&self, group_id: &str) -> Menu {
        menus::build_overflow_menu(self, group_id)
    }

    fn find_sash(&self, sash_key: &str) -> Option<SolvedSash> {
        if let Some(sash) = self.inner.solution.with_untracked(|sol| sol.sashes.iter().find(|s| s.key == sash_key).cloned()) {
            return Some(sash);
        }
        self.inner.popout_solutions.with_untracked(|map| {
            map.values()
                .find_map(|sol| sol.sashes.iter().find(|s| s.key == sash_key).cloned())
        })
    }

    pub(crate) fn popout_bounds_of(&self, window_id: &str) -> DockRect {
        if let Some(r) = self.inner.popout_bounds.borrow().get(window_id).copied()
            && !r.is_empty()
        {
            return r;
        }
        self.inner
            .state
            .with_untracked(|s| s.popouts.iter().find(|w| w.id == window_id).map(|w| DockRect::new(0.0, 0.0, w.rect.width, w.rect.height)))
            .unwrap_or(DockRect::ZERO)
    }

    pub(crate) fn solution_of(&self, surface: &Surface) -> GridSolution {
        match surface {
            Surface::Main => self.inner.solution.get(),
            Surface::Popout(wid) => self.inner.popout_solutions.with(|m| m.get(wid).cloned().unwrap_or_default()),
        }
    }

    pub(crate) fn solution_of_untracked(&self, surface: &Surface) -> GridSolution {
        match surface {
            Surface::Main => self.inner.solution.get_untracked(),
            Surface::Popout(wid) => self.inner.popout_solutions.with_untracked(|m| m.get(wid).cloned().unwrap_or_default()),
        }
    }

    pub(crate) fn recompute_solution(&self) {
        self.inner.state.with_untracked(|layout| self.solve_layout(layout));
    }

    fn solve_grid(&self, layout: &LayoutState) -> GridSolution {
        let opts = self.inner.options.get_untracked();
        solver::solve_grid_with_tab_width(
            layout,
            self.inner.root_bounds.get_untracked().size(),
            opts.limits,
            opts.single_tab_header,
            opts.tab_position,
            opts.vertical_tab_width,
            group_border_inset(&opts),
        )
    }

    fn solve_layout(&self, layout: &LayoutState) {
        let opts = self.inner.options.get_untracked();
        let border = group_border_inset(&opts);
        let sol = self.solve_grid(layout);
        *self.inner.prev_splits.borrow_mut() = sol.splits.clone();
        self.inner.solution.set_if_changed(sol);

        let mut pop_sols = BTreeMap::new();
        let mut next_prev = BTreeMap::new();
        {
            let bounds = self.inner.popout_bounds.borrow();
            for window in &layout.popouts {
                let size = bounds.get(&window.id).copied().filter(|r| !r.is_empty()).map_or(window.rect.size(), |r| r.size());
                let wsol = solver::solve_popout_with_tab_width(
                    window,
                    size,
                    layout,
                    opts.limits,
                    opts.single_tab_header,
                    opts.tab_position,
                    opts.vertical_tab_width,
                    border,
                );
                next_prev.insert(window.id.clone(), wsol.splits.clone());
                pop_sols.insert(window.id.clone(), wsol);
            }
        }
        self.inner.popout_bounds.borrow_mut().retain(|id, _| pop_sols.contains_key(id));
        *self.inner.popout_prev_splits.borrow_mut() = next_prev;
        self.inner.popout_solutions.set_if_changed(pop_sols);
        self.emit_panel_sizes(layout);
    }

    pub(crate) fn default_float_rect(&self, group_id: &str) -> DockRect {
        let layout = self.inner.state.get_untracked();
        let root = self.inner.root_bounds.get_untracked();
        let opts = self.inner.options.get_untracked();
        let sol = self.inner.solution.get_untracked();
        let room_w = if root.width > 0.0 { root.width } else { 960.0 };
        let room_h = if root.height > 0.0 { root.height } else { 640.0 };
        let source = sol.group(group_id).map(|g| g.rect).unwrap_or_else(|| DockRect::new(40.0, 40.0, 380.0, 300.0));
        let (min_sz, max_sz) = floating_size_bounds(&layout, &opts, group_id);
        let max_w = (room_w - FLOAT_MARGIN * 2.0).max(min_sz.width);
        let max_h = (room_h - FLOAT_MARGIN * 2.0).max(min_sz.height);
        let cap_w = max_sz.0.map_or(max_w, |m| max_w.min(m));
        let cap_h = max_sz.1.map_or(max_h, |m| max_h.min(m));
        let w = source.width.min(opts.floating.width).min(cap_w).max(min_sz.width);
        let h = source.height.min(opts.floating.height).min(cap_h).max(min_sz.height);
        let x = (source.x + 24.0).clamp(FLOAT_MARGIN, (room_w - w - FLOAT_MARGIN).max(FLOAT_MARGIN));
        let y = (source.y + 24.0).clamp(FLOAT_MARGIN, (room_h - h - FLOAT_MARGIN).max(FLOAT_MARGIN));
        DockRect::new(x, y, w, h)
    }

    pub(crate) fn default_popout_rect(&self, group_id: &str) -> DockRect {
        let layout = self.inner.state.get_untracked();
        if let Some(win) = ops::window_of(&layout, group_id) {
            let wsol = self.solution_of_untracked(&Surface::Popout(win.id.clone()));
            let source = wsol.group(group_id).map(|g| g.rect).unwrap_or_else(|| DockRect::new(0.0, 0.0, 520.0, 380.0));
            let origin = self.surface_origin(&Surface::Popout(win.id.clone()));
            let content = [origin[0] + source.x + 24.0, origin[1] + source.y + 24.0];
            return popout_rect_at(self, "", content, [source.width.max(POPOUT_MIN_W), source.height.max(POPOUT_MIN_H)]);
        }
        let sol = self.inner.solution.get_untracked();
        let source = sol
            .group(group_id)
            .map(|g| g.rect)
            .or_else(|| layout.floating.iter().find(|f| f.group.id == group_id).map(|f| f.rect))
            .unwrap_or_else(|| DockRect::new(120.0, 120.0, 520.0, 380.0));
        // 和拖出来的窗口同一套换算：内容区落在原位置右下方一点，外框按系统标题栏往上让
        let origin = self.surface_origin(&Surface::Main);
        let root = self.inner.root_bounds.get_untracked();
        let content = [origin[0] + root.x + source.x + 24.0, origin[1] + root.y + source.y + 24.0];
        popout_rect_at(self, "", content, [source.width.max(POPOUT_MIN_W), source.height.max(POPOUT_MIN_H)])
    }

    /// 登记主工作台所在的系统窗口句柄，供跨窗口拖拽坐标换算与窗口置前使用；工作台卸载时传入 `None` 解绑。
    pub fn register_main_window(&self, handle: Option<WindowHandle>) {
        *self.inner.main_window.borrow_mut() = handle;
    }

    /// 登记独立系统窗口句柄（按 [`PopoutWindow::id`](crate::PopoutWindow::id) 索引），供跨窗拖拽命中、移动与隐身控制使用。
    pub fn register_popout_window(&self, window_id: &str, handle: WindowHandle) {
        self.inner.popout_windows.borrow_mut().insert(window_id.to_owned(), handle);
    }

    /// 注销已关闭的独立系统窗口句柄及其缓存的几何信息。
    pub fn unregister_popout_window(&self, window_id: &str) {
        self.inner.popout_windows.borrow_mut().remove(window_id);
        self.inner.popout_bounds.borrow_mut().remove(window_id);
        self.inner.popout_prev_splits.borrow_mut().remove(window_id);
    }

    pub(crate) fn popout_window(&self, window_id: &str) -> Option<WindowHandle> {
        self.inner.popout_windows.borrow().get(window_id).copied()
    }

    pub(crate) fn focus_tab(&self, panel_id: &str) {
        if let Some(handle) = self.inner.tab_focus.borrow().get(panel_id).copied() {
            handle.focus();
        }
    }

    pub(crate) fn register_tab_focus(&self, panel_id: &str, handle: FocusHandle) -> u64 {
        let token = self.inner.next_id();
        self.inner.tab_focus.borrow_mut().insert(panel_id.to_owned(), handle);
        self.inner.tab_focus_gen.borrow_mut().insert(panel_id.to_owned(), token);
        token
    }

    pub(crate) fn unregister_tab_focus(&self, panel_id: &str, token: u64) {
        if self.inner.tab_focus_gen.borrow().get(panel_id).copied() == Some(token) {
            self.inner.tab_focus_gen.borrow_mut().remove(panel_id);
            self.inner.tab_focus.borrow_mut().remove(panel_id);
            self.inner.tab_rects.borrow_mut().remove(panel_id);
        }
    }

    pub(crate) fn register_tab_scroll(&self, group_id: &str, handle: ScrollHandle) -> u64 {
        let token = self.inner.next_id();
        self.inner.tab_scrolls.borrow_mut().insert(group_id.to_owned(), handle);
        self.inner.tab_scroll_gen.borrow_mut().insert(group_id.to_owned(), token);
        token
    }

    pub(crate) fn unregister_tab_scroll(&self, group_id: &str, token: u64) {
        if self.inner.tab_scroll_gen.borrow().get(group_id).copied() == Some(token) {
            self.inner.tab_scroll_gen.borrow_mut().remove(group_id);
            self.inner.tab_scrolls.borrow_mut().remove(group_id);
            self.inner.bar_rects.borrow_mut().remove(group_id);
        }
    }

    pub(crate) fn open_tab_menu_at(&self, panel_id: &str, window_pos: [f32; 2]) {
        let surface = self.inner.state.with_untracked(|s| {
            ops::group_of_panel(s, panel_id)
                .and_then(|g| ops::window_of(s, &g.id))
                .map_or(Surface::Main, |w| Surface::Popout(w.id.clone()))
        });
        self.inner.tab_menu_open.set(Some((surface, panel_id.to_owned(), window_pos)));
    }

    fn bump_history(&self) {
        self.inner.history_rev.update(|n| *n = n.wrapping_add(1));
    }

}

/// 网格/独立窗面板组卡片边框内缩像素。
pub(crate) fn group_border_inset(opts: &DockOptions) -> f32 {
    opts.group_border_width.max(0.0)
}

/// 浮动窗口边框内缩像素（关闭边框时为 `0.0`，开启时为 `border_width`）。
pub(crate) fn floating_border_inset(opts: &DockOptions) -> f32 {
    if opts.floating.bordered { opts.floating.border_width.max(0.0) } else { 0.0 }
}

/// 推导指定浮动组的外框最小/最大尺寸约束（叠加浮动边框内缩与组内面板的最小/最大宽高）。
fn floating_size_bounds(layout: &LayoutState, opts: &DockOptions, group_id: &str) -> (DockSize, (Option<f32>, Option<f32>)) {
    let base_min = DockSize::new(opts.floating.min_width, opts.floating.min_height);
    let Some(group) = ops::find_group(layout, group_id) else {
        return (base_min, (None, None));
    };
    let border = floating_border_inset(opts) * 2.0;
    let node = LayoutNode::Group(group.clone());
    let extent = opts.tab_bar_extent();
    let panel_min = constraints::min_size_of_for(&node, layout, opts.limits, false, opts.tab_position, extent);
    let panel_max = constraints::max_size_of_for(&node, layout, opts.limits, false, opts.tab_position, extent);
    let min_w = base_min.width.max(panel_min.width + border);
    let min_h = base_min.height.max(panel_min.height + border);
    let max_w = panel_max.0.map(|v| (v + border).max(min_w));
    let max_h = panel_max.1.map(|v| (v + border).max(min_h));
    (DockSize::new(min_w, min_h), (max_w, max_h))
}
