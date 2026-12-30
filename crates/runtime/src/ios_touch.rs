//! Android 与 iOS 触摸及软键盘高度的纯换算逻辑（不依赖 UIKit，可在桌面上跑单元测试）。
//!
//! - [`TouchTracker`]：按 `UITouch` 对象的地址映射到严格递增的稳定 [`PointerId`]，
//!   换算成核心的 [`InputEvent`]（`PointerKind::Touch`，位置已是视图里的逻辑像素）。
//! - [`keyboard_overlap_height`]：把视图坐标系下的软键盘结束矩形换算成挡住视图底部的高度。

use std::time::Duration;

use aureole_inline::InlineVec;

use aureole_core::{Buttons, InputEvent, InputKind, MouseButton, PointerId, PointerInput};

/// 单指及常见多指操作在栈上完成，手指数更多时自动扩展。
pub(crate) type TouchBatch = InlineVec<(usize, [f32; 2]), 4>;
pub(crate) type TouchEvents = InlineVec<InputEvent, 2>;

/// 一次触摸事件的阶段（对应 UIKit 的 `touchesBegan/Moved/Ended/Cancelled`）
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TouchPhase {
    Began,
    Moved,
    Ended,
    Cancelled,
}

#[derive(Clone, Copy, Debug)]
struct ActiveTouch {
    /// `UITouch` 对象地址
    key: usize,
    /// 分配给这根手指的递增指针编号
    id: u64,
    /// 最近一次已知的位置（视图逻辑像素）
    position: [f32; 2],
}

/// `UITouch` 对象地址到递增 [`PointerId`] 的映射与核心输入事件换算
#[derive(Debug, Default)]
pub(crate) struct TouchTracker {
    next_id: u64,
    active: InlineVec<ActiveTouch, 8>,
}

impl TouchTracker {
    pub(crate) fn batch(&mut self, phase: TouchPhase, touches: &[(usize, [f32; 2])], scale: f32, time: Duration) -> TouchEvents {
        touches.iter().filter_map(|&(id, [x, y])| self.translate(id, phase, [x / scale, y / scale], time)).collect()
    }

    /// 换算一次触摸事件：
    /// - `Began` 分配新的递增编号（即使同一内存地址被 UIKit 复用也不重用旧编号）；
    /// - `Moved` / `Ended` / `Cancelled` 按已登记的编号换算，未登记时忽略返回 `None`。
    pub(crate) fn translate(&mut self, key: usize, phase: TouchPhase, position: [f32; 2], time: Duration) -> Option<InputEvent> {
        // 异常采样不能进入命中测试。手指结束时仍须解除捕获。
        let (phase, position) = if position.iter().all(|v| v.is_finite()) {
            (phase, position)
        } else if matches!(phase, TouchPhase::Cancelled | TouchPhase::Ended) {
            (TouchPhase::Cancelled, self.active.iter().find(|t| t.key == key)?.position)
        } else {
            return None;
        };
        let kind = match phase {
            TouchPhase::Began => {
                if self.active.iter().any(|t| t.key == key) { return None; }
                self.next_id = self.next_id.wrapping_add(1).max(1);
                let id = self.next_id;
                self.active.push(ActiveTouch { key, id, position });
                let finger = PointerInput::touch(PointerId(id), position);
                InputKind::PointerDown(finger.button(MouseButton::Left))
            }
            TouchPhase::Moved => {
                let entry = self.active.iter_mut().find(|t| t.key == key)?;
                entry.position = position;
                let finger = PointerInput::touch(PointerId(entry.id), position);
                InputKind::PointerMove(finger)
            }
            TouchPhase::Ended => {
                let index = self.active.iter().position(|t| t.key == key)?;
                let entry = self.active.swap_remove(index);
                let finger = PointerInput::touch(PointerId(entry.id), position);
                InputKind::PointerUp(finger.button(MouseButton::Left).buttons(Buttons::empty()))
            }
            TouchPhase::Cancelled => {
                let index = self.active.iter().position(|t| t.key == key)?;
                let entry = self.active.swap_remove(index);
                let finger = PointerInput::touch(PointerId(entry.id), position);
                InputKind::PointerCancel(finger.buttons(Buttons::empty()))
            }
        };
        Some(InputEvent::new(time, kind))
    }

    /// 取消所有正在进行的触摸（应用进入后台或失去活跃状态时调用）
    pub(crate) fn cancel_all(&mut self, time: Duration) -> TouchEvents {
        let cancelled = self.active.iter()
            .map(|entry| {
                let finger = PointerInput::touch(PointerId(entry.id), entry.position);
                InputEvent::new(time, InputKind::PointerCancel(finger.buttons(Buttons::empty())))
            })
            .collect();
        self.active.clear();
        cancelled
    }

}

/// 根据软键盘最终矩形在根视图坐标系中的位置 `(kb_y, kb_height)`，计算挡住视图底部的高度（逻辑像素）。
/// 键盘完全在视图外、高度非正或存在非有限数时返回 `0.0`
#[cfg(target_os = "ios")]
pub(crate) fn keyboard_overlap_height(view_height: f32, kb_y: f32, kb_height: f32) -> f32 {
    if !view_height.is_finite() || !kb_y.is_finite() || !kb_height.is_finite() || view_height <= 0.0 || kb_height <= 0.0 {
        return 0.0;
    }
    let kb_bottom = kb_y + kb_height;
    // 浮动键盘未覆盖底边，不能把键盘下方的区域也从布局里扣掉。
    if !kb_bottom.is_finite() || kb_bottom < view_height - 0.5 || kb_y >= view_height {
        return 0.0;
    }
    (view_height - kb_y).clamp(0.0, view_height)
}
