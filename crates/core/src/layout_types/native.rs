//! 独立布局的数据模型。长度保留单位，计算表达式只保存线程内编号。
//! 布局结果以父级坐标表示，写回元素树之前统一取整。
use std::ops::{Deref, DerefMut};
use std::sync::Arc;

#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub(crate) struct Size<T> {
    pub width: T,
    pub height: T,
}
impl<T> Size<T> {
    pub fn map<U>(self, mut f: impl FnMut(T) -> U) -> Size<U> {
        Size {
            width: f(self.width),
            height: f(self.height),
        }
    }
}
impl Size<f32> {
    pub const ZERO: Self = Self {
        width: 0.,
        height: 0.,
    };
}
impl Size<Option<f32>> {
    pub const NONE: Self = Self {
        width: None,
        height: None,
    };
}
#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub(crate) struct Point<T> {
    pub x: T,
    pub y: T,
}
#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub(crate) struct Line<T> {
    pub start: T,
    pub end: T,
}
#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub(crate) struct Rect<T> {
    pub left: T,
    pub right: T,
    pub top: T,
    pub bottom: T,
}
impl<T: Copy> Rect<T> {
    pub const fn all(v: T) -> Self {
        Self {
            left: v,
            right: v,
            top: v,
            bottom: v,
        }
    }
    pub fn map<U>(self, mut f: impl FnMut(T) -> U) -> Rect<U> {
        Rect {
            left: f(self.left),
            right: f(self.right),
            top: f(self.top),
            bottom: f(self.bottom),
        }
    }
}
impl Rect<f32> {
    pub const ZERO: Self = Self::all(0.);
    pub fn horizontal_axis_sum(self) -> f32 {
        self.left + self.right
    }
    pub fn vertical_axis_sum(self) -> f32 {
        self.top + self.bottom
    }
    pub fn sum_axes(self) -> Size<f32> {
        Size {
            width: self.horizontal_axis_sum(),
            height: self.vertical_axis_sum(),
        }
    }
    pub fn union(self, r: Self) -> Self {
        Self {
            left: self.left.min(r.left),
            right: self.right.max(r.right),
            top: self.top.min(r.top),
            bottom: self.bottom.max(r.bottom),
        }
    }
}

pub(crate) mod style {
    pub(crate) use super::{
        Dimension as ExpandedDimension, LengthPercentage as ExpandedLengthPercentage,
        LengthPercentageAuto as ExpandedLengthPercentageAuto,
    };
    pub(crate) use crate::calc::CalcId as CalcHandle;
}
use style::CalcHandle;
pub(crate) use style::{ExpandedDimension, ExpandedLengthPercentage, ExpandedLengthPercentageAuto};

macro_rules! lengths{
    ($name:ident $(,$variant:ident)*)=>{
        #[derive(Clone,Copy,Debug,PartialEq)]
        pub(crate) enum $name {Length(f32),Percent(f32),Calc(CalcHandle),$($variant),*}
        impl $name{
            pub const fn length(v:f32)->Self{Self::Length(v)}
            pub fn percent(v:f32)->Self{Self::Percent(v)}
            pub fn calc(v:CalcHandle)->Self{Self::Calc(v)}
            pub fn expand(self)->Self{self}
        }
    };
}
lengths!(LengthPercentage);
lengths!(LengthPercentageAuto, Auto);
lengths!(Dimension, Auto, MinContent, MaxContent);
impl LengthPercentage {
    pub fn into_raw(self) -> Self {
        self
    }
    pub fn value(self) -> f32 {
        match self {
            Self::Length(v) | Self::Percent(v) => v,
            _ => 0.,
        }
    }
    pub fn resolve_or_zero(self, basis: Option<f32>, calc: impl Fn(CalcHandle, f32) -> f32) -> f32 {
        match self {
            Self::Length(n) => n,
            Self::Percent(p) => p * basis.unwrap_or_default(),
            Self::Calc(h) => basis.map_or(0., |b| calc(h, b)),
        }
    }
}
impl LengthPercentageAuto {
    pub const fn auto() -> Self {
        Self::Auto
    }
    pub fn is_auto(self) -> bool {
        self == Self::Auto
    }
    pub fn maybe_resolve(
        self,
        basis: Option<f32>,
        calc: impl Fn(CalcHandle, f32) -> f32,
    ) -> Option<f32> {
        match self {
            Self::Length(n) => Some(n),
            Self::Percent(p) => Some(p * basis?),
            Self::Calc(h) => Some(calc(h, basis?)),
            Self::Auto => None,
        }
    }
}
impl Dimension {
    pub fn auto() -> Self {
        Self::Auto
    }
    pub fn is_auto(self) -> bool {
        self == Self::Auto
    }
    pub fn min_content() -> Self {
        Self::MinContent
    }
    pub fn max_content() -> Self {
        Self::MaxContent
    }
    pub fn into_option(self) -> Option<f32> {
        if let Self::Length(n) = self {
            Some(n)
        } else {
            None
        }
    }
    pub fn tag(self) -> std::mem::Discriminant<Self> {
        std::mem::discriminant(&self)
    }
    pub fn value(self) -> f32 {
        match self {
            Self::Length(n) | Self::Percent(n) => n,
            _ => 0.,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Display {
    None,
    Flex,
    Grid,
}
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Position {
    Static,
    Relative,
    Absolute,
}
impl Position {
    pub fn is_out_of_flow(self) -> bool {
        self == Self::Absolute
    }
}
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Overflow {
    Visible,
    Hidden,
}
impl Overflow {
    pub fn is_scroll_container(self) -> bool {
        self == Self::Hidden
    }
}
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum FlexDirection {
    Row,
    Column,
}
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum FlexWrap {
    Wrap,
    NoWrap,
}
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum AlignItems {
    Normal,
    Start,
    End,
    Center,
    Stretch,
    Baseline,
}
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum JustifyContent {
    Normal,
    Start,
    End,
    Center,
    Stretch,
    Between,
    Around,
    Evenly,
}
macro_rules! alignment {
    ($name:ident) => {
        impl $name {
            pub const NORMAL: Self = Self::Normal;
            pub const START: Self = Self::Start;
            pub const END: Self = Self::End;
            pub const FLEX_START: Self = Self::Start;
            pub const FLEX_END: Self = Self::End;
            pub const CENTER: Self = Self::Center;
            pub const STRETCH: Self = Self::Stretch;
        }
    };
}
alignment!(AlignItems);
alignment!(JustifyContent);
impl AlignItems {
    pub const BASELINE: Self = Self::Baseline;
}
impl JustifyContent {
    pub const SPACE_BETWEEN: Self = Self::Between;
    pub const SPACE_AROUND: Self = Self::Around;
    pub const SPACE_EVENLY: Self = Self::Evenly;
}

use crate::layout::{GridAreas, GridFlow, Place, Tracks};

#[derive(Clone, Debug, PartialEq, Default)]
pub(crate) struct Grid {
    pub grid_flow: GridFlow,
    pub grid_row: Place,
    pub grid_column: Place,
    // 单元格只有位置，不为四个轨道列表占空间。
    template: Option<Box<GridTemplate>>,
}
#[derive(Clone, Debug, PartialEq, Default)]
pub(crate) struct GridTemplate {
    pub grid_areas: GridAreas,
    pub grid_template_rows: Tracks,
    pub grid_template_columns: Tracks,
    pub grid_auto_rows: Tracks,
    pub grid_auto_columns: Tracks,
}
impl Deref for Grid {
    type Target = GridTemplate;
    fn deref(&self) -> &Self::Target {
        static EMPTY: std::sync::OnceLock<GridTemplate> = std::sync::OnceLock::new();
        self.template
            .as_deref()
            .unwrap_or_else(|| EMPTY.get_or_init(GridTemplate::default))
    }
}
impl DerefMut for Grid {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.template.get_or_insert_with(Default::default)
    }
}
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Style {
    pub display: Display,
    pub position: Position,
    pub overflow: Point<Overflow>,
    pub size: Size<Dimension>,
    pub min_size: Size<LengthPercentageAuto>,
    pub max_size: Size<LengthPercentageAuto>,
    pub inset: Rect<LengthPercentageAuto>,
    pub margin: Rect<LengthPercentageAuto>,
    pub padding: Rect<LengthPercentage>,
    pub aspect_ratio: Option<f32>,
    pub gap: Size<LengthPercentage>,
    pub align_items: AlignItems,
    pub align_self: Option<AlignItems>,
    pub justify_items: AlignItems,
    pub justify_self: Option<AlignItems>,
    pub justify_content: JustifyContent,
    pub align_content: JustifyContent,
    pub reading_direction: crate::ReadingDirection,
    pub flex_direction: FlexDirection,
    pub flex_wrap: FlexWrap,
    pub flex_grow: f32,
    pub flex_shrink: f32,
    pub flex_basis: Dimension,
    pub grid: Option<Arc<Grid>>,
}
impl Style {
    pub const DEFAULT: Self = Self {
        display: Display::Flex,
        position: Position::Static,
        overflow: Point {
            x: Overflow::Visible,
            y: Overflow::Visible,
        },
        size: Size {
            width: Dimension::Auto,
            height: Dimension::Auto,
        },
        min_size: Size {
            width: LengthPercentageAuto::Auto,
            height: LengthPercentageAuto::Auto,
        },
        max_size: Size {
            width: LengthPercentageAuto::Auto,
            height: LengthPercentageAuto::Auto,
        },
        inset: Rect::all(LengthPercentageAuto::Auto),
        margin: Rect::all(LengthPercentageAuto::Length(0.)),
        padding: Rect::all(LengthPercentage::Length(0.)),
        aspect_ratio: None,
        gap: Size {
            width: LengthPercentage::Length(0.),
            height: LengthPercentage::Length(0.),
        },
        align_items: AlignItems::Normal,
        align_self: None,
        justify_items: AlignItems::Normal,
        justify_self: None,
        justify_content: JustifyContent::Normal,
        align_content: JustifyContent::Normal,
        reading_direction: crate::ReadingDirection::Inherit,
        flex_direction: FlexDirection::Row,
        flex_wrap: FlexWrap::NoWrap,
        flex_grow: 0.,
        flex_shrink: 1.,
        flex_basis: Dimension::Auto,
        grid: None,
    };
}
impl Default for Style {
    fn default() -> Self {
        Self::DEFAULT
    }
}
impl Deref for Style {
    type Target = Grid;
    fn deref(&self) -> &Grid {
        static EMPTY: std::sync::OnceLock<Grid> = std::sync::OnceLock::new();
        self.grid
            .as_deref()
            .unwrap_or_else(|| EMPTY.get_or_init(Grid::default))
    }
}
impl DerefMut for Style {
    fn deref_mut(&mut self) -> &mut Grid {
        Arc::make_mut(self.grid.get_or_insert_with(Default::default))
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum AvailableSpace {
    Definite(f32),
    MinContent,
    MaxContent,
}
impl AvailableSpace {
    pub fn definite(self) -> Option<f32> {
        if let Self::Definite(v) = self {
            Some(v)
        } else {
            None
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum RequestedAxis {
    Both,
    Horizontal,
    Vertical,
}
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum SizingMode {
    InherentSize,
    ContentSize,
}
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum RunMode {
    ComputeSize,
    PerformLayout,
    PerformHiddenLayout,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct LayoutInput {
    pub run_mode: RunMode,
    pub axis: RequestedAxis,
    pub sizing_mode: SizingMode,
    pub parent_size: Size<Option<f32>>,
    pub known_dimensions: Size<Option<f32>>,
    pub known_dimensions_are_definite: Size<bool>,
    pub available_space: Size<AvailableSpace>,
    pub vertical_margins_are_collapsible: Line<bool>,
}
impl LayoutInput {
    pub const HIDDEN: Self = Self {
        run_mode: RunMode::PerformHiddenLayout,
        axis: RequestedAxis::Both,
        sizing_mode: SizingMode::InherentSize,
        parent_size: Size::NONE,
        known_dimensions: Size::NONE,
        known_dimensions_are_definite: Size {
            width: true,
            height: true,
        },
        available_space: Size {
            width: AvailableSpace::MaxContent,
            height: AvailableSpace::MaxContent,
        },
        vertical_margins_are_collapsible: Line {
            start: false,
            end: false,
        },
    };
}
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Baselines {
    pub first: Option<f32>,
    pub last: Option<f32>,
}
impl Baselines {
    pub fn from_first(first: Option<f32>) -> Self {
        Self { first, last: None }
    }
}
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct ScrollableOverflow(Rect<f32>, Point<bool>);
impl ScrollableOverflow {
    pub fn new(r: Rect<f32>, direction: Point<bool>) -> Self {
        Self(r, direction)
    }
    pub fn rect(self) -> Rect<f32> {
        self.0
    }
    pub fn is_reversed(self) -> Point<bool> {
        self.1
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct LayoutOutput {
    pub size: Size<f32>,
    pub scrollable_overflow_rect: ScrollableOverflow,
    pub baselines: Baselines,
}
impl LayoutOutput {
    pub fn from_sizes(size: Size<f32>, scrollable_overflow_rect: ScrollableOverflow) -> Self {
        Self {
            size,
            scrollable_overflow_rect,
            ..Self::default()
        }
    }
    pub fn from_outer_size(size: Size<f32>) -> Self {
        Self {
            size,
            ..Self::default()
        }
    }
    pub fn from_sizes_and_baselines(
        size: Size<f32>,
        scrollable_overflow_rect: ScrollableOverflow,
        baselines: Baselines,
    ) -> Self {
        Self {
            size,
            scrollable_overflow_rect,
            baselines,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Layout {
    pub order: u32,
    pub size: Size<f32>,
    pub location: Point<f32>,
    pub padding: Rect<f32>,
    pub margin: Rect<f32>,
    pub scrollable_overflow_rect: ScrollableOverflow,
}
impl Layout {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn with_order(order: u32) -> Self {
        Self {
            order,
            ..Self::default()
        }
    }
    pub fn content_box_width(&self) -> f32 {
        self.size.width - self.padding.horizontal_axis_sum()
    }
    pub fn content_box_height(&self) -> f32 {
        self.size.height - self.padding.vertical_axis_sum()
    }
}
