//! 只共享内置图标的不可变几何。路径的编号是光栅缓存键的一部分，弹层重开、
//! 列表换行和主题重建都应复用它。颜色、描边和尺寸仍由每个控件单独设置。
use std::sync::LazyLock;

use aureole_core::VectorPath;

fn square(data: &str, side: f32) -> VectorPath {
    VectorPath::svg(data).view_box(0., 0., side, side)
}

pub(super) static EMPTY: LazyLock<VectorPath> = LazyLock::new(|| VectorPath::svg(""));
pub(super) static CALENDAR: LazyLock<VectorPath> = LazyLock::new(|| square("M5 6 H19 V20 H5 Z M5 10.5 H19 M9 3.5 V7.5 M15 3.5 V7.5", 24.));
pub(super) static CHECK: LazyLock<VectorPath> = LazyLock::new(|| square("M5 12.5 L10 17 L19 7", 24.));
pub(super) static CLOCK: LazyLock<VectorPath> = LazyLock::new(|| square("M12 3.5 A8.5 8.5 0 1 1 11.99 3.5 M12 7.5 V12 L15 14", 24.));
pub(super) static CROSS: LazyLock<VectorPath> = LazyLock::new(|| square("M7 7 L17 17 M17 7 L7 17", 24.));
pub(super) static DASH: LazyLock<VectorPath> = LazyLock::new(|| square("M6 12 H18", 24.));
pub(super) static DECREASE: LazyLock<VectorPath> = LazyLock::new(|| square("M2.5 4.25 L6 7.75 L9.5 4.25", 12.));
pub(super) static DOWN: LazyLock<VectorPath> = LazyLock::new(|| square("M6 9 L12 15 L18 9", 24.));
pub(super) static INCREASE: LazyLock<VectorPath> = LazyLock::new(|| square("M2.5 7.75 L6 4.25 L9.5 7.75", 12.));
pub(super) static NEXT: LazyLock<VectorPath> = LazyLock::new(|| square("M9 6 L15 12 L9 18", 24.));
pub(super) static NEXT_FAR: LazyLock<VectorPath> = LazyLock::new(|| square("M6 6 L12 12 L6 18 M12 6 L18 12 L12 18", 24.));
pub(super) static PREVIOUS: LazyLock<VectorPath> = LazyLock::new(|| square("M15 6 L9 12 L15 18", 24.));
pub(super) static PREVIOUS_FAR: LazyLock<VectorPath> = LazyLock::new(|| square("M12 6 L6 12 L12 18 M18 6 L12 12 L18 18", 24.));
pub(super) static UP: LazyLock<VectorPath> = LazyLock::new(|| square("M6 15 L12 9 L18 15", 24.));
