//! 面包屑路径导航：显示当前所在层级（如 `工作区 / 项目 / src / main.rs`），点击任意上层直达；
//! 层级超过上限时自动把中间段折叠为可点击的 `…` 菜单，不撑破窄窗口。

use std::rc::Rc;

use aureole::prelude::*;

use crate::parts::breadcrumb as part;
use crate::{MenuExt, glyphs, menu};

struct Crumb {
    label: String,
    on_click: Option<Rc<dyn Fn()>>,
}

/// 面包屑中单个层级的只读信息，供 [`BreadcrumbState`] 返回
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BreadcrumbItem {
    index: usize,
    label: String,
    clickable: bool,
    current: bool,
}

impl BreadcrumbItem {
    /// 层级下标（从 0 起）
    pub fn index(&self) -> usize {
        self.index
    }

    /// 显示名称
    pub fn label(&self) -> &str {
        &self.label
    }

    /// 是否可点击跳转
    pub fn is_clickable(&self) -> bool {
        self.clickable
    }

    /// 是否为当前所在层级（末尾项或不可点项）
    pub fn is_current(&self) -> bool {
        self.current
    }
}

struct BreadcrumbShared {
    crumbs: Vec<Crumb>,
    max_items: usize,
}

/// 面包屑的无头状态（`Copy`）：自动计算展示段与折叠段，并提供统一的跳转触发方法；
/// 默认面包屑界面也只调用这里的公开方法。通过 [`Breadcrumb::view`] 完全替换默认界面时可直接驱动交互
#[derive(Clone, Copy)]
pub struct BreadcrumbState {
    shared: crate::Stored<BreadcrumbShared>,
}

impl BreadcrumbState {
    /// 全部层级项
    pub fn items(self) -> Vec<BreadcrumbItem> {
        let shared = self.shared.get();
        let total = shared.crumbs.len();
        shared
            .crumbs
            .iter()
            .enumerate()
            .map(|(i, c)| {
                let clickable = c.on_click.is_some() && i + 1 < total;
                BreadcrumbItem { index: i, label: c.label.clone(), clickable, current: !clickable }
            })
            .collect()
    }

    /// 最多直接展开几段
    pub fn max_items(self) -> usize {
        self.shared.get().max_items
    }

    /// 当前层级数是否超过上限、已触发中间段折叠
    pub fn is_collapsed(self) -> bool {
        let shared = self.shared.get();
        shared.crumbs.len() > shared.max_items && shared.max_items >= 3
    }

    /// 直接展示在路径条上的层级（折叠时包含首段和末尾若干段，不含折叠进 `…` 的中间段）
    pub fn visible_items(self) -> Vec<BreadcrumbItem> {
        let all = self.items();
        let max_items = self.max_items();
        if all.len() > max_items && max_items >= 3 {
            let tail_count = max_items - 2;
            let split_at = all.len() - tail_count;
            let mut out = Vec::with_capacity(tail_count + 1);
            out.push(all[0].clone());
            out.extend_from_slice(&all[split_at..]);
            out
        } else {
            all
        }
    }

    /// 被折叠进 `…` 菜单的中间层级（未折叠时为空）
    pub fn collapsed_items(self) -> Vec<BreadcrumbItem> {
        let all = self.items();
        let max_items = self.max_items();
        if all.len() > max_items && max_items >= 3 {
            let tail_count = max_items - 2;
            let split_at = all.len() - tail_count;
            all[1..split_at].to_vec()
        } else {
            Vec::new()
        }
    }

    /// 触发第 `index` 级路径的跳转回调；若该级不可点则返回 `false`
    pub fn activate(self, index: usize) -> bool {
        let cb = {
            let shared = self.shared.get();
            if index + 1 >= shared.crumbs.len() {
                None
            } else {
                shared.crumbs.get(index).and_then(|c| c.on_click.clone())
            }
        };
        if let Some(cb) = cb {
            cb();
            true
        } else {
            false
        }
    }
}

type BreadcrumbCustomView = Box<dyn FnOnce(BreadcrumbState) -> Element>;

/// 面包屑路径导航，[`breadcrumb`] 建
pub struct Breadcrumb {
    crumbs: Vec<Crumb>,
    max_items: usize,
    item_style: Style,
    current_style: Style,
    separator_style: Style,
    separator_view: Option<Rc<dyn Fn() -> Element>>,
    view: Option<BreadcrumbCustomView>,
    after: crate::ElementCalls,
}

/// 空的面包屑导航（默认最多直接展示 4 段，超出时中间段自动收进 `…` 菜单）
///
/// ```no_run
/// # use aureole::prelude::*;
/// # use aureole_kit::prelude::*;
/// breadcrumb().items(["工作区", "文档", "架构", "指南.md"], |idx| println!("跳到第 {idx} 级"));
/// ```
pub fn breadcrumb() -> Breadcrumb {
    Breadcrumb {
        crumbs: Vec::new(),
        max_items: 4,
        item_style: Style::new(),
        current_style: Style::new(),
        separator_style: Style::new(),
        separator_view: None,
        view: None,
        after: Vec::new(),
    }
}

impl Breadcrumb {
    /// 加一级可点击的上层路径
    pub fn item(mut self, label: impl Into<String>, on_click: impl Fn() + 'static) -> Self {
        self.crumbs.push(Crumb { label: label.into(), on_click: Some(Rc::new(on_click)) });
        self
    }

    /// 加当前所在层级（末尾高亮，不可点）
    pub fn current(mut self, label: impl Into<String>) -> Self {
        self.crumbs.push(Crumb { label: label.into(), on_click: None });
        self
    }

    /// 一次性传入路径数组：前几级自动可点并回调对应下标，最后一级作为当前页
    pub fn items<I, S>(mut self, segments: I, on_select: impl Fn(usize) + 'static) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        let list: Vec<String> = segments.into_iter().map(Into::into).collect();
        let last = list.len().saturating_sub(1);
        let cb = Rc::new(on_select);
        for (idx, seg) in list.into_iter().enumerate() {
            if idx == last {
                self.crumbs.push(Crumb { label: seg, on_click: None });
            } else {
                let cb = cb.clone();
                self.crumbs.push(Crumb { label: seg, on_click: Some(Rc::new(move || cb(idx))) });
            }
        }
        self
    }

    /// 最多直接展开几段（最少 3，默认 4）；超过时保留首段、末尾若干段，中间折叠为可点的 `…` 菜单
    pub fn max_items(mut self, max: usize) -> Self {
        self.max_items = max.max(3);
        self
    }

    /// 覆写可点击层级项（及折叠 `…` 按钮）的样式
    pub fn item_style(mut self, style: &Style) -> Self {
        self.item_style = self.item_style.extend(style);
        self
    }

    /// 覆写当前所在层级项的样式
    pub fn current_style(mut self, style: &Style) -> Self {
        self.current_style = self.current_style.extend(style);
        self
    }

    /// 覆写层级分隔符样式
    pub fn separator_style(mut self, style: &Style) -> Self {
        self.separator_style = self.separator_style.extend(style);
        self
    }

    /// 自定义层级之间的分隔符内容（默认向右小箭头），每处分隔调用一次
    pub fn separator_view<V: View>(mut self, view: impl Fn() -> V + 'static) -> Self {
        self.separator_view = Some(Rc::new(move || view().into_element()));
        self
    }

    /// 完全替换默认界面：层级拆分、折叠计算与点击跳转逻辑保留在 [`BreadcrumbState`] 中
    pub fn view<V: View>(mut self, view: impl FnOnce(BreadcrumbState) -> V + 'static) -> Self {
        self.view = Some(Box::new(move |state| view(state).into_element()));
        self
    }

    /// 建成元素
    pub fn build(self) -> Element {
        let Breadcrumb { crumbs, max_items, item_style, current_style, separator_style, separator_view, view, after } = self;
        let state = BreadcrumbState { shared: crate::Stored::new(BreadcrumbShared { crumbs, max_items }) };
        if let Some(custom) = view {
            return crate::apply_after(custom(state), after);
        }
        let mut bar = row().style(&part::ROOT.style()).name("breadcrumb").accessibility_role(Role::Navigation);

        let sep = || match &separator_view {
            Some(view) => view().style(&separator_style).accessibility_hidden(true),
            None => glyphs::chevron_right(11.0).style(&part::SEPARATOR.style()).style(&separator_style).accessibility_hidden(true),
        };
        let build_crumb = |crumb: BreadcrumbItem| -> Element {
            let idx = crumb.index();
            let label = crumb.label().to_owned();
            if crumb.is_clickable() {
                row()
                    .style(&part::ITEM.style())
                    .style(&item_style)
                    .name(format!("breadcrumb:{idx}"))
                    .focusable(true)
                    .accessibility_role(Role::Button)
                    .accessibility_name(label.clone())
                    .on_click(move || {
                        state.activate(idx);
                    })
                    .child(text(label))
            } else {
                row()
                    .style(&part::CURRENT.style())
                    .style(&current_style)
                    .name(format!("breadcrumb:{idx}"))
                    .accessibility_role(Role::Label)
                    .accessibility_name(label.clone())
                    .accessibility_selected(true)
                    .child(text(label))
            }
        };

        let visible = state.visible_items();
        if state.is_collapsed() {
            let mut iter = visible.into_iter();
            if let Some(first) = iter.next() {
                bar = bar.child(build_crumb(first));
            }
            let mut hidden = menu();
            for c in state.collapsed_items() {
                let idx = c.index();
                hidden = hidden.item(c.label().to_owned(), move || {
                    state.activate(idx);
                });
            }
            let ellipsis = row()
                .style(&part::ITEM.style())
                .style(&item_style)
                .name("breadcrumb:ellipsis")
                .focusable(true)
                .accessibility_name(|| crate::texts::with_kit_texts(|t| t.expand_breadcrumb.clone()))
                .child(text("…"))
                .menu(hidden);
            bar = bar.child(sep()).child(ellipsis);
            for c in iter {
                bar = bar.child(sep()).child(build_crumb(c));
            }
        } else {
            for (i, c) in visible.into_iter().enumerate() {
                if i > 0 {
                    bar = bar.child(sep());
                }
                bar = bar.child(build_crumb(c));
            }
        }

        crate::apply_after(bar, after)
    }
}

impl View for Breadcrumb {
    fn into_element(self) -> Element {
        self.build()
    }
}

element_methods!([] Breadcrumb);
