//! 单个标签项：外观推导、关闭按钮、活动指示条、弧角底与拖动跟手 / 让位的平移。

use super::*;
use crate::options::DockOptions;

/// 凹弧角耳翼向标签主体内部延伸的比例（5%），防止 HiDPI 下接缝处透出亚像素暗线。
const CURVED_EAR_OVERLAP_RATIO: f32 = 0.05;

/// 弧角标签（`TabStyle::Curved`）外翻凹弧角耳翼的八向矢量路径（全部保持 1:1 圆弧与 5% 主体重叠）。
fn curved_ear_path(pos: TabPosition, leading: bool) -> VectorPath {
    match (pos, leading) {
        (TabPosition::Top, true) => {
            VectorPath::svg("M 10 0 C 10 5.523 5.523 10 0 10 L 10.5 10 L 10.5 0 Z").view_box(0.0, 0.0, 10.5, 10.0)
        }
        (TabPosition::Top, false) => {
            VectorPath::svg("M 0 0 C 0 5.523 4.477 10 10 10 L -0.5 10 L -0.5 0 Z").view_box(-0.5, 0.0, 10.5, 10.0)
        }
        (TabPosition::Bottom, true) => {
            VectorPath::svg("M 10 10 C 10 4.477 5.523 0 0 0 L 10.5 0 L 10.5 10 Z").view_box(0.0, 0.0, 10.5, 10.0)
        }
        (TabPosition::Bottom, false) => {
            VectorPath::svg("M 0 10 C 0 4.477 4.477 0 10 0 L -0.5 0 L -0.5 10 Z").view_box(-0.5, 0.0, 10.5, 10.0)
        }
        (TabPosition::Left, true) => {
            VectorPath::svg("M 10 0 C 10 5.523 5.523 10 0 10 L 0 10.5 L 10 10.5 Z").view_box(0.0, 0.0, 10.0, 10.5)
        }
        (TabPosition::Left, false) => {
            VectorPath::svg("M 0 0 C 5.523 0 10 4.477 10 10 L 10 -0.5 L 0 -0.5 Z").view_box(0.0, -0.5, 10.0, 10.5)
        }
        (TabPosition::Right, true) => {
            VectorPath::svg("M 0 0 C 0 5.523 4.477 10 10 10 L 10 10.5 L 0 10.5 Z").view_box(0.0, 0.0, 10.0, 10.5)
        }
        (TabPosition::Right, false) => {
            VectorPath::svg("M 10 0 C 4.477 0 0 4.477 0 10 L 0 -0.5 L 10 -0.5 Z").view_box(0.0, -0.5, 10.0, 10.5)
        }
    }
}

/// 构建弧角标签的内容侧直角补平垫片与两侧外翻凹弧角耳翼（绝对定位在底层，绝不推动流式布局）。
/// `active == true` 时用于活动标签（主体背景由 `tab_inner` 绘制）；`active == false` 时用于非活动悬停态（自带微亮圆角主体、直达内容区并带同色凹弧角耳翼）。
fn build_curved_chrome(pos: TabPosition, outer_r: f32, ear_r: f32, active: bool) -> Element {
    let overlap_len = ear_r * (1.0 + CURVED_EAR_OVERLAP_RATIO);
    let mut layer = rect().position(px(0.0), px(0.0)).full_size(true);
    let fill_style = if active { parts::TAB_CURVED_ACTIVE.style() } else { parts::TAB_CURVED_HOVER.style() };
    let ear_style = if active { parts::TAB_CURVED_EAR.style() } else { parts::TAB_CURVED_HOVER.style() };

    if !active {
        layer = layer.child(rect().position(px(0.0), px(0.0)).full_size(true).style(&fill_style).radius(outer_r));
    }

    // 1. 补平内容侧的两个圆角，让标签内容侧直边无缝贴齐面板主体
    if outer_r > 0.0 {
        let cap = rect().style(&fill_style).padding(0).gap(0);
        let cap = match pos {
            TabPosition::Top => cap.inset_left(px(0.0)).inset_right(px(0.0)).inset_bottom(px(0.0)).height(px(outer_r)),
            TabPosition::Bottom => cap.inset_left(px(0.0)).inset_right(px(0.0)).inset_top(px(0.0)).height(px(outer_r)),
            TabPosition::Left => cap.inset_top(px(0.0)).inset_bottom(px(0.0)).inset_right(px(0.0)).width(px(outer_r)),
            TabPosition::Right => cap.inset_top(px(0.0)).inset_bottom(px(0.0)).inset_left(px(0.0)).width(px(outer_r)),
        };
        layer = layer.child(cap);
    }

    // 2. 两侧向外平滑展开的凹弧角耳翼（耳翼路径只取 color 填充，容器背景强制透明，避免底色盖成实心方块）
    if ear_r > 0.0 {
        let ear_a = path(curved_ear_path(pos, true)).style(&ear_style).background(Color::TRANSPARENT);
        let ear_b = path(curved_ear_path(pos, false)).style(&ear_style).background(Color::TRANSPARENT);
        let (ear_a, ear_b) = match pos {
            TabPosition::Top => (
                ear_a.inset_left(px(-ear_r)).inset_bottom(px(0.0)).size(px(overlap_len), px(ear_r)),
                ear_b.inset_right(px(-ear_r)).inset_bottom(px(0.0)).size(px(overlap_len), px(ear_r)),
            ),
            TabPosition::Bottom => (
                ear_a.inset_left(px(-ear_r)).inset_top(px(0.0)).size(px(overlap_len), px(ear_r)),
                ear_b.inset_right(px(-ear_r)).inset_top(px(0.0)).size(px(overlap_len), px(ear_r)),
            ),
            TabPosition::Left => (
                ear_a.inset_top(px(-ear_r)).inset_right(px(0.0)).size(px(ear_r), px(overlap_len)),
                ear_b.inset_bottom(px(-ear_r)).inset_right(px(0.0)).size(px(ear_r), px(overlap_len)),
            ),
            TabPosition::Right => (
                ear_a.inset_top(px(-ear_r)).inset_left(px(0.0)).size(px(ear_r), px(overlap_len)),
                ear_b.inset_bottom(px(-ear_r)).inset_left(px(0.0)).size(px(ear_r), px(overlap_len)),
            ),
        };
        layer = layer.child(ear_a).child(ear_b);
    }

    layer
}

/// 标签外观的全部输入；尺寸与留白都由它几何推导。
#[derive(Clone, Copy)]
struct TabLook {
    vertical: bool,
    is_front: Memo<bool>,
    closable: Memo<bool>,
    close_at_start: Memo<bool>,
    pos: Memo<TabPosition>,
    style: Memo<TabStyle>,
    row_height: Memo<f32>,
    pill_height: Memo<f32>,
    hovered: Signal<bool>,
}

impl TabLook {
    fn is(self, style: TabStyle) -> bool {
        self.style.get() == style
    }

    fn front_as(self, style: TabStyle) -> bool {
        self.is_front.get() && self.is(style)
    }

    /// 标签的实际高度。
    fn effective_height(self) -> f32 {
        let row = self.row_height.get();
        match self.style.get() {
            TabStyle::Pill => self.pill_height.get(),
            TabStyle::Curved => if self.vertical { row } else { (row - CURVED_OUTER_INSET).max(22.0) },
            TabStyle::Underline | TabStyle::Attached => if self.vertical { row } else { (row - 1.0).max(22.0) },
        }
    }

    fn height(self) -> Length {
        if self.is(TabStyle::Pill) {
            px(self.pill_height.get())
        } else if self.vertical {
            px(self.row_height.get())
        } else {
            pct(100)
        }
    }

    fn radius(self) -> f32 {
        let m = parts::reactive_metrics();
        match self.style.get() {
            TabStyle::Pill => parts::pill_tab_radius(&m, self.pill_height.get()),
            TabStyle::Curved => {
                let (outer, _) = parts::curved_tab_radii(&m, self.effective_height());
                if self.is_front.get() { outer } else { 0.0 }
            }
            TabStyle::Underline | TabStyle::Attached => 0.0,
        }
    }

    /// 按标签实际高度与关闭按钮尺寸推导留白，确保关闭按钮上 / 外侧 / 下严格等距。
    fn close_side_pad(self) -> f32 {
        let m = parts::reactive_metrics();
        ((self.effective_height() - parts::tab_close_size(&m)) * 0.5).max(2.0)
    }

    fn plain_side_pad(self) -> f32 {
        if self.is(TabStyle::Pill) {
            let m = parts::reactive_metrics();
            let h = self.pill_height.get();
            if parts::pill_tab_radius(&m, h) >= h * 0.45 { 12.0 } else { 10.0 }
        } else {
            10.0
        }
    }

    fn show_close(self, at_start: bool) -> bool {
        self.closable.get() && self.close_at_start.get() == at_start
    }

    fn side_pad(self, at_start: bool) -> f32 {
        if self.show_close(at_start) { self.close_side_pad() } else { self.plain_side_pad() }
    }

    fn gap(self) -> f32 {
        match self.style.get() {
            TabStyle::Pill | TabStyle::Curved => self.close_side_pad().clamp(4.0, 6.0),
            TabStyle::Underline | TabStyle::Attached => 6.0,
        }
    }

    /// 弧角底的重建键：位置与内外圆角；不是弧角形态为 `None`。
    fn curved_key(self) -> Option<CurvedKey> {
        self.is(TabStyle::Curved).then(|| {
            let m = parts::reactive_metrics();
            let (outer, ear) = parts::curved_tab_radii(&m, self.effective_height());
            (self.pos.get(), outer.to_bits(), ear.to_bits())
        })
    }

    /// 贴在 `edge` 边上的活动指示条厚度：下划线在朝内容的一边，贴边标签在朝外的一边。
    fn indicator_extent(self, edge: TabPosition) -> Length {
        let show = self.is_front.get()
            && match self.style.get() {
                // 没有胶囊底色或弧角底板时，用朝向内容的一条线标识前景标签。
                TabStyle::Pill | TabStyle::Curved => aureole::theme::is_unstyled() && self.pos.get() == opposite(edge),
                TabStyle::Underline => self.pos.get() == opposite(edge),
                TabStyle::Attached => self.pos.get() == edge,
            };
        px(if show { 2.0 } else { 0.0 })
    }

    fn divider_opacity(self, show: bool) -> f32 {
        match self.style.get() {
            TabStyle::Attached if show => 0.7,
            TabStyle::Curved if show => 1.0,
            _ => 0.0,
        }
    }
}

type CurvedKey = (TabPosition, u32, u32);

const fn opposite(pos: TabPosition) -> TabPosition {
    match pos {
        TabPosition::Top => TabPosition::Bottom,
        TabPosition::Bottom => TabPosition::Top,
        TabPosition::Left => TabPosition::Right,
        TabPosition::Right => TabPosition::Left,
    }
}

/// 一个标签项的身份、焦点与派生状态，由各部位共用。
#[derive(Clone)]
struct TabItem {
    dock: Dock,
    slots: Rc<RenderSlots>,
    group_id: String,
    panel_id: String,
    hovered_tab: Signal<Option<String>>,
    focus: FocusHandle,
    element: ElementHandle,
    bounds: Signal<Rect>,
    look: TabLook,
    is_active_group: Memo<bool>,
    is_dragging_out: Memo<bool>,
    draggable: Memo<bool>,
    show_divider: Memo<bool>,
    /// 在标签栏里拖动：被拖的跟手（外层平移），邻居让位（内层平移）。松手改顺序时这两层在同一帧换算到新布局上，
    /// 画面不动，再由被拖的标签从松手处滑进新位置（不靠布局位置的过渡：它晚一帧才开始，接不上）
    follow: Memo<f32>,
    lifted: Memo<bool>,
    shift: Memo<f32>,
}

pub(super) fn build_tab_item(
    dock: Dock,
    slots: Rc<RenderSlots>,
    group_id: String,
    panel_id: String,
    vertical: bool,
    hovered_tab: Signal<Option<String>>,
) -> Element {
    TabItem::new(dock, slots, group_id, panel_id, vertical, hovered_tab).build()
}

impl TabItem {
    fn new(
        dock: Dock,
        slots: Rc<RenderSlots>,
        group_id: String,
        panel_id: String,
        vertical: bool,
        hovered_tab: Signal<Option<String>>,
    ) -> Self {
        let focus_handle = FocusHandle::new();
        let focus_token = dock.register_tab_focus(&panel_id, focus_handle);
        {
            let d = dock.clone();
            let pid = panel_id.clone();
            on_cleanup(move || {
                d.unregister_tab_focus(&pid, focus_token);
                if hovered_tab.with_untracked(|cur| cur.as_deref() == Some(pid.as_str())) {
                    hovered_tab.set(None);
                }
            });
        }

        let tab_bounds = signal(Rect::default());
        {
            let d = dock.clone();
            let gid = group_id.clone();
            let pid = panel_id.clone();
            Effect::new(move || {
                let r = tab_bounds.get();
                if r.width > 0.0 && r.height > 0.0 {
                    d.report_tab_bounds(&gid, &pid, DockRect::from(r));
                }
            });
        }

        let is_front = {
            let d = dock.clone();
            let gid = group_id.clone();
            let pid = panel_id.clone();
            memo(move || d.inner.state.with(|s| ops::find_group(s, &gid).and_then(|g| g.active.as_deref()) == Some(pid.as_str())))
        };
        let tab_el_handle = ElementHandle::new();
        Effect::new(move || {
            if is_front.get() {
                tab_el_handle.scroll_into_view();
            }
        });
        let option = |read: fn(&DockOptions) -> f32| {
            let d = dock.clone();
            memo(move || d.inner.options.with(read))
        };
        let is_active_group = {
            let d = dock.clone();
            let gid = group_id.clone();
            memo(move || d.inner.state.with(|s| s.active_group.as_deref() == Some(gid.as_str())))
        };
        let is_dragging_out = {
            let d = dock.clone();
            let pid = panel_id.clone();
            memo(move || {
                d.inner.drag.with(|dr| dr.as_ref().is_some_and(|s| s.is_lifting(&pid)))
            })
        };
        let closable = {
            let d = dock.clone();
            let pid = panel_id.clone();
            memo(move || {
                let (locked, close_mode) = d.inner.options.with(|o| (o.locked, o.tab_close));
                !locked && close_mode != TabCloseMode::None && d.inner.state.with(|s| s.panels.get(&pid).is_some_and(|p| p.closable))
            })
        };
        let look = TabLook {
            vertical,
            is_front,
            closable,
            close_at_start: {
                let d = dock.clone();
                memo(move || d.inner.options.with(|o| o.tab_close == TabCloseMode::Start))
            },
            pos: {
                let d = dock.clone();
                memo(move || d.inner.options.with(|o| o.tab_position))
            },
            style: {
                let d = dock.clone();
                memo(move || d.inner.options.with(|o| o.tab_style))
            },
            row_height: option(|o| o.limits.header_height),
            pill_height: option(|o| ((o.limits.header_height - 8.0).clamp(22.0, 28.0) * 0.5).round() * 2.0),
            hovered: signal(false),
        };
        let show_divider = {
            let d = dock.clone();
            let gid = group_id.clone();
            let pid = panel_id.clone();
            memo(move || {
                let hovered = hovered_tab.get();
                if hovered.as_deref() == Some(pid.as_str()) {
                    return false;
                }
                d.inner.state.with(|s| {
                    let Some(g) = ops::find_group(s, &gid) else { return false };
                    if g.active.as_deref() == Some(pid.as_str()) {
                        return false;
                    }
                    let Some(idx) = g.panels.iter().position(|id| id == &pid) else { return false };
                    g.panels.get(idx + 1).is_some_and(|next| {
                        g.active.as_deref() != Some(next.as_str()) && hovered.as_deref() != Some(next.as_str())
                    })
                })
            })
        };
        let draggable = {
            let d = dock.clone();
            let pid = panel_id.clone();
            memo(move || !d.is_locked() && d.inner.state.with(|s| s.panels.get(&pid).is_some_and(|p| p.draggable)))
        };
        let follow = {
            let d = dock.clone();
            let pid = panel_id.clone();
            memo(move || d.inner.tab_follow.with(|f| f.as_ref().filter(|(id, _)| *id == pid).map_or(0.0, |(_, x)| *x)))
        };
        let lifted = {
            let d = dock.clone();
            let pid = panel_id.clone();
            memo(move || d.inner.tab_follow.with(|f| f.as_ref().is_some_and(|(id, _)| *id == pid)))
        };
        let shift = {
            let d = dock.clone();
            let pid = panel_id.clone();
            memo(move || d.inner.tab_shifts.with(|s| s.get(&pid).copied().unwrap_or(0.0)))
        };
        Self {
            dock,
            slots,
            group_id,
            panel_id,
            hovered_tab,
            focus: focus_handle,
            element: tab_el_handle,
            bounds: tab_bounds,
            look,
            is_active_group,
            is_dragging_out,
            draggable,
            show_divider,
            follow,
            lifted,
            shift,
        }
    }

    fn title(&self) -> String {
        self.dock.inner.state.with(|s| s.panels.get(&self.panel_id).map_or_else(String::new, |p| p.title.clone()))
    }

    /// 标题或自定义内容。
    fn body(&self) -> Element {
        let vertical = self.look.vertical;
        if let Some(custom) = &self.slots.render_tab {
            let el = custom(PanelHandle::new(self.dock.clone(), self.panel_id.clone()));
            if vertical {
                row().grow(1).min_width(0).align(Align::Center).clip(true).child(el)
            } else {
                el
            }
        } else {
            let tab = self.clone();
            let label = text(move || tab.title()).max_lines(1);
            if vertical {
                row().grow(1).min_width(0).align(Align::Center).clip(true).child(label.min_width(0))
            } else {
                label.shrink(0)
            }
        }
    }

    fn close_button(&self) -> Element {
        let name = self.clone();
        let tip = self.dock.clone();
        let click = self.clone();
        row()
            .name(format!("dock:tab-close:{}", self.panel_id))
            .style(&parts::TAB_CLOSE.style())
            .size(
                move || px(parts::tab_close_size(&parts::reactive_metrics())),
                move || px(parts::tab_close_size(&parts::reactive_metrics())),
            )
            .radius(move || {
                let m = parts::reactive_metrics();
                parts::scaled_radius(&m, parts::tab_close_size(&m))
            })
            .style(&self.slots.styles.tab_close)
            .shrink(0)
            .cursor(Cursor::Pointer)
            .focusable(true)
            .accessibility_role(Role::Button)
            .accessibility_name(move || {
                let close = name.dock.inner.options.with(|o| o.texts.close.clone());
                let title = name.title();
                if title.is_empty() { close } else { format!("{close} {title}") }
            })
            .tooltip(move || tip.inner.options.with(|o| o.texts.close.clone()))
            .on_pointer_down(move |e: &PointerEvent| {
                e.stop_propagation();
                e.prevent_builtin(Builtin::DRAG);
            })
            .on_click(move |e: &ClickEvent| {
                e.stop_propagation();
                click.dock.close_panel(&click.panel_id);
            })
            .child(icons::x().size(11, 11))
    }

    /// 贴在一条边上的活动指示条。
    fn indicator(&self, edge: TabPosition) -> Element {
        let (look, is_active_group) = (self.look, self.is_active_group);
        let states = States::new().selected(move || is_active_group.get());
        let bar = rect().style_with(&parts::TAB_INDICATOR.style(), &states);
        let bar = match edge {
            TabPosition::Left | TabPosition::Top => bar.position(px(0.0), px(0.0)),
            TabPosition::Right => bar.inset_right(px(0.0)).inset_top(px(0.0)),
            TabPosition::Bottom => bar.inset_left(px(0.0)).inset_bottom(px(0.0)),
        };
        if edge.is_vertical() {
            bar.height(pct(100)).width(move || look.indicator_extent(edge))
        } else {
            bar.width(pct(100)).height(move || look.indicator_extent(edge))
        }
    }

    /// 非活动弧角标签悬停层：与活动标签同形直达内容区（顶圆角 + 底平直 + 外翻凹弧角），柔和微亮浮现、点击零形态跳变。
    fn curved_hover(&self) -> Element {
        let look = self.look;
        let key = memo(move || look.curved_key());
        let fade = Tween::new(if is_motion_reduced() { ms(0) } else { ms(100) }).ease_out();
        rect()
            .name(format!("dock:tab-hover:{}", self.panel_id))
            .position(px(0.0), px(0.0))
            .full_size(true)
            .opacity(move || if look.is(TabStyle::Curved) && !look.is_front.get() && look.hovered.get() { 1.0 } else { 0.0 })
            .transition(Property::Opacity, fade)
            .child_keyed(move || key.get(), |key| curved_layer(key, false))
    }

    /// 标签本体（内层）：样式、内容与交互。
    fn inner(&self) -> Element {
        let look = self.look;
        let Self { is_dragging_out, draggable, .. } = *self;
        let chrome_key = memo(move || if look.is_front.get() { look.curved_key() } else { None });
        let states = States::new().selected(move || look.is_front.get());
        let (edge_a, edge_b) =
            if look.vertical { (TabPosition::Left, TabPosition::Right) } else { (TabPosition::Top, TabPosition::Bottom) };
        let name = self.clone();
        let close_start = self.clone();
        let close_end = self.clone();
        let inner = row()
            .name(format!("dock:tab:{}", self.panel_id))
            .height(move || look.height())
            .radius(move || look.radius())
            .shrink(0)
            .align(Align::Center)
            .focusable(true)
            .focus_handle(self.focus)
            .element_handle(self.element)
            .accessibility_role(Role::Tab)
            .accessibility_selected(move || look.is_front.get())
            .accessibility_name(move || name.title())
            .report_bounds(self.bounds)
            .cursor(move || if draggable.get() { Cursor::Pointer } else { Cursor::Default })
            .opacity(move || if is_dragging_out.get() { 0.35 } else { 1.0 })
            .style_when(move || !look.is_front.get() && !look.is(TabStyle::Curved), &parts::TAB.style())
            .style_when(move || !look.is_front.get() && look.is(TabStyle::Curved), &parts::TAB_CURVED.style())
            .style_when(move || look.front_as(TabStyle::Pill), &parts::TAB_PILL_ACTIVE.style())
            .style_when(move || look.front_as(TabStyle::Underline), &parts::TAB_UNDERLINE_ACTIVE.style())
            .style_when(move || look.front_as(TabStyle::Attached), &parts::TAB_ACTIVE.style())
            .style_when(move || look.front_as(TabStyle::Curved), &parts::TAB_CURVED_ACTIVE.style())
            .gap(move || look.gap())
            .padding_left(move || look.side_pad(true))
            .padding_right(move || look.side_pad(false))
            .style_with(&self.slots.styles.tab, &states);
        self.gestures(inner)
            .child_keyed(move || chrome_key.get(), |key| curved_layer(key, true))
            .child(self.curved_hover())
            .child(self.indicator(edge_a))
            .child(self.indicator(edge_b))
            .child_when(move || look.show_close(true), move || close_start.close_button())
            .child(self.body())
            .child_when(move || look.show_close(false), move || close_end.close_button())
    }

    /// 悬停、点选、中键关闭、拖动、键盘与右键菜单。
    fn gestures(&self, el: Element) -> Element {
        let Self { hovered_tab, focus, .. } = *self;
        let hovered = self.look.hovered;
        let hover_id = self.panel_id.clone();
        let (down, click, middle, drag, key, menu) = (self.clone(), self.clone(), self.clone(), self.clone(), self.clone(), self.clone());
        el.on_hover(move |inside| {
            hovered.set(inside);
            if inside {
                hovered_tab.set(Some(hover_id.clone()));
            } else if hovered_tab.with_untracked(|cur| cur.as_deref() == Some(hover_id.as_str())) {
                hovered_tab.set(None);
            }
        })
        .on_pointer_down(move |e: &PointerEvent| {
            if e.button == Some(MouseButton::Left) {
                down.dock.set_active_panel(&down.panel_id);
            }
        })
        // 鼠标按下时已经换过了；朗读等辅助功能来按时没有按下这一步
        .on_click(move |e: &ClickEvent| {
            if e.source != aureole::ClickSource::Pointer {
                click.dock.set_active_panel(&click.panel_id);
            }
        })
        .on_double_click(|e: &ClickEvent| e.stop_propagation())
        .on_middle_click(move |e: &ClickEvent| {
            e.stop_propagation();
            let TabItem { dock, panel_id, .. } = &middle;
            if !dock.is_locked_untracked() && dock.inner.state.with_untracked(|s| s.panels.get(panel_id).is_some_and(|p| p.closable)) {
                dock.close_panel(panel_id);
            }
        })
        .on_drag(move |e: &DragEvent| press(&drag.dock, e, DragSubject::Panel(drag.panel_id.clone())))
        .on_key_down(move |e: &KeyEvent| {
            if focus.is_focused() && key.dock.dispatch_tab_key(&key.group_id, &key.panel_id, e) {
                e.stop_propagation();
            }
        })
        .context_menu(move || build_tab_menu(&menu.dock, &menu.panel_id, menu.slots.menu_hook.as_ref()))
    }

    /// 标签之间的分隔线（贴边与弧角形态才占位）。
    fn divider(&self) -> Element {
        let look = self.look;
        let show = self.show_divider;
        let line = rect()
            .name(format!("dock:tab-divider:{}", self.panel_id))
            .style(&parts::TAB_DIVIDER.style())
            .shrink(0)
            .opacity(move || look.divider_opacity(show.get()));
        let extent = move || px(if matches!(look.style.get(), TabStyle::Attached | TabStyle::Curved) { 1.0 } else { 0.0 });
        let slot = row().align(Align::Center).justify(Justify::Center).shrink(0);
        let slot_extent = move || px(if look.is(TabStyle::Attached) { 1.0 } else { 0.0 });
        if look.vertical {
            slot.width(pct(100))
                .height(slot_extent)
                .padding_x(move || if look.is(TabStyle::Curved) { 12.0 } else { 0.0 })
                .child(line.width(pct(100)).height(extent))
        } else {
            slot.width(slot_extent).height(pct(100)).child(line.width(extent))
        }
    }

    fn stack_order(&self) -> impl Fn() -> i32 + 'static {
        let (look, lifted) = (self.look, self.lifted);
        move || {
            if lifted.get() {
                10
            } else if look.front_as(TabStyle::Curved) {
                2
            } else if look.is(TabStyle::Curved) && look.hovered.get() {
                1
            } else {
                0
            }
        }
    }

    fn build(self) -> Element {
        let Self { follow, shift, .. } = self;
        let motion = if is_motion_reduced() { Duration::ZERO } else { self.dock.inner.options.get_untracked().drag.motion };
        let name = format!("dock:tab-slot:{}", self.panel_id);
        let (mut inner, mut slot, along) = if self.look.vertical {
            (
                self.inner().width(pct(100)).translation_y(move || shift.get()),
                column().name(name).width(pct(100)).translation_y(move || follow.get()),
                Property::TranslationY,
            )
        } else {
            (
                self.inner().translation_x(move || shift.get()),
                row().name(name).height(pct(100)).align(Align::Center).translation_x(move || follow.get()),
                Property::TranslationX,
            )
        };
        slot = slot.shrink(0).stack_order(self.stack_order());
        if !motion.is_zero() {
            let curve = Tween::new(motion).ease_out();
            inner = inner.transition(along, curve);
            slot = slot.transition(along, curve);
        }
        slot.child(inner).child(self.divider())
    }
}

/// 弧角底；没有键时放一个空占位。
fn curved_layer(key: Option<CurvedKey>, active: bool) -> Element {
    if let Some((pos, outer_bits, ear_bits)) = key {
        build_curved_chrome(pos, f32::from_bits(outer_bits), f32::from_bits(ear_bits), active)
    } else {
        rect().position(px(0.0), px(0.0)).size(0, 0)
    }
}
