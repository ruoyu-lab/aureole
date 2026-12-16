//! 应用外壳：侧栏 + 内容区，内容区按选中的那一项换页；顶上可以单独有一条标题栏。侧栏能整个藏起来；窗口窄时平时藏着，打开时盖在内容上面。
//! 对话框、轻提示也显示在这里。

use std::rc::Rc;

use aureole::prelude::*;
use aureole::{Number, title_bar_info, window_size};

use crate::parts::shell as part;
use crate::{StatusBar, TopBar};

/// 窗口比这个窄时侧栏平时藏着，逻辑像素
const NARROW: f32 = 640.0;
/// 一体的窗口里，自己画的窗口按钮多高
const CONTROLS: f32 = 36.0;
/// 窗口顶上一条（标题栏、侧栏最上面）至少多高
const STRIP: f32 = 38.0;

enum Entry<K> {
    Item(Box<Item<K>>),
    Section(String),
}

/// 侧栏的一项
struct Item<K> {
    key: K,
    label: String,
    icon: Element,
    badge: Option<Rc<dyn Fn() -> usize>>,
}

/// 应用外壳侧栏条目的只读描述，供 [`ShellState::entries`] 返回
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ShellEntry<K> {
    /// 分组标题
    Section(String),
    /// 可选中的页面导航项
    Item {
        /// 这一项的页面键
        key: K,
        /// 显示标题
        label: String,
    },
}

struct ShellShared<K: 'static> {
    entries: Vec<ShellEntry<K>>,
    items: Vec<(K, String)>,
    badges: Vec<(K, Rc<dyn Fn() -> usize>)>,
    content: Rc<dyn Fn(K) -> Element>,
    min_side: f32,
    max_side: f32,
    default_width: f32,
}

/// 应用外壳的无头状态（`Copy`）：管理当前页、侧栏收起/窄窗浮出态、侧栏宽度边界、徽标计数与键盘切页；
/// 默认外壳界面也只调用这里的公开方法。通过 [`Shell::view`] 完全替换默认界面时可直接驱动导航与页面切换（且仍自动保留对话框/轻提示/命令面板宿主）
pub struct ShellState<K: Clone + PartialEq + 'static> {
    selected: Signal<K>,
    collapsed: Signal<bool>,
    over: Signal<bool>,
    width: Signal<f32>,
    shared: crate::Stored<ShellShared<K>>,
}

impl<K: Clone + PartialEq + 'static> Clone for ShellState<K> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<K: Clone + PartialEq + 'static> Copy for ShellState<K> {}

impl<K: Clone + PartialEq + 'static> ShellState<K> {
    /// 当前选中的页面键，响应式
    pub fn selected(self) -> K {
        self.selected.get()
    }

    /// 指定键是否为当前选中页，响应式
    pub fn is_selected(self, key: &K) -> bool {
        self.selected.with(|cur| cur == key)
    }

    /// 宽窗口下用户是否收起了侧栏，响应式
    pub fn is_collapsed(self) -> bool {
        self.collapsed.get()
    }

    /// 窗口是否处于窄屏模式（宽度小于阈值时侧栏自动切换为浮层抽屉模式），响应式
    pub fn is_narrow(self) -> bool {
        window_size()[0] < NARROW
    }

    /// 侧栏是否正以窄屏浮层盖在内容区上方，响应式
    pub fn is_floating(self) -> bool {
        self.is_narrow() && self.over.get()
    }

    /// 侧栏是否正与内容区并排显示，响应式
    pub fn is_beside(self) -> bool {
        !self.is_narrow() && !self.collapsed.get()
    }

    /// 侧栏当前是否可见（并排或浮出），响应式
    pub fn is_sidebar_visible(self) -> bool {
        self.is_beside() || self.is_floating()
    }

    /// 当前窗口宽度下侧栏允许的 `[min, max]` 宽度范围，响应式
    pub fn sidebar_bounds(self) -> (f32, f32) {
        let shared = self.shared.get();
        let win_w = window_size()[0];
        let hi = if win_w > 0.0 { (win_w - 280.0).max(shared.min_side).min(shared.max_side) } else { shared.max_side };
        (shared.min_side, hi)
    }

    /// 当前侧栏宽度（已按边界钳制），响应式
    pub fn sidebar_width(self) -> f32 {
        let (lo, hi) = self.sidebar_bounds();
        self.width.get().clamp(lo, hi)
    }

    /// 默认侧栏宽度（双击拖动边线时还原至此值）
    pub fn default_sidebar_width(self) -> f32 {
        self.shared.get().default_width
    }

    /// 侧栏宽度绑定的原始信号
    pub fn sidebar_width_signal(self) -> Signal<f32> {
        self.width
    }

    /// 全部导航项 `(键, 标题)`（按添加顺序）
    pub fn items(self) -> Vec<(K, String)> {
        self.shared.get().items.clone()
    }

    /// 全部侧栏条目（含分组标题与导航项）
    pub fn entries(self) -> Vec<ShellEntry<K>> {
        self.shared.get().entries.clone()
    }

    /// 指定导航项是否配置了动态徽标
    pub fn has_badge(self, key: &K) -> bool {
        self.shared.get().badges.iter().any(|(k, _)| k == key)
    }

    /// 读取指定导航项的徽标计数，响应式；未配置徽标时返回 `0`
    pub fn badge_count(self, key: &K) -> usize {
        let reader = self.shared.get().badges.iter().find(|(k, _)| k == key).map(|(_, f)| f.clone());
        reader.map_or(0, |f| f())
    }

    /// 切换到指定页面，并在窄屏浮出模式下自动收起浮出侧栏
    pub fn select(self, key: K) {
        self.selected.set(key);
        self.over.set(false);
    }

    /// 切换侧栏展开/收起（窄屏下切换浮层，宽屏下切换 `collapsed`）
    pub fn toggle_collapsed(self) {
        if untracked(|| self.is_narrow()) {
            self.over.update(|o| *o = !*o);
        } else {
            self.collapsed.update(|c| *c = !*c);
        }
    }

    /// 直接设置宽屏下侧栏是否收起
    pub fn set_collapsed(self, collapsed: bool) {
        self.collapsed.set(collapsed);
    }

    /// 关闭窄屏下浮出的侧栏遮罩
    pub fn close_floating(self) {
        self.over.set(false);
    }

    /// 设置侧栏宽度（自动钳制到有效范围）
    pub fn set_sidebar_width(self, width: f32) {
        let (lo, hi) = untracked(|| self.sidebar_bounds());
        self.width.set(width.clamp(lo, hi));
    }

    /// 按步长循环切换页面（正数向下、负数向上）
    pub fn step(self, delta: isize) {
        let shared = self.shared.get();
        if shared.items.is_empty() {
            return;
        }
        let at = shared.items.iter().position(|(k, _)| *k == self.selected.get_untracked()).unwrap_or(0) as isize;
        let next = (at + delta).rem_euclid(shared.items.len() as isize) as usize;
        if let Some((key, _)) = shared.items.get(next) {
            let key = key.clone();
            drop(shared);
            self.selected.set(key);
        }
    }

    /// 处理侧栏上下方向键切页；消费按键时返回 `true`
    pub fn handle_nav_key(self, e: &KeyEvent) -> bool {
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

    /// 处理根容器按键（窄屏侧栏浮出时按 Esc 收起）；消费按键时返回 `true`
    pub fn handle_root_key(self, e: &KeyEvent) -> bool {
        if e.is("Escape") && untracked(|| self.is_floating()) {
            self.close_floating();
            true
        } else {
            false
        }
    }

    /// 构建指定页面键对应的内容区元素（调用 `.content(..)` 注册的回调）
    pub fn page(self, key: K) -> Element {
        (self.shared.get().content)(key)
    }
}

type ShellCustomView<K> = Box<dyn FnOnce(ShellState<K>) -> Element>;

/// 应用外壳的局部子部位样式覆写
#[derive(Clone, Default)]
struct ShellStyles {
    sidebar: Style,
    nav_item: Style,
    nav_icon: Style,
    nav_label: Style,
    nav_badge: Style,
    section: Style,
    footer: Style,
    content: Style,
    toggle: Style,
    line: Style,
    scrim: Style,
}

/// 应用外壳，[`shell`] 建
pub struct Shell<K: Clone + PartialEq + 'static> {
    selected: Signal<K>,
    entries: Vec<Entry<K>>,
    footer: Vec<Element>,
    content: Option<Rc<dyn Fn(K) -> Element>>,
    collapsed: Option<Signal<bool>>,
    sidebar_width: Option<Signal<f32>>,
    sidebar_range: (f32, f32),
    top_bar: Option<TopBar>,
    status_bar: Option<StatusBar>,
    styles: ShellStyles,
    view: Option<ShellCustomView<K>>,
    after: crate::ElementCalls,
}

/// 选中的项绑定到 `selected`（点侧栏的项改它，代码里改它就跳到那一页）
pub fn shell<K: Clone + PartialEq + 'static>(selected: Signal<K>) -> Shell<K> {
    Shell {
        selected,
        entries: Vec::new(),
        footer: Vec::new(),
        content: None,
        collapsed: None,
        sidebar_width: None,
        sidebar_range: (180.0, 380.0),
        top_bar: None,
        status_bar: None,
        styles: ShellStyles::default(),
        view: None,
        after: Vec::new(),
    }
}

impl<K: Clone + PartialEq + 'static> Shell<K> {
    /// 侧栏里的一项：选中它时内容区显示 `key` 对应的页。`icon` 是任何元素（图标、一个字）
    pub fn item(mut self, key: K, label: impl Into<String>, icon: impl View) -> Self {
        self.entries.push(Entry::Item(Box::new(Item { key, label: label.into(), icon: icon.into_element(), badge: None })));
        self
    }

    /// 给上一项加一个数（未读、待办），是 0 时不显示
    pub fn badge(mut self, count: impl Fn() -> usize + 'static) -> Self {
        if let Some(Entry::Item(item)) = self.entries.last_mut() {
            item.badge = Some(Rc::new(count));
        }
        self
    }

    /// 一段的标题，后面的项归到这一段
    pub fn section(mut self, title: impl Into<String>) -> Self {
        self.entries.push(Entry::Section(title.into()));
        self
    }

    /// 侧栏底部的东西（头像、账户名、设置入口），可以加几个，排成一行
    pub fn footer(mut self, view: impl View) -> Self {
        self.footer.push(view.into_element());
        self
    }

    /// 内容区：`page` 是选中的项，返回这一页。换页时整页重建、淡入一点点
    pub fn content<V: View>(mut self, page: impl Fn(K) -> V + 'static) -> Self {
        self.content = Some(Rc::new(move |key| page(key).into_element()));
        self
    }

    /// 窗口顶上单独的一条标题栏（[`crate::top_bar`]）：标题、左右两边的按钮，侧栏和内容区在它下面。
    /// 不设时是一体的：侧栏和内容直接顶到窗口上边
    pub fn top_bar(mut self, bar: TopBar) -> Self {
        self.top_bar = Some(bar);
        self
    }

    /// 窗口底部的细长状态栏（[`crate::status_bar`]），横跨在侧栏与内容区下方
    pub fn status_bar(mut self, bar: StatusBar) -> Self {
        self.status_bar = Some(bar);
        self
    }

    /// 侧栏藏没藏绑定到 `collapsed`（记住用户的选择）。不设时自己记。窗口窄时不看它：平时藏着，点左上角的按钮时盖在内容上面，
    /// 选了一页、点内容、按 Esc 又藏起来
    pub fn collapsed(mut self, collapsed: Signal<bool>) -> Self {
        self.collapsed = Some(collapsed);
        self
    }

    /// 侧栏宽度绑定到 `width`（逻辑像素，按住侧栏与内容区交界左右拖动会直接更新它）。不设时由外壳按外观大小自己管理
    pub fn sidebar_width(mut self, width: Signal<f32>) -> Self {
        self.sidebar_width = Some(width);
        self
    }

    /// 拖动调整侧栏宽度允许的最小、最大范围（逻辑像素，默认 `180.0..=380.0`）
    pub fn sidebar_range(mut self, min: impl Number, max: impl Number) -> Self {
        let min = min.to_f32().max(80.0);
        self.sidebar_range = (min, max.to_f32().max(min));
        self
    }

    /// 覆写侧栏容器样式（支持 `open` 状态表示窄窗浮出态）
    pub fn sidebar_style(mut self, style: &Style) -> Self {
        self.styles.sidebar = self.styles.sidebar.extend(style);
        self
    }

    /// 覆写侧栏导航项样式（支持 `selected` 选中态）
    pub fn nav_item_style(mut self, style: &Style) -> Self {
        self.styles.nav_item = self.styles.nav_item.extend(style);
        self
    }

    /// 覆写侧栏导航项图标容器样式（支持 `selected` 选中态）
    pub fn nav_icon_style(mut self, style: &Style) -> Self {
        self.styles.nav_icon = self.styles.nav_icon.extend(style);
        self
    }

    /// 覆写侧栏导航项文字样式
    pub fn nav_label_style(mut self, style: &Style) -> Self {
        self.styles.nav_label = self.styles.nav_label.extend(style);
        self
    }

    /// 覆写侧栏导航项徽标样式（支持 `selected` 选中态）
    pub fn nav_badge_style(mut self, style: &Style) -> Self {
        self.styles.nav_badge = self.styles.nav_badge.extend(style);
        self
    }

    /// 覆写侧栏分组标题样式
    pub fn section_style(mut self, style: &Style) -> Self {
        self.styles.section = self.styles.section.extend(style);
        self
    }

    /// 覆写侧栏底部区域样式
    pub fn footer_style(mut self, style: &Style) -> Self {
        self.styles.footer = self.styles.footer.extend(style);
        self
    }

    /// 覆写右侧内容区样式（支持 `open` 状态表示带独立顶栏）
    pub fn content_style(mut self, style: &Style) -> Self {
        self.styles.content = self.styles.content.extend(style);
        self
    }

    /// 覆写收起/展开侧栏按钮样式
    pub fn toggle_style(mut self, style: &Style) -> Self {
        self.styles.toggle = self.styles.toggle.extend(style);
        self
    }

    /// 覆写侧栏与内容区之间的分隔线样式
    pub fn line_style(mut self, style: &Style) -> Self {
        self.styles.line = self.styles.line.extend(style);
        self
    }

    /// 覆写窄窗下侧栏浮出时的遮罩样式
    pub fn scrim_style(mut self, style: &Style) -> Self {
        self.styles.scrim = self.styles.scrim.extend(style);
        self
    }

    /// 完全替换默认外壳界面：当前页、侧栏收起/窄屏浮出态、侧栏宽度、徽标计数、键盘导航与页面构建保留在 [`ShellState`] 中，
    /// 外层仍自动包入 [`crate::host`] 以支持对话框、轻提示与命令面板
    pub fn view<V: View>(mut self, view: impl FnOnce(ShellState<K>) -> V + 'static) -> Self {
        self.view = Some(Box::new(move |state| view(state).into_element()));
        self
    }

    /// 建成元素
    pub fn build(self) -> Element {
        let Shell { selected, entries, footer, content, collapsed, sidebar_width, sidebar_range, top_bar, status_bar, styles, view, after } = self;
        let default_wide = part::sidebar_width(&aureole::theme::metrics());
        let width = sidebar_width.unwrap_or_else(|| signal(default_wide));
        let (min_side, max_side) = sidebar_range;
        let has_separate_bar = top_bar.as_ref().is_some_and(|b| !b.is_integrated());
        let bar_line_style = top_bar.as_ref().map(crate::TopBar::custom_line_style).unwrap_or_default();
        let collapsed = collapsed.unwrap_or_else(|| signal(false));
        // 窗口窄时打开的：盖在内容上面
        let over = signal(false);

        let mut shell_entries = Vec::with_capacity(entries.len());
        let mut items = Vec::new();
        let mut badges = Vec::new();
        let mut icons: Vec<(K, Element)> = Vec::new();
        for entry in entries {
            match entry {
                Entry::Section(title) => shell_entries.push(ShellEntry::Section(title)),
                Entry::Item(it) => {
                    let Item { key, label, icon, badge } = *it;
                    items.push((key.clone(), label.clone()));
                    shell_entries.push(ShellEntry::Item { key: key.clone(), label });
                    if let Some(b) = badge {
                        badges.push((key.clone(), b));
                    }
                    icons.push((key, icon));
                }
            }
        }
        let content = content.unwrap_or_else(|| Rc::new(|_| column()));
        let state = ShellState {
            selected,
            collapsed,
            over,
            width,
            shared: crate::Stored::new(ShellShared { entries: shell_entries, items, badges, content, min_side, max_side, default_width: default_wide }),
        };
        Effect::new(move || {
            if !state.is_narrow() {
                state.close_floating();
            }
        });
        // 命令面板里也能找到各页（应用登记过命令时）
        crate::palette::register_pages(move || {
            let group = crate::texts::with_kit_texts(|t| t.palette_go_to.clone());
            state
                .items()
                .into_iter()
                .map(|(key, label)| crate::command(label, move || state.select(key.clone())).group(group.clone()).icon(|| crate::glyphs::chevron_right(12.0)))
                .collect()
        });
        if let Some(custom) = view {
            return crate::apply_after(crate::host(custom(state)), after);
        }

        let win = current_window();
        let area_rect = signal(Rect::default());
        let page_rect = signal(Rect::default());
        let edge_closed = signal(Rect::default());
        let controls_rect = signal(Rect::default());
        let is_integrated = top_bar.as_ref().is_some_and(crate::TopBar::is_integrated);
        let m = aureole::theme::metrics();
        let extra = part::strip_extra(&m);
        // 浮起 + 一体或大号顶栏增高时，系统窗口按钮（macOS 红绿灯）等距同步挪动；切回时自动归位
        Effect::new(move || {
            let area_offset = if is_integrated {
                let area = area_rect.get();
                if area.width == 0.0 {
                    return;
                }
                area.y
            } else {
                0.0
            };
            crate::window::sync_controls_offset(win, area_offset + extra / 2.0);
        });
        let strip = move || (title_bar_info().height - 2.0 * crate::window::controls_offset_y(win)).max(STRIP) + extra;
        let size = crate::parts::icon_button::small_size(&m);
        let toggle_states = States::new().open(move || state.is_sidebar_visible() && !has_separate_bar);
        let toggle_visual = row()
            .style_with(&part::TOGGLE.style(), &toggle_states)
            .style_with(&styles.toggle, &toggle_states)
            .child(crate::glyphs::sidebar(crate::parts::icon_button::small_icon(&m)));
        let toggle = crate::mobile::touch_hit_box(toggle_visual, size, size)
            .name("shell:toggle")
            .focusable(true)
            .accessibility_role(Role::Button)
            .accessibility_name(move || crate::texts::with_kit_texts(|t| if state.is_sidebar_visible() { t.collapse_sidebar.clone() } else { t.expand_sidebar.clone() }))
            .accessibility_expanded(move || state.is_sidebar_visible())
            .tooltip(move || crate::texts::with_kit_texts(|t| if state.is_sidebar_visible() { t.collapse_sidebar.clone() } else { t.expand_sidebar.clone() }))
            .on_click(move || state.toggle_collapsed());
        // 侧栏藏起来是整个滑出窗口：里面的东西不重新排；按住右边界可左右拖动调整宽度
        // 安全区缩进放在内层唯一容器上，既保留 `part::SIDEBAR` 自身内边距，又不引入多余 gap
        let sidebar_states = States::new().open(move || state.is_floating());
        let mut sidebar_inner = column()
            .grow(1)
            .min_width(0)
            .gap(2)
            .padding_left(move || aureole::safe_area().left)
            .padding_bottom(move || aureole::safe_area().bottom)
            .child(row().style(&part::STRIP.style()).window_drag_area(crate::window::is_full).height(move || if has_separate_bar { 4.0 } else { area_rect.get().y + aureole::safe_area().top + strip() }));
        let mut icon_iter = icons.into_iter();
        for entry in state.entries() {
            sidebar_inner = sidebar_inner.child(match entry {
                ShellEntry::Section(title) => text(title).style(&part::SECTION.style()).style(&styles.section),
                ShellEntry::Item { key, label } => {
                    let icon = icon_iter.next().map_or_else(rect, |(_, ic)| ic);
                    item(state, key, label, icon, &styles)
                }
            });
        }
        if !footer.is_empty() {
            sidebar_inner = sidebar_inner.child(footer.into_iter().fold(row().style(&part::FOOTER.style()).style(&styles.footer), Element::child));
        }
        let sidebar = column()
            .style_with(&part::SIDEBAR.style(), &sidebar_states)
            .style_with(&styles.sidebar, &sidebar_states)
            .position(0, 0)
            .width(move || px(state.sidebar_width() + aureole::safe_area().left))
            .height(pct(100))
            .translation_x(move || if state.is_sidebar_visible() { 0.0 } else { -state.sidebar_width() - aureole::safe_area().left - 24.0 })
            .transition(Property::TranslationX, crate::motion::slide())
            .disabled(move || !state.is_sidebar_visible())
            .accessibility_hidden(move || !state.is_sidebar_visible())
            .accessibility_role(Role::Navigation)
            .child(sidebar_inner);
        // ↑↓ 在侧栏的项之间换页
        let sidebar = sidebar.on_key_down(move |e: &KeyEvent| {
            if state.handle_nav_key(e) {
                e.stop_propagation();
            }
        });

        let page = column()
            .grow(1)
            .min_height(0)
            .padding_right(move || aureole::safe_area().right)
            .report_bounds(page_rect)
            .child_keyed(move || state.selected(), move |key| {
                let built = crate::mobile::with_shell_bottom(|| state.page(key));
                crate::motion::enter(built.grow(1), 4.0, 1.0, 160)
            });
        // 内容上面一条：给自己画的窗口按钮、侧栏不在旁边时的收起按钮以及顶部安全区让开；平时只留一点，能拖动窗口。有单独标题栏时这些都在标题栏里
        let above = move || {
            let safe_top = aureole::safe_area().top;
            let full = if crate::window::owns_controls() { CONTROLS } else if crate::window::is_full() { 8.0 } else { 0.0 };
            match (has_separate_bar, state.is_beside()) {
                (true, _) => 0.0,
                (false, true) => full + safe_top,
                (false, false) => (strip() - 8.0).max(full) + safe_top,
            }
        };
        let space = rect()
            .width(move || if state.is_beside() { state.sidebar_width() + aureole::safe_area().left } else { 0.0 })
            .shrink(0)
            .transition(Property::Width, crate::motion::slide());
        let edge = rect().style_with(&part::EDGE.style(), &States::new().open(move || state.is_beside())).transition(Property::Width, crate::motion::slide());
        let scrim_style = styles.scrim.clone();
        let scrim = move || {
            crate::motion::enter(
                rect().style(&part::SCRIM.style()).style(&scrim_style).name("shell:scrim").position(0, 0).size(pct(100), pct(100)).on_click(move || state.close_floating()),
                0.0,
                1.0,
                160,
            )
        };
        let top_gap = || row().height(above).shrink(0).transition(Property::Height, crate::motion::slide()).window_drag_area(crate::window::is_full);
        let content_style = styles.content.clone();
        let line_style = styles.line.clone();
        let has_status_bar = status_bar.is_some();
        let area = |top: Element| {
            let area_states = States::new().open(has_separate_bar);
            let mut el = column().style_with(&part::CONTENT.style(), &area_states).style_with(&content_style, &area_states).name("shell:content").child(top);
            if is_integrated {
                el = el.child(rect().style(&crate::parts::top_bar::INTEGRATED_LINE.style()).style(&bar_line_style));
            }
            el = el.child(page);
            // 无状态栏时把底部安全区与软键盘留白放进内容区内，使内容区底色无缝铺满底部横条后方，同时内容与动作条自动让开
            if !has_status_bar {
                el = el.child(rect().height(crate::mobile::bottom_clearance).shrink(0).transition(Property::Height, crate::mobile::keyboard_curve()));
            }
            el.report_bounds(area_rect)
        };
        let body = |area: Element| {
            row()
                .child(space)
                .child_when(move || state.is_beside(), move || rect().style(&part::LINE.style()).style(&line_style))
                .child_when(move || state.is_beside(), move || {
                    crate::split::resize_handle(crate::split::ResizeHandle {
                        direction: Direction::Row,
                        size: state.sidebar_width_signal(),
                        reset_to: state.default_sidebar_width(),
                        invert: false,
                        range: Rc::new(move || state.sidebar_bounds()),
                        on_resize: None,
                        line_part: &part::RESIZE_LINE,
                        handle_style: Style::new(),
                        line_style: Style::new(),
                        overlay_only: true,
                        name: Some("shell:resize"),
                    })
                })
                .child(edge)
                .child(area)
                .child_when(move || state.is_floating(), scrim)
                .child(sidebar)
        };
        let main = match top_bar {
            Some(bar) if !bar.is_integrated() => column()
                .grow(1)
                .min_height(0)
                .min_width(0)
                .child(bar.build_in_shell(toggle, move || state.is_beside(), move || if state.is_beside() { state.sidebar_width() } else { 0.0 }, strip))
                .child(rect().style(&crate::parts::top_bar::LINE.style()).style(&bar_line_style))
                .child(body(area(top_gap())).grow(1).min_height(0)),
            bar => {
                let (header, overlay) = match bar {
                    Some(bar) => {
                        let (lead, header) = bar.build_integrated(
                            toggle,
                            move || state.is_beside(),
                            move || state.is_sidebar_visible(),
                            move || state.sidebar_width(),
                            edge_closed,
                            area_rect,
                            controls_rect,
                            strip,
                        );
                        (header, lead)
                    }
                    None => (
                        top_gap(),
                        toggle.position(move || px(crate::window::lead() + aureole::safe_area().left), move || px(aureole::safe_area().top + (strip() - size) / 2.0)),
                    ),
                };
                // 收起按钮（或一体标题栏左边那组按钮）挨着系统的窗口按钮，侧栏藏起来它也不动
                // 自己画的窗口按钮贴着窗口的角：内容区浮起来时它们也不缩进去，鼠标甩到角上就点得到
                body(area(header))
                    .grow(1)
                    .min_height(0)
                    .min_width(0)
                    .child(rect().style(&part::EDGE.style()).height(0).position(0, 0).report_bounds(edge_closed))
                    .child(overlay)
                    .child_when(crate::window::owns_controls, move || {
                        let ctrl = crate::window::controls().height(CONTROLS).inset_right(0).inset_top(0);
                        if is_integrated { ctrl.report_bounds(controls_rect) } else { ctrl }
                    })
            }
        };
        // `part::ROOT` 铺在最外层（含状态栏），让系统材质在侧栏、顶栏与透底状态栏之间连成一整块；
        // 有状态栏时软键盘顶起状态栏（状态栏自身已让开底部安全区）；无状态栏时已在内容区内部底端让开安全区与软键盘
        let status_rect = signal(Rect::default());
        let root = match status_bar {
            Some(bar) => column()
                .style(&part::ROOT.style())
                .child(main)
                .child(bar.report_bounds(status_rect))
                .child(rect().height(aureole::keyboard_inset).shrink(0).transition(Property::Height, crate::mobile::keyboard_curve())),
            None => column().style(&part::ROOT.style()).child(main),
        };
        let root = root.on_key_down(move |e: &KeyEvent| {
            if state.handle_root_key(e) {
                e.stop_propagation();
            }
        });
        let toast_insets = move || {
            let [w, h] = window_size();
            let safe = aureole::safe_area();
            let kbd = aureole::keyboard_inset();
            let p = page_rect.get();
            let status_h = status_rect.get().height;
            if p.width > 0.0 && p.height > 0.0 {
                [
                    p.y.max(title_bar_info().height).max(safe.top),
                    (w - (p.x + p.width)).max(safe.right).max(0.0),
                    (h - (p.y + p.height)).max(status_h).max(safe.bottom).max(kbd),
                    p.x.max(safe.left).max(0.0),
                ]
            } else {
                let top = (if has_separate_bar || is_integrated { strip() + 1.0 + safe.top } else { title_bar_info().height.max(safe.top) }).max(title_bar_info().height);
                [top, safe.right, status_h.max(safe.bottom).max(kbd), safe.left]
            }
        };
        crate::apply_after(crate::host::host_with_insets(root, toast_insets), after)
    }
}

impl<K: Clone + PartialEq + 'static> View for Shell<K> {
    fn into_element(self) -> Element {
        self.build()
    }
}

element_methods!([K: Clone + PartialEq + 'static] Shell<K>);

/// 侧栏的一项（只调用 [`ShellState`] 公开方法）
fn item<K: Clone + PartialEq + 'static>(state: ShellState<K>, key: K, label: String, icon: Element, styles: &ShellStyles) -> Element {
    let this = key.clone();
    let selected = move || state.is_selected(&this);
    let states = States::new().selected(selected.clone());
    let mut el = row()
        .style_with(&part::ITEM.style(), &states)
        .style_with(&styles.nav_item, &states)
        .name(format!("shell:{label}"))
        .focusable(true)
        .accessibility_role(Role::Tab)
        .accessibility_name(label.clone())
        .accessibility_selected(selected)
        .child(row().style_with(&part::ICON.style(), &states).style_with(&styles.nav_icon, &states).child(icon))
        .child(text(label).style(&part::LABEL.style()).style(&styles.nav_label));
    if crate::mobile::is_touch() {
        el = el.min_height(crate::mobile::TOUCH_TARGET);
    }
    if state.has_badge(&key) {
        let k_show = key.clone();
        let k_text = key.clone();
        let states = states.clone();
        let badge_style = styles.nav_badge.clone();
        el = el.child_when(move || state.badge_count(&k_show) > 0, move || {
            let k_text = k_text.clone();
            row().name("shell:badge").style_with(&part::BADGE.style(), &states).style_with(&badge_style, &states).child(text(move || state.badge_count(&k_text).to_string()))
        });
    }
    // 回车、空格由核心在有焦点、能点的元素上合成点击
    el.on_click(move || state.select(key.clone()))
}
