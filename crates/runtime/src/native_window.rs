//! 与窗口库无关的原生窗口抽象：窗口登记表（[`crate::window`]）和共用的窗口启动流程只依赖它，
//! 桌面由窗口库的窗口实现，iOS 由 UIKit 视图和窗口实现。

#[cfg(not(any(target_os = "ios", target_os = "android")))]
use std::sync::Arc;

#[cfg(not(any(target_os = "ios", target_os = "android")))]
use raw_window_handle::{DisplayHandle, HandleError, HasDisplayHandle, HasWindowHandle, WindowHandle as RawWindowHandle};
use scene::Viewport;
#[cfg(not(any(target_os = "ios", target_os = "android")))]
use winit::dpi::{LogicalPosition, LogicalSize, PhysicalSize};
#[cfg(not(any(target_os = "ios", target_os = "android")))]
use winit::window::{CursorGrabMode, Fullscreen, WindowLevel};

use aureole_core::DisplayInfo;

use crate::window::{self, WindowHandle};

/// 宿主提供给窗口登记表和共用启动流程的原生窗口。
/// 桌面特有能力带默认空实现，移动端只需实现自己具备的部分
pub(crate) trait NativeWindow: platform::PlatformWindow {
    /// 创建这个窗口的 wgpu 表面
    fn create_surface(&self, instance: &wgpu::Instance) -> Result<wgpu::Surface<'static>, wgpu::CreateSurfaceError>;

    /// 内容区大小，物理像素
    fn inner_size(&self) -> [u32; 2];

    /// 逻辑像素到物理像素的缩放系数
    fn scale_factor(&self) -> f64;

    /// 内容区左上角在屏幕上的物理坐标；问不到时为 `None`
    fn inner_position(&self) -> Option<[i32; 2]> {
        None
    }

    /// 整个窗口（含系统标题栏）左上角在屏幕上的物理坐标；问不到时为 `None`
    fn outer_position(&self) -> Option<[i32; 2]> {
        None
    }

    /// 窗口标题
    fn title(&self) -> String {
        String::new()
    }

    /// 改窗口标题
    fn set_title(&self, _title: &str) {}

    /// 窗口是否可见；系统不告诉时为 `None`
    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    fn is_visible(&self) -> Option<bool> {
        None
    }

    /// 窗口是否最小化；系统不告诉时为 `None`
    fn is_minimized(&self) -> Option<bool> {
        None
    }

    /// 最小化或还原
    fn set_minimized(&self, _minimized: bool) {}

    /// 系统能安全读取最大化状态时才更新，其他情况沿用窗口请求登记的值。
    fn is_maximized(&self) -> Option<bool> {
        None
    }

    /// 最大化或还原
    fn set_maximized(&self, _maximized: bool) {}

    /// 窗口是否全屏
    fn is_fullscreen(&self) -> bool {
        false
    }

    /// 进入或退出全屏
    fn set_fullscreen(&self, _fullscreen: bool) {}

    /// 置顶或取消置顶
    fn set_always_on_top(&self, _on_top: bool) {}

    /// 请求获得焦点
    fn focus_window(&self) {}

    /// 按逻辑像素请求改内容区大小
    fn request_inner_size_logical(&self, _width: f64, _height: f64) {}

    /// 按物理像素请求改内容区大小
    fn request_inner_size_physical(&self, _width: u32, _height: u32) {}

    /// 按逻辑像素移动整个窗口左上角
    fn set_outer_position(&self, _x: f64, _y: f64) {}

    /// 锁定或释放系统指针
    fn set_cursor_locked(&self, _locked: bool) {}

    /// 窗口所在显示器的刷新率（赫兹）；问不到时为 `None`
    fn refresh_rate(&self) -> Option<f32> {
        None
    }

    fn current_display(&self) -> Option<DisplayInfo> {
        None
    }

    fn fullscreen_on(&self, _display: &DisplayInfo) -> bool {
        false
    }

    /// 当前所有可用显示器信息（主显示器排最前）
    fn displays(&self) -> Vec<DisplayInfo> {
        Vec::new()
    }
}

/// 无标题栏、固定尺寸窗口没有可靠的原生缩放标记。直接比较外框和所在屏幕的可用区域，
/// 都是 AppKit 屏幕坐标（点），不改样式，也能发现用户手动缩小了最大化窗口。
#[cfg(target_os = "macos")]
fn covers_work_area(window: &winit::window::Window) -> Option<bool> {
    use objc2::{MainThreadMarker, msg_send, rc::Retained, runtime::AnyObject};
    use objc2_foundation::NSRect;
    MainThreadMarker::new()?;
    let raw_window_handle::RawWindowHandle::AppKit(appkit) = window.window_handle().ok()?.as_raw() else { return None };
    // SAFETY: 窗口在当前调用期间存活。主线程上的 NSView.window 和 NSWindow.screen
    // 返回可空对象，NSWindow.frame 和 NSScreen.visibleFrame 均按值返回 NSRect。
    let (frame, work): (NSRect, NSRect) = unsafe {
        let view: &AnyObject = appkit.ns_view.cast().as_ref();
        let native: Option<Retained<AnyObject>> = msg_send![view, window];
        let native = native?;
        let screen: Option<Retained<AnyObject>> = msg_send![&*native, screen];
        let screen = screen?;
        (msg_send![&*native, frame], msg_send![&*screen, visibleFrame])
    };
    let pixel = window.scale_factor().recip();
    Some((frame.origin.x - work.origin.x).abs() <= pixel && (frame.origin.y - work.origin.y).abs() <= pixel
        && (frame.size.width - work.size.width).abs() <= pixel && (frame.size.height - work.size.height).abs() <= pixel)
}

/// 窗口库的窗口对 [`NativeWindow`] 的实现：持有 `Arc`，建表面时交给 wgpu 保活原窗口句柄
#[cfg(not(any(target_os = "ios", target_os = "android")))]
pub(crate) struct WinitNativeWindow(pub(crate) Arc<winit::window::Window>);

#[cfg(not(any(target_os = "ios", target_os = "android")))]
impl HasWindowHandle for WinitNativeWindow {
    fn window_handle(&self) -> Result<RawWindowHandle<'_>, HandleError> {
        self.0.window_handle()
    }
}

#[cfg(not(any(target_os = "ios", target_os = "android")))]
impl HasDisplayHandle for WinitNativeWindow {
    fn display_handle(&self) -> Result<DisplayHandle<'_>, HandleError> {
        self.0.display_handle()
    }
}

#[cfg(not(any(target_os = "ios", target_os = "android")))]
impl NativeWindow for WinitNativeWindow {
    fn create_surface(&self, instance: &wgpu::Instance) -> Result<wgpu::Surface<'static>, wgpu::CreateSurfaceError> {
        instance.create_surface(self.0.clone())
    }

    fn inner_size(&self) -> [u32; 2] {
        let size = self.0.inner_size();
        [size.width, size.height]
    }

    fn scale_factor(&self) -> f64 {
        self.0.scale_factor()
    }

    fn inner_position(&self) -> Option<[i32; 2]> {
        let pos = self.0.inner_position().ok()?;
        Some([pos.x, pos.y])
    }

    fn outer_position(&self) -> Option<[i32; 2]> {
        let pos = self.0.outer_position().ok()?;
        Some([pos.x, pos.y])
    }

    fn title(&self) -> String {
        self.0.title()
    }

    fn set_title(&self, title: &str) {
        self.0.set_title(title);
    }

    fn is_visible(&self) -> Option<bool> {
        self.0.is_visible()
    }

    fn is_minimized(&self) -> Option<bool> {
        self.0.is_minimized()
    }

    fn set_minimized(&self, minimized: bool) {
        self.0.set_minimized(minimized);
    }

    fn is_maximized(&self) -> Option<bool> {
        // AppKit 无标题栏或不可调整尺寸时，窗口库查询缩放状态会临时切换样式掩码。
        // 在尺寸通知里再查询会不断排入新通知，连定时器都无法执行。
        #[cfg(target_os = "macos")]
        if !self.0.is_decorated() || !self.0.is_resizable() {
            return covers_work_area(&self.0);
        }
        Some(self.0.is_maximized())
    }

    fn set_maximized(&self, maximized: bool) {
        self.0.set_maximized(maximized);
    }

    fn is_fullscreen(&self) -> bool {
        self.0.fullscreen().is_some()
    }

    fn set_fullscreen(&self, fullscreen: bool) {
        self.0.set_fullscreen(fullscreen.then_some(Fullscreen::Borderless(None)));
    }

    fn set_always_on_top(&self, on_top: bool) {
        self.0.set_window_level(if on_top { WindowLevel::AlwaysOnTop } else { WindowLevel::Normal });
    }

    fn focus_window(&self) {
        self.0.focus_window();
    }

    fn request_inner_size_logical(&self, width: f64, height: f64) {
        let _ = self.0.request_inner_size(LogicalSize::new(width, height));
    }

    fn request_inner_size_physical(&self, width: u32, height: u32) {
        let _ = self.0.request_inner_size(PhysicalSize::new(width, height));
    }

    fn set_outer_position(&self, x: f64, y: f64) {
        self.0.set_outer_position(LogicalPosition::new(x, y));
    }

    fn set_cursor_locked(&self, locked: bool) {
        if locked {
            let grabbed = self.0.set_cursor_grab(CursorGrabMode::Locked).or_else(|_| self.0.set_cursor_grab(CursorGrabMode::Confined));
            if let Err(error) = grabbed {
                tracing::debug!("无法锁定系统指针：{error}");
            }
            self.0.set_cursor_visible(false);
        } else {
            let _ = self.0.set_cursor_grab(CursorGrabMode::None);
            self.0.set_cursor_visible(true);
        }
    }

    fn refresh_rate(&self) -> Option<f32> {
        let millihertz = self.0.current_monitor()?.refresh_rate_millihertz()?;
        Some(millihertz as f32 / 1000.0)
    }

    fn current_display(&self) -> Option<DisplayInfo> {
        let monitor = self.0.current_monitor()?;
        Some(display_info(&monitor, self.0.primary_monitor().as_ref()))
    }

    fn fullscreen_on(&self, display: &DisplayInfo) -> bool {
        let primary = self.0.primary_monitor();
        let Some(monitor) = self.0.available_monitors().find(|m| display_info(m, primary.as_ref()) == *display) else {
            return false;
        };
        self.0.set_fullscreen(Some(Fullscreen::Borderless(Some(monitor))));
        true
    }

    fn displays(&self) -> Vec<DisplayInfo> {
        let primary = self.0.primary_monitor();
        let mut displays: Vec<_> = self.0.available_monitors().map(|monitor| display_info(&monitor, primary.as_ref())).collect();
        displays.sort_by_key(|display| !display.primary);
        displays
    }
}

#[cfg(not(any(target_os = "ios", target_os = "android")))]
fn display_info(monitor: &winit::monitor::MonitorHandle, primary: Option<&winit::monitor::MonitorHandle>) -> DisplayInfo {
    let scale = monitor.scale_factor();
    let position = monitor.position().to_logical::<f32>(scale);
    let size = monitor.size().to_logical::<f32>(scale);
    DisplayInfo::new(monitor.name().unwrap_or_default(), [position.x, position.y], [size.width, size.height], scale as f32)
        .primary(primary == Some(monitor))
}

/// 把窗口此刻的大小、位置、全屏、最小化、最大化状态写进它的响应式状态
pub(crate) fn sync_state(handle: WindowHandle, window: &dyn NativeWindow) {
    let Some(state) = window::state(handle) else { return };
    let minimized = window.is_minimized();
    // Windows 最小化后会报告零尺寸和停放图标的位置。保留还原前的窗口几何，避免绑定跟着跳变。
    if cfg!(target_os = "windows") && minimized == Some(true) {
        state.minimized.set_if_changed(true);
        return;
    }
    let scale = window.scale_factor();
    let [width, height] = window.inner_size();
    let fullscreen = window.is_fullscreen();
    let position = window.outer_position();
    let maximized = if window::is_zooming(handle) { None } else { window.is_maximized() };
    // 一次跨屏可能连续收到移动、改尺寸和焦点事件。整批写入，让订阅者只读到同一次窗口快照。
    reactive::batch(|| {
        state.fullscreen.set_if_changed(fullscreen);
        // 自绘标题栏高度取决于全屏状态，须在写入这一项后再读。
        let title_bar = window::drawn_title_bar_height(handle);
        state.size.set_if_changed([(width as f64 / scale) as f32, ((height as f64 / scale) as f32 - title_bar).max(0.0)]);
        if let Some([x, y]) = position {
            state.position.set_if_changed([(x as f64 / scale) as f32, (y as f64 / scale) as f32]);
        }
        if let Some(maximized) = maximized {
            state.maximized.set_if_changed(maximized);
        }
        // 不告诉（Wayland）时留着最后一次设的值
        if let Some(minimized) = minimized {
            state.minimized.set_if_changed(minimized);
        }
    });
}

/// 物理尺寸与缩放换算成渲染视口（宽高至少 1 像素）
pub(crate) fn physical_viewport(size: [u32; 2], scale: f64) -> Viewport {
    Viewport { width: size[0].max(1), height: size[1].max(1), scale_factor: scale as f32 }
}
