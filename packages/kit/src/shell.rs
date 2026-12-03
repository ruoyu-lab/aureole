//! 应用外壳：侧栏 + 内容区，内容区按选中的那一项换页；顶上可以单独有一条标题栏。侧栏能整个藏起来；窗口窄时平时藏着，打开时盖在内容上面。
//! 对话框、轻提示也显示在这里。

use std::rc::Rc;

use aureole::prelude::*;
use aureole::{title_bar_info, window_size};

use crate::TopBar;
use crate::parts::shell as part;

/// 窗口比这个窄时侧栏平时藏着，逻辑像素
const NARROW: f32 = 640.0;
/// 侧栏的宽
const WIDE: f32 = 224.0;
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

/// 应用外壳，[`shell`] 建
pub struct Shell<K: Clone + PartialEq + 'static> {
    selected: Signal<K>,
    entries: Vec<Entry<K>>,
    footer: Vec<Element>,
    content: Option<Rc<dyn Fn(K) -> Element>>,
    collapsed: Option<Signal<bool>>,
    top_bar: Option<TopBar>,
}

/// 选中的项绑定到 `selected`（点侧栏的项改它，代码里改它就跳到那一页）
pub fn shell<K: Clone + PartialEq + 'static>(selected: Signal<K>) -> Shell<K> {
    Shell { selected, entries: Vec::new(), footer: Vec::new(), content: None, collapsed: None, top_bar: None }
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

    /// 侧栏藏没藏绑定到 `collapsed`（记住用户的选择）。不设时自己记。窗口窄时不看它：平时藏着，点左上角的按钮时盖在内容上面，
    /// 选了一页、点内容、按 Esc 又藏起来
    pub fn collapsed(mut self, collapsed: Signal<bool>) -> Self {
        self.collapsed = Some(collapsed);
        self
    }

    /// 建成元素
    pub fn build(self) -> Element {
        let Shell { selected, entries, footer, content, collapsed, top_bar } = self;
        let has_bar = top_bar.is_some();
        let collapsed = collapsed.unwrap_or_else(|| signal(false));
        let narrow = || window_size()[0] < NARROW;
        // 窗口窄时打开的：盖在内容上面
        let over = signal(false);
        Effect::new(move || {
            if !narrow() {
                over.set(false);
            }
        });
        let floating = move || narrow() && over.get();
        // 和内容并排
        let beside = move || !narrow() && !collapsed.get();
        let visible = move || beside() || floating();
        // 命令面板里也能找到各页（应用登记过命令时）
        let pages: Vec<(K, String)> = entries.iter().filter_map(|e| if let Entry::Item(item) = e { Some((item.key.clone(), item.label.clone())) } else { None }).collect();
        crate::palette::register_pages(move || {
            pages.iter().cloned().map(|(key, label)| crate::command(label, move || selected.set(key.clone())).group("前往").icon(|| crate::glyphs::chevron_right(12.0))).collect()
        });
        let keys: Rc<Vec<K>> = Rc::new(entries.iter().filter_map(|e| if let Entry::Item(item) = e { Some(item.key.clone()) } else { None }).collect());

        let strip = || title_bar_info().height.max(STRIP);
        let size = crate::parts::icon_button::SMALL;
        let toggle = row()
            .name("shell:toggle")
            .style_with(&part::TOGGLE.style(), &States::new().open(move || visible() && !has_bar))
            .focusable(true)
            .accessibility_role(Role::Button)
            .accessibility_name(move || if visible() { "收起侧栏" } else { "展开侧栏" })
            .accessibility_expanded(visible)
            .tooltip(move || if visible() { "收起侧栏" } else { "展开侧栏" })
            .on_click(move || if untracked(narrow) { over.update(|o| *o = !*o) } else { collapsed.update(|c| *c = !*c) })
            .child(crate::glyphs::sidebar(crate::parts::icon_button::SMALL_ICON));
        // 侧栏总是一样宽，藏起来是整个滑出窗口：里面的东西不重新排
        let mut sidebar = column()
            .style_with(&part::SIDEBAR.style(), &States::new().open(floating))
            .position(0, 0)
            .width(WIDE)
            .height(pct(100))
            .translation_x(move || if visible() { 0.0 } else { -WIDE - 24.0 })
            .transition(Property::TranslationX, crate::motion::slide())
            .disabled(move || !visible())
            .accessibility_hidden(move || !visible())
            .accessibility_role(Role::Navigation)
            .child(row().style(&part::STRIP.style()).window_drag_area(crate::window::is_full).height(move || if has_bar { 4.0 } else { strip() }));
        for entry in entries {
            sidebar = sidebar.child(match entry {
                Entry::Section(title) => text(title).style(&part::SECTION.style()),
                Entry::Item(entry) => item(selected, *entry, over),
            });
        }
        if !footer.is_empty() {
            sidebar = sidebar.child(footer.into_iter().fold(row().style(&part::FOOTER.style()), Element::child));
        }
        // ↑↓ 在侧栏的项之间换页
        let sidebar = sidebar.on_key_down(move |e: &KeyEvent| {
            let step = if e.is("ArrowDown") {
                1
            } else if e.is("ArrowUp") {
                -1
            } else {
                return;
            };
            let at = keys.iter().position(|k| *k == selected.get_untracked()).unwrap_or(0) as isize;
            if let Some(next) = keys.get((at + step).rem_euclid(keys.len().max(1) as isize) as usize) {
                selected.set(next.clone());
                e.stop_propagation();
            }
        });

        let content = content.unwrap_or_else(|| Rc::new(|_| column()));
        let page = column().grow(1).min_height(0).child_keyed(move || selected.get(), move |key| crate::motion::enter(content(key).grow(1), 4.0, 1.0, 160));
        // 内容上面一条：给自己画的窗口按钮、侧栏不在旁边时的收起按钮让开；平时只留一点，能拖动窗口。有标题栏时这些都在标题栏里
        let above = move || {
            let full = if crate::window::owns_controls() { CONTROLS } else if crate::window::is_full() { 8.0 } else { 0.0 };
            match (has_bar, beside()) {
                (true, _) => 0.0,
                (false, true) => full,
                (false, false) => (strip() - 8.0).max(full),
            }
        };
        let top = row()
            .height(above)
            .shrink(0)
            .transition(Property::Height, crate::motion::slide())
            .window_drag_area(crate::window::is_full);
        let area = column().style_with(&part::CONTENT.style(), &States::new().open(has_bar)).child(top).child(page);
        let space = rect().width(move || if beside() { WIDE } else { 0.0 }).shrink(0).transition(Property::Width, crate::motion::slide());
        let edge = rect().style_with(&part::EDGE.style(), &States::new().open(beside)).transition(Property::Width, crate::motion::slide());
        let scrim = move || crate::motion::enter(rect().style(&part::SCRIM.style()).name("shell:scrim").position(0, 0).size(pct(100), pct(100)).on_click(move || over.set(false)), 0.0, 1.0, 160);
        let body = row().child(space).child_when(beside, || rect().style(&part::LINE.style())).child(edge).child(area).child_when(floating, scrim).child(sidebar);
        let root = match top_bar {
            Some(bar) => column()
                .style(&part::ROOT.style())
                .child(bar.build(toggle, move || if beside() { WIDE } else { 0.0 }).height(strip))
                .child(rect().style(&crate::parts::top_bar::LINE.style()))
                .child(body.grow(1).min_height(0)),
            // 收起按钮挨着系统的窗口按钮，侧栏藏起来它也不动
            // 自己画的窗口按钮贴着窗口的角：内容区浮起来时它们也不缩进去，鼠标甩到角上就点得到
            None => body
                .style(&part::ROOT.style())
                .child(toggle.position(|| px(crate::window::lead()), move || px((strip() - size) / 2.0)))
                .child_when(crate::window::owns_controls, || crate::window::controls().height(CONTROLS).inset_right(0).inset_top(0)),
        };
        let root = root.on_key_down(move |e: &KeyEvent| {
            if e.is("Escape") && untracked(floating) {
                over.set(false);
                e.stop_propagation();
            }
        });
        crate::host(root)
    }
}

impl<K: Clone + PartialEq + 'static> View for Shell<K> {
    fn into_element(self) -> Element {
        self.build()
    }
}

/// 侧栏的一项；选了它，盖在内容上面的侧栏（`over`）藏起来
fn item<K: Clone + PartialEq + 'static>(selected: Signal<K>, Item { key, label, icon, badge }: Item<K>, over: Signal<bool>) -> Element {
    let this = key.clone();
    let states = States::new().selected(move || selected.get() == this);
    let mut el = row()
        .style_with(&part::ITEM.style(), &states)
        .name(format!("shell:{label}"))
        .focusable(true)
        .accessibility_role(Role::Tab)
        .accessibility_name(label.clone())
        .child(row().style_with(&part::ICON.style(), &states).child(icon))
        .child(text(label).style(&part::LABEL.style()));
    if let Some(count) = badge {
        let shown = count.clone();
        let states = states.clone();
        el = el.child_when(move || shown() > 0, move || {
            let count = count.clone();
            row().name("shell:badge").style_with(&part::BADGE.style(), &states).child(text(move || count().to_string()))
        });
    }
    // 回车、空格由核心在有焦点、能点的元素上合成点击
    el.on_click(move || {
        selected.set(key.clone());
        over.set(false);
    })
}
