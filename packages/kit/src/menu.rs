//! 菜单：点按钮弹出（[`MenuExt::menu`]）、点右键弹出（[`MenuExt::context_menu`]）。
//! 支持图标（`.icon(..)`）、二级/多级子菜单（`.submenu(..)`，带斜向移动楔形安全区）、勾选态（`.checked(..)`）、
//! 禁用态（`.disabled(..)`）、分组标题（`.header(..)`）与快捷键提示（`.shortcut(..)`）。
//!
//! ↑↓ 在可用项之间走，→ 展开子菜单，← 退回上级，回车选，Esc 或点外面关掉；键盘菜单键、Shift+F10 也能打开右键菜单。

use std::cell::Cell;
use std::rc::Rc;
use std::time::Duration;

use aureole::prelude::*;
use aureole::{Rect, after};

use crate::glyphs;
use crate::parts::menu as part;

type IconFn = Rc<dyn Fn() -> Element>;

/// 斜向移向子菜单时，在楔形安全区内停顿多久后确认切到当前悬停项
const AIM_GRACE_MS: u64 = 260;

#[derive(Clone)]
enum Entry {
    Item {
        label: String,
        icon: Option<IconFn>,
        shortcut: Option<String>,
        checked: Option<bool>,
        danger: bool,
        disabled: bool,
        on_click: Rc<dyn Fn()>,
    },
    Submenu {
        label: String,
        icon: Option<IconFn>,
        disabled: bool,
        menu: Menu,
    },
    Header(String),
    Separator,
}

/// 菜单条目的只读描述，供 [`MenuState::entries`] 返回
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MenuEntryKind {
    /// 可执行菜单项
    Item {
        /// 显示文字
        label: String,
        /// 格式化后的快捷键提示
        shortcut: Option<String>,
        /// 勾选状态（`None` 表示普通项）
        checked: Option<bool>,
        /// 是否为危险操作
        danger: bool,
        /// 是否禁用
        disabled: bool,
        /// 是否设置了前置图标
        has_icon: bool,
    },
    /// 子菜单触发项
    Submenu {
        /// 显示文字
        label: String,
        /// 是否禁用
        disabled: bool,
        /// 是否设置了前置图标
        has_icon: bool,
    },
    /// 分组小标题
    Header(String),
    /// 分隔线
    Separator,
}

/// 子菜单的指针状态。只有斜向移动的宽限期能拥有计时器。
#[derive(Clone, Copy, Default)]
enum Aim {
    #[default]
    Ready,
    Inside,
    Waiting { target: Option<usize>, ticket: u64, timer: aureole::Timer },
}

impl Aim {
    fn change(state: &Cell<Self>, next: Self) {
        if let Self::Waiting { timer, .. } = state.replace(next) {
            timer.cancel();
        }
    }
}

struct MenuShared {
    entries: Vec<Entry>,
    focusables: Vec<(usize, FocusHandle)>,
    close_root: Rc<dyn Fn()>,
    close_self: Option<Rc<dyn Fn()>>,
    open_sub: Signal<Option<usize>>,
    keyboard_sub: Signal<bool>,
    sub_bounds: Signal<Rect>,
    aim: Cell<Aim>,
    aim_anchor: Rc<Cell<Option<[f32; 2]>>>,
    trig_rect: Rc<Cell<Option<Rect>>>,
    next_ticket: Cell<u64>,
}

impl Drop for MenuShared {
    fn drop(&mut self) {
        Aim::change(&self.aim, Aim::Ready);
    }
}

/// 弹出菜单的无头状态（`Copy`）：管理菜单条目、键盘聚焦循环、子菜单展开与斜向移动楔形安全区；
/// 默认菜单界面也只调用这里的公开方法。通过 [`Menu::view`] 完全替换弹出菜单界面时可直接驱动交互
#[derive(Clone, Copy)]
pub struct MenuState {
    shared: crate::Stored<MenuShared>,
}

impl MenuState {
    /// 菜单中的全部条目描述（按顺序）
    pub fn entries(self) -> Vec<MenuEntryKind> {
        self.shared
            .get()
            .entries
            .iter()
            .map(|e| match e {
                Entry::Item { label, icon, shortcut, checked, danger, disabled, .. } => MenuEntryKind::Item {
                    label: label.clone(),
                    shortcut: shortcut.clone(),
                    checked: *checked,
                    danger: *danger,
                    disabled: *disabled,
                    has_icon: icon.is_some(),
                },
                Entry::Submenu { label, icon, disabled, .. } => MenuEntryKind::Submenu {
                    label: label.clone(),
                    disabled: *disabled,
                    has_icon: icon.is_some(),
                },
                Entry::Header(title) => MenuEntryKind::Header(title.clone()),
                Entry::Separator => MenuEntryKind::Separator,
            })
            .collect()
    }

    /// 菜单中是否存在带图标或勾选标记的项（决定是否统一预留前置图标列对齐）
    pub fn has_leading(self) -> bool {
        self.shared.get().entries.iter().any(|e| match e {
            Entry::Item { icon, checked, .. } => icon.is_some() || checked.is_some(),
            Entry::Submenu { icon, .. } => icon.is_some(),
            Entry::Header(_) | Entry::Separator => false,
        })
    }

    /// 当前正展开的子菜单所在条目下标，响应式
    pub fn open_sub(self) -> Option<usize> {
        self.shared.get().open_sub.get()
    }

    /// 第 `index` 项对应的子菜单此刻是否正展开，响应式
    pub fn is_open_sub(self, index: usize) -> bool {
        self.shared.get().open_sub.get() == Some(index)
    }

    /// 当前键盘焦点所在的条目下标，响应式
    pub fn active_index(self) -> Option<usize> {
        self.shared.get().focusables.iter().find(|(_, h)| h.is_focused()).map(|(i, _)| *i)
    }

    /// 第 `index` 项对应的焦点句柄（禁用的项、标题与分隔线返回 `None`）
    pub fn focus_handle(self, index: usize) -> Option<FocusHandle> {
        self.shared.get().focusables.iter().find(|(i, _)| *i == index).map(|(_, h)| *h)
    }

    /// 第一条可用项的焦点句柄
    pub fn first_focus_handle(self) -> Option<FocusHandle> {
        self.shared.get().focusables.first().map(|(_, h)| *h)
    }

    /// 当前菜单是否是嵌套子菜单（支持按 `←` / `Esc` 退回上级）
    pub fn is_submenu(self) -> bool {
        self.shared.get().close_self.is_some()
    }

    /// 渲染第 `index` 项配置的前置图标元素（未配置时返回 `None`）
    pub fn icon(self, index: usize) -> Option<Element> {
        match self.shared.get().entries.get(index)? {
            Entry::Item { icon: Some(ic), .. } | Entry::Submenu { icon: Some(ic), .. } => Some(ic()),
            _ => None,
        }
    }

    /// 关掉整棵菜单树
    pub fn close(self) {
        if let Some(shared) = self.shared.try_get() {
            Aim::change(&shared.aim, Aim::Ready);
            (shared.close_root)();
        }
    }

    /// 若是子菜单则只关闭本级并把焦点还给上级触发项，返回 `true`；根菜单时返回 `false`
    pub fn close_self(self) -> bool {
        let cb = self.shared.try_get().and_then(|s| s.close_self.clone());
        if let Some(back) = cb {
            back();
            true
        } else {
            false
        }
    }

    /// 激活第 `index` 项：普通可用项会关闭菜单并在作用域外执行回调；可用子菜单项会展开其子菜单。执行或展开时返回 `true`
    pub fn activate(self, index: usize) -> bool {
        let shared = self.shared.get();
        match shared.entries.get(index) {
            Some(Entry::Item { disabled: false, on_click, .. }) => {
                Aim::change(&shared.aim, Aim::Ready);
                let close_root = shared.close_root.clone();
                let on_click = on_click.clone();
                drop(shared);
                close_root();
                aureole::detached(|| on_click());
                true
            }
            Some(Entry::Submenu { disabled: false, .. }) => {
                drop(shared);
                self.open_submenu(index, false);
                true
            }
            _ => false,
        }
    }

    /// 立即展开第 `index` 项的子菜单；`via_keyboard` 为 `true` 时子菜单挂载后自动聚焦其首项
    pub fn open_submenu(self, index: usize, via_keyboard: bool) {
        self.commit_sub(Some(index), via_keyboard);
    }

    /// 立即关闭当前展开的子菜单
    pub fn close_submenu(self) {
        self.commit_sub(None, false);
    }

    fn commit_sub(self, target: Option<usize>, via_keyboard: bool) {
        let Some(shared) = self.shared.try_get() else { return };
        Aim::change(&shared.aim, Aim::Ready);
        shared.keyboard_sub.set(via_keyboard);
        if shared.open_sub.get_untracked() != target {
            shared.sub_bounds.set(Rect::default());
            shared.aim_anchor.set(None);
            shared.trig_rect.set(None);
            shared.open_sub.set(target);
        }
    }

    fn schedule_grace(self, target: Option<usize>) {
        let Some(shared) = self.shared.try_get() else { return };
        let ticket = shared.next_ticket.get().wrapping_add(1);
        shared.next_ticket.set(ticket);
        // 定时器归菜单所有，避免每次指针移动都给作用域追加一条清理回调。
        let timer = aureole::detached(|| after(Duration::from_millis(AIM_GRACE_MS), move || {
            let Some(shared) = self.shared.try_get() else { return };
            // 同一轮已经取出的过期回调可能来不及撤销。
            if let Aim::Waiting { target, ticket: active, .. } = shared.aim.get()
                && ticket == active
            {
                self.commit_sub(target, false);
            }
        }));
        Aim::change(&shared.aim, Aim::Waiting { target, ticket, timer });
    }

    /// 指针悬停到另一项时请求切换子菜单目标（若当前正展开着别的子菜单且处于瞄准安全区，会自动走宽限延时）
    pub fn request_hover(self, target: Option<usize>) {
        let shared = self.shared.get();
        let current = shared.open_sub.get_untracked();
        if current == target {
            Aim::change(&shared.aim, Aim::Ready);
            return;
        }
        if current.is_none() {
            drop(shared);
            self.commit_sub(target, false);
            return;
        }
        let has_anchor = shared.aim_anchor.get().is_some();
        drop(shared);
        if has_anchor && self.resolve_sub_rect().is_some() {
            self.schedule_grace(target);
        } else {
            self.commit_sub(target, false);
        }
    }

    /// 指针在已展开子菜单触发项上移动时更新瞄准起点与触发矩形
    pub fn handle_pointer_move_item(self, index: usize, window_pos: [f32; 2], local_pos: [f32; 2], item_bounds: Rect) {
        let shared = self.shared.get();
        if shared.open_sub.get_untracked() == Some(index) {
            shared.aim_anchor.set(Some(window_pos));
            if item_bounds.width > 0.0 && item_bounds.height > 0.0 {
                shared.trig_rect.set(Some(Rect {
                    x: window_pos[0] - local_pos[0],
                    y: window_pos[1] - local_pos[1],
                    width: item_bounds.width,
                    height: item_bounds.height,
                }));
            }
        }
    }

    /// 指针在菜单列表内移动时实时评估楔形安全区：移出安全区立刻切换，仍在斜向瞄准子菜单则续期宽限
    pub fn handle_pointer_move_list(self, window_pos: [f32; 2]) {
        let (target, anchor) = {
            let shared = self.shared.get();
            let Aim::Waiting { target, .. } = shared.aim.get() else { return };
            (target, shared.aim_anchor.get())
        };
        if let (Some(anchor), Some(rect)) = (anchor, self.resolve_sub_rect())
            && Self::in_aim_wedge(window_pos, anchor, rect)
        {
            self.schedule_grace(target);
        } else {
            self.commit_sub(target, false);
        }
    }

    /// 按步长在可用菜单项之间循环移动键盘焦点（正数向下、负数向上），返回新聚焦的条目下标
    pub fn step(self, delta: isize) -> Option<usize> {
        let shared = self.shared.get();
        Aim::change(&shared.aim, Aim::Ready);
        if shared.focusables.is_empty() {
            return None;
        }
        let at = shared.focusables.iter().position(|(_, h)| h.is_focused());
        let next = crate::cycle_index(at, delta, shared.focusables.len());
        let (idx, handle) = shared.focusables[next];
        handle.focus();
        Some(idx)
    }

    /// 处理菜单列表键盘导航（↑↓ 移动焦点，子菜单中 ← / Esc 退回上级）；消费按键时返回 `true`
    pub fn handle_key(self, e: &KeyEvent) -> bool {
        if e.composing { return false; }
        if self.is_submenu() && (e.is("ArrowLeft") || e.is("Escape")) {
            return self.close_self();
        }
        if e.is("ArrowDown") {
            self.step(1);
            true
        } else if e.is("ArrowUp") {
            self.step(-1);
            true
        } else {
            false
        }
    }

    /// 判断鼠标当前位置 `point` 是否落在从起点 `anchor` 指向已展开子菜单矩形 `rect` 的楔形安全区内
    pub fn in_aim_wedge(point: [f32; 2], anchor: [f32; 2], rect: Rect) -> bool {
        in_aim_wedge(point, anchor, rect)
    }

    /// 由当前触发项矩形与子菜单实测尺寸推算子菜单在窗口内的位置（含靠窗边自动翻转至左侧）
    pub fn resolve_sub_rect(self) -> Option<Rect> {
        let shared = self.shared.get();
        let trig = shared.trig_rect.get()?;
        let sub = shared.sub_bounds.get_untracked();
        if sub.width <= 0.0 || sub.height <= 0.0 {
            return None;
        }
        let [win_w, win_h] = aureole::window_size();
        let right_x = trig.x + trig.width + 2.0;
        let sub_x = if win_w <= 0.0 || right_x + sub.width <= win_w { right_x } else { (trig.x - 2.0 - sub.width).max(0.0) };
        let sub_y = if win_h > 0.0 { trig.y.min((win_h - sub.height).max(0.0)) } else { trig.y };
        Some(Rect { x: sub_x, y: sub_y, width: sub.width, height: sub.height })
    }

    /// 为第 `index` 项子菜单构建可直接传给 `.overlay(move || state.is_open_sub(index), overlay)` 的浮层（已接入楔形安全区与焦点退回）
    pub fn submenu_overlay(self, index: usize) -> Option<Overlay> {
        let (sub_menu, close_root, trigger_h, keyboard_sub, sub_bounds) = {
            let shared = self.shared.get();
            let Some(Entry::Submenu { disabled: false, menu: sub, .. }) = shared.entries.get(index) else {
                return None;
            };
            let trigger_h = shared.focusables.iter().find(|(i, _)| *i == index).map(|(_, h)| *h);
            (sub.clone(), shared.close_root.clone(), trigger_h, shared.keyboard_sub, shared.sub_bounds)
        };
        let close_this_sub: Rc<dyn Fn()> = Rc::new(move || {
            self.close_submenu();
            if let Some(h) = trigger_h {
                h.focus();
            }
        });
        let on_enter_sub: Rc<dyn Fn(bool)> = Rc::new(move |entered| {
            let Some(shared) = self.shared.try_get() else { return };
            // 前一个子菜单仍可能在退场，旧的离开事件不能取消新菜单的宽限期。
            if shared.open_sub.get_untracked() == Some(index) {
                if entered {
                    Aim::change(&shared.aim, Aim::Inside);
                } else if matches!(shared.aim.get(), Aim::Inside) {
                    shared.aim.set(Aim::Ready);
                }
            }
        });
        Some(
            Overlay::new(move || {
                let focus_kb = keyboard_sub.get_untracked();
                crate::motion::enter(
                    sub_menu.build_popup(close_root.clone(), Some(close_this_sub.clone()), focus_kb, Some(sub_bounds), Some(on_enter_sub.clone())),
                    -2.0,
                    1.0,
                    100,
                )
            })
            .placement(Placement::right().start())
            .offset(2)
            .on_dismiss(move |_| {
                if self.shared.try_get().is_some_and(|s| s.open_sub.get_untracked() == Some(index)) {
                    self.close_submenu();
                }
            }),
        )
    }
}

type MenuCustomView = Rc<dyn Fn(MenuState) -> Element>;

/// 菜单子部位局部样式覆写
#[derive(Clone, Default)]
struct MenuStyles {
    list: Style,
    item: Style,
    danger: Style,
    icon: Style,
    check: Style,
    chevron: Style,
    header: Style,
    shortcut: Style,
    separator: Style,
}

/// 显式菜单项构建器，[`menu_item`] 建，配合 [`Menu::entry`] 显式声明每一项的图标、快捷键、勾选、危险与禁用属性，
/// 避免复杂菜单里依赖“修饰上一项”的隐式顺序
#[derive(Clone)]
pub struct MenuItem {
    label: String,
    icon: Option<IconFn>,
    shortcut: Option<String>,
    checked: Option<bool>,
    danger: bool,
    disabled: bool,
    on_click: Rc<dyn Fn()>,
}

/// 构造一条独立的菜单项，传给 [`Menu::entry`]
pub fn menu_item(label: impl Into<String>, on_click: impl Fn() + 'static) -> MenuItem {
    MenuItem { label: label.into(), icon: None, shortcut: None, checked: None, danger: false, disabled: false, on_click: Rc::new(on_click) }
}

impl MenuItem {
    /// 设置前置图标
    pub fn icon<V: View>(mut self, icon: impl Fn() -> V + 'static) -> Self {
        self.icon = Some(Rc::new(move || icon().into_element()));
        self
    }

    /// 设置右侧快捷键展示文本（如 `"CmdOrCtrl+S"` 按当前平台格式化）
    pub fn shortcut(mut self, keys: impl Into<String>) -> Self {
        self.shortcut = Some(crate::chord::chord_label(&keys.into()));
        self
    }

    /// 设置勾选状态（`true` 显示对勾，`false` 保留对齐空位）
    pub fn checked(mut self, checked: bool) -> Self {
        self.checked = Some(checked);
        self
    }

    /// 设为危险操作项（使用危险色）
    pub fn danger(mut self, danger: bool) -> Self {
        self.danger = danger;
        self
    }

    /// 设置禁用状态
    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }
}

/// 一个菜单，[`menu`] 建。克隆只加引用计数
#[derive(Clone, Default)]
pub struct Menu {
    entries: Vec<Entry>,
    styles: MenuStyles,
    view: Option<MenuCustomView>,
}

/// 空的菜单
pub fn menu() -> Menu {
    Menu::default()
}

impl Menu {
    /// 追加一条通过 [`menu_item`] 显式构造的菜单项
    pub fn entry(mut self, item: MenuItem) -> Self {
        self.entries.push(Entry::Item {
            label: item.label,
            icon: item.icon,
            shortcut: item.shortcut,
            checked: item.checked,
            danger: item.danger,
            disabled: item.disabled,
            on_click: item.on_click,
        });
        self
    }

    /// 一项：选了它调用 `on_click`
    pub fn item(mut self, label: impl Into<String>, on_click: impl Fn() + 'static) -> Self {
        self.entries.push(Entry::Item {
            label: label.into(),
            icon: None,
            shortcut: None,
            checked: None,
            danger: false,
            disabled: false,
            on_click: Rc::new(on_click),
        });
        self
    }

    /// 危险的一项（删除、退出）：危险色的字
    pub fn danger(mut self, label: impl Into<String>, on_click: impl Fn() + 'static) -> Self {
        self.entries.push(Entry::Item {
            label: label.into(),
            icon: None,
            shortcut: None,
            checked: None,
            danger: true,
            disabled: false,
            on_click: Rc::new(on_click),
        });
        self
    }

    /// 嵌套子菜单（悬停、点击或按 → 在侧边展开，支持斜向移动楔形安全区与多级嵌套）
    pub fn submenu(mut self, label: impl Into<String>, sub: Menu) -> Self {
        self.entries.push(Entry::Submenu { label: label.into(), icon: None, disabled: false, menu: sub });
        self
    }

    /// 给上一项或上一个子菜单加上前置图标（如 `.icon(icons::folder_plus)`）
    pub fn icon<V: View>(mut self, icon: impl Fn() -> V + 'static) -> Self {
        let f: IconFn = Rc::new(move || icon().into_element());
        if let Some(Entry::Item { icon: slot, .. } | Entry::Submenu { icon: slot, .. }) = self.entries.last_mut() {
            *slot = Some(f);
        }
        self
    }

    /// 上一项右边显示的快捷键（只是显示，快捷键本身用 `aureole::shortcut` 登记）。写成 `"CmdOrCtrl+R"` 时按平台的习惯显示
    pub fn shortcut(mut self, keys: impl Into<String>) -> Self {
        if let Some(Entry::Item { shortcut, .. }) = self.entries.last_mut() {
            *shortcut = Some(crate::chord::chord_label(&keys.into()));
        }
        self
    }

    /// 给上一项标出勾选状态（`true` 显示对勾，`false` 留出对齐空位；适合排序、开关型菜单项）
    pub fn checked(mut self, checked: bool) -> Self {
        if let Some(Entry::Item { checked: slot, .. }) = self.entries.last_mut() {
            *slot = Some(checked);
        }
        self
    }

    /// 禁用上一项或上一个子菜单（置灰、不可点击，键盘 ↑↓ 自动跳过）
    pub fn disabled(mut self, disabled: bool) -> Self {
        if let Some(Entry::Item { disabled: slot, .. } | Entry::Submenu { disabled: slot, .. }) = self.entries.last_mut() {
            *slot = disabled;
        }
        self
    }

    /// 分组小标题（不可点，说明后面几项的用途）
    pub fn header(mut self, title: impl Into<String>) -> Self {
        self.entries.push(Entry::Header(title.into()));
        self
    }

    /// 一条分隔线
    pub fn separator(mut self) -> Self {
        self.entries.push(Entry::Separator);
        self
    }

    /// 菜单里是不是还没有任何项
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// 覆写弹出菜单列表容器样式
    pub fn list_style(mut self, style: &Style) -> Self {
        self.styles.list = self.styles.list.extend(style);
        self
    }

    /// 覆写菜单项行样式（支持 `hovered` / `selected` / `disabled` 等状态）
    pub fn item_style(mut self, style: &Style) -> Self {
        self.styles.item = self.styles.item.extend(style);
        self
    }

    /// 覆写危险菜单项样式
    pub fn danger_style(mut self, style: &Style) -> Self {
        self.styles.danger = self.styles.danger.extend(style);
        self
    }

    /// 覆写前置图标容器样式
    pub fn icon_style(mut self, style: &Style) -> Self {
        self.styles.icon = self.styles.icon.extend(style);
        self
    }

    /// 覆写右侧勾选标记样式
    pub fn check_style(mut self, style: &Style) -> Self {
        self.styles.check = self.styles.check.extend(style);
        self
    }

    /// 覆写子菜单右箭头样式
    pub fn chevron_style(mut self, style: &Style) -> Self {
        self.styles.chevron = self.styles.chevron.extend(style);
        self
    }

    /// 覆写分组小标题样式
    pub fn header_style(mut self, style: &Style) -> Self {
        self.styles.header = self.styles.header.extend(style);
        self
    }

    /// 覆写快捷键提示文字样式
    pub fn shortcut_style(mut self, style: &Style) -> Self {
        self.styles.shortcut = self.styles.shortcut.extend(style);
        self
    }

    /// 覆写菜单项分隔线样式
    pub fn separator_style(mut self, style: &Style) -> Self {
        self.styles.separator = self.styles.separator.extend(style);
        self
    }

    /// 完全替换弹出菜单界面：菜单条目、键盘聚焦循环、子菜单展开与楔形安全区保留在 [`MenuState`] 中
    pub fn view<V: View>(mut self, view: impl Fn(MenuState) -> V + 'static) -> Self {
        self.view = Some(Rc::new(move |state| view(state).into_element()));
        self
    }

    /// 把菜单建成可放进自定义 [`Overlay`] 的弹出元素；选了项、按 Esc 或关闭时调用 `on_close`
    pub fn into_popup(self, on_close: impl Fn() + 'static) -> Element {
        let close: Rc<dyn Fn()> = Rc::new(on_close);
        crate::motion::enter(self.build_popup(close, None, false, None, None), -4.0, 1.0, 120)
    }

    /// 弹出来的那一块：`close_root` 关掉整棵菜单树；`close_self` 仅在子菜单里关闭本级并返回上级焦点；
    /// `report_bounds` 与 `on_enter_self` 供上级菜单构建斜向移动的楔形安全区
    fn build_popup(
        &self,
        close_root: Rc<dyn Fn()>,
        close_self: Option<Rc<dyn Fn()>>,
        focus_first: bool,
        report_bounds: Option<Signal<Rect>>,
        on_enter_self: Option<Rc<dyn Fn(bool)>>,
    ) -> Element {
        let mut focusables: Vec<(usize, FocusHandle)> = Vec::new();
        for (idx, entry) in self.entries.iter().enumerate() {
            let enabled = match entry {
                Entry::Item { disabled, .. } | Entry::Submenu { disabled, .. } => !disabled,
                Entry::Header(_) | Entry::Separator => false,
            };
            if enabled {
                focusables.push((idx, FocusHandle::new()));
            }
        }
        let state = MenuState {
            shared: crate::Stored::new(MenuShared {
                entries: self.entries.clone(),
                focusables,
                close_root,
                close_self,
                open_sub: signal(None),
                keyboard_sub: signal(false),
                sub_bounds: signal(Rect::default()),
                aim: Cell::default(),
                aim_anchor: Rc::new(Cell::new(None)),
                trig_rect: Rc::new(Cell::new(None)),
                next_ticket: Cell::new(0),
            }),
        };

        let mut list = if let Some(custom) = &self.view {
            custom(state)
        } else {
            let has_leading = state.has_leading();
            let mut list = column().style(&part::LIST.style()).style(&self.styles.list).accessibility_role(Role::Menu);

            for (idx, entry) in state.entries().into_iter().enumerate() {
                list = list.child(match entry {
                    MenuEntryKind::Separator => rect().style(&part::SEPARATOR.style()).style(&self.styles.separator).accessibility_hidden(true),
                    MenuEntryKind::Header(title) => text(title.clone()).style(&part::HEADER.style()).style(&self.styles.header).accessibility_role(Role::Heading).accessibility_name(title),
                    MenuEntryKind::Item { label, shortcut, checked, danger, disabled, has_icon } => {
                        let role = if checked.is_some() { Role::MenuItemCheckBox } else { Role::MenuItem };
                        let mut item = row()
                            .style(&part::ITEM.style())
                            .style(&self.styles.item)
                            .name(format!("menu:{label}"))
                            .disabled(disabled)
                            .accessibility_role(role)
                            .accessibility_name(label.clone());
                        if let Some(val) = checked {
                            item = item.accessibility_checked(aureole::Toggled::from(val));
                        }

                        if has_leading {
                            let mut lead = if let Some(ic) = state.icon(idx) {
                                row().style(&part::ICON.style()).style(&self.styles.icon).child(ic.size(14, 14).shrink(0))
                            } else if checked == Some(true) {
                                row().style(&part::ICON.style()).style(&self.styles.icon).child(glyphs::check_small(13.0))
                            } else {
                                row().style(&part::ICON.style()).style(&self.styles.icon)
                            };
                            if danger && !aureole::theme::is_unstyled() {
                                lead = lead.color(aureole::theme::tone(|p| p.danger));
                            }
                            item = item.child(lead);
                        }

                        item = item.child(text(label).grow(1));

                        if has_icon && checked == Some(true) {
                            item = item.child(row().style(&part::CHECK.style()).style(&self.styles.check).child(glyphs::check_small(13.0)));
                        }
                        if danger {
                            item = item.style(&part::DANGER.style()).style(&self.styles.danger);
                        }
                        if let Some(keys) = shortcut {
                            item = item.child(text(keys).style(&part::SHORTCUT.style()).style(&self.styles.shortcut));
                        }
                        if !disabled {
                            item = item
                                .focusable(true)
                                .on_hover(move |entered| {
                                    if entered {
                                        state.request_hover(None);
                                    }
                                })
                                .on_click(move || {
                                    state.activate(idx);
                                });
                            if let Some(h) = state.focus_handle(idx) {
                                item = item.focus_handle(h);
                            }
                        }
                        item
                    }
                    MenuEntryKind::Submenu { label, disabled, .. } => {
                        let sub_open = move || state.is_open_sub(idx);
                        let sub_states = States::new().selected(sub_open);
                        let mut item = row()
                            .style_with(&part::ITEM.style(), &sub_states)
                            .style_with(&self.styles.item, &sub_states)
                            .name(format!("menu:{label}"))
                            .disabled(disabled)
                            .accessibility_role(Role::MenuItem)
                            .accessibility_name(label.clone())
                            .accessibility_expanded(sub_open);

                        if has_leading {
                            let lead = if let Some(ic) = state.icon(idx) {
                                row().style(&part::ICON.style()).style(&self.styles.icon).child(ic.size(14, 14).shrink(0))
                            } else {
                                row().style(&part::ICON.style()).style(&self.styles.icon)
                            };
                            item = item.child(lead);
                        }

                        item = item.child(text(label).grow(1)).child(glyphs::chevron_right(11.0).style(&part::CHEVRON.style()).style(&self.styles.chevron));

                        if !disabled {
                            if let Some(h) = state.focus_handle(idx) {
                                item = item.focus_handle(h);
                            }
                            let own_bounds = signal(Rect::default());
                            item = item
                                .report_bounds(own_bounds)
                                .focusable(true)
                                .on_hover(move |entered| {
                                    if entered {
                                        state.request_hover(Some(idx));
                                    }
                                })
                                .on_pointer_move(move |e: &PointerEvent| {
                                    state.handle_pointer_move_item(idx, e.window_position, e.position, own_bounds.get_untracked());
                                })
                                .on_click(move || state.open_submenu(idx, false))
                                .on_key_down(move |e: &KeyEvent| {
                                    if e.is("ArrowRight") || e.is("Enter") || e.is(" ") {
                                        state.open_submenu(idx, true);
                                        e.stop_propagation();
                                    }
                                });
                            if let Some(sub_overlay) = state.submenu_overlay(idx) {
                                item = item.overlay(sub_open, sub_overlay);
                            }
                        }
                        item
                    }
                });
            }

            list = list
                .on_pointer_move(move |e: &PointerEvent| state.handle_pointer_move_list(e.window_position))
                .on_key_down(move |e: &KeyEvent| {
                    if state.handle_key(e) {
                        e.stop_propagation();
                    }
                });
            list
        };

        if let Some(bounds_sig) = report_bounds {
            list = list.report_bounds(bounds_sig);
        }
        if let Some(enter_cb) = on_enter_self {
            list = list.on_hover(move |entered| enter_cb(entered));
        }
        if focus_first && let Some(h) = state.first_focus_handle() {
            list = list.on_mount(move || h.focus());
        }
        list
    }
}

/// 判断鼠标当前位置 `p` 是否仍在从起点 `anchor` 指向已展开子菜单矩形 `rect` 的楔形（三角形）安全区内。
/// 同时支持子菜单展在右侧与靠窗边翻转到左侧两种方向
fn in_aim_wedge(p: [f32; 2], anchor: [f32; 2], rect: Rect) -> bool {
    if rect.width <= 0.0 || rect.height <= 0.0 {
        return false;
    }
    const PAD: f32 = 10.0;
    let top = rect.y - PAD;
    let bottom = rect.y + rect.height + PAD;

    if rect.x >= anchor[0] {
        // 子菜单在右侧：必须向右逼近，且落在 (anchor, 子菜单左上, 子菜单左下) 构成的三角形内
        if p[0] <= anchor[0] || p[0] > rect.x + 4.0 {
            return false;
        }
        point_in_triangle(p, anchor, [rect.x + 2.0, top], [rect.x + 2.0, bottom])
    } else if rect.x + rect.width <= anchor[0] {
        // 子菜单翻转到了左侧：必须向左逼近，且落在 (anchor, 子菜单右上, 子菜单右下) 构成的三角形内
        let edge = rect.x + rect.width;
        if p[0] >= anchor[0] || p[0] < edge - 4.0 {
            return false;
        }
        point_in_triangle(p, anchor, [edge - 2.0, top], [edge - 2.0, bottom])
    } else {
        false
    }
}

fn point_in_triangle(p: [f32; 2], a: [f32; 2], b: [f32; 2], c: [f32; 2]) -> bool {
    let cross = |u: [f32; 2], v: [f32; 2], w: [f32; 2]| (u[0] - w[0]) * (v[1] - w[1]) - (v[0] - w[0]) * (u[1] - w[1]);
    let d1 = cross(p, a, b);
    let d2 = cross(p, b, c);
    let d3 = cross(p, c, a);
    let has_neg = d1 < 0.0 || d2 < 0.0 || d3 < 0.0;
    let has_pos = d1 > 0.0 || d2 > 0.0 || d3 > 0.0;
    !(has_neg && has_pos)
}

/// 给元素、图标按钮、列表、树的行和状态栏项挂菜单
pub trait MenuExt: Sized {
    /// 点它弹出菜单（在它下面，左边对齐）
    fn menu(self, menu: Menu) -> Self;
    /// 点它弹出动态菜单（每次打开时调用 `menu` 按此刻的状态生成；返回空菜单时不弹出）
    fn menu_dynamic(self, menu: impl Fn() -> Menu + 'static) -> Self;
    /// 点右键弹出菜单（在指针的位置）；`menu` 每次打开时调用，返回空菜单时不弹出
    fn context_menu(self, menu: impl Fn() -> Menu + 'static) -> Self;
}

impl MenuExt for Element {
    fn menu(self, menu: Menu) -> Self {
        self.menu_dynamic(move || menu.clone())
    }

    fn menu_dynamic(self, menu: impl Fn() -> Menu + 'static) -> Self {
        let open = signal(None::<Menu>);
        let close: Rc<dyn Fn()> = Rc::new(move || open.set(None));
        let overlay = Overlay::new(move || {
            let current = open.get_untracked().unwrap_or_default();
            crate::motion::enter(current.build_popup(close.clone(), None, false, None, None), -4.0, 1.0, 120)
        })
        .placement(Placement::bottom().start())
        .offset(4)
        .auto_focus(true)
        .on_dismiss(move |_| open.set(None));
        self.accessibility_expanded(move || open.get().is_some())
            .on_click(move || {
                if open.get_untracked().is_some() {
                    open.set(None);
                } else {
                    let built = menu();
                    if !built.is_empty() {
                        open.set(Some(built));
                    }
                }
            })
            .overlay(move || open.get().is_some(), overlay)
    }

    fn context_menu(self, menu: impl Fn() -> Menu + 'static) -> Self {
        let open = signal(None::<Menu>);
        let anchor = signal([0.0f32; 2]);
        let close: Rc<dyn Fn()> = Rc::new(move || open.set(None));
        let overlay = Overlay::new(move || {
            let current = open.get_untracked().unwrap_or_default();
            crate::motion::enter(current.build_popup(close.clone(), None, false, None, None), -4.0, 1.0, 120)
        })
        .at(anchor)
        .placement(Placement::bottom().start())
        .auto_focus(true)
        .on_dismiss(move |_| open.set(None));
        self.on_secondary_click(move |e: &ClickEvent| {
            let built = menu();
            if !built.is_empty() {
                e.stop_propagation();
                anchor.set(e.window_position);
                open.set(Some(built));
            }
        })
        .overlay(move || open.get().is_some(), overlay)
    }
}

macro_rules! builder_menus {
    ($($ty:ty),*) => {$(
        impl MenuExt for $ty {
            fn menu(self, menu: Menu) -> Self {
                self.element(move |el| el.menu(menu))
            }
            fn menu_dynamic(self, menu: impl Fn() -> Menu + 'static) -> Self {
                self.element(move |el| el.menu_dynamic(menu))
            }
            fn context_menu(self, menu: impl Fn() -> Menu + 'static) -> Self {
                self.element(move |el| el.context_menu(menu))
            }
        }
    )*};
}

builder_menus!(crate::ListRow, crate::TreeRow, crate::IconButton);

impl MenuExt for crate::StatusItem {
    fn menu(self, menu: Menu) -> Self {
        self.mark_interactive().element(move |el| el.menu(menu))
    }
    fn menu_dynamic(self, menu: impl Fn() -> Menu + 'static) -> Self {
        self.mark_interactive().element(move |el| el.menu_dynamic(menu))
    }
    fn context_menu(self, menu: impl Fn() -> Menu + 'static) -> Self {
        self.element(move |el| el.context_menu(menu))
    }
}
