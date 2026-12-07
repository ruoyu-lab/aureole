//! 拖放命中、标签重排下标与停靠区域预览的纯几何算法。

use crate::model::{DockRect, DockSide};

/// 将标签拉离其所在标签栏多少像素后脱离标签栏进入停靠模式。
pub const TEAR_OUT: f32 = 28.0;
/// 组内容区边缘占比阈值：指针落入某侧该比例内即拆分为新列/新行。
pub const EDGE_SHARE: f32 = 0.25;
/// 指针距离整个工作台外边缘多少像素内即沿工作台外缘整边停靠。
pub const ROOT_RIM: f32 = 16.0;

/// 点是否在矩形内（含边界）。
pub fn contains(rect: DockRect, x: f32, y: f32) -> bool {
    x >= rect.x && x <= rect.right() && y >= rect.y && y <= rect.bottom()
}

/// 点是否在矩形向外扩张 `margin` 像素的范围内。
pub fn near(rect: DockRect, x: f32, y: f32, margin: f32) -> bool {
    contains(DockRect::new(rect.x - margin, rect.y - margin, rect.width + margin * 2.0, rect.height + margin * 2.0), x, y)
}

/// 点落入矩形哪一侧的 `share` 比例边缘带内（取最近一侧）；位于中央区域返回 `None`。
pub fn edge_of(rect: DockRect, x: f32, y: f32, share: f32) -> Option<DockSide> {
    if rect.width <= 0.0 || rect.height <= 0.0 {
        return None;
    }
    let across = (x - rect.x) / rect.width;
    let down = (y - rect.y) / rect.height;
    let sides = [
        (DockSide::Left, across),
        (DockSide::Right, 1.0 - across),
        (DockSide::Top, down),
        (DockSide::Bottom, 1.0 - down),
    ];
    let (side, dist) = sides.into_iter().min_by(|a, b| a.1.total_cmp(&b.1))?;
    (dist < share).then_some(side)
}

/// 点是否距离矩形内侧边缘不超过 `pixels` 像素（取最近一侧）；更靠里或在矩形外返回 `None`。
pub fn rim_of(rect: DockRect, x: f32, y: f32, pixels: f32) -> Option<DockSide> {
    if !contains(rect, x, y) {
        return None;
    }
    let sides = [
        (DockSide::Left, x - rect.x),
        (DockSide::Right, rect.right() - x),
        (DockSide::Top, y - rect.y),
        (DockSide::Bottom, rect.bottom() - y),
    ];
    let (side, dist) = sides.into_iter().min_by(|a, b| a.1.total_cmp(&b.1))?;
    (dist >= 0.0 && dist < pixels).then_some(side)
}

/// 跨组拖入标签栏时，按指针 X 与现有各标签中点计算插入下标。
pub fn index_among(middles: &[f32], x: f32) -> usize {
    middles.iter().filter(|&&mid| mid < x).count()
}

/// 在本组标签栏内沿横轴拖动时，按拖拽标签左右边越过邻居标签中点的情况计算目标下标。
pub fn index_along(other_middles: &[f32], at: usize, left: f32, right: f32) -> usize {
    other_middles
        .iter()
        .enumerate()
        .filter(|&(index, &mid)| if index < at { left > mid } else { right > mid })
        .count()
}

/// 新停靠的列/行占目标框的份额：首选 `preferred` 像素，最多占一半。
pub fn share_of(rect: DockRect, side: DockSide, preferred: f32) -> f32 {
    let room = match side {
        DockSide::Left | DockSide::Right => rect.width,
        DockSide::Top | DockSide::Bottom => rect.height,
    };
    if room > 0.0 { (preferred.min(room * 0.5) / room).clamp(0.1, 0.5) } else { 0.5 }
}

/// 计算停靠在 `rect` 某一侧时预览高亮框的像素矩形。
pub fn split_box(rect: DockRect, side: DockSide, share: f32) -> DockRect {
    let w = rect.width * share;
    let h = rect.height * share;
    match side {
        DockSide::Left => DockRect::new(rect.x, rect.y, w, rect.height),
        DockSide::Right => DockRect::new(rect.x + rect.width - w, rect.y, w, rect.height),
        DockSide::Top => DockRect::new(rect.x, rect.y, rect.width, h),
        DockSide::Bottom => DockRect::new(rect.x, rect.y + rect.height - h, rect.width, h),
    }
}
