//! 按窗口大小切换样式：尺寸档（[`window_size_class`]）、断点（[`is_window_at_least`]）、按档取值（[`responsive`]）。
//!
//! 每个窗口（和每个测试工具）有一份自己的窗口大小信号，挂在窗口的作用域上（[`reactive::provide_context`]）；
//! 窗口里的绑定在哪个窗口里执行，就读哪个窗口的大小，多窗口互不影响。尺寸档、断点都是派生值：
//! 拖动改变窗口大小时它们每帧重算一次（比较一个数），只有跨过分档宽度时值才变，读它的绑定才重新执行。

use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

use reactive::{Memo, Scope, Signal, memo, signal};

use crate::geometry::Rect;
use crate::host::{WindowId, current_window_id};

/// 窗口宽度的档位，见 [`window_size_class`]。可以比较大小：`Compact < Regular < Wide`
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum SizeClass {
    /// 窄：默认宽度小于 640
    Compact,
    /// 中等：默认 640 到 1024
    #[default]
    Regular,
    /// 宽：默认 1024 及以上
    Wide,
}

impl SizeClass {
    /// 按分档宽度（[`set_size_class_widths`]）给出 `width` 属于哪一档。在绑定里调用时，改分档宽度也会让它重新执行；
    /// 量到的容器宽度（[`crate::Element::report_bounds`]）也可以这样分档
    pub fn from_width(width: f32) -> Self {
        let [regular, wide] = thresholds().get();
        if width >= wide {
            Self::Wide
        } else if width >= regular {
            Self::Regular
        } else {
            Self::Compact
        }
    }

    /// 是否是窄档
    pub fn is_compact(self) -> bool {
        self == Self::Compact
    }

    /// 是否是宽档
    pub fn is_wide(self) -> bool {
        self == Self::Wide
    }

    /// 按档位取一个值：`class.pick(12.0, 16.0, 24.0)`
    pub fn pick<T>(self, compact: T, regular: T, wide: T) -> T {
        match self {
            Self::Compact => compact,
            Self::Regular => regular,
            Self::Wide => wide,
        }
    }
}

/// 窗口或容器按高度分档，默认分界为 480 和 900 逻辑像素。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum HeightClass {
    /// 紧凑高度。
    Short,
    /// 常规高度。
    #[default]
    Medium,
    /// 较高。
    Tall,
}

impl HeightClass {
    /// 按全应用的高度分界计算档位。
    pub fn from_height(height: f32) -> Self {
        let [medium, tall] = heights().get();
        if height >= tall { Self::Tall } else if height >= medium { Self::Medium } else { Self::Short }
    }

    /// 从三种高度对应的值里选择。
    pub fn pick<T>(self, short: T, medium: T, tall: T) -> T {
        match self { Self::Short => short, Self::Medium => medium, Self::Tall => tall }
    }
}

/// 内容区的宽高关系，与设备旋转锁定设置无关。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum WindowShape {
    /// 宽大于高。
    Landscape,
    /// 宽小于高。
    Portrait,
    /// 宽高相同。
    #[default]
    Square,
}

impl WindowShape {
    /// 按逻辑尺寸计算形状。
    pub fn from_size([w, h]: [f32; 2]) -> Self {
        if w > h { Self::Landscape } else if w < h { Self::Portrait } else { Self::Square }
    }
}

thread_local! {
    static HEIGHTS: Cell<Option<Signal<[f32; 2]>>> = const { Cell::new(None) };
    /// 分档宽度 [中等, 宽]，全应用一份
    static THRESHOLDS: Cell<Option<Signal<[f32; 2]>>> = const { Cell::new(None) };
    /// 所有窗口（和测试工具）的大小，找不到所在窗口时按当前窗口或最后一个查
    static REGISTRY: RefCell<Vec<(Option<WindowId>, Weak<Inner>)>> = const { RefCell::new(Vec::new()) };
}

fn heights() -> Signal<[f32; 2]> {
    HEIGHTS.with(|cell| {
        cell.get().unwrap_or_else(|| {
            let signal = reactive::detached(|| signal([480., 900.]));
            cell.set(Some(signal));
            signal
        })
    })
}

/// 设置全应用的窗口高度档位分界。
pub fn set_size_class_heights(medium: f32, tall: f32) {
    heights().set_if_changed([medium, tall.max(medium)]);
}

/// 响应式读取当前窗口的高度档位。只在跨档时通知。
pub fn window_height_class() -> HeightClass {
    metrics().map_or_else(HeightClass::default, |m| m.height_class.get())
}

/// 响应式读取当前窗口的宽高关系。
pub fn window_shape() -> WindowShape {
    metrics().map_or_else(WindowShape::default, |m| m.shape.get())
}

/// 响应式读取逻辑像素到物理像素的倍率，支持跨显示器移动。
pub fn window_scale_factor() -> f32 {
    metrics().map_or(1., |m| m.scale.get())
}

fn thresholds() -> Signal<[f32; 2]> {
    THRESHOLDS.with(|cell| {
        cell.get().unwrap_or_else(|| {
            let s = reactive::detached(|| signal([640.0, 1024.0]));
            cell.set(Some(s));
            s
        })
    })
}

/// 改尺寸档的分界：宽度不小于 `regular` 是中等档，不小于 `wide` 是宽档（默认 640、1024）。
/// 全应用一份；所有窗口里读 [`window_size_class`] 的绑定跟着更新
pub fn set_size_class_widths(regular: f32, wide: f32) {
    thresholds().set_if_changed([regular, wide.max(regular)]);
}

/// 当前窗口宽度的档位（响应式）。窗口大小每帧都可能变，但只有跨过分档宽度时值才变，
/// 读它的绑定只在这时重新执行：
///
/// ```no_run
/// # use aureole::prelude::*;
/// use aureole::{SizeClass, window_size_class};
/// column()
///     .direction(move || if window_size_class() >= SizeClass::Regular { Direction::Row } else { Direction::Column })
///     .gap(move || window_size_class().pick(12.0, 16.0, 24.0));
/// ```
///
/// "当前窗口"是调用它的代码所在的窗口：元素的绑定属于挂载它的窗口（测试工具里是 `Harness`
/// 的虚拟窗口），在哪个窗口里重新执行都一样。要在绑定里调用；在构建视图的函数体里直接调用只读一次，不会跟着变
pub fn window_size_class() -> SizeClass {
    metrics().map_or_else(SizeClass::default, |m| m.class.get())
}

/// 当前窗口内容区的大小，逻辑像素（响应式，每次变化都通知；只关心档位时用 [`window_size_class`] 或 [`is_window_at_least`]）
pub fn window_size() -> [f32; 2] {
    metrics().map_or([0.0; 2], |m| m.size.get())
}

/// 当前窗口宽度是否不小于 `width`（响应式）：只在跨过这个宽度时通知。同一个窗口里同一个宽度共用一个派生值
///
/// ```no_run
/// # use aureole::prelude::*;
/// use aureole::is_window_at_least;
/// row().child_when(move || is_window_at_least(900.0), || text("宽窗口才显示的侧栏"));
/// ```
pub fn is_window_at_least(width: f32) -> bool {
    let Some(m) = metrics() else { return false };
    let bits = width.to_bits();
    let existing = m.breakpoints.borrow().iter().find(|(w, _)| *w == bits).map(|(_, memo)| *memo);
    let memo = existing.unwrap_or_else(|| {
        let size = m.size;
        // 建在窗口的作用域里：不随调用它的绑定重新执行而释放
        let memo = m.scope.run(|| memo(move || size.get()[0] >= width));
        m.breakpoints.borrow_mut().push((bits, memo));
        memo
    });
    memo.get()
}

/// 按当前窗口的档位取值，直接传给属性：`.gap(responsive(12.0, 16.0, 24.0))`、
/// `.direction(responsive(Direction::Column, Direction::Row, Direction::Row))`。只在跨过分档宽度时重新取值
pub fn responsive<T: Clone + 'static>(compact: T, regular: T, wide: T) -> impl Fn() -> T + 'static {
    move || window_size_class().pick(compact.clone(), regular.clone(), wide.clone())
}

/// 四边的内缩距离，逻辑像素（[`safe_area`]）
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Insets {
    /// 上边（例如状态栏、刘海、灵动岛）
    pub top: f32,
    /// 右边
    pub right: f32,
    /// 下边（例如底部指示条）
    pub bottom: f32,
    /// 左边
    pub left: f32,
}

impl Insets {
    /// 把非有限数和负值规整为 0
    pub(crate) fn sanitized(self) -> Self {
        let clean = |v: f32| if v.is_finite() { v.max(0.0) } else { 0.0 };
        Self { top: clean(self.top), right: clean(self.right), bottom: clean(self.bottom), left: clean(self.left) }
    }
}

/// 当前窗口的安全区内缩，逻辑像素（响应式）。
///
/// 移动端上表示刘海、圆角、状态栏、底部指示条等系统区域占用的边距，应用可让背景铺满屏幕、
/// 再用这个值把内容让开；旋转或分屏时自动更新。桌面上恒为零
pub fn safe_area() -> Insets {
    metrics().map_or_else(Insets::default, |m| m.safe_area.get())
}

/// 当前窗口底部被软键盘挡住的高度，逻辑像素（响应式）。
///
/// 软键盘弹出、收起或高度变化时，这个值在系统动画开始时就设成最终高度；需要跟着键盘平滑移动的
/// 元素（例如底部操作栏）请自己加约 0.25 秒的过渡（如 `Tween::new(ms(250)).ease_out()`）。
/// 获得焦点的输入框被键盘挡住时，外层的滚动视口会自动把它滚到可见区域。桌面上恒为零
pub fn keyboard_inset() -> f32 {
    metrics().map_or(0.0, |m| m.keyboard_inset.get())
}

/// 隐藏了的标题栏占了多少（[`title_bar_info`]）。都是窗口内容区里的逻辑像素
#[derive(Clone, Copy, Debug, Default, PartialEq)]
#[non_exhaustive]
pub struct TitleBarInfo {
    /// 标题栏这一条有多高：自己画标题栏时用它当高度。系统的标题栏（内容不在标题栏下面）、全屏时是 0
    pub height: f32,
    /// 系统窗口按钮（macOS 的红绿灯）的范围。要应用自己画按钮的平台（Windows、Linux）、全屏时是 `None`
    pub controls: Option<Rect>,
    /// 标题栏的内容要从左边让开多少，才不和系统窗口按钮叠在一起
    pub inset_left: f32,
    /// 标题栏的内容要从右边让开多少，才不和系统窗口按钮叠在一起
    pub inset_right: f32,
}

/// 当前窗口隐藏了的标题栏（`TitleBar::Hidden`）占了多少：高度、系统窗口按钮在哪、标题栏的内容要让开多少（响应式）。
/// 窗口缩放、进出全屏、挪了按钮时变，绑定跟着更新，所以可以直接绑到布局上：
///
/// ```no_run
/// # use aureole::prelude::*;
/// use aureole::title_bar_info;
/// row()
///     .window_drag_area(true)
///     .height(move || px(title_bar_info().height))
///     .child(text("我的应用").margin_left(move || px(title_bar_info().inset_left)));
/// ```
///
/// "当前窗口"的意思同 [`window_size`]。测试工具里是 [`TitleBarInfo::default`]，用 `Harness::set_title_bar_info` 模拟
pub fn title_bar_info() -> TitleBarInfo {
    metrics().map_or_else(TitleBarInfo::default, |m| m.title_bar.get())
}

/// 一个窗口（或测试工具）的大小和由它派生的档位、隐藏了的标题栏、安全区与软键盘遮挡高度
pub(crate) struct Inner {
    size: Signal<[f32; 2]>,
    class: Memo<SizeClass>,
    height_class: Memo<HeightClass>,
    shape: Memo<WindowShape>,
    scale: Signal<f32>,
    title_bar: Signal<TitleBarInfo>,
    safe_area: Signal<Insets>,
    keyboard_inset: Signal<f32>,
    breakpoints: RefCell<Vec<(u32, Memo<bool>)>>,
    callbacks: RefCell<Vec<Box<dyn FnOnce()>>>,
    scope: Scope,
    /// 作用域释放后不能再读里面的信号
    alive: Cell<bool>,
}

/// 窗口大小的句柄，元素树里留一份（每帧把新大小写进去），作用域上提供一份（绑定里查）
#[derive(Clone)]
pub(crate) struct WindowMetrics(Rc<Inner>);

pub(crate) fn after_frame(f: impl FnOnce() + 'static) -> bool {
    let Some(m) = metrics() else { return false; };
    m.callbacks.borrow_mut().push(Box::new(f));
    true
}

impl WindowMetrics {
    pub(crate) fn finish_frame(&self) {
        if self.0.callbacks.borrow().is_empty() { return; }
        for f in self.0.callbacks.take() { f(); }
    }

    /// 在布局阶段重建的绑定也归所属窗口管理，读取这个窗口的尺寸和上下文。
    pub(crate) fn child_scope(&self) -> Scope {
        self.0.scope.run(Scope::new)
    }

    /// 在当前作用域（窗口或测试工具的）里建好，提供给里面的代码，并登记（找不到所在窗口时用）
    pub fn attach(size: [f32; 2], scale: f32, window: Option<WindowId>) -> Self {
        let scope = Scope::current().unwrap_or_default();
        let size = signal(size);
        let class = memo(move || SizeClass::from_width(size.get()[0]));
        let title_bar = signal(TitleBarInfo::default());
        let safe_area = signal(Insets::default());
        let keyboard_inset = signal(0.0);
        let inner = Rc::new(Inner {
            size,
            class,
            height_class: memo(move || HeightClass::from_height(size.get()[1])),
            shape: memo(move || WindowShape::from_size(size.get())),
            scale: signal(scale),
            title_bar,
            safe_area,
            keyboard_inset,
            breakpoints: RefCell::new(Vec::new()),
            callbacks: RefCell::default(),
            scope,
            alive: Cell::new(true),
        });
        let metrics = Self(inner);
        reactive::provide_context(metrics.clone());
        let weak = Rc::downgrade(&metrics.0);
        REGISTRY.with(|r| {
            let mut r = r.borrow_mut();
            r.retain(|(_, w)| w.upgrade().is_some_and(|i| i.alive.get()));
            r.push((window, weak.clone()));
        });
        reactive::on_cleanup(move || {
            if let Some(inner) = weak.upgrade() {
                inner.alive.set(false);
            }
        });
        metrics
    }

    /// 窗口大小变了（每帧开始时，不借用元素树时调用）
    pub fn update(&self, size: [f32; 2], scale: f32) {
        if self.0.alive.get() {
            reactive::batch(|| {
                self.0.size.set_if_changed(size);
                self.0.scale.set_if_changed(scale);
            });
        }
    }

    /// 隐藏了的标题栏的度量变了（不借用元素树时调用）
    pub fn set_title_bar(&self, info: TitleBarInfo) {
        if self.0.alive.get() {
            self.0.title_bar.set_if_changed(info);
        }
    }

    /// 安全区内缩变了（不借用元素树时调用）
    pub fn set_safe_area(&self, insets: Insets) {
        if self.0.alive.get() {
            self.0.safe_area.set_if_changed(insets.sanitized());
        }
    }

    /// 软键盘挡住底部的高度变了（不借用元素树时调用）
    pub fn set_keyboard_inset(&self, inset: f32) {
        if self.0.alive.get() {
            let inset = if inset.is_finite() { inset.max(0.0) } else { 0.0 };
            self.0.keyboard_inset.set_if_changed(inset);
        }
    }
}

/// 调用方所在窗口的大小：先沿作用域找，找不到（不在任何窗口的作用域里）时用当前窗口，再不行用最后建的那个
fn metrics() -> Option<Rc<Inner>> {
    if let Some(m) = reactive::context::<WindowMetrics>() {
        return m.0.alive.get().then_some(m.0);
    }
    let current = current_window_id();
    REGISTRY.with(|r| {
        let r = r.borrow();
        let live = |(_, w): &(Option<WindowId>, Weak<Inner>)| w.upgrade().filter(|i| i.alive.get());
        r.iter().rev().find(|(h, _)| current.is_some() && *h == current).and_then(live).or_else(|| r.iter().rev().find_map(live))
    })
}
