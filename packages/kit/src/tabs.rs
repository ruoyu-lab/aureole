//! 标签页：一排标签，选中那个下面一条强调色，换标签时滑过去。只是标签条，下面的内容按选中的值自己换。

use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};

use aureole::prelude::*;

use crate::parts::tabs as part;

/// 标签条里的单个标签信息，传给 [`Tabs::tab_view`]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TabItem<K> {
    key: K,
    label: String,
}

impl<K> TabItem<K> {
    /// 这一项对应的键
    pub fn key(&self) -> &K {
        &self.key
    }

    /// 这一项的标题文字
    pub fn label(&self) -> &str {
        &self.label
    }
}

type TabViewFn<K> = Rc<dyn Fn(&TabItem<K>, bool) -> Element>;
type TabsCustomView<K> = Box<dyn FnOnce(TabsState<K>) -> Element>;

struct TabsShared<K: 'static> {
    items: Vec<TabItem<K>>,
    on_change: Option<Rc<dyn Fn(K)>>,
    indicator_key: String,
}

/// 标签条的无头状态（`Copy`）：持有选中信号、标签列表、键盘切换与共享元素指示条键；
/// 默认标签条界面也只调用这里的公开方法。通过 [`Tabs::view`] 完全替换默认界面时可直接驱动交互
pub struct TabsState<K: Clone + PartialEq + 'static> {
    selected: Signal<K>,
    shared: crate::Stored<TabsShared<K>>,
}

impl<K: Clone + PartialEq + 'static> Clone for TabsState<K> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<K: Clone + PartialEq + 'static> Copy for TabsState<K> {}

impl<K: Clone + PartialEq + 'static> TabsState<K> {
    /// 当前选中的键，响应式
    pub fn selected(self) -> K {
        self.selected.get()
    }

    /// 指定的 `key` 此刻是否处于选中态，响应式
    pub fn is_selected(self, key: &K) -> bool {
        self.selected.with(|cur| cur == key)
    }

    /// 全部标签项（按添加顺序）
    pub fn items(self) -> Vec<TabItem<K>> {
        self.shared.get().items.clone()
    }

    /// 选中 `key`；值变化时更新信号并触发 `on_change`
    pub fn select(self, key: K) {
        if self.selected.with_untracked(|cur| *cur == key) {
            return;
        }
        self.selected.set(key.clone());
        if let Some(cb) = &self.shared.get().on_change {
            cb(key);
        }
    }

    /// 按步长循环切换标签（正数向右、负数向左）
    pub fn step(self, delta: isize) {
        let shared = self.shared.get();
        if shared.items.is_empty() {
            return;
        }
        let at = self.selected.with_untracked(|key| shared.items.iter().position(|item| &item.key == key));
        let next = crate::cycle_index(at, delta, shared.items.len());
        if let Some(item) = shared.items.get(next) {
            let key = item.key.clone();
            drop(shared);
            self.select(key);
        }
    }

    /// 底部滑动指示条对应的唯一共享元素键（配合 `.shared_with(..)` 复用平滑过渡）
    pub fn indicator_key(self) -> String {
        self.shared.get().indicator_key.clone()
    }

    /// 处理左右方向键和 Home、End 切换；消费了按键时返回 `true`
    pub fn handle_key(self, e: &KeyEvent) -> bool {
        if e.composing { return false; }
        if e.is("Home") || e.is("End") {
            let shared = self.shared.get();
            let item = if e.is("Home") { shared.items.first() } else { shared.items.last() };
            let Some(key) = item.map(|item| item.key.clone()) else { return false };
            drop(shared);
            self.select(key);
            true
        } else if e.is("ArrowRight") {
            self.step(1);
            true
        } else if e.is("ArrowLeft") {
            self.step(-1);
            true
        } else {
            false
        }
    }
}

/// 标签条，[`tabs`] 建
pub struct Tabs<K: Clone + PartialEq + 'static> {
    selected: Signal<K>,
    tabs: Vec<TabItem<K>>,
    on_change: Option<Rc<dyn Fn(K)>>,
    bar_style: Style,
    tab_style: Style,
    indicator_style: Style,
    line_style: Style,
    tab_view: Option<TabViewFn<K>>,
    view: Option<TabsCustomView<K>>,
    after: crate::ElementCalls,
}

/// 选中的标签绑定到 `selected`
pub fn tabs<K: Clone + PartialEq + 'static>(selected: Signal<K>) -> Tabs<K> {
    Tabs {
        selected,
        tabs: Vec::new(),
        on_change: None,
        bar_style: Style::new(),
        tab_style: Style::new(),
        indicator_style: Style::new(),
        line_style: Style::new(),
        tab_view: None,
        view: None,
        after: Vec::new(),
    }
}

impl<K: Clone + PartialEq + 'static> Tabs<K> {
    /// 一个标签：选中它时 `selected` 是 `key`
    pub fn tab(mut self, key: K, label: impl Into<String>) -> Self {
        self.tabs.push(TabItem { key, label: label.into() });
        self
    }

    /// 用户点击或按方向键切到别的标签时调用（代码直接改 `selected` 信号时不触发）
    pub fn on_change(mut self, handler: impl Fn(K) + 'static) -> Self {
        self.on_change = Some(Rc::new(handler));
        self
    }

    /// 覆写标签排容器样式
    pub fn bar_style(mut self, style: &Style) -> Self {
        self.bar_style = self.bar_style.extend(style);
        self
    }

    /// 覆写单个标签样式（支持 `selected` / `hovered` 等状态）
    pub fn tab_style(mut self, style: &Style) -> Self {
        self.tab_style = self.tab_style.extend(style);
        self
    }

    /// 覆写选中标签底部强调指示条样式
    pub fn indicator_style(mut self, style: &Style) -> Self {
        self.indicator_style = self.indicator_style.extend(style);
        self
    }

    /// 覆写标签条底部分隔线样式
    pub fn line_style(mut self, style: &Style) -> Self {
        self.line_style = self.line_style.extend(style);
        self
    }

    /// 自定义每个标签里的内容（如放置图标、徽标或关闭按钮）：参数 `item` 为标签信息，`active` 为此刻是否选中。
    /// 外层点击切换、左右方向键导航、焦点与底部滑动指示条仍由标签页自动管理
    pub fn tab_view<V: View>(mut self, view: impl Fn(&TabItem<K>, bool) -> V + 'static) -> Self {
        self.tab_view = Some(Rc::new(move |item, active| view(item, active).into_element()));
        self
    }

    /// 完全替换默认界面：绑定的 `selected`、`on_change` 与键盘切换逻辑保留在 [`TabsState`] 中
    pub fn view<V: View>(mut self, view: impl FnOnce(TabsState<K>) -> V + 'static) -> Self {
        self.view = Some(Box::new(move |state| view(state).into_element()));
        self
    }

    /// 建成元素
    pub fn build(self) -> Element {
        // 下面那条是一个共享元素：从旧的标签上卸掉、在新的标签上挂上，中间飞过去
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let ink = format!("aureole-kit.tabs.{}", NEXT.fetch_add(1, Ordering::Relaxed));
        let Tabs { selected, tabs, on_change, bar_style, tab_style, indicator_style, line_style, tab_view, view, after } = self;
        let state = TabsState { selected, shared: crate::Stored::new(TabsShared { items: tabs, on_change, indicator_key: ink }) };
        if let Some(custom) = view {
            return crate::apply_after(custom(state), after);
        }
        let mut bar = row().style(&part::ROOT.style()).style(&bar_style);
        for item in state.items() {
            let this = item.key().clone();
            let on = move || state.is_selected(&this);
            let states = States::new().selected(on.clone());
            let pick = item.key().clone();
            let indicator_style = indicator_style.clone();
            let label = item.label().to_owned();
            let content = match tab_view.clone() {
                Some(render) => column().grow(1).justify(Justify::Center).child_keyed(on.clone(), move |active| render(&item, active)),
                None => column().grow(1).justify(Justify::Center).child(text(label.clone())),
            };
            bar = bar.child(
                column()
                    .style_with(&part::TAB.style(), &states)
                    .style_with(&tab_style, &states)
                    .name(format!("tab:{label}"))
                    .focusable(true)
                    .accessibility_role(Role::Tab)
                    .accessibility_name(label)
                    .accessibility_selected(on.clone())
                    .on_click(move || state.select(pick.clone()))
                    .child(content)
                    .child_when(on.clone(), move || rect().style(&part::INK.style()).style(&indicator_style).width(pct(100)).shared_with(state.indicator_key(), crate::motion::slide()))
                    .child_when(move || !on(), || rect().height(2)),
            );
        }
        // ← → 换标签
        let bar = bar.on_key_down(move |e: &KeyEvent| {
            if state.handle_key(e) {
                e.stop_propagation();
            }
        });
        crate::apply_after(column().accessibility_role(Role::TabList).child(bar).child(rect().style(&part::LINE.style()).style(&line_style)), after)
    }
}

impl<K: Clone + PartialEq + 'static> View for Tabs<K> {
    fn into_element(self) -> Element {
        self.build()
    }
}

element_methods!([K: Clone + PartialEq + 'static] Tabs<K>);
