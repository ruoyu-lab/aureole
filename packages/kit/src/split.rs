//! 可拖动分栏：两栏并排（左右）或上下排列，按住中间分界线拖动改变大小，双击恢复初始大小，键盘方向键也能微调。
//! 嵌套就能搭出三栏或上中下复杂工作区。

use std::cell::RefCell;
use std::rc::Rc;

use aureole::prelude::*;
use aureole::{Cursor, Direction, DragEvent, GesturePhase, KeyEvent, Number, RangeValue, State, without_animation};

use crate::parts::split as part;

/// 分界线两侧各扩出多少好抓的像素（负外边距，不占额外布局空间）
const GRAB: f32 = 4.0;
/// 键盘每次调整的步长
const KEY_STEP: f32 = 16.0;
/// 按住 Shift 时键盘每次调整的步长
const KEY_STEP_LARGE: f32 = 48.0;

/// 拖动时改哪一栏的大小
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum SplitPrimary {
    /// 改第一栏（左栏或上栏，默认），另一栏自动占满剩下的空间
    #[default]
    First,
    /// 改第二栏（右栏或下栏，比如底部的输出区、右边的检查器），第一栏自动占满剩下的空间
    Second,
}

struct SplitShared {
    direction: Direction,
    primary: SplitPrimary,
    initial: f32,
    min: f32,
    max: f32,
    min_second: f32,
    on_resize: Option<Rc<dyn Fn(f32)>>,
    first: RefCell<Option<Element>>,
    second: RefCell<Option<Element>>,
}

/// 可拖动分栏的无头状态（`Copy`）：管理主栏尺寸、容器边界约束、拖拽/双击还原/方向键逻辑；
/// 默认分栏界面也只调用这里的公开方法。通过 [`Split::view`] 完全替换默认界面时可直接用 [`SplitState::attach_container`] 与 [`SplitState::attach_handle`] 接入交互
#[derive(Clone, Copy)]
pub struct SplitState {
    size: Signal<f32>,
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
    on_resize: Option<Rc<dyn Fn(f32)>>,
    pane_style: Style,
    handle_style: Style,
    line_style: Style,
    view: Option<SplitCustomView>,
    after: crate::ElementCalls,
}

/// 左右两栏可拖动改变大小；设 `.vertical()`（或 `.direction(Direction::Column)`）改成上下两栏。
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

    /// 改成上下分栏（等价于 `.direction(Direction::Column)`）
    pub fn vertical(mut self) -> Self {
        self.direction = Direction::Column;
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
        let Split { first, second, direction, primary, size, initial, min, max, min_second, on_resize, pane_style, handle_style, line_style, view, after } = self;
        let reset_to = initial.unwrap_or_else(|| size.map_or(240.0, |s| s.get_untracked()));
        let size = size.unwrap_or_else(|| signal(reset_to));
        let state = SplitState {
            size,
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
                on_resize,
                first: RefCell::new(Some(first)),
                second: RefCell::new(Some(second)),
            }),
        };
        if let Some(custom) = view {
            return crate::apply_after(custom(state), after);
        }
        let horizontal = state.direction() == Direction::Row;
        let sized = |el: Element| {
            let pane = column().style(&part::PANE.style()).style(&pane_style).shrink(0).child(el.grow(1));
            if horizontal { pane.width(move || px(state.size())) } else { pane.height(move || px(state.size())) }
        };
        let flex = |el: Element| column().style(&part::PANE.style()).style(&pane_style).grow(1).child(el.grow(1));
        let line_states = States::new().when(State::Hovered, move || state.is_handle_hovered()).selected(move || state.is_dragging());
        let active = move || state.is_handle_hovered() || state.is_dragging();
        let line = rect().style_with(&part::LINE.style(), &line_states).style_with(&line_style, &line_states);
        let thickness = move || px(if active() { 2.0 } else { 1.0 });
        let line = if horizontal { line.width(thickness).height(pct(100)) } else { line.height(thickness).width(pct(100)) };
        let handle_base = if horizontal {
            row().style(&part::HANDLE.style()).style(&handle_style).width(1.0 + GRAB * 2.0).margin_x(-GRAB).height(pct(100))
        } else {
            column().style(&part::HANDLE.style()).style(&handle_style).height(1.0 + GRAB * 2.0).margin_y(-GRAB).width(pct(100))
        };
        let handle = state.attach_handle(handle_base.name("split:handle").stack_order(2)).child(line);
        let (left, right) = match state.primary() {
            SplitPrimary::First => (sized(state.first()), flex(state.second())),
            SplitPrimary::Second => (flex(state.first()), sized(state.second())),
        };
        let root = state.attach_container(if horizontal { row() } else { column() }).style(&part::ROOT.style()).child(left).child(handle).child(right);
        crate::apply_after(root, after)
    }
}

element_methods!([] Split);

impl View for Split {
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
