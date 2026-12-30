//! 工作台停靠布局视图（[`DockView`]）：根视图与扁平保活面板层在这里，其余按部位分在子模块：
//! `header`（组标题栏与标签）、`frames`（主网格组外框、分隔线、浮动窗口外框与缩放）、
//! `popout`（独立系统窗口的同步与窗口里的视图）、`overlay`（拖放预览、跟手浮标与键盘菜单浮层）。

use std::rc::Rc;
use std::time::Duration;

use aureole::prelude::*;
use aureole::{
    Builtin, DragEvent, Effect, HitTest, KeyEvent,
    PointerEvent, Property, Rect, Tween, current_window, memo,
    on_cleanup, signal,
};
use aureole_kit::Menu;

use crate::options::DockMenuContext;
use crate::controller::{Dock, GroupHandle, PanelHandle, floating_border_inset, group_border_inset};
use crate::drag::on_root_drag;
use crate::interaction::{ResizeEdge, Surface, mounted_panels};
use crate::menus::DockMenuHook;
use crate::model::{DockRect, PanelState};
use crate::ops;
use crate::parts;

mod frames;
mod header;
mod overlay;
mod popout;

use frames::{build_floating_resize_handle, build_floating_window_chrome, build_grid_group_chrome, build_sash_handle};
use overlay::{build_drag_overlay, build_keyboard_tab_menu_overlay};

type PanelViewFn = Rc<dyn Fn(PanelHandle) -> Element>;
type TabViewFn = Rc<dyn Fn(PanelHandle) -> Element>;
type GroupActionsFn = Rc<dyn Fn(GroupHandle) -> Element>;
type GhostViewFn = Rc<dyn Fn(&[PanelState]) -> Element>;
type EmptyViewFn = Rc<dyn Fn() -> Element>;

#[derive(Clone, Default)]
pub(crate) struct DockStyles {
    pub(crate) root: Style,
    pub(crate) group: Style,
    pub(crate) header: Style,
    pub(crate) tab: Style,
    pub(crate) tab_close: Style,
    pub(crate) content: Style,
    pub(crate) sash: Style,
    pub(crate) floating: Style,
    pub(crate) drop_preview: Style,
    pub(crate) drop_marker: Style,
    pub(crate) empty: Style,
    pub(crate) button: Style,
    pub(crate) ghost: Style,
}

pub(crate) struct RenderSlots {
    pub(crate) render_panel: PanelViewFn,
    pub(crate) render_tab: Option<TabViewFn>,
    pub(crate) render_group_actions: Option<GroupActionsFn>,
    pub(crate) render_ghost: Option<GhostViewFn>,
    pub(crate) render_empty: Option<EmptyViewFn>,
    pub(crate) menu_hook: Option<DockMenuHook>,
    pub(crate) styles: DockStyles,
}

/// 工作台停靠布局视图构建器，由 [`dock_view`] 创建。
///
/// 实现 [`View`] 与 [`ElementMethods`]，可直接放进 `.child(..)` 并链式设置尺寸、圆角或外边距；
/// 还提供与 [`parts`] 对称的单实例 `*_style(&Style)` 部位覆写方法，以及标签/动作/浮标/空态/菜单内容插槽。
pub struct DockView {
    dock: Dock,
    render_panel: PanelViewFn,
    render_tab: Option<TabViewFn>,
    render_group_actions: Option<GroupActionsFn>,
    render_ghost: Option<GhostViewFn>,
    render_empty: Option<EmptyViewFn>,
    menu_hook: Option<DockMenuHook>,
    styles: DockStyles,
    group_motion: Duration,
    after: Vec<Box<dyn FnOnce(Element) -> Element>>,
}

/// 创建一个工作台停靠视图：绑定 [`Dock`] 控制器与面板渲染回调 `render_panel`。
///
/// 在 `RenderMode::Always`（默认）下，同一面板跨组拖动、拆分、浮动或停靠回主网格时，
/// `render_panel` 只调用一次且其元素子树与内部状态全程保留，不会重建。
pub fn dock_view<V: View>(dock: Dock, render_panel: impl Fn(PanelHandle) -> V + 'static) -> DockView {
    DockView {
        dock,
        render_panel: Rc::new(move |handle| render_panel(handle).into_element()),
        render_tab: None,
        render_group_actions: None,
        render_ghost: None,
        render_empty: None,
        menu_hook: None,
        styles: DockStyles::default(),
        group_motion: Duration::ZERO,
        after: Vec::new(),
    }
}

impl DockView {
    /// 收起或恢复主网格的一组时，其余组过渡到新位置的时长，默认立即到位。
    /// 那一组在过渡期间停在原处，由相邻组的边缘盖住或让开，内容不会随高度重排。
    /// 系统打开"减少动态效果"时立即到位，拖动分隔线和改变窗口大小始终跟手。
    pub fn group_motion(mut self, duration: Duration) -> Self {
        self.group_motion = duration;
        self
    }

    /// 覆写工作台根容器（[`parts::ROOT`]）的实例级样式（同步应用于衍生的独立系统窗口）。
    pub fn style(mut self, style: &Style) -> Self {
        self.styles.root = self.styles.root.extend(style);
        self
    }

    /// 覆写主网格与独立窗口内面板组外框（[`parts::GROUP`] / [`parts::GROUP_BORDER`]）的实例级样式。
    pub fn group_style(mut self, style: &Style) -> Self {
        self.styles.group = self.styles.group.extend(style);
        self
    }

    /// 覆写组标题栏（[`parts::HEADER`] / [`parts::HEADER_ATTACHED`]）的实例级样式。
    pub fn header_style(mut self, style: &Style) -> Self {
        self.styles.header = self.styles.header.extend(style);
        self
    }

    /// 覆写标签项（[`parts::TAB`] 及各活动标签部位）的实例级样式；支持通过 `.selected(..)` 单独修饰当前前景标签。
    pub fn tab_style(mut self, style: &Style) -> Self {
        self.styles.tab = self.styles.tab.extend(style);
        self
    }

    /// 覆写标签关闭按钮（[`parts::TAB_CLOSE`]）的实例级样式。
    pub fn tab_close_style(mut self, style: &Style) -> Self {
        self.styles.tab_close = self.styles.tab_close.extend(style);
        self
    }

    /// 覆写面板内容承载槽（[`parts::CONTENT`]）的实例级样式。
    pub fn content_style(mut self, style: &Style) -> Self {
        self.styles.content = self.styles.content.extend(style);
        self
    }

    /// 覆写相邻组分隔线（[`parts::SASH`]）的实例级样式；支持 `.hovered(..)` 与 `.selected(..)`（拖动中）。
    pub fn sash_style(mut self, style: &Style) -> Self {
        self.styles.sash = self.styles.sash.extend(style);
        self
    }

    /// 覆写浮动窗口外框（[`parts::FLOATING`] / [`parts::FLOATING_BORDER`]）的实例级样式；支持 `.selected(..)`（当前活动浮动窗）。
    pub fn floating_style(mut self, style: &Style) -> Self {
        self.styles.floating = self.styles.floating.extend(style);
        self
    }

    /// 覆写拖放区域预览高亮框（[`parts::DROP_PREVIEW`]）的实例级样式。
    pub fn drop_preview_style(mut self, style: &Style) -> Self {
        self.styles.drop_preview = self.styles.drop_preview.extend(style);
        self
    }

    /// 覆写标签栏拖放插入竖线（[`parts::DROP_MARKER`]）的实例级样式。
    pub fn drop_marker_style(mut self, style: &Style) -> Self {
        self.styles.drop_marker = self.styles.drop_marker.extend(style);
        self
    }

    /// 覆写空工作台占位容器（[`parts::EMPTY`]）的实例级样式。
    pub fn empty_style(mut self, style: &Style) -> Self {
        self.styles.empty = self.styles.empty.extend(style);
        self
    }

    /// 覆写组标题栏内置操作按钮（[`parts::ACTION_BUTTON`]）的实例级样式。
    pub fn button_style(mut self, style: &Style) -> Self {
        self.styles.button = self.styles.button.extend(style);
        self
    }

    /// 覆写默认拖拽跟手浮标（[`parts::GHOST`]）的实例级样式。
    pub fn ghost_style(mut self, style: &Style) -> Self {
        self.styles.ghost = self.styles.ghost.extend(style);
        self
    }

    /// 自定义标签内容（例如前置图标、未保存圆点、状态徽标），取代默认的纯标题文字。
    pub fn tab_view<V: View>(mut self, f: impl Fn(PanelHandle) -> V + 'static) -> Self {
        self.render_tab = Some(Rc::new(move |handle| f(handle).into_element()));
        self
    }

    /// 在每个面板组标题栏右侧、内置按钮之前插入自定义动作元素（例如新建面板 `+` 按钮）。
    pub fn group_actions<V: View>(mut self, f: impl Fn(GroupHandle) -> V + 'static) -> Self {
        self.render_group_actions = Some(Rc::new(move |group| f(group).into_element()));
        self
    }

    /// 自定义拖拽时跟随指针的浮标内容。
    pub fn ghost_view<V: View>(mut self, f: impl Fn(&[PanelState]) -> V + 'static) -> Self {
        self.render_ghost = Some(Rc::new(move |panels| f(panels).into_element()));
        self
    }

    /// 自定义工作台没有任何面板时的空状态视图。
    pub fn empty_view<V: View>(mut self, f: impl Fn() -> V + 'static) -> Self {
        self.render_empty = Some(Rc::new(move || f().into_element()));
        self
    }

    /// 自定义标签或组标题栏的右键上下文菜单（可修改、追加默认菜单项，或返回 `None` 禁用右键菜单）。
    pub fn context_menu(mut self, hook: impl Fn(&DockMenuContext, Menu) -> Option<Menu> + 'static) -> Self {
        self.menu_hook = Some(Rc::new(hook));
        self
    }

    /// 构建成 [`Element`]。通常无需手动调用，直接放进 `.child(..)` 即可。
    pub fn build(self) -> Element {
        let DockView { dock, render_panel, render_tab, render_group_actions, render_ghost, render_empty, menu_hook, styles, group_motion, after } = self;
        dock.inner.group_motion.set(group_motion);
        let slots = Rc::new(RenderSlots { render_panel, render_tab, render_group_actions, render_ghost, render_empty, menu_hook, styles });

        // 0. 登记主工作台所在窗口句柄，供跨窗实时拖出/拖回做屏幕坐标映射
        dock.register_main_window(current_window());
        {
            let d = dock.clone();
            on_cleanup(move || d.register_main_window(None));
        }

        {
            let d = dock.clone();
            Effect::new(move || d.set_main_window_size(aureole::window_size()));
        }

        // 1. 监听根容器尺寸变化并同步到求解器（处理 keeps_size 与 panel on_resize）
        let raw_bounds = signal(Rect::default());
        {
            let dock = dock.clone();
            Effect::new(move || {
                let rect = raw_bounds.get();
                if rect.width > 0.0 && rect.height > 0.0 {
                    dock.set_root_bounds(DockRect::from(rect));
                }
            });
        }

        // 2. 启动原生多窗口弹出同步器
        popout::mount_popout_manager(dock.clone(), slots.clone());

        // 3. 响应式键集合（只有增删键时才触发对应 .each 重排，改尺寸/焦点零重建）
        let is_empty = {
            let d = dock.clone();
            memo(move || d.inner.state.with(|s| s.root.is_none() && s.floating.is_empty()))
        };
        let grid_group_ids = {
            let d = dock.clone();
            memo(move || {
                let mut ids = d.inner.solution.with(|sol| sol.groups.iter().map(|g| g.id.clone()).collect::<Vec<_>>());
                d.inner.reveal.with(|r| {
                    if let Some(gone) = r.as_ref().and_then(|r| r.leaving.as_ref()).filter(|g| !ids.contains(&g.id)) {
                        ids.push(gone.id.clone());
                    }
                });
                ids
            })
        };
        let sash_keys = {
            let d = dock.clone();
            memo(move || d.inner.solution.with(|sol| sol.sashes.iter().map(|s| s.key.clone()).collect::<Vec<_>>()))
        };
        let floating_ids = {
            let d = dock.clone();
            memo(move || d.inner.state.with(|s| s.floating.iter().map(|f| f.group.id.clone()).collect::<Vec<_>>()))
        };
        let floating_resize_keys = {
            let ids = floating_ids;
            let d = dock.clone();
            memo(move || {
                if d.is_locked() {
                    return Vec::new();
                }
                ids.get()
                    .into_iter()
                    .flat_map(|gid| ResizeEdge::ALL.into_iter().map(move |edge| (gid.clone(), edge)))
                    .collect::<Vec<_>>()
            })
        };
        let mounted_panel_ids = {
            let d = dock.clone();
            memo(move || d.inner.state.with(|s| mounted_panels(s, &Surface::Main, d.inner.options.with(|o| o.render_mode))))
        };

        // 4. 拖放高亮预览与浮标覆盖层（passthrough = true，绝不阻挡指针命中）
        let drag_overlay = build_drag_overlay(dock.clone(), slots.clone(), Surface::Main);
        let drag_active = {
            let d = dock.clone();
            move || d.inner.drag.with(Option::is_some)
        };

        // 5. 键盘快捷键（Shift+F10 / ContextMenu）弹出的程序化标签菜单浮层
        let tab_menu_overlay = build_keyboard_tab_menu_overlay(dock.clone(), slots.clone(), Surface::Main);
        let tab_menu_open = {
            let d = dock.clone();
            move || d.inner.tab_menu_open.with(|v| v.as_ref().is_some_and(|(s, _, _)| *s == Surface::Main))
        };

        let d_empty = dock.clone();
        let slots_empty = slots.clone();
        let d_grid = dock.clone();
        let slots_grid = slots.clone();
        let d_sash = dock.clone();
        let sash_style = slots.styles.sash.clone();
        let root_style = slots.styles.root.clone();
        let d_float = dock.clone();
        let slots_float = slots.clone();
        let d_float_resize = dock.clone();
        let d_panels = dock.clone();
        let slots_panels = slots.clone();
        let d_esc = dock.clone();
        let d_root_drag = dock.clone();
        let d_stale = dock.clone();
        let d_reveal = dock.clone();
        let d_reveal_view = dock.clone();

        let root = rect()
            .name("dock:root")
            .style(&parts::ROOT.style())
            .style(&root_style)
            .grow(1)
            .min_width(0)
            .min_height(0)
            .report_bounds(raw_bounds)
            .on_drag(move |e: &DragEvent| on_root_drag(&d_root_drag, &Surface::Main, e))
            .on_pointer_down_capture(move |_: &PointerEvent| d_stale.settle_stale_drag(Some(&Surface::Main)))
            .on_key_down_capture(move |e: &KeyEvent| {
                if e.is("Escape") && d_esc.cancel_drag() {
                    e.stop_propagation();
                    e.prevent_builtin(Builtin::DISMISS);
                }
            })
            .child_keyed(
                move || d_reveal.inner.reveal.with(|r| r.as_ref().map(|r| (r.group.clone(), r.leaving.is_some()))),
                move |active: Option<(String, bool)>| if active.is_some() { build_reveal_driver(&d_reveal_view) } else { rect().position(px(0.0), px(0.0)).size(0, 0) },
            )
            // 层 0：空状态
            .child_when(move || is_empty.get(), move || build_empty_view(&d_empty, &slots_empty))
            // 层 10/20：主网格组框架与标签栏
            .each(
                move || grid_group_ids.get(),
                |id| id.clone(),
                move |gid| build_grid_group_chrome(d_grid.clone(), slots_grid.clone(), gid, Surface::Main),
            )
            // 层 12/22（网格）与 102+10i（浮动）：扁平保活面板内容层（跨组/拆分/浮动零重建！）
            .each(
                move || mounted_panel_ids.get(),
                |id| id.clone(),
                move |pid| build_keepalive_panel_slot(d_panels.clone(), slots_panels.clone(), pid),
            )
            // 层 30：主网格可拖动分隔线
            .each(
                move || sash_keys.get(),
                |key| key.clone(),
                move |key| build_sash_handle(d_sash.clone(), key, Surface::Main, sash_style.clone()),
            )
            // 层 100+10i：浮动窗口外框与标题栏
            .each(
                move || floating_ids.get(),
                |id| id.clone(),
                move |gid| build_floating_window_chrome(d_float.clone(), slots_float.clone(), gid),
            )
            // 层 105+10i：浮动窗口八向缩放热区（严格位于对应浮动面板内容层 102+10i 之上、上层浮动窗之下）
            .each(
                move || floating_resize_keys.get(),
                |(gid, edge)| (gid.clone(), *edge),
                move |(gid, edge)| build_floating_resize_handle(d_float_resize.clone(), gid, edge),
            )
            .overlay(drag_active, drag_overlay)
            .overlay(tab_menu_open, tab_menu_overlay);

        after.into_iter().fold(root, |el, f| f(el))
    }
}

impl ElementMethods for DockView {
    fn element(mut self, f: impl FnOnce(Element) -> Element + 'static) -> Self {
        self.after.push(Box::new(f));
        self
    }
}

impl View for DockView {
    fn into_element(self) -> Element {
        self.build()
    }
}

/// 用一个看不见的元素的宽度过渡来推进进度：跟着统一动画时钟，暂停、慢放和测试里的虚拟时间都照样生效
fn build_reveal_driver(dock: &Dock) -> Element {
    const SPAN: f32 = 1000.0;
    let inner = dock.inner.clone();
    let started = signal(false);
    let bounds = signal(Rect::default());
    Effect::new(move || {
        let t = (bounds.get().width / SPAN).clamp(0.0, 1.0);
        inner.reveal_progress.set_if_changed(t);
        if t >= 1.0 {
            inner.reveal.set(None);
        }
    });
    rect()
        .position(px(-2.0 * SPAN), px(0.0))
        .height(1)
        .width(move || if started.get() { SPAN } else { 0.0 })
        .transition(Property::Width, Tween::new(dock.inner.group_motion.get()).ease_out())
        .hit_test(HitTest::None)
        .report_bounds(bounds)
        .on_mount(move || started.set(true))
}

fn build_empty_view(dock: &Dock, slots: &Rc<RenderSlots>) -> Element {
    let inner = if let Some(custom) = &slots.render_empty {
        custom()
    } else {
        let d = dock.clone();
        text(move || d.inner.options.with(|o| o.texts.empty_text.clone()))
    };
    column()
        .name("dock:empty")
        .style(&parts::EMPTY.style())
        .style(&slots.styles.empty)
        .position(px(0.0), px(0.0))
        .full_size(true)
        .stack_order(1)
        .child(inner)
}

// ── 扁平保活面板层 ──────────────────────────────────────────────────────────

fn build_keepalive_panel_slot(dock: Dock, slots: Rc<RenderSlots>, panel_id: String) -> Element {
    let handle = PanelHandle::new(dock.clone(), panel_id.clone());
    let content = (slots.render_panel)(handle);

    let slot_geometry = {
        let d = dock.clone();
        let pid = panel_id.clone();
        memo(move || d.inner.state.with(|layout| {
            let entry = ops::locate_panel(layout, &pid)?;
            if entry.group.active.as_ref() != Some(&pid) {
                return None;
            }
            let reveal = d.inner.reveal.with(|r| r.clone().filter(|r| r.group == entry.group.id));
            if reveal.as_ref().is_none_or(|r| r.leaving.is_none()) && !entry.visible(layout) {
                return None;
            }
            d.inner.options.with(|opts| {
                let metrics = parts::reactive_metrics();
                let (z, radius) = match entry.owner {
                    ops::Owner::Grid => {
                        let z = if reveal.is_some() { 9 } else if layout.maximized.as_ref() == Some(&entry.group.id) { 22 } else { 12 };
                        (z, (opts.resolved_group_radius(&metrics) - group_border_inset(opts)).max(0.0))
                    }
                    ops::Owner::Floating(index, _) => {
                        (100 + index as i32 * 10 + 2, (metrics.panel_radius - floating_border_inset(opts)).max(0.0))
                    }
                    ops::Owner::Popout(_) => return None,
                };
                let rect = if matches!(entry.owner, ops::Owner::Grid) {
                    d.shown_groups().into_iter().find(|g| g.id == entry.group.id)?.content
                } else {
                    d.inner.solution.with(|sol| crate::interaction::located_rect(layout, sol, opts, entry))?
                };
                Some((rect, z, radius))
            })
        }))
    };

    let panel_title = {
        let d = dock.clone();
        let pid = panel_id.clone();
        move || d.inner.state.with(|s| s.panels.get(&pid).map_or_else(String::new, |p| p.title.clone()))
    };
    let d_key = dock.clone();
    let d_click = dock;
    let pid_click = panel_id.clone();

    // 隐藏保活槽位不用 disabled(true)，以免改写内部控件的禁用态或破坏编辑/滚动状态：
    // 无过渡的 opacity(0.0) 已使整棵子树脱离 Tab 焦点链，accessibility_hidden(true) 将其移出读屏树，
    // 按键捕获守卫兜底拦住程序化切走后尚未移出的残余焦点输入。
    column()
        .name(format!("dock:panel:{panel_id}"))
        .style(&parts::CONTENT.style())
        .accessibility_role(Role::TabPanel)
        .accessibility_name(panel_title)
        .accessibility_hidden(move || slot_geometry.get().is_none())
        .radius(move || slot_geometry.get().map_or(0.0, |(_, _, r)| r))
        .style(&slots.styles.content)
        .position(
            move || px(slot_geometry.get().map_or(-99_999.0, |(r, _, _)| r.x)),
            move || px(slot_geometry.get().map_or(-99_999.0, |(r, _, _)| r.y)),
        )
        .size(
            move || px(slot_geometry.get().map_or(0.0, |(r, _, _)| r.width)),
            move || px(slot_geometry.get().map_or(0.0, |(r, _, _)| r.height)),
        )
        .opacity(move || if slot_geometry.get().is_some() { 1.0 } else { 0.0 })
        .stack_order(move || slot_geometry.get().map_or(-100, |(_, z, _)| z))
        .on_key_down_capture(move |e: &KeyEvent| {
            if slot_geometry.with_untracked(Option::is_none) && !e.is("Tab") && !e.is("Shift+Tab") {
                e.stop_propagation();
                e.prevent_builtin(Builtin::EDIT);
                e.prevent_builtin(Builtin::ACTIVATE);
                e.prevent_builtin(Builtin::CONTEXT_MENU);
                e.prevent_builtin(Builtin::SCROLL);
                if let Some(active) = d_key.active_panel() {
                    d_key.focus_tab(&active);
                }
            }
        })
        .on_pointer_down_capture(move |_: &PointerEvent| {
            let gid = d_click.inner.state.with_untracked(|s| ops::group_of_panel(s, &pid_click).map(|g| g.id.clone()));
            if let Some(gid) = gid {
                d_click.set_active_group(&gid);
            }
        })
        .child(content.grow(1).min_width(0).min_height(0))
}
