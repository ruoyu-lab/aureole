//! 桌面上没有相机画面：开的时候报不可用，拍照报没开着。

use aureole_core::Rect;

use crate::view::{CameraStatus, Event, Settings, event};

static NEXT_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

pub(crate) fn next_id() -> u64 {
    NEXT_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

pub(crate) fn start(id: u64, _settings: Settings) {
    event(id, Event::Status(CameraStatus::Unavailable("这个平台没有相机画面（桌面上可以用 scan_codes 认图片里的码）".into())));
}

pub(crate) fn place(_id: u64, _frame: Rect, _visible: Option<Rect>) {}

pub(crate) fn stop(_id: u64) {}

pub(crate) fn set_torch(_id: u64, _on: bool) {}

pub(crate) fn capture(id: u64, token: u64) {
    event(id, Event::Captured(token, Err(crate::CameraError::NotRunning)));
}
