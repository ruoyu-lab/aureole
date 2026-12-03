//! 分页：上一页、页码（多了中间用省略号）、下一页。

use std::rc::Rc;

use aureole::prelude::*;

use crate::parts::pagination as part;

/// 分页，[`pagination`] 建
pub struct Pagination {
    page: Signal<usize>,
    pages: Rc<dyn Fn() -> usize>,
}

/// 当前页绑定到 `page`（从 1 数），`pages` 读出一共几页（读信号，跟着变）
pub fn pagination(page: Signal<usize>, pages: impl Fn() -> usize + 'static) -> Pagination {
    Pagination { page, pages: Rc::new(pages) }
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
    /// 建成元素
    pub fn build(self) -> Element {
        let Pagination { page, pages } = self;
        // 第 i 个位置此刻显示哪一页（省略号是 None，没有这个位置也是 None）
        let slot = {
            let pages = pages.clone();
            Rc::new(move |i: usize| slots(page.get(), pages()).get(i).copied().flatten())
        };
        let used = {
            let pages = pages.clone();
            move |i: usize| slots(page.get(), pages()).len() > i
        };
        let go = {
            let pages = pages.clone();
            Rc::new(move |by: isize| {
                let next = page.get_untracked() as isize + by;
                let ok = next >= 1 && next as usize <= pages();
                if ok {
                    page.set(next as usize);
                }
                ok
            })
        };
        let arrow = |icon: Element, label: &str, by: isize, enabled: Rc<dyn Fn() -> bool>| {
            let go = go.clone();
            row()
                .style(&part::BUTTON.style())
                .name(format!("page:{label}"))
                .focusable(true)
                .accessibility_role(Role::Button)
                .accessibility_name(label.to_owned())
                .disabled(move || !enabled())
                .on_click(move || {
                    go(by);
                })
                .child(icon)
        };
        // 页码：最多 7 个位置，元素不重建（点了页码焦点还在，方向键接着用），位置上的数跟着当前页变；省略号的位置不能点
        let mut numbers = row().gap(4);
        for i in 0..7 {
            let slot = slot.clone();
            let used = used.clone();
            numbers = numbers.child_when(move || used(i), move || {
                let (selected, name, label, off, pick, shown) = (slot.clone(), slot.clone(), slot.clone(), slot.clone(), slot.clone(), slot.clone());
                let states = States::new().selected(move || selected(i).is_some_and(|n| n == page.get()));
                row()
                    .style_with(&part::BUTTON.style(), &states)
                    .name(move || name(i).map_or_else(|| "page:…".to_owned(), |n| format!("page:{n}")))
                    .focusable(true)
                    .accessibility_role(Role::Button)
                    .accessibility_name(move || label(i).map_or_else(|| "更多页".to_owned(), |n| format!("第 {n} 页")))
                    .disabled(move || off(i).is_none())
                    .on_click(move || {
                        if let Some(n) = pick(i) {
                            page.set(n);
                        }
                    })
                    .child(text(move || shown(i).map_or_else(|| "…".to_owned(), |n| n.to_string())))
            });
        }
        let last = pages.clone();
        let keys = go.clone();
        row()
            .style(&part::ROOT.style())
            .accessibility_role(Role::Navigation)
            .child(arrow(crate::glyphs::chevron_left(14.0), "上一页", -1, Rc::new(move || page.get() > 1)))
            .child(numbers)
            .child(arrow(crate::glyphs::chevron_right(14.0), "下一页", 1, Rc::new(move || page.get() < last())))
            // ← → 翻页
            .on_key_down(move |e: &KeyEvent| {
                let by = if e.is("ArrowRight") {
                    1
                } else if e.is("ArrowLeft") {
                    -1
                } else {
                    return;
                };
                if keys(by) {
                    e.stop_propagation();
                }
            })
    }
}

impl View for Pagination {
    fn into_element(self) -> Element {
        self.build()
    }
}
