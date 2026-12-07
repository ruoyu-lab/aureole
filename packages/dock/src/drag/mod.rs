//! 统一拖放状态机，标签拖出去就是窗口：
//! 1. 标签在标签栏里左右滑动重排；拉离标签栏后在主工作台里找停靠位（标签栏插入、组中央合并、组边缘拆分、工作台外缘整边停靠）；
//! 2. 一拖出主窗口，标签立刻变成跟着指针走的独立系统窗口，不用等松手；拖回主窗口又变回停靠预览；
//! 3. 浮动窗口、独立窗口拖标题栏空白处（或只有一个标签时拖标签）就是拖窗口本身：浮动窗拖出主窗口立刻变独立窗口、拖回来又变回浮动窗；
//!    窗口拖到别的组的标签栏、主网格组边缘或工作台外缘时亮起预览（独立窗口暂时让开不挡预览），松手停靠；
//! 4. 外部元素拖入（[`DockDragSourceExt::dock_draggable`]）。
//!
//! 标签和标题栏只在拖动开始时登记要拖什么、让出手势，由常驻的工作台根元素（独立窗口里是窗口根元素）接手：
//! 标签被移进新窗口、原来的组消失了，拖动也不会断。每次完整拖拽只记一次撤销；`Esc` 取消并还原。

pub(crate) mod steer;
pub(crate) mod surface;
pub(crate) mod targets;

use aureole::prelude::*;
use aureole::{DragEvent, GesturePhase, MouseButton, without_animation};
use aureole_kit::{IconButton, ListRow, TreeRow};

use surface::Surface;
use crate::controller::Dock;
use crate::interaction::DragSnapshot;
use crate::model::{DockPlacement, DockRect, GroupLocation, LayoutState, PanelState};
use crate::ops;
use targets::{DropTarget, Probe};

/// 拖拽会话中被拖动的对象。
#[derive(Clone, Debug, PartialEq)]
pub enum DragSubject {
    /// 单个标签面板（面板 ID）。
    Panel(String),
    /// 整个面板组（组 ID，通常由拖动标题栏空白处触发）。
    Group(String),
    /// 来自工作台外部的新建（或已有）面板。
    External(PanelState),
}

impl DragSubject {
    /// 构造单个面板标签的拖拽对象。
    pub fn panel(panel_id: impl Into<String>) -> Self {
        Self::Panel(panel_id.into())
    }

    /// 构造整组面板的拖拽对象。
    pub fn group(group_id: impl Into<String>) -> Self {
        Self::Group(group_id.into())
    }

    /// 构造外部拖入面板的拖拽对象。
    pub fn external(panel: PanelState) -> Self {
        Self::External(panel)
    }
}

/// 拖拽过程中当前随指针移动的承载形态。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DragCarrier {
    /// 标签正在原标签栏内水平滑动重排。
    TabStrip,
    /// 预览层中的跟手浮标胶囊（正在工作台或独立窗口内寻找停靠落点）。
    Ghost,
    /// 主工作台内的浮动窗口本身。
    Floating {
        /// 正在被拖动的浮动组 ID。
        group: String,
    },
    /// 独立系统窗口本身（单组独立窗或刚撕出的跟手窗口）；`hidden` 为 `true` 时表示指针停在另一窗口的有效落点上，
    /// 该独立窗暂时隐身（仍持续接收本次手势事件），由目标窗口负责绘制停靠预览。
    Popout {
        /// 独立窗口 ID。
        window: String,
        /// 窗口内对应的面板组 ID。
        group: String,
        /// 是否因停留在其他窗口落点上而暂时隐身。
        hidden: bool,
    },
}

/// 标签在原标签栏里换位：拖动中只是邻居让位（视觉上的），松手时才真的改顺序。
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Along {
    pub(crate) group: String,
    /// 原来的下标
    pub(crate) from: usize,
    /// 松手时要放到的下标
    pub(crate) to: usize,
}

/// 一次拖拽的状态（存在 `DockInner.drag` 里，各窗口的预览层都读它）。
#[derive(Clone, Debug)]
pub(crate) struct ActiveDrag {
    pub(crate) subject: DragSubject,
    pub(crate) source_group: Option<String>,
    pub(crate) dragged_panels: Vec<PanelState>,
    pub(crate) before: LayoutState,
    /// 手势所在的窗口：指针事件从这里来。
    pub(crate) gesture: Surface,
    /// 指针此刻在屏幕上的位置。
    pub(crate) screen: [f32; 2],
    /// 指针相对被拖内容左上角（标签，或窗口内容区）的位置，跟手时保持不变。
    pub(crate) grab: [f32; 2],
    pub(crate) carrier: DragCarrier,
    /// 跟手的独立窗口是这次拖动里撕出来（或由浮动窗变来）的：指针回到来处时还原成这份布局。
    pub(crate) torn_from: Option<LayoutState>,
    /// 跟手的独立窗口此刻的外框矩形（屏幕坐标），松手时写回布局。
    pub(crate) window_rect: Option<DockRect>,
    /// 拖窗口开始时指针下就有的落点所在组：指针离开它之前不算，免得一按下就吸附。
    pub(crate) pinned: Option<String>,
    pub(crate) target: DropTarget,
    /// 标签在原标签栏里换位的进度（只在 [`DragCarrier::TabStrip`] 时有）
    pub(crate) along: Option<Along>,
    /// 拖到标签栏两端时自动滚动：标签栏应当滚到的横向偏移（滚动请求下一帧才生效，跟手和让位先按它算）
    pub(crate) strip_scroll: Option<f32>,
    /// 指针压进标签栏两端边缘区的深度（负数是左端），0 时不滚
    pub(crate) edge_push: f32,
    /// 是拖标签开始的（不是拖标题栏空白处）：独立窗口被拖进主窗口时按标签的完整落点停靠，而不只是吸附强停靠区。
    pub(crate) by_tab: bool,
    /// 浮标胶囊画在哪个窗口、窗口坐标的哪里。
    pub(crate) ghost: Option<(Surface, [f32; 2])>,
    /// 本次拖动最近一次置前的窗口，用于切回原窗口或换到新目标窗口时补置前而不重复调用系统接口。
    pub(crate) raised: Option<Surface>,
    /// 降级拖出模式（例如 Wayland 无全局窗口坐标）：拖出窗口外缘时不中途拉起独立窗，
    /// 仅记录松手后待弹出的目标矩形并显示「拖出为独立窗口」提示。
    pub(crate) pending_popout: Option<DockRect>,
}

impl ActiveDrag {
    /// 导出只读快照供自定义工作台和公开 [`Dock::drag_state`] 使用。
    pub(crate) fn to_snapshot(&self) -> DragSnapshot {
        DragSnapshot {
            subject: self.subject.clone(),
            source_group: self.source_group.clone(),
            dragged_panels: self.dragged_panels.clone(),
            carrier: self.carrier.clone(),
            target: self.target.clone(),
            pointer_screen: self.screen,
            origin_surface: self.gesture.clone(),
            ghost: self.ghost.clone(),
        }
    }

    /// 是否正把这个标签拖出标签栏（标签本身变淡）。
    pub(crate) fn is_lifting(&self, panel_id: &str) -> bool {
        (self.ghost.is_some() || self.pending_popout.is_some()) && matches!(&self.subject, DragSubject::Panel(id) if id == panel_id)
    }

    pub(crate) fn probe(&self) -> Probe<'_> {
        let panel = match &self.subject {
            DragSubject::Panel(id) => Some(id.as_str()),
            _ => None,
        };
        let whole = panel.is_none()
            || self
                .source_group
                .as_deref()
                .is_some_and(|gid| ops::find_group(&self.before, gid).is_some_and(|g| g.panels.len() <= 1));
        Probe { source: self.source_group.as_deref(), panel, whole }
    }

    /// 浮标胶囊的位置文字。
    pub(crate) fn ghost_label(&self) -> String {
        self.dragged_panels.iter().map(|p| p.title.as_str()).collect::<Vec<_>>().join(" · ")
    }
}

/// 标签或标题栏空白处的拖动开始：登记要拖什么，把手势让给外层常驻的根元素。
pub(crate) fn press(dock: &Dock, e: &DragEvent, subject: DragSubject) {
    if e.phase == GesturePhase::Start && e.button == MouseButton::Left {
        if dock.is_locked_untracked() {
            e.decline_gesture();
            return;
        }
        *dock.inner.pending_drag.borrow_mut() = Some(subject);
        e.decline_gesture();
    }
}

/// 仅当内层元素（如单个标签）尚未登记待拖对象时才登记（标题栏空白兜底，不覆盖内层标签拖动）。
pub(crate) fn press_if_empty(dock: &Dock, e: &DragEvent, subject: DragSubject) {
    if e.phase == GesturePhase::Start && e.button == MouseButton::Left {
        if dock.is_locked_untracked() {
            e.decline_gesture();
            return;
        }
        let mut pending = dock.inner.pending_drag.borrow_mut();
        if pending.is_none() {
            *pending = Some(subject);
        }
        e.decline_gesture();
    }
}

/// 工作台根元素（`surface` 是它所在的窗口）上的拖动：接手标签、标题栏登记的拖动，没有登记的不要。
pub(crate) fn on_root_drag(dock: &Dock, surface: &Surface, e: &DragEvent) {
    if e.button != MouseButton::Left {
        return;
    }
    match e.phase {
        GesturePhase::Start => {
            settle_stale(dock, None);
            if dock.is_locked_untracked() {
                dock.inner.pending_drag.borrow_mut().take();
                e.decline_gesture();
                return;
            }
            let Some(subject) = dock.inner.pending_drag.borrow_mut().take() else {
                e.decline_gesture();
                return;
            };
            if begin_session(dock, surface.clone(), subject, e.start_position, e.window_position) {
                e.claim_gesture();
            } else {
                e.decline_gesture();
            }
        }
        GesturePhase::Move => dock.update_drag(surface, e.window_position),
        GesturePhase::End => dock.end_drag(),
        GesturePhase::Cancel => {
            dock.cancel_drag();
        }
    }
}

/// 外部拖拽源上的拖动（元素自己拿着手势，不会中途消失）。
fn on_external_drag(dock: &Dock, e: &DragEvent, create: impl FnOnce() -> Option<PanelState>) {
    if e.button != MouseButton::Left {
        return;
    }
    match e.phase {
        GesturePhase::Start => {
            settle_stale(dock, None);
            if dock.is_locked_untracked() {
                e.decline_gesture();
                return;
            }
            if let Some(panel) = create() {
                begin_session(dock, Surface::Main, DragSubject::External(panel), e.start_position, e.window_position);
            }
        }
        GesturePhase::Move => dock.update_drag(&Surface::Main, e.window_position),
        GesturePhase::End => dock.end_drag(),
        GesturePhase::Cancel => {
            dock.cancel_drag();
        }
    }
}

/// 标签栏里跟手、让位的偏移归零（带过渡：拉出标签栏、取消时邻居滑回原位）。
pub(crate) fn clear_tab_offsets(dock: &Dock) {
    if dock.inner.tab_follow.with_untracked(Option::is_some) {
        dock.inner.tab_follow.set(None);
    }
    if dock.inner.tab_shifts.with_untracked(|s| !s.is_empty()) {
        dock.inner.tab_shifts.set(Default::default());
    }
}

/// 上一次拖动没收到松手（手势所在的窗口没等到松开，比如系统把它交给了别的窗口）就又按下了：按松手收尾，
/// 不让它卡在半路（预览定住、被拖的窗口停在原处）。`pressed_in` 是这次按下的窗口：拖动本来就在那个窗口里时不算。
pub(crate) fn settle_stale(dock: &Dock, pressed_in: Option<&Surface>) {
    let stale = dock.inner.drag.with_untracked(|d| d.as_ref().is_some_and(|s| pressed_in.is_none_or(|on| *on != s.gesture)));
    if stale {
        finish(dock, true);
    }
}

/// 取消当前正在进行的拖拽（例如按 `Escape`）并还原布局。
pub(crate) fn cancel_active_drag(dock: &Dock) -> bool {
    if dock.inner.drag.with_untracked(Option::is_some) {
        finish(dock, false);
        true
    } else {
        false
    }
}

/// 开始一次拖动：决定跟着指针走的是什么。返回是否真的开始（锁定或不可拖的面板不开始）。
pub(crate) fn begin_session(dock: &Dock, gesture: Surface, subject: DragSubject, start: [f32; 2], current: [f32; 2]) -> bool {
    if dock.is_locked_untracked() {
        return false;
    }
    let by_tab = matches!(subject, DragSubject::Panel(_));
    let layout = dock.layout_untracked();
    let panels_of = |gid: &str| -> Vec<PanelState> {
        ops::find_group(&layout, gid).map_or_else(Vec::new, |g| g.panels.iter().filter_map(|id| layout.panels.get(id).cloned()).collect())
    };
    let (subject, source_group, dragged_panels) = match subject {
        DragSubject::Panel(id) => {
            let Some(panel) = layout.panels.get(&id).cloned() else { return false };
            let Some(group) = ops::group_of_panel(&layout, &id) else { return false };
            if !panel.draggable {
                return false;
            }
            let gid = group.id.clone();
            // 浮动窗、未分屏的单组独立窗只有这一个标签：拖标签就是拖窗口；已分屏的独立窗里拖单标签则留在窗内重排/拆分
            let alone = group.panels.len() == 1 && (ops::is_floating(&layout, &gid) || ops::is_sole_popout_group(&layout, &gid));
            if alone { (DragSubject::Group(gid.clone()), Some(gid), vec![panel]) } else { (DragSubject::Panel(id), Some(gid), vec![panel]) }
        }
        DragSubject::Group(gid) => {
            let panels = panels_of(&gid);
            if panels.is_empty() || panels.iter().any(|p| !p.draggable) {
                return false;
            }
            (DragSubject::Group(gid.clone()), Some(gid), panels)
        }
        DragSubject::External(panel) => (DragSubject::External(panel.clone()), None, vec![panel]),
    };

    let root = dock.inner.root_bounds.get_untracked();
    let (carrier, grab) = match (&subject, source_group.as_deref().and_then(|g| ops::location_of(&layout, g))) {
        (DragSubject::Panel(id), _) => {
            let tab = dock.inner.tab_rects.borrow().get(id).copied();
            (DragCarrier::TabStrip, tab.map_or([16.0, 14.0], |r| [start[0] - r.x, start[1] - r.y]))
        }
        (DragSubject::Group(gid), Some(GroupLocation::Floating)) => {
            dock.set_active_group(gid);
            let rect = layout.floating.iter().find(|f| &f.group.id == gid).map(|f| f.rect).unwrap_or_default();
            (DragCarrier::Floating { group: gid.clone() }, [start[0] - root.x - rect.x, start[1] - root.y - rect.y])
        }
        (DragSubject::Group(gid), Some(GroupLocation::Popout)) if ops::is_sole_popout_group(&layout, gid) => {
            if !dock.supports_live_popout_drag() {
                return false;
            }
            let wid = ops::window_of(&layout, gid).map(|w| w.id.clone()).unwrap_or_default();
            (DragCarrier::Popout { window: wid, group: gid.clone(), hidden: false }, start)
        }
        _ => (DragCarrier::Ghost, [16.0, 14.0]),
    };
    let window_rect = match &carrier {
        DragCarrier::Popout { window, .. } => {
            let size = dock.popout_window(window).map(|w| w.size());
            layout.popouts.iter().find(|p| &p.id == window).map(|p| {
                let outer = dock.popout_window(window).map_or([p.rect.x, p.rect.y], |w| w.position());
                let size = size.unwrap_or([p.rect.width, p.rect.height]);
                DockRect::new(outer[0], outer[1], size[0], size[1])
            })
        }
        _ => None,
    };

    let mut session = ActiveDrag {
        subject,
        source_group,
        dragged_panels,
        before: layout,
        screen: dock.cursor_screen(&gesture, start),
        raised: Some(gesture.clone()),
        gesture: gesture.clone(),
        grab,
        carrier,
        torn_from: None,
        window_rect,
        pinned: None,
        target: DropTarget::None,
        along: None,
        strip_scroll: None,
        edge_push: 0.0,
        by_tab,
        ghost: None,
        pending_popout: None,
    };
    session.pinned = crate::drag::steer::initial_pin(dock, &session);
    dock.inner.drag.set(Some(session));
    crate::drag::steer::steer_on(dock, &gesture, current);
    true
}

/// 结束拖动：`commit` 时落到当前落点（没有落点时留在跟手的窗口里），否则还原。
pub(crate) fn finish(dock: &Dock, commit: bool) {
    let Some(session) = dock.inner.drag.get_untracked() else {
        return;
    };
    dock.inner.drag.set(None);
    dock.inner.ghost_pos.set(None);
    steer::stop_edge_scroll(dock);
    let ActiveDrag { subject, before, carrier, target, window_rect, gesture, along, pending_popout, .. } = session;

    if !commit {
        // 拖着走的是本来就有的独立窗口：放回原处（撕出来的窗口随布局还原自动关掉）
        if let DragCarrier::Popout { window, .. } = &carrier
            && let Some(rect) = before.popouts.iter().find(|p| &p.id == window).map(|p| p.rect)
            && gesture == Surface::Popout(window.clone())
        {
            dock.move_popout_window(window, [rect.x, rect.y]);
        }
        if let DragCarrier::Popout { window, .. } = &carrier
            && before.popouts.iter().any(|p| &p.id == window)
        {
            dock.cloak_popout_window(window, false);
            dock.raise_surface(&Surface::Popout(window.clone()));
        } else {
            dock.raise_surface(&gesture);
        }
        dock.finish_gesture_commit(before.clone(), before, false);
        clear_tab_offsets(dock);
        return;
    }

    let current = dock.layout_untracked();
    let next = match (target.to_placement(), &carrier, pending_popout) {
        // 在标签栏里换位：拖动中只是让位，这里才改顺序。改顺序的这一帧画面不能动：被拖的标签偏移换成"松手处相对新位置"、
        // 让位的归零（都不做动画，和新布局同一帧上屏），然后只有被拖的标签从松手处滑进新位置
        (None, DragCarrier::TabStrip, _) => match (&subject, along) {
            (DragSubject::Panel(id), Some(Along { group, from, to })) if from != to => {
                let delta = steer::landing_shift(dock, &group, id, from, to);
                let follow = dock.inner.tab_follow.with_untracked(|f| f.as_ref().map_or(0.0, |(_, x)| *x));
                without_animation(|| {
                    dock.inner.tab_follow.set(Some((id.clone(), follow - delta)));
                    dock.inner.tab_shifts.set(Default::default());
                });
                ops::move_panel(&current, id, &DockPlacement::Tabs { group, index: Some(to) })
            }
            _ => current,
        },
        (None, DragCarrier::Floating { group: gid }, Some(rect)) => ops::popout_group(&current, gid, rect),
        (None, _, Some(rect)) => apply_drop(&current, &subject, &DockPlacement::Popout(rect)),
        (Some(placement), DragCarrier::Floating { group: gid } | DragCarrier::Popout { group: gid, .. }, _) => ops::move_group(&current, gid, &placement),
        (Some(placement), _, _) => apply_drop(&current, &subject, &placement),
        (None, DragCarrier::Popout { window, .. }, None) => match window_rect {
            Some(rect) => ops::set_window_rect(&current, window, rect),
            None => current,
        },
        (None, _, None) => current,
    };
    let stays = match &carrier {
        DragCarrier::Popout { window, .. } => next.popouts.iter().any(|p| &p.id == window),
        _ => false,
    };
    dock.finish_gesture_commit(before, next, true);
    clear_tab_offsets(dock);
    // 窗口还在（没有落点，或落点没收下）：确保它看得见、到前面来；
    // 落到另一个窗口里时把承接落点的窗口激活到前台，键盘焦点跟着面板走
    if stays
        && let DragCarrier::Popout { window, .. } = &carrier
        && let Some(handle) = dock.popout_window(window)
    {
        handle.set_cloaked(false);
        handle.focus();
    } else if let Some(landed) = target.surface()
        && landed != gesture
        && let Some(handle) = dock.surface_window(&landed)
    {
        handle.focus();
    }
}

fn apply_drop(layout: &LayoutState, subject: &DragSubject, placement: &DockPlacement) -> LayoutState {
    match subject {
        DragSubject::Panel(id) => ops::move_panel(layout, id, placement),
        DragSubject::Group(id) => ops::move_group(layout, id, placement),
        DragSubject::External(panel) => {
            if layout.panels.contains_key(&panel.id) {
                ops::move_panel(layout, &panel.id, placement)
            } else {
                ops::add_panel(layout, panel.clone(), Some(placement.clone()))
            }
        }
    }
}

/// 为任意宿主元素（文件树行、工具栏按钮、面板目录项）赋予「拖入工作台打开/移动面板」的能力。
///
/// 拖动开始时调用 `create` 生成 [`PanelState`]（返回 `None` 则取消本次拖拽）；
/// 若该 `id` 的面板已在工作台打开，松手时自动改为移动它，否则新建面板并放到落点位置。
pub trait DockDragSourceExt: Sized {
    /// 绑定外部拖拽源到指定工作台 [`Dock`]。
    fn dock_draggable(self, dock: Dock, create: impl Fn() -> Option<PanelState> + 'static) -> Self;
}

impl DockDragSourceExt for Element {
    fn dock_draggable(self, dock: Dock, create: impl Fn() -> Option<PanelState> + 'static) -> Self {
        self.on_drag(move |e: &DragEvent| on_external_drag(&dock, e, &create))
    }
}

macro_rules! builder_dock_drag {
    ($($ty:ty),*) => {$(
        impl DockDragSourceExt for $ty {
            fn dock_draggable(self, dock: Dock, create: impl Fn() -> Option<PanelState> + 'static) -> Self {
                self.element(move |el| el.dock_draggable(dock, create))
            }
        }
    )*};
}

builder_dock_drag!(ListRow, TreeRow, IconButton);
