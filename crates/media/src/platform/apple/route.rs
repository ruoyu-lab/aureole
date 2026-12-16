//! 让用户直接操作 AVKit 的 AirPlay 选择器。原生视图只在对应元素挂载期间存在。

use aureole_core::{Element, Rect, rect};
use objc2::msg_send;
use objc2::rc::Retained;
use objc2::runtime::AnyClass;
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use objc2_ui_kit::UIView;
use reactive::{effect, on_cleanup, signal};

#[link(name = "AVKit", kind = "framework")]
unsafe extern "C" {}

pub(super) fn frame(bounds: Rect) -> CGRect {
    CGRect::new(
        CGPoint::new(f64::from(bounds.x), f64::from(bounds.y)),
        CGSize::new(f64::from(bounds.width), f64::from(bounds.height)),
    )
}

/// iOS 系统 AirPlay 声音输出选择器。用于只放音乐的界面或自定义控件，设备和连接由系统管理。
pub fn route_picker() -> Element {
    let bounds = signal(Rect::default());
    rect().name("video-airplay").size(44, 44).report_bounds(bounds).on_mount(move || {
        let Some(host) = runtime::current_window().and_then(|w| w.ui_view()) else { return };
        let Some(class) = AnyClass::get(c"AVRoutePickerView") else { return };
        // SAFETY: AVRoutePickerView 继承 UIView，挂载和卸载回调在 UIKit 主线程。
        let picker: Retained<UIView> = unsafe { msg_send![class, new] };
        host.addSubview(&picker);
        let view = picker.clone();
        effect(move || view.setFrame(frame(bounds.get())));
        on_cleanup(move || picker.removeFromSuperview());
    })
}
