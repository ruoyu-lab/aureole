//! 可搜索单选组合框（[`combobox`]）与可搜索多选下拉（[`multi_select`]）。
//!
//! - 弹窗内带模糊搜索（复用 [`crate::search`]）与虚拟滚动（[`aureole::virtual_list`]），千级选项流畅不卡顿，选项少时自然贴合内容高度；
//! - 完整三层定制：第 1 层 [`crate::parts::combobox`]、第 2 层各部位 `*_style(&Style)` 与 `option_view`/`chip_view` 插槽、
//!   第 3 层无头状态 [`ComboboxState`] / [`MultiSelectState`] 与 `.view(|state| ..)`；
//! - 键盘：触发器聚焦按 ↓/↑/回车/空格打开，弹窗内打字实时过滤、↑/↓/Home/End 移动高亮、回车选中/切换、Esc 关闭并归还焦点。

use std::collections::HashSet;
use std::hash::Hash;
use std::rc::Rc;

use aureole::prelude::*;
use aureole::{ClickEvent, KeyEvent, Prop, Rect, ScrollHandle, virtual_list};

use crate::glyphs;
use crate::parts::combobox as part;
use crate::search;

/// 弹窗虚拟列表的最大高度（逻辑像素）
const POPUP_MAX_LIST_HEIGHT: f32 = 240.0;

/// 组合框 / 多选下拉中的一条选项
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SelectOption<K> {
    /// 选项值
    pub value: K,
    /// 显示文字
    pub label: String,
    /// 额外搜索关键字（别名、缩写、拼音等），不直接显示
    pub keywords: String,
    /// 是否禁用（置灰不可选，键盘自动跳过）
    pub disabled: bool,
}

impl<K> SelectOption<K> {
    /// 创建一条选项
    pub fn new(value: K, label: impl Into<String>) -> Self {
        Self { value, label: label.into(), keywords: String::new(), disabled: false }
    }

    /// 补充搜索关键字
    pub fn keywords(mut self, keywords: impl Into<String>) -> Self {
        self.keywords = keywords.into();
        self
    }

    /// 设置是否禁用
    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }
}

impl<K> From<(K, &str)> for SelectOption<K> {
    fn from((value, label): (K, &str)) -> Self {
        Self::new(value, label)
    }
}

impl<K> From<(K, String)> for SelectOption<K> {
    fn from((value, label): (K, String)) -> Self {
        Self::new(value, label)
    }
}

fn filter_options<K>(options: &[SelectOption<K>], query: &str) -> Vec<usize> {
    let q = query.trim();
    if q.is_empty() {
        return (0..options.len()).collect();
    }
    let mut scored: Vec<(i32, usize)> = options
        .iter()
        .enumerate()
        .filter_map(|(i, opt)| search::matches(q, &opt.label, &[&opt.keywords]).map(|hit| (hit.score, i)))
        .collect();
    scored.sort_by_key(|(score, _)| std::cmp::Reverse(*score));
    scored.into_iter().map(|(_, i)| i).collect()
}

fn next_enabled<K>(options: &[SelectOption<K>], filtered: &[usize], current: Option<usize>, delta: isize) -> Option<usize> {
    let enabled: Vec<usize> = filtered.iter().copied().filter(|&i| options.get(i).is_some_and(|o| !o.disabled)).collect();
    if enabled.is_empty() {
        return None;
    }
    let at = current.and_then(|c| enabled.iter().position(|&i| i == c));
    let next = match at {
        Some(pos) => (pos as isize + delta).rem_euclid(enabled.len() as isize) as usize,
        None if delta >= 0 => 0,
        None => enabled.len() - 1,
    };
    Some(enabled[next])
}

fn first_enabled<K>(options: &[SelectOption<K>], filtered: &[usize]) -> Option<usize> {
    filtered.iter().copied().find(|&i| options.get(i).is_some_and(|o| !o.disabled))
}

fn last_enabled<K>(options: &[SelectOption<K>], filtered: &[usize]) -> Option<usize> {
    filtered.iter().copied().rev().find(|&i| options.get(i).is_some_and(|o| !o.disabled))
}

fn read_flag(flag: &Option<Prop<bool>>) -> bool {
    match flag {
        None => false,
        Some(Prop::Static(v)) => *v,
        Some(Prop::Dynamic(f)) => f(),
    }
}

// ── 单选可搜索组合框 Combobox ─────────────────────────────────────────────────

struct ComboboxShared<K: 'static> {
    value: Signal<Option<K>>,
    options: Vec<SelectOption<K>>,
    open: Signal<bool>,
    query: Signal<String>,
    filtered: Memo<Vec<usize>>,
    active: Signal<Option<usize>>,
    follow: Signal<bool>,
    focus: FocusHandle,
    disabled: Option<Prop<bool>>,
    on_change: Option<Rc<dyn Fn(Option<K>)>>,
}

/// 可搜索组合框的无头状态（`Copy`）：管理展开态、搜索过滤、键盘高亮、选中与清除逻辑；
/// 默认组合框界面也只调用这里的公开方法。通过 [`Combobox::view`] 替换默认界面时可直接驱动交互
pub struct ComboboxState<K: 'static> {
    shared: crate::Stored<ComboboxShared<K>>,
}

impl<K: 'static> Clone for ComboboxState<K> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<K: 'static> Copy for ComboboxState<K> {}

impl<K: Clone + PartialEq + 'static> ComboboxState<K> {
    /// 当前选中的值，响应式
    pub fn value(self) -> Option<K> {
        self.shared.get().value.get()
    }

    /// 当前选中项对应的显示文字，响应式
    pub fn selected_label(self) -> Option<String> {
        let shared = self.shared.get();
        shared.value.with(|val| {
            let v = val.as_ref()?;
            shared.options.iter().find(|o| &o.value == v).map(|o| o.label.clone())
        })
    }

    /// 弹窗此刻是否展开，响应式
    pub fn is_open(self) -> bool {
        self.shared.get().open.get()
    }

    /// 打开下拉弹窗并重置搜索词与初始高亮项
    pub fn open(self) {
        if self.is_disabled() {
            return;
        }
        let shared = self.shared.get();
        shared.query.set(String::new());
        let initial = shared
            .value
            .with_untracked(|v| v.as_ref().and_then(|val| shared.options.iter().position(|o| &o.value == val && !o.disabled)))
            .or_else(|| first_enabled(&shared.options, &(0..shared.options.len()).collect::<Vec<_>>()));
        shared.active.set(initial);
        shared.follow.set(true);
        shared.open.set(true);
    }

    /// 关闭下拉弹窗；`restore_focus` 为 `true` 时把焦点还给触发器
    pub fn close(self, restore_focus: bool) {
        let shared = self.shared.get();
        shared.open.set(false);
        shared.query.set(String::new());
        if restore_focus {
            shared.focus.focus();
        }
    }

    /// 切换弹窗展开/收起
    pub fn toggle(self) {
        if self.shared.get().open.get_untracked() {
            self.close(true);
        } else {
            self.open();
        }
    }

    /// 当前搜索词，响应式
    pub fn query(self) -> String {
        self.shared.get().query.get()
    }

    /// 搜索词底层信号（可直接传给 `text_field(state.query_signal())`）
    pub fn query_signal(self) -> Signal<String> {
        self.shared.get().query
    }

    /// 修改搜索词
    pub fn set_query(self, query: impl Into<String>) {
        self.shared.get().query.set(query.into());
    }

    /// 全部选项列表
    pub fn options(self) -> Vec<SelectOption<K>> {
        self.shared.get().options.clone()
    }

    /// 按下标读取某条选项
    pub fn option(self, index: usize) -> Option<SelectOption<K>> {
        self.shared.get().options.get(index).cloned()
    }

    /// 经当前搜索词过滤排序后的选项下标列表，响应式
    pub fn filtered(self) -> Vec<usize> {
        self.shared.get().filtered.get()
    }

    /// 当前匹配到的选项数量，响应式
    pub fn filtered_count(self) -> usize {
        self.shared.get().filtered.with(Vec::len)
    }

    /// 过滤结果底层派生信号（可直接传给 `virtual_list` 零拷贝订阅）
    pub fn filtered_signal(self) -> Memo<Vec<usize>> {
        self.shared.get().filtered
    }

    /// 当前高亮的选项下标，响应式
    pub fn active(self) -> Option<usize> {
        self.shared.get().active.get()
    }

    /// 指定下标此刻是否高亮，响应式
    pub fn is_active(self, index: usize) -> bool {
        self.shared.get().active.get() == Some(index)
    }

    /// 指针悬停时更新高亮项（不触发键盘滚动跟随）
    pub fn set_active(self, index: Option<usize>) {
        let shared = self.shared.get();
        shared.follow.set(false);
        shared.active.set(index);
    }

    /// 高亮移动是否来自键盘导航，响应式
    pub fn is_keyboard_follow(self) -> bool {
        self.shared.get().follow.get()
    }

    /// 第 `index` 项此刻是否处于已选状态，响应式
    pub fn is_selected(self, index: usize) -> bool {
        let shared = self.shared.get();
        let Some(opt) = shared.options.get(index) else { return false };
        shared.value.with(|v| v.as_ref() == Some(&opt.value))
    }

    /// 选中第 `index` 项并关闭弹窗（若禁用或越界则返回 `false`）
    pub fn choose(self, index: usize) -> bool {
        if self.is_disabled() {
            return false;
        }
        let (next, on_change) = {
            let shared = self.shared.get();
            let Some(opt) = shared.options.get(index) else { return false };
            if opt.disabled {
                return false;
            }
            (Some(opt.value.clone()), shared.on_change.clone())
        };
        let changed = self.shared.get().value.with_untracked(|cur| *cur != next);
        if changed {
            self.shared.get().value.set(next.clone());
            if let Some(cb) = on_change {
                cb(next);
            }
        }
        self.close(true);
        true
    }

    /// 清空当前选中值
    pub fn clear(self) {
        if self.is_disabled() {
            return;
        }
        let shared = self.shared.get();
        if shared.value.with_untracked(Option::is_some) {
            shared.value.set(None);
            if let Some(cb) = &shared.on_change {
                cb(None);
            }
        }
    }

    /// 是否禁用，响应式
    pub fn is_disabled(self) -> bool {
        read_flag(&self.shared.get().disabled)
    }

    /// 触发器的焦点句柄
    pub fn focus_handle(self) -> FocusHandle {
        self.shared.get().focus
    }

    /// 处理弹窗内的键盘导航（↑↓/Home/End/回车/Esc）；消费按键时返回 `true`
    pub fn handle_key(self, e: &KeyEvent) -> bool {
        if e.is("Escape") {
            self.close(true);
            return true;
        }
        if e.is("Enter") {
            if let Some(idx) = self.shared.get().active.get_untracked() {
                self.choose(idx);
            }
            return true;
        }
        let next = {
            let shared = self.shared.get();
            shared.filtered.with_untracked(|list| {
                if e.is("ArrowDown") {
                    Some(next_enabled(&shared.options, list, shared.active.get_untracked(), 1))
                } else if e.is("ArrowUp") {
                    Some(next_enabled(&shared.options, list, shared.active.get_untracked(), -1))
                } else if e.is("Home") {
                    Some(first_enabled(&shared.options, list))
                } else if e.is("End") {
                    Some(last_enabled(&shared.options, list))
                } else {
                    None
                }
            })
        };
        if let Some(target) = next {
            let shared = self.shared.get();
            shared.active.set(target);
            shared.follow.set(true);
            return true;
        }
        false
    }
}

type OptionViewFn<K> = Rc<dyn Fn(&SelectOption<K>, bool) -> Element>;
type ComboboxCustomView<K> = Box<dyn FnOnce(ComboboxState<K>) -> Element>;

/// 可搜索单选组合框，[`combobox`] 建
pub struct Combobox<K: Clone + PartialEq + 'static> {
    value: Signal<Option<K>>,
    options: Vec<SelectOption<K>>,
    placeholder: Option<String>,
    search_placeholder: Option<String>,
    clearable: bool,
    disabled: Option<Prop<bool>>,
    on_change: Option<Rc<dyn Fn(Option<K>)>>,
    field_style: Style,
    popup_style: Style,
    search_style: Style,
    option_style: Style,
    clear_style: Style,
    option_view: Option<OptionViewFn<K>>,
    view: Option<ComboboxCustomView<K>>,
    pub(crate) focus: Option<FocusHandle>,
    after: crate::ElementCalls,
}

/// 可搜索单选组合框：`value` 绑定当前选中项（`None` 表示未选），`options` 可传 `(值, "显示名")` 数组或 [`SelectOption`] 集合。
///
/// ```no_run
/// # use aureole::prelude::*;
/// # use aureole_kit::prelude::*;
/// let lang = signal(Some("rust"));
/// combobox(lang, [("rust", "Rust"), ("go", "Go"), ("zig", "Zig")]).placeholder("选择语言");
/// ```
pub fn combobox<K: Clone + PartialEq + 'static>(value: Signal<Option<K>>, options: impl IntoIterator<Item = impl Into<SelectOption<K>>>) -> Combobox<K> {
    Combobox {
        value,
        options: options.into_iter().map(Into::into).collect(),
        placeholder: None,
        search_placeholder: None,
        clearable: true,
        disabled: None,
        on_change: None,
        field_style: Style::new(),
        popup_style: Style::new(),
        search_style: Style::new(),
        option_style: Style::new(),
        clear_style: Style::new(),
        option_view: None,
        view: None,
        focus: None,
        after: Vec::new(),
    }
}

impl<K: Clone + PartialEq + 'static> Combobox<K> {
    /// 追加一条选项
    pub fn option(mut self, value: K, label: impl Into<String>) -> Self {
        self.options.push(SelectOption::new(value, label));
        self
    }

    /// 追加一条带关键字或禁用配置的 [`SelectOption`]
    pub fn option_item(mut self, option: SelectOption<K>) -> Self {
        self.options.push(option);
        self
    }

    /// 未选中时的占位提示文字（默认读 [`crate::KitTexts::select_placeholder`]）
    pub fn placeholder(mut self, text: impl Into<String>) -> Self {
        self.placeholder = Some(text.into());
        self
    }

    /// 弹窗内搜索框占位提示文字（默认读 [`crate::KitTexts::search_options`]）
    pub fn search_placeholder(mut self, text: impl Into<String>) -> Self {
        self.search_placeholder = Some(text.into());
        self
    }

    /// 有选中值时是否显示右侧一键清除按钮（默认 `true`）
    pub fn clearable(mut self, clearable: bool) -> Self {
        self.clearable = clearable;
        self
    }

    /// 是否禁用
    pub fn disabled(mut self, disabled: impl IntoProp<bool>) -> Self {
        self.disabled = Some(disabled.into_prop());
        self
    }

    /// 用户修改或清除选中项时调用
    pub fn on_change(mut self, handler: impl Fn(Option<K>) + 'static) -> Self {
        self.on_change = Some(Rc::new(handler));
        self
    }

    /// 覆写触发外框样式
    pub fn field_style(mut self, style: &Style) -> Self {
        self.field_style = self.field_style.extend(style);
        self
    }

    /// 覆写弹出面板样式
    pub fn popup_style(mut self, style: &Style) -> Self {
        self.popup_style = self.popup_style.extend(style);
        self
    }

    /// 覆写弹窗搜索栏样式
    pub fn search_style(mut self, style: &Style) -> Self {
        self.search_style = self.search_style.extend(style);
        self
    }

    /// 覆写单条选项样式
    pub fn option_style(mut self, style: &Style) -> Self {
        self.option_style = self.option_style.extend(style);
        self
    }

    /// 覆写清除按钮样式
    pub fn clear_style(mut self, style: &Style) -> Self {
        self.clear_style = self.clear_style.extend(style);
        self
    }

    /// 自定义每条选项的内容区域（保留高亮、点击、键盘导航与对勾）
    pub fn option_view<V: View>(mut self, render: impl Fn(&SelectOption<K>, bool) -> V + 'static) -> Self {
        self.option_view = Some(Rc::new(move |opt, sel| render(opt, sel).into_element()));
        self
    }

    /// 完全替换默认界面：展开、搜索过滤、键盘导航与选中逻辑保留在 [`ComboboxState`] 中
    pub fn view<V: View>(mut self, view: impl FnOnce(ComboboxState<K>) -> V + 'static) -> Self {
        self.view = Some(Box::new(move |state| view(state).into_element()));
        self
    }

    /// 建成元素。一般不用调用：直接放进 `.child(..)`
    pub fn build(self) -> Element {
        let Combobox { value, options, placeholder, search_placeholder, clearable, disabled, on_change, field_style, popup_style, search_style, option_style, clear_style, option_view, view, focus, after } = self;
        let open = signal(false);
        let query = signal(String::new());
        let active = signal(None::<usize>);
        let follow = signal(false);
        let opts_for_filter = options.clone();
        let filtered = memo(move || query.with(|q| filter_options(&opts_for_filter, q)));
        let opts_for_effect = options.clone();
        Effect::new(move || {
            let list = filtered.get();
            if open.get_untracked() {
                active.set(first_enabled(&opts_for_effect, &list));
                follow.set(true);
            }
        });
        let state = ComboboxState {
            shared: crate::Stored::new(ComboboxShared { value, options, open, query, filtered, active, follow, focus: focus.unwrap_or_else(FocusHandle::new), disabled, on_change }),
        };
        if let Some(custom) = view {
            return crate::apply_after(custom(state), after);
        }

        let trigger_bounds = signal(Rect::default());
        let placeholder_rc = Rc::new(placeholder);
        let search_ph_rc = Rc::new(search_placeholder);
        let popup_overlay = Overlay::new(move || {
            let m = aureole::theme::metrics();
            let opt_h = part::option_height(&m);
            let slot_h = opt_h;
            let max_list_h = (opt_h * 8.0).min(POPUP_MAX_LIST_HEIGHT);
            let min_w = part::popup_min_width(&m);
            let search_ph = Rc::clone(&search_ph_rc);
            let opt_style = option_style.clone();
            let opt_view = option_view.clone();
            let scroll = ScrollHandle::new();
            Effect::new(move || {
                let Some(act) = state.active() else { return };
                if !state.is_keyboard_follow() {
                    return;
                }
                let pos = state.filtered_signal().with_untracked(|list| list.iter().position(|&i| i == act));
                let Some(row_idx) = pos else { return };
                untracked(|| {
                    let (top, offset, vp) = (row_idx as f32 * slot_h, scroll.offset_y(), scroll.viewport_size()[1]);
                    if vp <= 0.0 {
                        return;
                    }
                    if top < offset {
                        scroll.jump_to(0.0, top);
                    } else if top + slot_h > offset + vp {
                        scroll.jump_to(0.0, top + slot_h - vp);
                    }
                });
            });
            let build_list = move || {
                let opt_style = opt_style.clone();
                let opt_view = opt_view.clone();
                virtual_list(state.filtered_signal(), |&i| i, slot_h, move |idx| {
                    let Some(opt) = state.option(idx) else { return row() };
                    let is_sel = move || state.is_selected(idx);
                    let is_act = move || state.is_active(idx);
                    let is_dis = opt.disabled;
                    let states = States::new().selected(is_sel).focused(is_act).disabled(is_dis);
                    let content = match &opt_view {
                        Some(render) => render(&opt, is_sel()),
                        None => text(opt.label.clone()).grow(1).min_width(0).max_lines(1),
                    };
                    row()
                        .style_with(&part::OPTION.style(), &states)
                        .style_with(&opt_style, &states)
                        .height(opt_h)
                        .name(format!("combobox:option:{idx}"))
                        .accessibility_role(Role::ListBoxOption)
                        .accessibility_name(opt.label.clone())
                        .accessibility_selected(is_sel)
                        .accessibility_active(is_act)
                        .on_pointer_move(move || {
                            if !is_dis {
                                state.set_active(Some(idx));
                            }
                        })
                        .on_click(move || {
                            state.choose(idx);
                        })
                        .child(content)
                        .child_when(is_sel, || row().style(&part::CHECK.style()).child(glyphs::check_small(12.0)))
                })
                .scroll_handle(scroll)
                .accessibility_role(Role::ListBox)
                .height(move || (state.filtered_count() as f32 * slot_h).min(max_list_h))
            };

            column()
                .style(&part::POPUP.style())
                .style(&popup_style)
                .width(move || trigger_bounds.get().width.max(min_w))
                .name("combobox:popup")
                .on_key_down_capture(move |e: &KeyEvent| {
                    if state.handle_key(e) {
                        e.stop_propagation();
                    }
                })
                .child(
                    row()
                        .style(&part::SEARCH.style())
                        .style(&search_style)
                        .child(row().style(&crate::parts::search::ICON.style()).child(glyphs::search(14.0)))
                        .child(
                            text_field(state.query_signal())
                                .style(&crate::parts::search::INPUT.style())
                                .name("combobox:search")
                                .placeholder(move || match search_ph.as_ref() {
                                    Some(p) => p.clone(),
                                    None => crate::texts::with_kit_texts(|t| t.search_options.clone()),
                                })
                                .accessibility_name(|| crate::texts::with_kit_texts(|t| t.search_options.clone())),
                        ),
                )
                .child_when(move || state.filtered_count() > 0, build_list)
                .child_when(move || state.filtered_count() == 0, || {
                    text(|| crate::texts::with_kit_texts(|t| t.no_options.clone())).style(&part::EMPTY.style()).name("combobox:empty")
                })
        })
        .placement(Placement::bottom().start())
        .margin(4)
        .auto_focus(true)
        .on_dismiss(move |_| state.close(true));

        let ph_for_text = Rc::clone(&placeholder_rc);
        let trigger_states = States::new().selected(move || state.is_open()).disabled(move || state.is_disabled());
        let mut trigger = row()
            .style_with(&part::ROOT.style(), &trigger_states)
            .style_with(&field_style, &trigger_states)
            .name("combobox")
            .focusable(move || !state.is_disabled())
            .focus_handle(state.focus_handle())
            .disabled(move || state.is_disabled())
            .accessibility_role(Role::ComboBox)
            .accessibility_expanded(move || state.is_open())
            .accessibility_value_text(move || state.selected_label().unwrap_or_default())
            .report_bounds(trigger_bounds)
            .on_click(move || state.toggle())
            .on_key_down(move |e: &KeyEvent| {
                if !state.is_disabled() && (e.is("ArrowDown") || e.is("ArrowUp") || e.is("Enter") || e.is("Space")) {
                    state.open();
                    e.stop_propagation();
                }
            })
            .child_when(move || state.selected_label().is_some(), move || text(move || state.selected_label().unwrap_or_default()).style(&part::VALUE.style()).name("combobox:value"))
            .child_when(move || state.selected_label().is_none(), move || {
                let ph = Rc::clone(&ph_for_text);
                text(move || match ph.as_ref() {
                    Some(p) => p.clone(),
                    None => crate::texts::with_kit_texts(|t| t.select_placeholder.clone()),
                })
                .style(&part::PLACEHOLDER.style())
                .name("combobox:placeholder")
            });

        if clearable {
            let clear_style = clear_style.clone();
            trigger = trigger.child_when(move || state.value().is_some() && !state.is_disabled(), move || {
                row()
                    .style(&part::CLEAR.style())
                    .style(&clear_style)
                    .name("combobox:clear")
                    .focusable(true)
                    .accessibility_role(Role::Button)
                    .accessibility_name(|| crate::texts::with_kit_texts(|t| t.clear.clone()))
                    .on_click(move |e: &ClickEvent| {
                        state.clear();
                        e.stop_propagation();
                    })
                    .child(glyphs::close(10.0))
            });
        }

        let el = trigger
            .child(row().style(&part::ARROW.style()).name("combobox:arrow").child(glyphs::chevron_right(11.0).rotation(deg(90.0))))
            .overlay(move || state.is_open(), popup_overlay);
        crate::apply_after(el, after)
    }
}

impl<K: Clone + PartialEq + 'static> View for Combobox<K> {
    fn into_element(self) -> Element {
        self.build()
    }
}

element_methods!([K: Clone + PartialEq + 'static] Combobox<K>);

// ── 多选可搜索下拉 MultiSelect ────────────────────────────────────────────────

struct MultiSelectShared<K: 'static> {
    value: Signal<Vec<K>>,
    selected_set: Memo<Rc<HashSet<K>>>,
    options: Vec<SelectOption<K>>,
    open: Signal<bool>,
    query: Signal<String>,
    filtered: Memo<Vec<usize>>,
    active: Signal<Option<usize>>,
    follow: Signal<bool>,
    max_selected: Option<usize>,
    focus: FocusHandle,
    disabled: Option<Prop<bool>>,
    on_change: Option<Rc<dyn Fn(Vec<K>)>>,
}

/// 多选下拉的无头状态（`Copy`）：管理已选集合（哈希索引 O(1) 查询）、上限校验、搜索过滤与键盘交互；
/// 默认多选下拉界面也只调用这里的公开方法。通过 [`MultiSelect::view`] 替换默认界面时可直接驱动交互
pub struct MultiSelectState<K: 'static> {
    shared: crate::Stored<MultiSelectShared<K>>,
}

impl<K: 'static> Clone for MultiSelectState<K> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<K: 'static> Copy for MultiSelectState<K> {}

impl<K: Clone + Eq + Hash + 'static> MultiSelectState<K> {
    /// 当前全部已选值，响应式
    pub fn selected(self) -> Vec<K> {
        self.shared.get().value.get()
    }

    /// 当前全部已选项完整信息（按选中顺序），响应式
    pub fn selected_options(self) -> Vec<SelectOption<K>> {
        let shared = self.shared.get();
        shared.value.with(|vals| {
            vals.iter()
                .filter_map(|v| shared.options.iter().find(|o| &o.value == v).cloned())
                .collect()
        })
    }

    /// 某个值此刻是否已选（哈希集合 O(1) 查询），响应式
    pub fn is_selected(self, value: &K) -> bool {
        self.shared.get().selected_set.with(|set| set.contains(value))
    }

    /// 第 `index` 条选项此刻是否已选，响应式
    pub fn is_option_selected(self, index: usize) -> bool {
        let shared = self.shared.get();
        let Some(opt) = shared.options.get(index) else { return false };
        shared.selected_set.with(|set| set.contains(&opt.value))
    }

    /// 是否允许继续新增选中项（未超过 `max_selected` 上限）
    pub fn can_add_more(self) -> bool {
        let shared = self.shared.get();
        match shared.max_selected {
            Some(limit) => shared.value.with_untracked(Vec::len) < limit,
            None => true,
        }
    }

    /// 切换第 `index` 条选项的选中态；受禁用或上限约束未变更时返回 `false`
    pub fn toggle(self, index: usize) -> bool {
        if self.is_disabled() {
            return false;
        }
        let (val, max_selected, on_change) = {
            let shared = self.shared.get();
            let Some(opt) = shared.options.get(index) else { return false };
            if opt.disabled {
                return false;
            }
            (opt.value.clone(), shared.max_selected, shared.on_change.clone())
        };
        let mut next = self.shared.get().value.get_untracked();
        if let Some(pos) = next.iter().position(|v| *v == val) {
            next.remove(pos);
        } else {
            if max_selected.is_some_and(|limit| next.len() >= limit) {
                return false;
            }
            next.push(val);
        }
        self.shared.get().value.set(next.clone());
        if let Some(cb) = on_change {
            cb(next);
        }
        true
    }

    /// 移除指定已选值；实际移除了返回 `true`
    pub fn remove(self, value: &K) -> bool {
        if self.is_disabled() {
            return false;
        }
        let mut next = self.shared.get().value.get_untracked();
        let Some(pos) = next.iter().position(|v| v == value) else { return false };
        next.remove(pos);
        self.shared.get().value.set(next.clone());
        if let Some(cb) = &self.shared.get().on_change {
            cb(next);
        }
        true
    }

    /// 移除最后一项已选值（退格键快捷删除）；非空且移除成功时返回 `true`
    pub fn remove_last(self) -> bool {
        if self.is_disabled() {
            return false;
        }
        let mut next = self.shared.get().value.get_untracked();
        if next.pop().is_none() {
            return false;
        }
        self.shared.get().value.set(next.clone());
        if let Some(cb) = &self.shared.get().on_change {
            cb(next);
        }
        true
    }

    /// 清空全部已选值
    pub fn clear(self) {
        if self.is_disabled() {
            return;
        }
        let shared = self.shared.get();
        if shared.value.with_untracked(|v| !v.is_empty()) {
            shared.value.set(Vec::new());
            if let Some(cb) = &shared.on_change {
                cb(Vec::new());
            }
        }
    }

    /// 弹窗是否展开，响应式
    pub fn is_open(self) -> bool {
        self.shared.get().open.get()
    }

    /// 打开弹窗
    pub fn open(self) {
        if self.is_disabled() {
            return;
        }
        let shared = self.shared.get();
        shared.query.set(String::new());
        shared.active.set(first_enabled(&shared.options, &(0..shared.options.len()).collect::<Vec<_>>()));
        shared.follow.set(true);
        shared.open.set(true);
    }

    /// 关闭弹窗
    pub fn close(self, restore_focus: bool) {
        let shared = self.shared.get();
        shared.open.set(false);
        shared.query.set(String::new());
        if restore_focus {
            shared.focus.focus();
        }
    }

    /// 切换弹窗展开/收起
    pub fn toggle_open(self) {
        if self.shared.get().open.get_untracked() {
            self.close(true);
        } else {
            self.open();
        }
    }

    /// 搜索词，响应式
    pub fn query(self) -> String {
        self.shared.get().query.get()
    }

    /// 搜索词底层信号
    pub fn query_signal(self) -> Signal<String> {
        self.shared.get().query
    }

    /// 修改搜索词
    pub fn set_query(self, query: impl Into<String>) {
        self.shared.get().query.set(query.into());
    }

    /// 按下标读取某条选项
    pub fn option(self, index: usize) -> Option<SelectOption<K>> {
        self.shared.get().options.get(index).cloned()
    }

    /// 过滤后的选项下标列表，响应式
    pub fn filtered(self) -> Vec<usize> {
        self.shared.get().filtered.get()
    }

    /// 过滤后的选项数量，响应式
    pub fn filtered_count(self) -> usize {
        self.shared.get().filtered.with(Vec::len)
    }

    /// 过滤结果底层派生信号（零拷贝传入 `virtual_list`）
    pub fn filtered_signal(self) -> Memo<Vec<usize>> {
        self.shared.get().filtered
    }

    /// 当前高亮选项下标，响应式
    pub fn active(self) -> Option<usize> {
        self.shared.get().active.get()
    }

    /// 指定下标是否高亮，响应式
    pub fn is_active(self, index: usize) -> bool {
        self.shared.get().active.get() == Some(index)
    }

    /// 指针悬停设置高亮项
    pub fn set_active(self, index: Option<usize>) {
        let shared = self.shared.get();
        shared.follow.set(false);
        shared.active.set(index);
    }

    /// 高亮移动是否来自键盘，响应式
    pub fn is_keyboard_follow(self) -> bool {
        self.shared.get().follow.get()
    }

    /// 是否禁用，响应式
    pub fn is_disabled(self) -> bool {
        read_flag(&self.shared.get().disabled)
    }

    /// 触发器焦点句柄
    pub fn focus_handle(self) -> FocusHandle {
        self.shared.get().focus
    }

    /// 处理弹窗键盘导航（↑↓/Home/End/回车切换选中/Esc 关闭/空搜索退格删最后胶囊）
    pub fn handle_key(self, e: &KeyEvent) -> bool {
        if e.is("Escape") {
            self.close(true);
            return true;
        }
        if e.is("Enter") {
            if let Some(idx) = self.shared.get().active.get_untracked() {
                self.toggle(idx);
            }
            return true;
        }
        if e.is("Backspace") && self.shared.get().query.with_untracked(String::is_empty) {
            return self.remove_last();
        }
        let next = {
            let shared = self.shared.get();
            shared.filtered.with_untracked(|list| {
                if e.is("ArrowDown") {
                    Some(next_enabled(&shared.options, list, shared.active.get_untracked(), 1))
                } else if e.is("ArrowUp") {
                    Some(next_enabled(&shared.options, list, shared.active.get_untracked(), -1))
                } else if e.is("Home") {
                    Some(first_enabled(&shared.options, list))
                } else if e.is("End") {
                    Some(last_enabled(&shared.options, list))
                } else {
                    None
                }
            })
        };
        if let Some(target) = next {
            let shared = self.shared.get();
            shared.active.set(target);
            shared.follow.set(true);
            return true;
        }
        false
    }
}

type ChipViewFn<K> = Rc<dyn Fn(&SelectOption<K>, Rc<dyn Fn()>) -> Element>;
type MultiSelectCustomView<K> = Box<dyn FnOnce(MultiSelectState<K>) -> Element>;

/// 可搜索多选下拉，[`multi_select`] 建
pub struct MultiSelect<K: Clone + Eq + Hash + 'static> {
    value: Signal<Vec<K>>,
    options: Vec<SelectOption<K>>,
    placeholder: Option<String>,
    search_placeholder: Option<String>,
    clearable: bool,
    max_selected: Option<usize>,
    disabled: Option<Prop<bool>>,
    on_change: Option<Rc<dyn Fn(Vec<K>)>>,
    field_style: Style,
    chip_style: Style,
    popup_style: Style,
    search_style: Style,
    option_style: Style,
    option_view: Option<OptionViewFn<K>>,
    chip_view: Option<ChipViewFn<K>>,
    view: Option<MultiSelectCustomView<K>>,
    pub(crate) focus: Option<FocusHandle>,
    after: crate::ElementCalls,
}

/// 可搜索多选下拉：`value` 绑定已选值列表，已选项以同心圆角胶囊展示在框内并支持逐个移除或一键清除。
///
/// ```no_run
/// # use aureole::prelude::*;
/// # use aureole_kit::prelude::*;
/// let tags = signal(vec!["ui"]);
/// multi_select(tags, [("ui", "界面"), ("perf", "性能"), ("a11y", "无障碍")]).placeholder("选择分类");
/// ```
pub fn multi_select<K: Clone + Eq + Hash + 'static>(value: Signal<Vec<K>>, options: impl IntoIterator<Item = impl Into<SelectOption<K>>>) -> MultiSelect<K> {
    MultiSelect {
        value,
        options: options.into_iter().map(Into::into).collect(),
        placeholder: None,
        search_placeholder: None,
        clearable: true,
        max_selected: None,
        disabled: None,
        on_change: None,
        field_style: Style::new(),
        chip_style: Style::new(),
        popup_style: Style::new(),
        search_style: Style::new(),
        option_style: Style::new(),
        option_view: None,
        chip_view: None,
        view: None,
        focus: None,
        after: Vec::new(),
    }
}

impl<K: Clone + Eq + Hash + 'static> MultiSelect<K> {
    /// 追加一条选项
    pub fn option(mut self, value: K, label: impl Into<String>) -> Self {
        self.options.push(SelectOption::new(value, label));
        self
    }

    /// 追加一条带关键字或禁用配置的 [`SelectOption`]
    pub fn option_item(mut self, option: SelectOption<K>) -> Self {
        self.options.push(option);
        self
    }

    /// 未选任何项时的占位提示文字
    pub fn placeholder(mut self, text: impl Into<String>) -> Self {
        self.placeholder = Some(text.into());
        self
    }

    /// 弹窗内搜索框占位提示文字
    pub fn search_placeholder(mut self, text: impl Into<String>) -> Self {
        self.search_placeholder = Some(text.into());
        self
    }

    /// 是否显示一键清除按钮（默认 `true`）
    pub fn clearable(mut self, clearable: bool) -> Self {
        self.clearable = clearable;
        self
    }

    /// 最多允许选中几项
    pub fn max_selected(mut self, limit: usize) -> Self {
        self.max_selected = Some(limit);
        self
    }

    /// 是否禁用
    pub fn disabled(mut self, disabled: impl IntoProp<bool>) -> Self {
        self.disabled = Some(disabled.into_prop());
        self
    }

    /// 选区变化时调用
    pub fn on_change(mut self, handler: impl Fn(Vec<K>) + 'static) -> Self {
        self.on_change = Some(Rc::new(handler));
        self
    }

    /// 覆写触发外框样式
    pub fn field_style(mut self, style: &Style) -> Self {
        self.field_style = self.field_style.extend(style);
        self
    }

    /// 覆写已选胶囊样式
    pub fn chip_style(mut self, style: &Style) -> Self {
        self.chip_style = self.chip_style.extend(style);
        self
    }

    /// 覆写弹出面板样式
    pub fn popup_style(mut self, style: &Style) -> Self {
        self.popup_style = self.popup_style.extend(style);
        self
    }

    /// 覆写弹窗搜索栏样式
    pub fn search_style(mut self, style: &Style) -> Self {
        self.search_style = self.search_style.extend(style);
        self
    }

    /// 覆写单条选项样式
    pub fn option_style(mut self, style: &Style) -> Self {
        self.option_style = self.option_style.extend(style);
        self
    }

    /// 自定义每条选项的内容区域
    pub fn option_view<V: View>(mut self, render: impl Fn(&SelectOption<K>, bool) -> V + 'static) -> Self {
        self.option_view = Some(Rc::new(move |opt, sel| render(opt, sel).into_element()));
        self
    }

    /// 自定义每个已选胶囊的渲染（第 2 参数为移除回调）
    pub fn chip_view<V: View>(mut self, render: impl Fn(&SelectOption<K>, Rc<dyn Fn()>) -> V + 'static) -> Self {
        self.chip_view = Some(Rc::new(move |opt, remove| render(opt, remove).into_element()));
        self
    }

    /// 完全替换默认界面：已选集合、上限校验、搜索过滤与键盘导航保留在 [`MultiSelectState`] 中
    pub fn view<V: View>(mut self, view: impl FnOnce(MultiSelectState<K>) -> V + 'static) -> Self {
        self.view = Some(Box::new(move |state| view(state).into_element()));
        self
    }

    /// 建成元素。一般不用调用：直接放进 `.child(..)`
    pub fn build(self) -> Element {
        let MultiSelect {
            value,
            options,
            placeholder,
            search_placeholder,
            clearable,
            max_selected,
            disabled,
            on_change,
            field_style,
            chip_style,
            popup_style,
            search_style,
            option_style,
            option_view,
            chip_view,
            view,
            focus,
            after,
        } = self;
        let open = signal(false);
        let query = signal(String::new());
        let active = signal(None::<usize>);
        let follow = signal(false);
        let selected_set = memo(move || value.with(|v| Rc::new(v.iter().cloned().collect::<HashSet<_>>())));
        let opts_for_filter = options.clone();
        let filtered = memo(move || query.with(|q| filter_options(&opts_for_filter, q)));
        let opts_for_effect = options.clone();
        Effect::new(move || {
            let list = filtered.get();
            if open.get_untracked() {
                active.set(first_enabled(&opts_for_effect, &list));
                follow.set(true);
            }
        });
        let state = MultiSelectState {
            shared: crate::Stored::new(MultiSelectShared {
                value,
                selected_set,
                options,
                open,
                query,
                filtered,
                active,
                follow,
                max_selected,
                focus: focus.unwrap_or_else(FocusHandle::new),
                disabled,
                on_change,
            }),
        };
        if let Some(custom) = view {
            return crate::apply_after(custom(state), after);
        }

        let trigger_bounds = signal(Rect::default());
        let placeholder_rc = Rc::new(placeholder);
        let search_ph_rc = Rc::new(search_placeholder);

        let popup_overlay = Overlay::new(move || {
            let m = aureole::theme::metrics();
            let opt_h = part::option_height(&m);
            let slot_h = opt_h;
            let max_list_h = (opt_h * 8.0).min(POPUP_MAX_LIST_HEIGHT);
            let min_w = part::popup_min_width(&m);
            let search_ph = Rc::clone(&search_ph_rc);
            let opt_style = option_style.clone();
            let opt_view = option_view.clone();
            let scroll = ScrollHandle::new();
            Effect::new(move || {
                let Some(act) = state.active() else { return };
                if !state.is_keyboard_follow() {
                    return;
                }
                let pos = state.filtered_signal().with_untracked(|list| list.iter().position(|&i| i == act));
                let Some(row_idx) = pos else { return };
                untracked(|| {
                    let (top, offset, vp) = (row_idx as f32 * slot_h, scroll.offset_y(), scroll.viewport_size()[1]);
                    if vp <= 0.0 {
                        return;
                    }
                    if top < offset {
                        scroll.jump_to(0.0, top);
                    } else if top + slot_h > offset + vp {
                        scroll.jump_to(0.0, top + slot_h - vp);
                    }
                });
            });
            let build_list = move || {
                let opt_style = opt_style.clone();
                let opt_view = opt_view.clone();
                virtual_list(state.filtered_signal(), |&i| i, slot_h, move |idx| {
                    let Some(opt) = state.option(idx) else { return row() };
                    let is_sel = move || state.is_option_selected(idx);
                    let is_act = move || state.is_active(idx);
                    let is_dis = opt.disabled;
                    let states = States::new().selected(is_sel).focused(is_act).disabled(is_dis);
                    let content = match &opt_view {
                        Some(render) => render(&opt, is_sel()),
                        None => text(opt.label.clone()).grow(1).min_width(0).max_lines(1),
                    };
                    row()
                        .style_with(&part::OPTION.style(), &states)
                        .style_with(&opt_style, &states)
                        .height(opt_h)
                        .name(format!("multi_select:option:{idx}"))
                        .accessibility_role(Role::ListBoxOption)
                        .accessibility_name(opt.label.clone())
                        .accessibility_selected(is_sel)
                        .accessibility_active(is_act)
                        .on_pointer_move(move || {
                            if !is_dis {
                                state.set_active(Some(idx));
                            }
                        })
                        .on_click(move || {
                            state.toggle(idx);
                        })
                        .child(content)
                        .child_when(is_sel, || row().style(&part::CHECK.style()).child(glyphs::check_small(12.0)))
                })
                .scroll_handle(scroll)
                .accessibility_role(Role::ListBox)
                .height(move || (state.filtered_count() as f32 * slot_h).min(max_list_h))
            };

            column()
                .style(&part::POPUP.style())
                .style(&popup_style)
                .width(move || trigger_bounds.get().width.max(min_w))
                .name("multi_select:popup")
                .on_key_down_capture(move |e: &KeyEvent| {
                    if state.handle_key(e) {
                        e.stop_propagation();
                    }
                })
                .child(
                    row()
                        .style(&part::SEARCH.style())
                        .style(&search_style)
                        .child(row().style(&crate::parts::search::ICON.style()).child(glyphs::search(14.0)))
                        .child(
                            text_field(state.query_signal())
                                .style(&crate::parts::search::INPUT.style())
                                .name("multi_select:search")
                                .placeholder(move || match search_ph.as_ref() {
                                    Some(p) => p.clone(),
                                    None => crate::texts::with_kit_texts(|t| t.search_options.clone()),
                                })
                                .accessibility_name(|| crate::texts::with_kit_texts(|t| t.search_options.clone())),
                        ),
                )
                .child_when(move || state.filtered_count() > 0, build_list)
                .child_when(move || state.filtered_count() == 0, || {
                    text(|| crate::texts::with_kit_texts(|t| t.no_options.clone())).style(&part::EMPTY.style()).name("multi_select:empty")
                })
        })
        .placement(Placement::bottom().start())
        .margin(4)
        .auto_focus(true)
        .on_dismiss(move |_| state.close(true));

        let chip_style_each = chip_style.clone();
        let chip_view_each = chip_view.clone();
        let ph_for_text = Rc::clone(&placeholder_rc);
        let chips_area = row()
            .grow(1)
            .min_width(0)
            .wrap(true)
            .gap(4)
            .align(Align::Center)
            .child_when(move || state.selected_options().is_empty(), move || {
                let ph = Rc::clone(&ph_for_text);
                text(move || match ph.as_ref() {
                    Some(p) => p.clone(),
                    None => crate::texts::with_kit_texts(|t| t.select_placeholder.clone()),
                })
                .style(&part::PLACEHOLDER.style())
                .padding_left(5)
                .name("multi_select:placeholder")
            })
            .each(
                move || state.selected_options(),
                |opt| opt.value.clone(),
                move |opt| {
                    let key_rm = opt.value.clone();
                    let remove_cb: Rc<dyn Fn()> = Rc::new(move || {
                        state.remove(&key_rm);
                    });
                    if let Some(render) = &chip_view_each {
                        return render(&opt, remove_cb);
                    }
                    let label = opt.label.clone();
                    let label_for_a11y = label.clone();
                    row()
                        .style(&part::CHIP.style())
                        .style(&chip_style_each)
                        .name(format!("multi_select:chip:{label}"))
                        .child(text(label))
                        .child(
                            row()
                                .style(&part::CHIP_REMOVE.style())
                                .name(format!("multi_select:remove:{}", opt.label))
                                .focusable(move || !state.is_disabled())
                                .accessibility_role(Role::Button)
                                .accessibility_name(move || crate::texts::with_kit_texts(|t| t.format_remove_item(&label_for_a11y)))
                                .on_click(move |e: &ClickEvent| {
                                    remove_cb();
                                    e.stop_propagation();
                                })
                                .child(glyphs::close(9.0)),
                        )
                },
            );

        let trigger_states = States::new().selected(move || state.is_open()).disabled(move || state.is_disabled());
        let mut trigger = row()
            .style_with(&part::MULTI_ROOT.style(), &trigger_states)
            .style_with(&field_style, &trigger_states)
            .name("multi_select")
            .focusable(move || !state.is_disabled())
            .focus_handle(state.focus_handle())
            .disabled(move || state.is_disabled())
            .accessibility_role(Role::ComboBox)
            .accessibility_expanded(move || state.is_open())
            .accessibility_value_text(move || state.selected_options().into_iter().map(|o| o.label).collect::<Vec<_>>().join(", "))
            .report_bounds(trigger_bounds)
            .on_click(move || state.toggle_open())
            .on_key_down(move |e: &KeyEvent| {
                if !state.is_disabled() && (e.is("ArrowDown") || e.is("ArrowUp") || e.is("Enter") || e.is("Space")) {
                    state.open();
                    e.stop_propagation();
                } else if !state.is_disabled() && e.is("Backspace") {
                    state.remove_last();
                    e.stop_propagation();
                }
            })
            .child(chips_area);

        if clearable {
            trigger = trigger.child_when(move || !state.selected().is_empty() && !state.is_disabled(), move || {
                row()
                    .style(&part::CLEAR.style())
                    .name("multi_select:clear")
                    .focusable(true)
                    .accessibility_role(Role::Button)
                    .accessibility_name(|| crate::texts::with_kit_texts(|t| t.clear.clone()))
                    .on_click(move |e: &ClickEvent| {
                        state.clear();
                        e.stop_propagation();
                    })
                    .child(glyphs::close(10.0))
            });
        }

        let el = trigger
            .child(row().style(&part::ARROW.style()).name("multi_select:arrow").child(glyphs::chevron_right(11.0).rotation(deg(90.0))))
            .overlay(move || state.is_open(), popup_overlay);
        crate::apply_after(el, after)
    }
}

impl<K: Clone + Eq + Hash + 'static> View for MultiSelect<K> {
    fn into_element(self) -> Element {
        self.build()
    }
}

element_methods!([K: Clone + Eq + Hash + 'static] MultiSelect<K>);
