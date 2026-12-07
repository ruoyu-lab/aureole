//! 分页：上一页、页码（多了中间用省略号）、下一页。

use std::rc::Rc;

use aureole::prelude::*;

use crate::parts::pagination as part;

struct PaginationShared {
    pages: Memo<usize>,
    on_change: Option<Rc<dyn Fn(usize)>>,
}

/// 分页的无头状态（`Copy`）：持有当前页、总页数、已缓存的页码省略槽位与翻页逻辑；
/// 默认分页界面也只调用这里的公开方法。通过 [`Pagination::view`] 完全替换默认界面时可直接驱动交互
#[derive(Clone, Copy)]
pub struct PaginationState {
    page: Signal<usize>,
    slots: Memo<Vec<Option<usize>>>,
    shared: crate::Stored<PaginationShared>,
}

impl PaginationState {
    /// 当前页码（从 1 起），响应式
    pub fn page(self) -> usize {
        self.page.get()
    }

    /// 总页数，响应式（内部由 `memo` 缓存）
    pub fn pages(self) -> usize {
        self.shared.get().pages.get()
    }

    /// 当前应显示的页码槽位（最多 7 格，`None` 表示省略号），响应式（内部由 `memo` 缓存，单次翻页只算一次）
    pub fn slots(self) -> Vec<Option<usize>> {
        self.slots.get()
    }

    /// 第 `index` 格的页码（零克隆读取缓存槽位），响应式
    pub fn slot_at(self, index: usize) -> Option<usize> {
        self.slots.with(|s| s.get(index).copied().flatten())
    }

    /// 当前显示的槽位总数（零克隆读取缓存槽位），响应式
    pub fn slot_count(self) -> usize {
        self.slots.with(Vec::len)
    }

    /// 是否还能往前翻页，响应式
    pub fn can_prev(self) -> bool {
        self.page() > 1
    }

    /// 是否还能往后翻页，响应式
    pub fn can_next(self) -> bool {
        self.page() < self.pages()
    }

    /// 跳转到指定页码（有效范围 `1..=pages()`）；实际翻页时更新信号、触发 `on_change` 并返回 `true`
    pub fn go_to(self, page: usize) -> bool {
        let total = self.shared.get().pages.get_untracked();
        if page < 1 || page > total {
            return false;
        }
        if self.page.get_untracked() == page {
            return false;
        }
        self.page.set(page);
        if let Some(cb) = &self.shared.get().on_change {
            cb(page);
        }
        true
    }

    /// 翻到上一页；成功时返回 `true`
    pub fn prev(self) -> bool {
        self.step(-1)
    }

    /// 翻到下一页；成功时返回 `true`
    pub fn next(self) -> bool {
        self.step(1)
    }

    /// 按偏移翻页（正数向后、负数向前）；成功时返回 `true`
    pub fn step(self, delta: isize) -> bool {
        let next = self.page.get_untracked() as isize + delta;
        if next < 1 {
            return false;
        }
        self.go_to(next as usize)
    }

    /// 处理左右方向键翻页；成功翻页时返回 `true`
    pub fn handle_key(self, e: &KeyEvent) -> bool {
        if e.is("ArrowRight") {
            self.next()
        } else if e.is("ArrowLeft") {
            self.prev()
        } else {
            false
        }
    }
}

type PaginationCustomView = Box<dyn FnOnce(PaginationState) -> Element>;

/// 分页，[`pagination`] 建
pub struct Pagination {
    page: Signal<usize>,
    pages: Rc<dyn Fn() -> usize>,
    on_change: Option<Rc<dyn Fn(usize)>>,
    button_style: Style,
    active_style: Style,
    view: Option<PaginationCustomView>,
    after: crate::ElementCalls,
}

/// 当前页绑定到 `page`（从 1 数），`pages` 读出一共几页（读信号，跟着变）
pub fn pagination(page: Signal<usize>, pages: impl Fn() -> usize + 'static) -> Pagination {
    Pagination { page, pages: Rc::new(pages), on_change: None, button_style: Style::new(), active_style: Style::new(), view: None, after: Vec::new() }
}

/// 要显示的页码：一共不超过 7 格，首页、末页总在，当前页两边各一个，隔开的地方是省略号（`None`）
pub(crate) fn slots(page: usize, pages: usize) -> Vec<Option<usize>> {
    if pages <= 7 {
        return (1..=pages).map(Some).collect();
    }
    let page = page.clamp(1, pages);
    let (from, to) = if page <= 4 {
        (2, 5)
    } else if page >= pages - 3 {
        (pages - 4, pages - 1)
    } else {
        (page - 1, page + 1)
    };
    let mut out = vec![Some(1)];
    if from > 2 {
        out.push(None);
    }
    out.extend((from..=to).map(Some));
    if to < pages - 1 {
        out.push(None);
    }
    out.push(Some(pages));
    out
}

impl Pagination {
    /// 用户点击页码、上一页/下一页或按方向键翻页时调用（代码直接改 `page` 信号时不触发）
    pub fn on_change(mut self, handler: impl Fn(usize) + 'static) -> Self {
        self.on_change = Some(Rc::new(handler));
        self
    }

    /// 覆写分页按钮（页码与上/下一页箭头）样式（支持 `selected` / `hovered` / `disabled` 等状态）
    pub fn button_style(mut self, style: &Style) -> Self {
        self.button_style = self.button_style.extend(style);
        self
    }

    /// 覆写当前选中页码按钮的样式
    pub fn active_style(mut self, style: &Style) -> Self {
        self.active_style = self.active_style.extend(style);
        self
    }

    /// 完全替换默认界面：当前页、总页数、省略槽位与翻页逻辑保留在 [`PaginationState`] 中
    pub fn view<V: View>(mut self, view: impl FnOnce(PaginationState) -> V + 'static) -> Self {
        self.view = Some(Box::new(move |state| view(state).into_element()));
        self
    }

    /// 建成元素
    pub fn build(self) -> Element {
        let Pagination { page, pages, on_change, button_style, active_style, view, after } = self;
        let cached_pages = memo(move || pages());
        let cached_slots = memo(move || slots(page.get(), cached_pages.get()));
        let state = PaginationState { page, slots: cached_slots, shared: crate::Stored::new(PaginationShared { pages: cached_pages, on_change }) };
        if let Some(custom) = view {
            return crate::apply_after(custom(state), after);
        }
        // 第 i 个位置此刻显示哪一页（省略号是 None，没有这个位置也是 None）；共享单一 memo 零克隆读取
        let slot = move |i: usize| state.slot_at(i);
        let used = move |i: usize| state.slot_count() > i;
        let arrow = |icon: Element, name_key: &str, label: fn(&crate::KitTexts) -> String, by: isize, enabled: Rc<dyn Fn() -> bool>| {
            row()
                .style(&part::BUTTON.style())
                .style(&button_style)
                .name(format!("page:{name_key}"))
                .focusable(true)
                .accessibility_role(Role::Button)
                .accessibility_name(move || crate::texts::with_kit_texts(label))
                .disabled(move || !enabled())
                .on_click(move || {
                    state.step(by);
                })
                .child(icon)
        };
        // 页码：最多 7 个位置，元素不重建（点了页码焦点还在，方向键接着用），位置上的数跟着当前页变；省略号的位置不能点
        let active_layer = Style::new().selected(|s| s.extend(&active_style));
        let mut numbers = row().gap(4);
        for i in 0..7 {
            let button_style = button_style.clone();
            let active_layer = active_layer.clone();
            numbers = numbers.child_when(move || used(i), move || {
                let is_current = move || slot(i).is_some_and(|n| n == state.page());
                let states = States::new().selected(is_current);
                row()
                    .style_with(&part::BUTTON.style(), &states)
                    .style_with(&button_style, &states)
                    .style_with(&active_layer, &states)
                    .name(move || slot(i).map_or_else(|| "page:…".to_owned(), |n| format!("page:{n}")))
                    .focusable(true)
                    .accessibility_role(Role::Button)
                    .accessibility_selected(is_current)
                    .accessibility_name(move || match slot(i) {
                        Some(n) => crate::texts::with_kit_texts(|t| t.format_page(n)),
                        None => crate::texts::with_kit_texts(|t| t.more_pages.clone()),
                    })
                    .disabled(move || slot(i).is_none())
                    .on_click(move || {
                        if let Some(n) = slot(i) {
                            state.go_to(n);
                        }
                    })
                    .child(text(move || slot(i).map_or_else(|| "…".to_owned(), |n| n.to_string())))
            });
        }
        let el = row()
            .style(&part::ROOT.style())
            .accessibility_role(Role::Navigation)
            .child(arrow(crate::glyphs::chevron_left(14.0), "上一页", |t| t.previous_page.clone(), -1, Rc::new(move || state.can_prev())))
            .child(numbers)
            .child(arrow(crate::glyphs::chevron_right(14.0), "下一页", |t| t.next_page.clone(), 1, Rc::new(move || state.can_next())))
            // ← → 翻页
            .on_key_down(move |e: &KeyEvent| {
                if state.handle_key(e) {
                    e.stop_propagation();
                }
            });
        crate::apply_after(el, after)
    }
}

impl View for Pagination {
    fn into_element(self) -> Element {
        self.build()
    }
}

element_methods!([] Pagination);
