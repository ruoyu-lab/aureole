//! 原生覆盖层：盖在框架画面上面、放在一个元素位置上的系统视图（手机上的页面视图、相机画面）。
//!
//! 外面一层裁剪容器放在元素看得见的部分上（滚出容器、被祖先裁掉的地方切掉），系统视图按整个元素的位置放在容器里。
//! 框架的合成管不到它：圆角、透明度、变换对它无效，框架的浮层压不到它上面。
//!
//! - iOS：[`Overlay`]，加在框架画面所在视图的上面
//! - Android：框架的 Java 活动的 `attachOverlay`、`detachOverlay`（各功能自己的 Java 代码建好系统视图交给它），
//!   摆放经 [`place`]
//!
//! 编号由 [`next_id`] 统一发，各功能的覆盖层不会撞号。坐标都是窗口里的逻辑像素：`[x, y, 宽, 高]`。

use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_ID: AtomicU64 = AtomicU64::new(1);

/// 新覆盖层的编号
pub fn next_id() -> u64 {
    NEXT_ID.fetch_add(1, Ordering::Relaxed)
}

#[cfg(target_os = "ios")]
pub use crate::ios::overlay::Overlay;

/// 把覆盖层 `id` 放到元素的位置：`frame` 是整个元素，`visible` 是看得见的部分；`None` 时藏起来（Android）
#[cfg(target_os = "android")]
pub fn place(id: u64, frame: [f32; 4], visible: Option<[f32; 4]>) {
    crate::android::place_overlay(id, frame, visible);
}
