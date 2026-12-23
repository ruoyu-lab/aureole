//! 布局的值：长度（像素、百分比、auto、fr）、网格轨道和网格位置，方向和对齐；外边距、定位的简写。
//!
//! 布局属性本身（尺寸、内外边距、网格、换行、定位……）定义在属性表（`tree/property_table.rs`）。

use std::ops::{Add, Div, Mul, Sub};

use crate::layout_types::{Dimension, LengthPercentage, LengthPercentageAuto, Style};
pub(crate) mod grid;
/// 子树的阅读顺序。只改变水平流向，不翻转文字、图标或显式绝对坐标。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ReadingDirection {
    /// 从父容器继承。窗口根默认从左到右。
    #[default]
    Inherit,
    /// 从左到右。
    Ltr,
    /// 从右到左。
    Rtl,
}

pub use grid::{GridAreas, GridFlow, Place, Track, Tracks};

use crate::calc::{self, CalcExpr};
pub use crate::calc::CalcId;
use crate::element::Element;
use crate::property::registry::{PropId, split};
use crate::property::{IntoProp, Prop};

/// 长度：宽高、最小最大尺寸、外边距、定位、网格轨道都用它。
///
/// 数字直接当像素：`.width(200)`；其他用 [`px`]、[`pct`]、[`vw`]、[`vh`]、[`em`]、[`rem`]、[`calc`]、[`auto`]、[`fr`] 构造，
/// 也支持直接用 `+` / `-` / `*` / `/` 组合混合单位（例如 `pct(100) - px(24)`）
#[derive(Clone, Copy, Debug, PartialEq)]
#[non_exhaustive]
pub enum Length {
    /// 逻辑像素
    Px(f32),
    /// 父元素的百分比，0～100（宽、左右边距和定位按父元素宽度，高、上下按高度）
    Pct(f32),
    /// 窗口视口宽度的百分比，0～100（`vw(50)` 是窗口宽的一半）
    Vw(f32),
    /// 窗口视口高度的百分比，0～100（`vh(100)` 是整个窗口高）
    Vh(f32),
    /// 当前节点继承字号的倍数（`em(1.5)` 是当前字号的 1.5 倍）
    Em(f32),
    /// 根节点默认字号的倍数（`rem(1.0)` 是根字号）
    Rem(f32),
    /// 混合单位计算表达式（布局求解阶段按实时父尺寸、视口与字号求值）
    Calc(CalcId),
    /// 由内容和布局决定；外边距是 auto 时吃掉剩余空间，用来把元素推到一边
    Auto,
    /// 网格里剩余空间的份数，只对网格轨道有效，用在别处等同于 auto
    Fr(f32),
    /// 内容能缩到的最小宽度（文字是最长的一个词）
    MinContent,
    /// 内容不换行时的宽度
    MaxContent,
}

pub use scene::Number;

macro_rules! numbers {
    ($($t:ty),*) => {
        $(
            impl From<$t> for Length {
                fn from(v: $t) -> Self {
                    Length::Px(v as f32)
                }
            }
        )*
    };
}

numbers!(f32, f64, i32, u32);

/// 逻辑像素
pub fn px(value: impl Number) -> Length {
    Length::Px(value.to_f32())
}

/// 父元素的百分比，`pct(50)` 是一半
pub fn pct(percent: impl Number) -> Length {
    Length::Pct(percent.to_f32())
}

/// 窗口视口宽度的百分比，`vw(50)` 是窗口宽的一半
pub fn vw(percent: impl Number) -> Length {
    Length::Vw(percent.to_f32())
}

/// 窗口视口高度的百分比，`vh(100)` 是整个窗口高
pub fn vh(percent: impl Number) -> Length {
    Length::Vh(percent.to_f32())
}

/// 当前节点继承字号的倍数，`em(1.5)` 是当前字号的 1.5 倍
pub fn em(factor: impl Number) -> Length {
    Length::Em(factor.to_f32())
}

/// 根节点字号的倍数，`rem(2)` 是根字号的 2 倍
pub fn rem(factor: impl Number) -> Length {
    Length::Rem(factor.to_f32())
}

/// 解析混合单位计算表达式：`calc("100% - 24px")`、`calc("min(100% - 32px, 800px)")`、`calc("50vw + 1rem")`
pub fn calc(expr: &str) -> Result<Length, String> {
    calc::parse_calc(expr)
}

/// 由内容和布局决定，见 [`Length::Auto`]
pub fn auto() -> Length {
    Length::Auto
}

/// 网格里剩余空间的份数：`[px(200), fr(1), fr(2)]`
pub fn fr(fraction: impl Number) -> Length {
    Length::Fr(fraction.to_f32())
}

/// 内容能缩到的最小尺寸，见 [`Length::MinContent`]
pub fn min_content() -> Length {
    Length::MinContent
}

/// 内容不换行时的尺寸，见 [`Length::MaxContent`]
pub fn max_content() -> Length {
    Length::MaxContent
}

impl Add for Length {
    type Output = Length;

    fn add(self, rhs: Length) -> Length {
        match (calc::length_to_expr(self), calc::length_to_expr(rhs)) {
            (Some(a), Some(b)) => CalcExpr::Add(Box::new(a), Box::new(b)).into_length(),
            _ => self,
        }
    }
}

impl Sub for Length {
    type Output = Length;

    fn sub(self, rhs: Length) -> Length {
        match (calc::length_to_expr(self), calc::length_to_expr(rhs)) {
            (Some(a), Some(b)) => CalcExpr::Sub(Box::new(a), Box::new(b)).into_length(),
            _ => self,
        }
    }
}

impl Mul<f32> for Length {
    type Output = Length;

    fn mul(self, rhs: f32) -> Length {
        match calc::length_to_expr(self) {
            Some(a) => CalcExpr::Mul(Box::new(a), rhs).into_length(),
            None => self,
        }
    }
}

impl Mul<Length> for f32 {
    type Output = Length;

    fn mul(self, rhs: Length) -> Length {
        rhs * self
    }
}

impl Div<f32> for Length {
    type Output = Length;

    fn div(self, rhs: f32) -> Length {
        if rhs == 0.0 {
            return self;
        }
        match calc::length_to_expr(self) {
            Some(a) => CalcExpr::Div(Box::new(a), rhs).into_length(),
            None => self,
        }
    }
}

impl IntoProp<Length> for Length {
    fn into_prop(self) -> Prop<Length> {
        Prop::Static(self)
    }
}

impl Length {
    /// 取两个长度中较小的那个（布局求解时按实时参考尺寸比较）。
    pub fn min_of(a: impl Into<Length>, b: impl Into<Length>) -> Length {
        match (calc::length_to_expr(a.into()), calc::length_to_expr(b.into())) {
            (Some(x), Some(y)) => CalcExpr::Min(vec![x, y]).into_length(),
            _ => Length::Auto,
        }
    }

    /// 取两个长度中较大的那个（布局求解时按实时参考尺寸比较）。
    pub fn max_of(a: impl Into<Length>, b: impl Into<Length>) -> Length {
        match (calc::length_to_expr(a.into()), calc::length_to_expr(b.into())) {
            (Some(x), Some(y)) => CalcExpr::Max(vec![x, y]).into_length(),
            _ => Length::Auto,
        }
    }

    /// 把 `val` 钳制在 `[min, max]` 之间（布局求解时按实时参考尺寸计算）。
    pub fn clamp_of(min: impl Into<Length>, val: impl Into<Length>, max: impl Into<Length>) -> Length {
        match (calc::length_to_expr(min.into()), calc::length_to_expr(val.into()), calc::length_to_expr(max.into())) {
            (Some(lo), Some(v), Some(hi)) => CalcExpr::Clamp(Box::new(lo), Box::new(v), Box::new(hi)).into_length(),
            _ => Length::Auto,
        }
    }

    pub(crate) fn calc_handle(self) -> Option<crate::layout_types::style::CalcHandle> {
        match self {
            Length::Vw(v) => Some(calc::intern(CalcExpr::Vw(v))),
            Length::Vh(v) => Some(calc::intern(CalcExpr::Vh(v))),
            Length::Em(v) => Some(calc::intern(CalcExpr::Em(v))),
            Length::Rem(v) => Some(calc::intern(CalcExpr::Rem(v))),
            Length::Calc(id) => Some(id),
            _ => None,
        }
    }

    pub(crate) fn dimension(self) -> Dimension {
        if let Some(h) = self.calc_handle() {
            return Dimension::calc(h);
        }
        match self {
            Length::Px(v) => Dimension::length(v),
            Length::Pct(v) => Dimension::percent(v / 100.0),
            Length::Auto | Length::Fr(_) => Dimension::auto(),
            Length::MinContent => Dimension::min_content(),
            Length::MaxContent => Dimension::max_content(),
            Length::Vw(_) | Length::Vh(_) | Length::Em(_) | Length::Rem(_) | Length::Calc(_) => Dimension::auto(),
        }
    }

    /// 内边距、间距：像素、百分比或计算表达式；auto 这些对它们没有意义，当作 0
    pub(crate) fn lp(self) -> LengthPercentage {
        if let Some(h) = self.calc_handle() {
            return LengthPercentage::calc(h);
        }
        match self {
            Length::Px(v) => LengthPercentage::length(v),
            Length::Pct(v) => LengthPercentage::percent(v / 100.0),
            _ => LengthPercentage::length(0.0),
        }
    }

    pub(crate) fn lpa(self) -> LengthPercentageAuto {
        if let Some(h) = self.calc_handle() {
            return LengthPercentageAuto::calc(h);
        }
        match self {
            Length::Px(v) => LengthPercentageAuto::length(v),
            Length::Pct(v) => LengthPercentageAuto::percent(v / 100.0),
            _ => LengthPercentageAuto::auto(),
        }
    }

}

/// 网格容器：用 [`Element::columns`] / [`Element::rows`] 定义轨道，子元素按行自动排进格子，
/// 或者用 [`Element::grid_column`] / [`Element::grid_row`] 指定位置
#[track_caller]
pub fn grid() -> Element {
    Element { grid_layout: true, ..Default::default() }.tag_name("grid")
}

// Element 和 Style 的长度简写共用一份定义。只展开声明，不在挂载时重复设置其他轴。
macro_rules! layout_methods {
    ($put:ident) => {
        /// 宽度撑满父元素。开启时为 100%，关闭时为自动宽度，支持绑定。
        pub fn full_width(mut self, full: impl IntoProp<bool>) -> Self {
            self.$put(PropId::WIDTH, full.into_slot($crate::layout::full_length));
            self
        }

        /// 高度撑满父元素。开启时为 100%，关闭时为自动高度，支持绑定。
        pub fn full_height(mut self, full: impl IntoProp<bool>) -> Self {
            self.$put(PropId::HEIGHT, full.into_slot($crate::layout::full_length));
            self
        }

        /// 同时设置两个轴的撑满状态，后续可单独覆盖宽或高。
        pub fn full_size(mut self, full: impl IntoProp<bool>) -> Self {
            let [w, h] = split(full.into_slot($crate::layout::full_length));
            self.$put(PropId::WIDTH, w);
            self.$put(PropId::HEIGHT, h);
            self
        }

        /// 四边外边距。自动外边距会分配剩余空间。
        pub fn margin<L: Into<Length> + 'static>(mut self, value: impl IntoProp<L>) -> Self {
            let [left, right, top, bottom] = split(value.into_slot(L::into));
            self.$put(PropId::MARGIN_LEFT, left);
            self.$put(PropId::MARGIN_RIGHT, right);
            self.$put(PropId::MARGIN_TOP, top);
            self.$put(PropId::MARGIN_BOTTOM, bottom);
            self
        }

        /// 左右外边距，`.margin_x(auto())` 水平居中。
        pub fn margin_x<L: Into<Length> + 'static>(mut self, value: impl IntoProp<L>) -> Self {
            let [left, right] = split(value.into_slot(L::into));
            self.$put(PropId::MARGIN_LEFT, left);
            self.$put(PropId::MARGIN_RIGHT, right);
            self
        }

        /// 上下外边距。
        pub fn margin_y<L: Into<Length> + 'static>(mut self, value: impl IntoProp<L>) -> Self {
            let [top, bottom] = split(value.into_slot(L::into));
            self.$put(PropId::MARGIN_TOP, top);
            self.$put(PropId::MARGIN_BOTTOM, bottom);
            self
        }

        /// 放进命名区域，等价于在两轴上分别指定同名的 Place，后写的单轴设置可以覆盖。
        pub fn grid_area<S: Into<String> + 'static>(mut self, name: impl IntoProp<S>) -> Self {
            let [column, row] = split(name.into_slot(|s| $crate::Place::named(s.into())));
            self.$put(PropId::GRID_COLUMN, column);
            self.$put(PropId::GRID_ROW, row);
            self
        }

        /// 左上角放在父元素内边距框里的 (x, y)。
        pub fn position<X: Into<Length> + 'static, Y: Into<Length> + 'static>(self, x: impl IntoProp<X>, y: impl IntoProp<Y>) -> Self {
            self.inset_left(x).inset_top(y)
        }

        /// 四边到父元素内边距框的距离。`.inset(0)` 盖满父元素。
        pub fn inset<L: Into<Length> + 'static>(mut self, value: impl IntoProp<L>) -> Self {
            let [left, right, top, bottom] = split(value.into_slot(L::into));
            self.$put(PropId::INSET_LEFT, left);
            self.$put(PropId::INSET_RIGHT, right);
            self.$put(PropId::INSET_TOP, top);
            self.$put(PropId::INSET_BOTTOM, bottom);
            self
        }

        /// 同时设置到父元素左右两边的距离。
        pub fn inset_x<L: Into<Length> + 'static>(mut self, value: impl IntoProp<L>) -> Self {
            let [left, right] = split(value.into_slot(L::into));
            self.$put(PropId::INSET_LEFT, left);
            self.$put(PropId::INSET_RIGHT, right);
            self
        }

        /// 同时设置到父元素上下两边的距离。
        pub fn inset_y<L: Into<Length> + 'static>(mut self, value: impl IntoProp<L>) -> Self {
            let [top, bottom] = split(value.into_slot(L::into));
            self.$put(PropId::INSET_TOP, top);
            self.$put(PropId::INSET_BOTTOM, bottom);
            self
        }
    };
}
pub(crate) use layout_methods;

pub(crate) fn full_length(full: bool) -> Length {
    if full { pct(100) } else { Length::Auto }
}

impl Element {
    layout_methods!(put);
}

/// 宽高写进样式（像素值以外的，或者没有声明动画的像素值）
pub(crate) fn set_dimension(style: &mut Style, height: bool, length: Length) {
    let dimension = length.dimension();
    if height {
        style.size.height = dimension;
    } else {
        style.size.width = dimension;
    }
}

// ---- 方向和对齐 ----

/// 子元素的排列方向
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    /// 横排，从左到右
    Row,
    /// 竖排，从上到下
    Column,
}

/// 子元素在交叉轴上的对齐（横排时是竖直方向）
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Align {
    /// 靠起点（上或左）
    Start,
    /// 居中
    Center,
    /// 靠终点（下或右）
    End,
    /// 拉伸填满（没有固定尺寸的子元素）
    Stretch,
    /// 按第一行文字的基线对齐：大标题和旁边的小字看起来坐在同一条线上
    Baseline,
}

/// 子元素在主轴上的分布（横排时是水平方向）
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Justify {
    /// 挤在起点
    Start,
    /// 挤在中间
    Center,
    /// 挤在终点
    End,
    /// 首尾贴边，剩余空间平分到子元素之间
    SpaceBetween,
    /// 每个子元素两侧留相同空间（首尾的边距是中间间隔的一半）
    SpaceAround,
    /// 所有间隔（包括首尾）都相等
    SpaceEvenly,
    /// 拉伸：网格的 auto 轨道、换行后的各行分掉剩余空间（用于 `align_content` 和网格；弹性布局的主轴上同 `Start`）
    Stretch,
}

pub(crate) fn align_items(align: Align) -> crate::layout_types::AlignItems {
    match align {
        Align::Start => crate::layout_types::AlignItems::START,
        Align::Center => crate::layout_types::AlignItems::CENTER,
        Align::End => crate::layout_types::AlignItems::END,
        Align::Stretch => crate::layout_types::AlignItems::STRETCH,
        Align::Baseline => crate::layout_types::AlignItems::BASELINE,
    }
}

pub(crate) fn justify_content(justify: Justify) -> crate::layout_types::JustifyContent {
    match justify {
        Justify::Start => crate::layout_types::JustifyContent::START,
        Justify::Center => crate::layout_types::JustifyContent::CENTER,
        Justify::End => crate::layout_types::JustifyContent::END,
        Justify::SpaceBetween => crate::layout_types::JustifyContent::SPACE_BETWEEN,
        Justify::SpaceAround => crate::layout_types::JustifyContent::SPACE_AROUND,
        Justify::SpaceEvenly => crate::layout_types::JustifyContent::SPACE_EVENLY,
        Justify::Stretch => crate::layout_types::JustifyContent::STRETCH,
    }
}

pub(crate) fn flex_direction(direction: Direction) -> crate::layout_types::FlexDirection {
    match direction {
        Direction::Row => crate::layout_types::FlexDirection::Row,
        Direction::Column => crate::layout_types::FlexDirection::Column,
    }
}
