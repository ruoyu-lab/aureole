//! 贴底虚拟消息流容器（[`message_feed`]）：面向聊天对话、流式输出与实时日志。
//!
//! - 内部基于 [`aureole::virtual_list`]，万级消息只挂载可视窗口内的条目；
//! - 默认贴底自动跟随新到达与流式增长的消息；用户向上回翻时自动解除贴底锁定，累计未读新消息数并浮现“回到底部”按钮；
//! - 完整三层定制：第 1 层 [`crate::parts::message_feed`]、第 2 层局部样式与 `jump_view` 插槽、
//!   第 3 层无头状态 [`MessageFeedState`] 与 `.view(|state| ..)`。

use std::cell::Cell;
use std::hash::Hash;
use std::rc::Rc;

use aureole::prelude::*;
use aureole::{Number, Rect, ScrollHandle, measured, virtual_list};

use crate::parts::message_feed as part;

struct MessageFeedShared {
    scroll: ScrollHandle,
    pinned: Signal<bool>,
    at_bottom: Memo<bool>,
    unread: Signal<usize>,
    count: Memo<usize>,
    threshold: f32,
}

/// 贴底虚拟消息流的无头状态（`Copy`）：管理贴底锁定、未读新消息计数与滚动控制；
/// 默认消息流界面也只调用这里的公开方法。通过 [`MessageFeed::view`] 完全替换默认界面时可直接驱动交互
#[derive(Clone, Copy)]
pub struct MessageFeedState {
    shared: crate::Stored<MessageFeedShared>,
}

impl MessageFeedState {
    /// 视口此刻是否处于底部阈值范围内，响应式
    pub fn is_at_bottom(self) -> bool {
        self.shared.get().at_bottom.get()
    }

    /// 是否正处于自动贴底跟随态，响应式
    pub fn is_pinned(self) -> bool {
        self.shared.get().pinned.get()
    }

    /// 用户向上翻看期间新到达的未读消息数，响应式
    pub fn unread_count(self) -> usize {
        self.shared.get().unread.get()
    }

    /// 当前消息总数，响应式
    pub fn item_count(self) -> usize {
        self.shared.get().count.get()
    }

    /// 底层滚动句柄（用于读取偏移或附加给自定义滚动容器）
    pub fn scroll_handle(self) -> ScrollHandle {
        self.shared.get().scroll
    }

    /// 平滑滚回最新底部并恢复自动贴底、清零未读计数
    pub fn scroll_to_bottom(self) {
        let shared = self.shared.get();
        shared.pinned.set(true);
        shared.unread.set(0);
        let max_y = shared.scroll.max_offset()[1];
        shared.scroll.scroll_to(0.0, max_y);
    }

    /// 立即跳到最新底部并恢复自动贴底、清零未读计数
    pub fn jump_to_bottom(self) {
        let shared = self.shared.get();
        shared.pinned.set(true);
        shared.unread.set(0);
        let max_y = shared.scroll.max_offset()[1];
        shared.scroll.jump_to(0.0, max_y);
    }

    /// 判定视口贴底的像素阈值
    pub fn bottom_threshold(self) -> f32 {
        self.shared.get().threshold
    }
}

type BuildListFn = Box<dyn FnOnce(Option<f32>, f32, ScrollHandle, &Style) -> Element>;
type JumpViewFn = Rc<dyn Fn(MessageFeedState) -> Element>;
type MessageFeedCustomView = Box<dyn FnOnce(MessageFeedState, Element) -> Element>;

/// 贴底虚拟消息流容器，[`message_feed`] 建
pub struct MessageFeed {
    build_list: BuildListFn,
    count: Rc<dyn Fn() -> usize>,
    row_height: Option<f32>,
    estimate_height: f32,
    bottom_threshold: f32,
    show_jump_button: bool,
    empty: Option<Rc<dyn Fn() -> Element>>,
    root_style: Style,
    list_style: Style,
    jump_style: Style,
    jump_view: Option<JumpViewFn>,
    view: Option<MessageFeedCustomView>,
    after: crate::ElementCalls,
}

/// 创建一个贴底虚拟消息流：`items` 返回消息列表（读信号），`key` 给每条稳定键，`row` 构建单条消息视图。
/// 默认按内容自动实测行高（`measured()`），消息等高时可调用 [`.row_height(...)`](MessageFeed::row_height) 进一步提速。
///
/// ```no_run
/// # use aureole::prelude::*;
/// # use aureole_kit::prelude::*;
/// let msgs = signal(vec![(1u64, "你好".to_owned())]);
/// message_feed(move || msgs.get(), |(id, _)| *id, |(_, body)| text(body).padding(10));
/// ```
pub fn message_feed<T, K, V>(
    items: impl Fn() -> Vec<T> + 'static,
    key: impl Fn(&T) -> K + 'static,
    row: impl Fn(T) -> V + 'static,
) -> MessageFeed
where
    T: Clone + 'static,
    K: Eq + Hash + 'static,
    V: View,
{
    let items = Rc::new(items);
    let items_for_count = Rc::clone(&items);
    MessageFeed {
        build_list: Box::new(move |fixed, estimate, scroll, list_style| {
            let items = Rc::clone(&items);
            let el = match fixed {
                Some(h) => virtual_list(move || items(), move |t| key(t), h, move |t| row(t).into_element()),
                None => virtual_list(move || items(), move |t| key(t), measured().estimate(estimate), move |t| row(t).into_element()),
            };
            el.style(&part::LIST.style())
                .style(list_style)
                .name("message_feed:list")
                .scroll_handle(scroll)
                .accessibility_role(Role::Log)
                .accessibility_live(Live::Polite)
        }),
        count: Rc::new(move || items_for_count().len()),
        row_height: None,
        estimate_height: 64.0,
        bottom_threshold: 24.0,
        show_jump_button: true,
        empty: None,
        root_style: Style::new(),
        list_style: Style::new(),
        jump_style: Style::new(),
        jump_view: None,
        view: None,
        after: Vec::new(),
    }
}

impl MessageFeed {
    /// 指定固定行高（逻辑像素，等高日志/简讯场景可跳过每行实测）
    pub fn row_height(mut self, height: impl Number) -> Self {
        self.row_height = Some(height.to_f32().max(1.0));
        self
    }

    /// 自动实测行高模式下未挂载行的初始估算高度（默认 `64.0`）
    pub fn estimate_height(mut self, height: impl Number) -> Self {
        self.estimate_height = height.to_f32().max(1.0);
        self
    }
    /// 距离底部多少逻辑像素以内视为贴底（默认 `24.0`）
    pub fn bottom_threshold(mut self, px: impl Number) -> Self {
        self.bottom_threshold = px.to_f32().max(1.0);
        self
    }

    /// 离开底部时是否自动显示悬浮“回到底部 / N 条新消息”按钮（默认 `true`）
    pub fn show_jump_button(mut self, show: bool) -> Self {
        self.show_jump_button = show;
        self
    }

    /// 消息为空时显示的占位内容
    pub fn empty<V: View>(mut self, view: impl Fn() -> V + 'static) -> Self {
        self.empty = Some(Rc::new(move || view().into_element()));
        self
    }

    /// 覆写外层容器样式
    pub fn style(mut self, style: &Style) -> Self {
        self.root_style = self.root_style.extend(style);
        self
    }

    /// 覆写虚拟列表视口样式
    pub fn list_style(mut self, style: &Style) -> Self {
        self.list_style = self.list_style.extend(style);
        self
    }

    /// 覆写“回到底部”悬浮按钮样式
    pub fn jump_style(mut self, style: &Style) -> Self {
        self.jump_style = self.jump_style.extend(style);
        self
    }

    /// 自定义“回到底部”悬浮按钮视图
    pub fn jump_view<V: View>(mut self, render: impl Fn(MessageFeedState) -> V + 'static) -> Self {
        self.jump_view = Some(Rc::new(move |state| render(state).into_element()));
        self
    }

    /// 完全替换默认外壳界面：传入无头状态 [`MessageFeedState`] 与已接入贴底逻辑的虚拟列表元素
    pub fn view<V: View>(mut self, view: impl FnOnce(MessageFeedState, Element) -> V + 'static) -> Self {
        self.view = Some(Box::new(move |state, list| view(state, list).into_element()));
        self
    }

    /// 建成元素。一般不用调用：直接放进 `.child(..)`
    pub fn build(self) -> Element {
        let MessageFeed { build_list, count, row_height, estimate_height, bottom_threshold, show_jump_button, empty, root_style, list_style, jump_style, jump_view, view, after } = self;
        let scroll = ScrollHandle::new();
        let pinned = signal(true);
        let unread = signal(0usize);
        let count_memo = memo(move || count());
        let at_bottom = memo(move || {
            let max_y = scroll.max_offset()[1];
            let y = scroll.offset_y();
            max_y <= 0.5 || (max_y - y) <= bottom_threshold
        });

        let prev_max = Cell::new(0.0f32);
        let prev_y = Cell::new(0.0f32);
        let prev_count = Cell::new(count_memo.get_untracked());

        // 监听内容最大滚动高度与当前滚动偏移：
        // - 内容增长且正处于贴底态时，自动跟到最新底部（适配流式文字增高与新消息追加）；
        // - 用户向上滚离底部超过阈值时，解除贴底锁定；滑回阈值内时恢复贴底并清零未读（平滑滚回过程向下移动不误触发解绑）。
        Effect::new(move || {
            let max_y = scroll.max_offset()[1];
            let y = scroll.offset_y();
            let old_max = prev_max.get();
            let old_y = prev_y.get();
            prev_max.set(max_y);
            prev_y.set(y);
            if max_y > old_max + 0.5 && pinned.get_untracked() {
                prev_y.set(max_y);
                untracked(|| scroll.jump_to(0.0, max_y));
                return;
            }
            let near_bottom = max_y <= 0.5 || (max_y - y) <= bottom_threshold;
            if near_bottom {
                if !pinned.get_untracked() {
                    pinned.set(true);
                }
                if unread.get_untracked() != 0 {
                    unread.set(0);
                }
            } else if y < old_y - 0.5 && pinned.get_untracked() {
                pinned.set(false);
            }
        });

        // 监听消息条数变化：贴底时滚到新末尾，离底时累计未读数
        Effect::new(move || {
            let now = count_memo.get();
            let old = prev_count.get();
            prev_count.set(now);
            if now > old {
                if pinned.get_untracked() {
                    untracked(|| {
                        let max_y = scroll.max_offset()[1];
                        if max_y > 0.0 {
                            scroll.jump_to(0.0, max_y);
                        } else {
                            scroll.jump_to_index(now - 1);
                        }
                    });
                } else {
                    unread.update(|n| *n += now - old);
                }
            } else if now == 0 {
                unread.set(0);
                pinned.set(true);
            }
        });

        let state = MessageFeedState {
            shared: crate::Stored::new(MessageFeedShared { scroll, pinned, at_bottom, unread, count: count_memo, threshold: bottom_threshold }),
        };

        let list_el = build_list(row_height, estimate_height, scroll, &list_style);
        if let Some(custom) = view {
            return crate::apply_after(custom(state, list_el), after);
        }

        let root_bounds = signal(Rect::default());
        let mut root = column()
            .style(&part::ROOT.style())
            .style(&root_style)
            .name("message_feed")
            .report_bounds(root_bounds)
            .child(list_el);

        if let Some(empty_fn) = empty {
            root = root.child_when(move || state.item_count() == 0, move || {
                column()
                    .position(0, 0)
                    .size(pct(100), pct(100))
                    .align(Align::Center)
                    .justify(Justify::Center)
                    .child(empty_fn())
            });
        }

        if show_jump_button {
            root = root.child_when(move || !state.is_at_bottom() && state.item_count() > 0, move || {
                let btn_bounds = signal(Rect::default());
                let btn = match &jump_view {
                    Some(render) => render(state),
                    None => row()
                        .style(&part::JUMP.style())
                        .style(&jump_style)
                        .name("message_feed:jump")
                        .focusable(true)
                        .accessibility_role(Role::Button)
                        .accessibility_name(move || {
                            let n = state.unread_count();
                            crate::texts::with_kit_texts(|t| if n > 0 { t.format_new_messages(n) } else { t.jump_to_latest.clone() })
                        })
                        .on_click(move || state.scroll_to_bottom())
                        .child(crate::glyphs::chevron_right(11.0).rotation(deg(90.0)))
                        .child(text(move || {
                            let n = state.unread_count();
                            crate::texts::with_kit_texts(|t| if n > 0 { t.format_new_messages(n) } else { t.jump_to_latest.clone() })
                        })),
                };
                btn.report_bounds(btn_bounds).position(
                    move || px(((root_bounds.get().width - btn_bounds.get().width) * 0.5).max(0.0)),
                    move || px((root_bounds.get().height - btn_bounds.get().height - 12.0).max(0.0)),
                )
            });
        }

        crate::apply_after(root, after)
    }
}

impl View for MessageFeed {
    fn into_element(self) -> Element {
        self.build()
    }
}

element_methods!([] MessageFeed);
