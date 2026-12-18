//! 屏幕方向（手机、平板）。

use crate::system::with_backend;

/// 屏幕方向（[`set_orientation`]）
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Orientation {
    /// 跟着设备转（应用声明支持的方向里）
    #[default]
    Any,
    /// 竖着
    Portrait,
    /// 横着（向左、向右都行）
    Landscape,
}

/// 锁定屏幕方向（游戏、视频横着，表单竖着），[`Orientation::Any`] 解开。手机和平板上有，屏幕马上转过去；
/// 桌面上返回 `false`。在主线程上调用
pub fn set_orientation(orientation: Orientation) -> bool {
    with_backend(|backend| backend.set_orientation(orientation)).unwrap_or(false)
}
