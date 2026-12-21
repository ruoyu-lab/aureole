//! 可拖动分栏：两栏并排（左右）或上下排列，按住中间分界线拖动改变大小，双击恢复初始大小，键盘方向键也能微调。
//! 嵌套就能搭出三栏或上中下复杂工作区。
//! 在窄屏或触摸设备上支持自动收成单栏：一次只显示一个面板，切到第二栏时从右侧滑入，支持左边缘右滑跟手返回与 [`split_back_button`] 返回按钮。

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use aureole::prelude::*;
use aureole::{Cursor, Direction, DragEvent, GesturePhase, HitTest, KeyEvent, Number, RangeValue, State, window_size, without_animation};

use crate::parts::split as part;

/// 分界线两侧各扩出多少好抓的像素（负外边距，不占额外布局空间）
const GRAB: f32 = 4.0;
/// 键盘每次调整的步长
const KEY_STEP: f32 = 16.0;
/// 按住 Shift 时键盘每次调整的步长
const KEY_STEP_LARGE: f32 = 48.0;
/// 收起态左边缘右滑返回的触发区宽度（逻辑像素）
const EDGE_SWIPE_WIDTH: f32 = 28.0;
/// 左边缘右滑松手触发返回的速度阈值（逻辑像素/秒）
const SWIPE_BACK_VELOCITY: f32 = 420.0;

/// 拖动时改哪一栏的大小
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum SplitPrimary {
    /// 改第一栏（左栏或上栏，默认），另一栏自动占满剩下的空间
    #[default]
    First,
    /// 改第二栏（右栏或下栏，比如底部的输出区、右边的检查器），第一栏自动占满剩下的空间
    Second,
}

/// 分栏在窄屏收起为单栏时当前显示的面板
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum SplitPane {
    /// 第一栏（左栏或上栏，默认；常用于列表）
    #[default]
    First,
    /// 第二栏（右栏或下栏；常用于详情或编辑区）
    Second,
}

struct CollapseEntry {
    id: u64,
    showing: Signal<SplitPane>,
    collapsed: Rc<dyn Fn() -> bool>,
}

thread_local! {
    static COLLAPSE_ENTRIES: RefCell<Vec<CollapseEntry>> = const { RefCell::new(Vec::new()) };
    static NEXT_ENTRY_ID: Cell<u64> = const { Cell::new(1) };
    static COLLAPSE_VERSION: Cell<Option<Signal<u64>>> = const { Cell::new(None) };
}

fn collapse_version() -> Signal<u64> {
    COLLAPSE_VERSION.with(|cell| {
        cell.get().unwrap_or_else(|| {
            let s = aureole::detached(|| signal(0u64));
            cell.set(Some(s));
            s
        })
    })
}

fn register_split(showing: Signal<SplitPane>, collapsed: Rc<dyn Fn() -> bool>) -> u64 {
    let id = NEXT_ENTRY_ID.with(|next| {
        let cur = next.get();
        next.set(cur.wrapping_add(1).max(1));
        cur
    });
    COLLAPSE_ENTRIES.with(|list| list.borrow_mut().push(CollapseEntry { id, showing, collapsed }));
    collapse_version().update(|v| *v = v.wrapping_add(1));
    id
}

fn unregister_split(id: u64) {
    let removed = COLLAPSE_ENTRIES.with(|list| {
        let mut list = list.borrow_mut();
        let before = list.len();
        list.retain(|e| e.id != id);
        list.len() != before
    });
    if removed {
        let _ = COLLAPSE_VERSION.try_with(|cell| {
            if let Some(s) = cell.get() {
                s.update(|v| *v = v.wrapping_add(1));
            }
        });
    }
}

/// 查询绑定到 `showing` 的分栏当前是否处于收起态（响应式；对应分栏卸载后自动返回 `false`）
fn is_split_collapsed(showing: Signal<SplitPane>) -> bool {
    let _ = collapse_version().get();
    let reader = COLLAPSE_ENTRIES.with(|list| {
        list.borrow().iter().rev().find(|e| e.showing == showing).map(|e| e.collapsed.clone())
    });
    reader.is_some_and(|f| f())
}

/// 判断左边缘右滑返回手势在松手时是否应返回第一栏（纯函数，供单元测试覆盖）
pub(crate) fn should_swipe_back(translation_x: f32, velocity_x: f32, width: f32) -> bool {
    let threshold = (width * 0.35).clamp(72.0, 140.0);
    velocity_x > SWIPE_BACK_VELOCITY || (translation_x > threshold && velocity_x >= -80.0)
}

struct SplitShared {
    direction: Direction,
    primary: SplitPrimary,
    initial: f32,
    min: f32,
    max: f32,
    min_second: f32,
    /// `None` 表示未显式配置（走默认：触摸设备横向 640，桌面与纵向不收）；`Some(v)` 表示显式配置
    collapse_below: Option<Option<f32>>,
    on_resize: Option<Rc<dyn Fn(f32)>>,
    first: RefCell<Option<Element>>,
    second: RefCell<Option<Element>>,
}

/// 可拖动分栏的无头状态（`Copy`）：管理主栏尺寸、容器边界约束、窄屏收起态与当前面板、拖拽/双击还原/方向键逻辑；
/// 默认分栏界面也只调用这里的公开方法。通过 [`Split::view`] 完全替换默认界面时可直接用 [`SplitState::attach_container`] 与 [`SplitState::attach_handle`] 接入交互
#[derive(Clone, Copy)]
pub struct SplitState {
    size: Signal<f32>,
    showing: Signal<SplitPane>,
    bounds: Signal<Rect>,
    hovered: Signal<bool>,
    dragging: Signal<bool>,
    drag_start: StoredValue<f32>,
    shared: crate::Stored<SplitShared>,
}

impl SplitState {
    /// 当前主栏尺寸（已按容器与最小/最大边界钳制），响应式
    pub fn size(self) -> f32 {
        let (lo, hi) = self.bounds();
        self.size.get().clamp(lo, hi)
    }

    /// 绑定信号里未经钳制的原始主栏尺寸，响应式
    pub fn raw_size(self) -> f32 {
        self.size.get()
    }

    /// 分栏方向
    pub fn direction(self) -> Direction {
        self.shared.get().direction
    }

    /// 哪一栏作为主栏
    pub fn primary(self) -> SplitPrimary {
        self.shared.get().primary
    }

    /// 配置的主栏最小尺寸
    pub fn min(self) -> f32 {
        self.shared.get().min
    }

    /// 配置的主栏最大尺寸
    pub fn max(self) -> f32 {
        self.shared.get().max
    }

    /// 配置的另一栏最小保留尺寸
    pub fn min_second(self) -> f32 {
        self.shared.get().min_second
    }

    /// 初始大小（双击分界线时还原至此值）
    pub fn initial(self) -> f32 {
        self.shared.get().initial
    }

    /// 当前容器尺寸下的有效 `[min, max]` 范围，响应式
    pub fn bounds(self) -> (f32, f32) {
        let shared = self.shared.get();
        let rect = self.bounds.get();
        let total = match shared.direction {
            Direction::Row => rect.width,
            Direction::Column => rect.height,
        };
        let hi = if total > 0.0 { (total - shared.min_second - 1.0).max(shared.min).min(shared.max) } else { shared.max.max(shared.min) };
        (shared.min, hi.max(shared.min))
    }

    /// 指针是否悬停在分界把手上，响应式
    pub fn is_handle_hovered(self) -> bool {
        self.hovered.get()
    }

    /// 是否正在拖动分界把手，响应式
    pub fn is_dragging(self) -> bool {
        self.dragging.get()
    }

    /// 当前是否处于窄屏单栏收起态（横向按宽度、纵向按高度与阈值比较），响应式
    pub fn is_collapsed(self) -> bool {
        let shared = self.shared.get();
        let threshold = match shared.collapse_below {
            Some(v) => v,
            None if shared.direction == Direction::Row && crate::mobile::is_touch() => Some(crate::mobile::NARROW_WIDTH),
            None => None,
        };
        let Some(limit) = threshold else {
            return false;
        };
        let rect = self.bounds.get();
        let measured = match shared.direction {
            Direction::Row => rect.width,
            Direction::Column => rect.height,
        };
        // 首帧尚未回传容器尺寸时回退窗口尺寸估算，避免宽屏/窄屏首帧闪跳
        let total = if measured > 0.0 {
            measured
        } else {
            let win = window_size();
            match shared.direction {
                Direction::Row => win[0],
                Direction::Column => win[1],
            }
        };
        total > 0.0 && total < limit
    }

    /// 收起态下当前显示的面板（[`SplitPane::First`] 或 [`SplitPane::Second`]），响应式
    pub fn showing(self) -> SplitPane {
        self.showing.get()
    }

    /// 切换收起态下显示的面板
    pub fn set_showing(self, pane: SplitPane) {
        self.showing.set(pane);
    }

    /// 返回绑定当前显示面板的信号（便于传给 [`split_back_button`]）
    pub fn showing_signal(self) -> Signal<SplitPane> {
        self.showing
    }

    /// 把主栏设为 `value`（自动钳制并跳过过渡动画）；实际变化时触发 `on_resize`
    pub fn set_size(self, value: f32) {
        let (lo, hi) = aureole::untracked(|| self.bounds());
        let next = value.clamp(lo, hi);
        if (next - self.size.get_untracked()).abs() > 0.01 {
            without_animation(|| self.size.set(next));
            if let Some(cb) = &self.shared.get().on_resize {
                cb(next);
            }
        }
    }

    /// 还原主栏到初始大小并触发 `on_resize`
    pub fn reset(self) {
        let (lo, hi) = aureole::untracked(|| self.bounds());
        let next = self.initial().clamp(lo, hi);
        self.size.set(next);
        if let Some(cb) = &self.shared.get().on_resize {
            cb(next);
        }
    }

    /// 按增量调整主栏大小（正数增宽/增高，负数缩窄/缩矮）
    pub fn step(self, delta: f32) {
        let (lo, hi) = aureole::untracked(|| self.bounds());
        let current = self.size.get_untracked().clamp(lo, hi);
        let next = (current + delta).clamp(lo, hi);
        without_animation(|| self.size.set(next));
        if let Some(cb) = &self.shared.get().on_resize {
            cb(next);
        }
    }

    /// 处理方向键与 `Home` / `End` 调整；消费按键时返回 `true`
    pub fn handle_key(self, e: &KeyEvent) -> bool {
        let horizontal = self.direction() == Direction::Row;
        let invert = self.primary() == SplitPrimary::Second;
        let step = if e.modifiers.has_shift() { KEY_STEP_LARGE } else { KEY_STEP };
        let (lo, hi) = aureole::untracked(|| self.bounds());
        let current = self.size.get_untracked().clamp(lo, hi);
        let next = if horizontal && e.is("ArrowRight") || !horizontal && e.is("ArrowDown") {
            if invert { current - step } else { current + step }
        } else if horizontal && e.is("ArrowLeft") || !horizontal && e.is("ArrowUp") {
            if invert { current + step } else { current - step }
        } else if e.is("Home") {
            lo
        } else if e.is("End") {
            hi
        } else {
            return false;
        };
        let next = next.clamp(lo, hi);
        without_animation(|| self.size.set(next));
        if let Some(cb) = &self.shared.get().on_resize {
            cb(next);
        }
        true
    }

    /// 取出传入的第一栏内容元素（只能取出一次；再次调用返回空 `column()`）
    pub fn first(self) -> Element {
        self.shared.get().first.borrow_mut().take().unwrap_or_else(column)
    }

    /// 取出传入的第二栏内容元素（只能取出一次；再次调用返回空 `column()`）
    pub fn second(self) -> Element {
        self.shared.get().second.borrow_mut().take().unwrap_or_else(column)
    }

    /// 把外层容器接入尺寸上报，使 [`SplitState::bounds`] 随容器缩放自动更新
    pub fn attach_container(self, el: Element) -> Element {
        el.report_bounds(self.bounds)
    }

    /// 把任意元素绑定成可拖动分界把手（自动接入指针拖拽、双击还原、键盘微调、光标样式与无障碍角色）
    pub fn attach_handle(self, el: Element) -> Element {
        let horizontal = self.direction() == Direction::Row;
        let invert = self.primary() == SplitPrimary::Second;
        el.cursor(if horizontal { Cursor::ColumnResize } else { Cursor::RowResize })
            .focusable(true)
            .accessibility_role(Role::Splitter)
            .accessibility_name(move || crate::texts::with_kit_texts(|t| if horizontal { t.resize_horizontal.clone() } else { t.resize_vertical.clone() }))
            .accessibility_value(move || {
                let (lo, hi) = self.bounds();
                RangeValue::new(self.size() as f64, lo as f64, hi as f64).step(KEY_STEP as f64)
            })
            .on_value_request(move |v| self.set_size(v as f32))
            .on_hover(move |inside| self.hovered.set(inside))
            .on_drag(move |e: &DragEvent| match e.phase {
                GesturePhase::Start => {
                    let (lo, hi) = aureole::untracked(|| self.bounds());
                    self.drag_start.set(self.size.get_untracked().clamp(lo, hi));
                    self.dragging.set(true);
                }
                GesturePhase::Move => {
                    let delta = if horizontal { e.translation[0] } else { e.translation[1] };
                    let signed = if invert { -delta } else { delta };
                    self.set_size(self.drag_start.get() + signed);
                }
                _ => self.dragging.set(false),
            })
            .on_double_click(move || self.reset())
            .on_key_down(move |e: &KeyEvent| {
                if self.handle_key(e) {
                    e.stop_propagation();
                }
            })
    }
}

type SplitCustomView = Box<dyn FnOnce(SplitState) -> Element>;

/// 可拖动分栏，[`split`] 建
pub struct Split {
    first: Element,
    second: Element,
    direction: Direction,
    primary: SplitPrimary,
    size: Option<Signal<f32>>,
    initial: Option<f32>,
    min: f32,
    max: f32,
    min_second: f32,
    collapse_below: Option<Option<f32>>,
    showing: Option<Signal<SplitPane>>,
    on_resize: Option<Rc<dyn Fn(f32)>>,
    pane_style: Style,
    handle_style: Style,
    line_style: Style,
    view: Option<SplitCustomView>,
    after: crate::ElementCalls,
}

/// 左右两栏可拖动改变大小；设 `.direction(Direction::Column)`改成上下两栏。
/// 嵌套使用即可搭出三栏或更复杂的工作区布局。
///
/// ```no_run
/// # use aureole::prelude::*;
/// # use aureole_kit::prelude::*;
/// split(page("列表"), page("详情")).initial(280.0).min(180.0).max(480.0);
/// ```
pub fn split(first: impl View, second: impl View) -> Split {
    Split {
        first: first.into_element(),
        second: second.into_element(),
        direction: Direction::Row,
        primary: SplitPrimary::First,
        size: None,
        initial: None,
        min: 120.0,
        max: f32::INFINITY,
        min_second: 120.0,
        collapse_below: None,
        showing: None,
        on_resize: None,
        pane_style: Style::new(),
        handle_style: Style::new(),
        line_style: Style::new(),
        view: None,
        after: Vec::new(),
    }
}

impl Split {
    /// 分栏方向：`Direction::Row` 左右分（默认），`Direction::Column` 上下分
    pub fn direction(mut self, direction: Direction) -> Self {
        self.direction = direction;
        self
    }

    /// 指定哪一栏按固定像素调整，另一栏占满剩余空间（默认 [`SplitPrimary::First`]）
    pub fn primary(mut self, primary: SplitPrimary) -> Self {
        self.primary = primary;
        self
    }

    /// 把主栏大小绑定到外部信号（逻辑像素），拖动或键盘调整会直接写回它（不遮蔽 [`ElementMethods::size`]）
    pub fn primary_size(mut self, size: Signal<f32>) -> Self {
        self.size = Some(size);
        self
    }

    /// 初始大小（逻辑像素，默认 `240.0`），双击分界线时恢复到它
    pub fn initial(mut self, px: impl Number) -> Self {
        self.initial = Some(px.to_f32());
        self
    }

    /// 主栏最小尺寸（逻辑像素，默认 `120.0`）
    pub fn min(mut self, px: impl Number) -> Self {
        self.min = px.to_f32().max(0.0);
        self
    }

    /// 主栏最大尺寸（逻辑像素，默认不额外限制，只受容器减去另一栏最小尺寸约束）
    pub fn max(mut self, px: impl Number) -> Self {
        self.max = px.to_f32().max(0.0);
        self
    }

    /// 另一栏至少保留的尺寸（逻辑像素，默认 `120.0`），防止拖过头把另一栏压没
    pub fn min_second(mut self, px: impl Number) -> Self {
        self.min_second = px.to_f32().max(0.0);
        self
    }

    /// 容器尺寸小于 `px`（横向分栏按宽度、纵向分栏按高度）时收成单栏，一次只显示一个面板；
    /// 传 `0` 关闭自动收起。未显式调用时：触摸设备的横向分栏默认 `640`，桌面端与纵向分栏默认不收起
    pub fn collapse_below(mut self, px: impl Number) -> Self {
        let v = px.to_f32();
        self.collapse_below = Some((v > 0.0).then_some(v));
        self
    }

    /// 绑定收起成单栏时显示哪一个面板（[`SplitPane::First`] 或 [`SplitPane::Second`]）；
    /// 应用点列表项时可设为 `SplitPane::Second`，左边缘右滑或点击 [`split_back_button`] 时自动设回 `SplitPane::First`。
    /// 不传时收起状态默认显示第一栏
    pub fn showing(mut self, showing: Signal<SplitPane>) -> Self {
        self.showing = Some(showing);
        self
    }

    /// 大小变了（拖动、键盘微调或双击还原）时回调，参数是新的逻辑像素值
    pub fn on_resize(mut self, handler: impl Fn(f32) + 'static) -> Self {
        self.on_resize = Some(Rc::new(handler));
        self
    }

    /// 覆写两侧面板容器样式
    pub fn pane_style(mut self, style: &Style) -> Self {
        self.pane_style = self.pane_style.extend(style);
        self
    }

    /// 覆写分界把手热区样式
    pub fn handle_style(mut self, style: &Style) -> Self {
        self.handle_style = self.handle_style.extend(style);
        self
    }

    /// 覆写分界线指示条样式（支持 `hovered` / `selected` 拖动高亮态）
    pub fn line_style(mut self, style: &Style) -> Self {
        self.line_style = self.line_style.extend(style);
        self
    }

    /// 完全替换默认界面：主栏尺寸、边界约束、拖拽/双击还原与键盘微调保留在 [`SplitState`] 中
    pub fn view<V: View>(mut self, view: impl FnOnce(SplitState) -> V + 'static) -> Self {
        self.view = Some(Box::new(move |state| view(state).into_element()));
        self
    }

    /// 建成元素。一般不用调用：直接放进 `.child(..)`
    pub fn build(self) -> Element {
        let Split { first, second, direction, primary, size, initial, min, max, min_second, collapse_below, showing, on_resize, pane_style, handle_style, line_style, view, after } = self;
        let reset_to = initial.unwrap_or_else(|| size.map_or(240.0, |s| s.get_untracked()));
        let size = size.unwrap_or_else(|| signal(reset_to));
        let showing = showing.unwrap_or_else(|| signal(SplitPane::First));
        let state = SplitState {
            size,
            showing,
            bounds: signal(Rect::default()),
            hovered: signal(false),
            dragging: signal(false),
            drag_start: stored_value(0.0f32),
            shared: crate::Stored::new(SplitShared {
                direction,
                primary,
                initial: reset_to,
                min,
                max,
                min_second,
                collapse_below,
                on_resize,
                first: RefCell::new(Some(first)),
                second: RefCell::new(Some(second)),
            }),
        };
        let reg_id = register_split(showing, Rc::new(move || state.is_collapsed()));
        aureole::on_cleanup(move || unregister_split(reg_id));

        if let Some(custom) = view {
            return crate::apply_after(custom(state), after);
        }

        let horizontal = state.direction() == Direction::Row;
        let is_collapsed = move || state.is_collapsed();
        let first_pane = build_first_pane(state, horizontal, &pane_style);
        let second_pane = build_second_pane(state, horizontal, &pane_style);
        let build_handle = move || build_split_handle(state, horizontal, &handle_style, &line_style);

        let mut root = state
            .attach_container(if horizontal { row() } else { column() })
            .style(&part::ROOT.style())
            .clip(is_collapsed)
            .child(first_pane)
            .child_when(move || !is_collapsed(), build_handle);
        // 第二栏为主栏时，流里为它留出占位，确保第一栏与把手位置精确对齐
        if state.primary() == SplitPrimary::Second {
            let space = if horizontal {
                rect().width(move || if is_collapsed() { px(0.0) } else { px(state.size()) }).shrink(0)
            } else {
                rect().height(move || if is_collapsed() { px(0.0) } else { px(state.size()) }).shrink(0)
            };
            root = root.child(space);
        }
        crate::apply_after(root.child(second_pane), after)
    }
}

fn build_first_pane(state: SplitState, horizontal: bool, pane_style: &Style) -> Element {
    let is_collapsed = move || state.is_collapsed();
    let showing_second = move || state.showing() == SplitPane::Second;
    let base = column().style(&part::PANE.style()).style(pane_style);
    let sized = match state.primary() {
        SplitPrimary::First => {
            let p = base.shrink(0);
            if horizontal {
                p.width(move || if is_collapsed() { pct(100) } else { px(state.size()) }).height(pct(100))
            } else {
                p.height(move || if is_collapsed() { pct(100) } else { px(state.size()) }).width(pct(100))
            }
        }
        SplitPrimary::Second => {
            let p = base.grow(1);
            if horizontal { p.height(pct(100)) } else { p.width(pct(100)) }
        }
    };
    sized
        .disabled(move || is_collapsed() && showing_second())
        .accessibility_hidden(move || is_collapsed() && showing_second())
        .hit_test(move || if is_collapsed() && showing_second() { HitTest::None } else { HitTest::Normal })
        .child(state.first().grow(1))
}

fn build_split_handle(state: SplitState, horizontal: bool, handle_style: &Style, line_style: &Style) -> Element {
    let line_states = States::new().when(State::Hovered, move || state.is_handle_hovered()).selected(move || state.is_dragging());
    let active = move || state.is_handle_hovered() || state.is_dragging();
    let line = rect().style_with(&part::LINE.style(), &line_states).style_with(line_style, &line_states);
    let thickness = move || px(if active() { 2.0 } else { 1.0 });
    let line = if horizontal { line.width(thickness).height(pct(100)) } else { line.height(thickness).width(pct(100)) };
    let handle_base = if horizontal {
        row().style(&part::HANDLE.style()).style(handle_style).width(1.0 + GRAB * 2.0).margin_x(-GRAB).height(pct(100))
    } else {
        column().style(&part::HANDLE.style()).style(handle_style).height(1.0 + GRAB * 2.0).margin_y(-GRAB).width(pct(100))
    };
    state.attach_handle(handle_base.name("split:handle").stack_order(2)).child(line)
}

fn build_second_pane(state: SplitState, horizontal: bool, pane_style: &Style) -> Element {
    let is_collapsed = move || state.is_collapsed();
    let showing_second = move || state.showing() == SplitPane::Second;
    let pane_width = move || {
        let w = state.bounds.get().width;
        if w > 0.0 { w } else { window_size()[0].max(320.0) }
    };
    let drag_x = signal(0.0f32);
    let collapse_bg = Style::new().background(move || if is_collapsed() { aureole::theme::palette().background } else { Color::TRANSPARENT });
    let base = column().style(&collapse_bg).style(&part::PANE.style()).style(pane_style);
    let positioned = match (horizontal, state.primary()) {
        (true, SplitPrimary::First) => base
            .inset_top(0)
            .inset_bottom(0)
            .inset_right(0)
            .inset_left(move || if is_collapsed() { px(0.0) } else { px(state.size() + 1.0) }),
        (true, SplitPrimary::Second) => base
            .inset_top(0)
            .inset_bottom(0)
            .inset_right(0)
            .width(move || if is_collapsed() { pct(100) } else { px(state.size()) }),
        (false, SplitPrimary::First) => base
            .inset_left(0)
            .inset_right(0)
            .inset_bottom(0)
            .inset_top(move || if is_collapsed() { px(0.0) } else { px(state.size() + 1.0) }),
        (false, SplitPrimary::Second) => base
            .inset_left(0)
            .inset_right(0)
            .inset_bottom(0)
            .height(move || if is_collapsed() { pct(100) } else { px(state.size()) }),
    };
    // 断点和容器尺寸由布局决定，不能把旧的滑出距离叠加到新布局上。
    // 只有单栏内切换面板才走过渡，跨断点时也要中止正在进行的滑动。
    let narrow_width = signal(None);
    Effect::new(move || {
        let width = is_collapsed().then(pane_width);
        if width != narrow_width.get_untracked() {
            without_animation(|| narrow_width.set(width));
        }
    });
    positioned
        .translation_x(move || match narrow_width.get() {
            None => 0.0,
            Some(_) if showing_second() => drag_x.get(),
            Some(width) => width,
        })
        .transition(Property::TranslationX, crate::motion::slide())
        .disabled(move || is_collapsed() && !showing_second())
        .accessibility_hidden(move || is_collapsed() && !showing_second())
        .hit_test(move || if is_collapsed() && !showing_second() { HitTest::None } else { HitTest::Normal })
        .on_drag_capture(move |e: &DragEvent| match e.phase {
            GesturePhase::Start => {
                let collapsed = aureole::untracked(|| state.is_collapsed());
                let on_second = aureole::untracked(|| state.showing() == SplitPane::Second);
                let container = state.bounds.get_untracked();
                let from_edge = e.start_position[0] <= container.x + EDGE_SWIPE_WIDTH;
                if collapsed && on_second && from_edge && e.delta[0] > 0.0 && e.delta[0].abs() >= e.delta[1].abs() {
                    e.claim_gesture();
                    let w = if container.width > 0.0 { container.width } else { window_size()[0].max(320.0) };
                    without_animation(|| drag_x.set(e.translation[0].clamp(0.0, w)));
                }
            }
            GesturePhase::Move => {
                let w = aureole::untracked(pane_width);
                without_animation(|| drag_x.set(e.translation[0].clamp(0.0, w)));
            }
            GesturePhase::End => {
                let w = aureole::untracked(pane_width);
                if should_swipe_back(e.translation[0], e.velocity[0], w) {
                    aureole::batch(|| {
                        drag_x.set(0.0);
                        state.set_showing(SplitPane::First);
                    });
                } else {
                    drag_x.set(0.0);
                }
            }
            GesturePhase::Cancel => {
                drag_x.set(0.0);
            }
        })
        .child(state.second().grow(1))
}

element_methods!([] Split);

impl View for Split {
    fn into_element(self) -> Element {
        self.build()
    }
}

/// 条件挂载槽位：`(是否显示, 构建元素)`
pub(crate) type ConditionalSlot = (Rc<dyn Fn() -> bool>, Rc<dyn Fn() -> Element>);

/// 分栏在窄屏收起态显示第二栏时的返回按钮，[`split_back_button`] 建。
/// 仅在与 `showing` 绑定的 [`Split`] 处于收起态且显示 [`SplitPane::Second`] 时出现，点击后切回 [`SplitPane::First`]；
/// 既可直接放进 [`crate::TopBar::leading`]（自动小一号且隐藏时不占任何间距），也可放入页面或工具栏。
pub struct SplitBackButton {
    showing: Signal<SplitPane>,
    label: Option<String>,
    compact: bool,
    after: crate::ElementCalls,
}

/// 分栏窄屏收起时的返回按钮：只在对应分栏收起且显示第二栏时出现，点击把 `showing` 设回 [`SplitPane::First`]
pub fn split_back_button(showing: Signal<SplitPane>) -> SplitBackButton {
    SplitBackButton { showing, label: None, compact: false, after: Vec::new() }
}

impl SplitBackButton {
    /// 覆写无障碍名称与悬停提示文字（默认读 [`crate::KitTexts::back`]）
    pub fn label(mut self, label: impl Into<String>) -> Self {
        self.label = Some(label.into());
        self
    }

    /// 是否使用小一号图标按钮（放入 [`crate::TopBar::leading`] 时自动开启）
    pub fn compact(mut self, compact: bool) -> Self {
        self.compact = compact;
        self
    }

    /// 供 [`crate::TopBar`] 条件挂载，隐藏时不产生额外子节点与间距
    pub(crate) fn into_conditional(self, force_compact: bool) -> ConditionalSlot {
        let SplitBackButton { showing, label, compact, after } = self;
        let compact = compact || force_compact;
        let after = RefCell::new(Some(after));
        let visible: Rc<dyn Fn() -> bool> = Rc::new(move || is_split_collapsed(showing) && showing.get() == SplitPane::Second);
        let build: Rc<dyn Fn() -> Element> = Rc::new(move || {
            let initial_label = label.clone().unwrap_or_else(|| aureole::untracked(|| crate::texts::with_kit_texts(|t| t.back.clone())));
            let mut btn = crate::icon_button(crate::glyphs::chevron_left(16.0), initial_label)
                .compact(compact)
                .name("split:back")
                .on_click(move || showing.set(SplitPane::First))
                .build();
            if label.is_none() {
                btn = btn
                    .accessibility_name(|| crate::texts::with_kit_texts(|t| t.back.clone()))
                    .tooltip(|| crate::texts::with_kit_texts(|t| t.back.clone()));
            }
            if let Some(calls) = after.borrow_mut().take() {
                crate::apply_after(btn, calls)
            } else {
                btn
            }
        });
        (visible, build)
    }

    /// 建成元素。一般不用调用：直接放进 `.child(..)` 或 `top_bar(..).leading(..)`
    pub fn build(self) -> Element {
        let SplitBackButton { showing, label, compact, after } = self;
        let (visible, build) = SplitBackButton { showing, label, compact, after: Vec::new() }.into_conditional(false);
        crate::apply_after(row().shrink(0).child_when(move || visible(), move || build()), after)
    }
}

element_methods!([] SplitBackButton);

impl View for SplitBackButton {
    fn into_element(self) -> Element {
        self.build()
    }
}

/// 拖动改变大小的分界把手配置（[`Split`] 与 [`crate::Shell`] 共用）
pub(crate) struct ResizeHandle {
    pub(crate) direction: Direction,
    pub(crate) size: Signal<f32>,
    pub(crate) reset_to: f32,
    pub(crate) invert: bool,
    pub(crate) range: Rc<dyn Fn() -> (f32, f32)>,
    pub(crate) on_resize: Option<Rc<dyn Fn(f32)>>,
    pub(crate) line_part: &'static aureole::theme::Part,
    pub(crate) handle_style: Style,
    pub(crate) line_style: Style,
    /// `true`：自身不占布局空间（宽/高 0），平时完全透明，悬停或拖动时才浮出 2px 指示条（用于外壳侧栏边界）
    pub(crate) overlay_only: bool,
    pub(crate) name: Option<&'static str>,
}

/// 建成一根可拖动的分界把手：支持指针拖动（`without_animation` 零延迟）、双击还原、键盘方向键与 Home/End
pub(crate) fn resize_handle(cfg: ResizeHandle) -> Element {
    let ResizeHandle { direction, size, reset_to, invert, range, on_resize, line_part, handle_style, line_style, overlay_only, name } = cfg;
    let start = stored_value(0.0f32);
    let hovered = signal(false);
    let dragging = signal(false);
    let active = move || hovered.get() || dragging.get();
    let horizontal = direction == Direction::Row;

    let drag_range = range.clone();
    let drag_cb = on_resize.clone();
    let dbl_range = range.clone();
    let dbl_cb = on_resize.clone();
    let val_range = range.clone();
    let req_range = range.clone();
    let req_cb = on_resize.clone();
    let key_range = range;
    let key_cb = on_resize;

    let states = States::new().when(State::Hovered, hovered).selected(dragging);
    let line = rect().style_with(&line_part.style(), &states).style_with(&line_style, &states);
    let line = if overlay_only {
        let thickness = move || px(if active() { 2.0 } else { 0.0 });
        if horizontal {
            line.width(thickness).height(pct(100)).radius(1)
        } else {
            line.height(thickness).width(pct(100)).radius(1)
        }
    } else {
        let thickness = move || px(if active() { 2.0 } else { 1.0 });
        if horizontal {
            line.width(thickness).height(pct(100))
        } else {
            line.height(thickness).width(pct(100))
        }
    };

    let base = if overlay_only { 0.0 } else { 1.0 };
    let mut handle = if horizontal {
        row()
            .style(&part::HANDLE.style())
            .style(&handle_style)
            .width(base + GRAB * 2.0)
            .margin_x(-GRAB)
            .height(pct(100))
            .cursor(Cursor::ColumnResize)
    } else {
        column()
            .style(&part::HANDLE.style())
            .style(&handle_style)
            .height(base + GRAB * 2.0)
            .margin_y(-GRAB)
            .width(pct(100))
            .cursor(Cursor::RowResize)
    };
    if let Some(name) = name {
        handle = handle.name(name);
    }
    handle
        .stack_order(2)
        .focusable(true)
        .accessibility_role(Role::Splitter)
        .accessibility_name(move || crate::texts::with_kit_texts(|t| if horizontal { t.resize_horizontal.clone() } else { t.resize_vertical.clone() }))
        .accessibility_value(move || {
            let (lo, hi) = val_range();
            let hi = hi.max(lo);
            RangeValue::new(size.get().clamp(lo, hi) as f64, lo as f64, hi as f64).step(KEY_STEP as f64)
        })
        .on_value_request(move |v| {
            let (lo, hi) = req_range();
            let next = (v as f32).clamp(lo, hi.max(lo));
            if (next - size.get_untracked()).abs() > 0.01 {
                without_animation(|| size.set(next));
                if let Some(cb) = &req_cb {
                    cb(next);
                }
            }
        })
        .on_hover(move |inside| hovered.set(inside))
        .on_drag(move |e: &DragEvent| match e.phase {
            GesturePhase::Start => {
                let (lo, hi) = drag_range();
                start.set(size.get_untracked().clamp(lo, hi.max(lo)));
                dragging.set(true);
            }
            GesturePhase::Move => {
                let delta = if horizontal { e.translation[0] } else { e.translation[1] };
                let signed = if invert { -delta } else { delta };
                let (lo, hi) = drag_range();
                let next = (start.get() + signed).clamp(lo, hi.max(lo));
                if (next - size.get_untracked()).abs() > 0.01 {
                    without_animation(|| size.set(next));
                    if let Some(cb) = &drag_cb {
                        cb(next);
                    }
                }
            }
            _ => dragging.set(false),
        })
        .on_double_click(move || {
            let (lo, hi) = dbl_range();
            let next = reset_to.clamp(lo, hi.max(lo));
            size.set(next);
            if let Some(cb) = &dbl_cb {
                cb(next);
            }
        })
        .on_key_down(move |e: &KeyEvent| {
            let step = if e.modifiers.has_shift() { KEY_STEP_LARGE } else { KEY_STEP };
            let (lo, hi) = key_range();
            let current = size.get_untracked().clamp(lo, hi.max(lo));
            let next = if horizontal && e.is("ArrowRight") || !horizontal && e.is("ArrowDown") {
                if invert { current - step } else { current + step }
            } else if horizontal && e.is("ArrowLeft") || !horizontal && e.is("ArrowUp") {
                if invert { current + step } else { current - step }
            } else if e.is("Home") {
                lo
            } else if e.is("End") {
                hi
            } else {
                return;
            };
            let next = next.clamp(lo, hi.max(lo));
            without_animation(|| size.set(next));
            if let Some(cb) = &key_cb {
                cb(next);
            }
            e.stop_propagation();
        })
        .child(line)
}
