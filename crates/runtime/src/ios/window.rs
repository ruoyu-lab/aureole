//! iOS 原生窗口（[`IosNativeWindow`]）、窗口宿主接口实现（[`IosHostWindow`]）与打开窗口状态（[`IosOpenWindow`]）。

use std::cell::{Cell, RefCell};
use std::ffi::c_void;
use std::ptr::NonNull;
use std::rc::Rc;
use std::sync::mpsc::Sender;
use std::thread::JoinHandle;

use objc2::rc::Retained;
use objc2_ui_kit::UIWindow;
use platform::WindowMaterial;
use raw_window_handle::{
    DisplayHandle, HandleError, HasDisplayHandle, HasWindowHandle, RawDisplayHandle, RawWindowHandle, UiKitDisplayHandle, UiKitWindowHandle,
    WindowHandle as RawWindowHandleRef,
};
use reactive::Scope;
use scene::Color;

use aureole_core::host::{DragOutRequest, HostWindow, RenderFrame, TreeUpdate, WindowHost};
use aureole_core::{Appearance, AppearanceMode, Cursor, DisplayInfo, ImeRequest, TextInputState};

use crate::display_color::OutputState;
use crate::ios_touch::TouchTracker;
use crate::native_window::NativeWindow;
use crate::pacing::FramePacer;
use crate::render_thread::RenderMsg;
use crate::session::WindowOutput;
use crate::window::{self, WindowHandle};

use super::accessibility::IosAccessibility;
use super::keyboard::KeyboardObserver;
use super::view::{AureoleView, AureoleViewController};

/// UIKit 视图对 [`NativeWindow`] 的实现（供窗口登记表、帧时钟与表面创建使用）。
/// 视图对象的强引用由 [`IosOpenWindow`] 在主线程持有，在渲染线程退出且句柄摘除后才释放
pub(super) struct IosNativeWindow {
    ui_view: NonNull<c_void>,
    ui_view_controller: Option<NonNull<c_void>>,
    physical_size: Cell<[u32; 2]>,
    scale: Cell<f64>,
    refresh_rate: Cell<Option<f32>>,
    title: RefCell<String>,
}

impl IosNativeWindow {
    pub(super) fn new(
        view: &AureoleView,
        controller: &AureoleViewController,
        physical_size: [u32; 2],
        scale: f64,
        refresh_rate: Option<f32>,
        title: String,
    ) -> Self {
        let ui_view = NonNull::from(view).cast();
        let ui_view_controller = Some(NonNull::from(controller).cast());
        Self {
            ui_view,
            ui_view_controller,
            physical_size: Cell::new(physical_size),
            scale: Cell::new(scale.max(1.0)),
            refresh_rate: Cell::new(refresh_rate),
            title: RefCell::new(title),
        }
    }

    /// 视图尺寸或缩放比例变化时更新记录；若有变化返回 `true`
    pub(super) fn update_metrics(&self, physical_size: [u32; 2], scale: f64) -> bool {
        let scale = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };
        let changed = self.physical_size.get() != physical_size || (self.scale.get() - scale).abs() > 1e-4;
        self.physical_size.set(physical_size);
        self.scale.set(scale);
        changed
    }

    fn raw_window_handle(&self) -> RawWindowHandle {
        let mut handle = UiKitWindowHandle::new(self.ui_view);
        handle.ui_view_controller = self.ui_view_controller;
        RawWindowHandle::UiKit(handle)
    }
}

impl HasWindowHandle for IosNativeWindow {
    fn window_handle(&self) -> Result<RawWindowHandleRef<'_>, HandleError> {
        // SAFETY: `self.ui_view` 指向主线程持有的有效 `AureoleView` 实例，在本句柄借用期内始终存活。
        Ok(unsafe { RawWindowHandleRef::borrow_raw(self.raw_window_handle()) })
    }
}

impl HasDisplayHandle for IosNativeWindow {
    fn display_handle(&self) -> Result<DisplayHandle<'_>, HandleError> {
        // SAFETY: `UiKitDisplayHandle` 不含指针，生命周期始终有效。
        Ok(unsafe { DisplayHandle::borrow_raw(RawDisplayHandle::UiKit(UiKitDisplayHandle::new())) })
    }
}

impl NativeWindow for IosNativeWindow {
    fn create_surface(&self, instance: &wgpu::Instance) -> Result<wgpu::Surface<'static>, wgpu::CreateSurfaceError> {
        let target = wgpu::SurfaceTargetUnsafe::RawHandle {
            raw_display_handle: Some(RawDisplayHandle::UiKit(UiKitDisplayHandle::new())),
            raw_window_handle: self.raw_window_handle(),
        };
        // SAFETY: `self.ui_view` 指向有效的 `AureoleView`（根图层是 `CAMetalLayer`），
        // 且仅在主线程调用；Metal 后端会 `retain` 根 `CAMetalLayer` 并在后台挂起时由宿主显式释放表面。
        unsafe { instance.create_surface_unsafe(target) }
    }

    fn inner_size(&self) -> [u32; 2] {
        self.physical_size.get()
    }

    fn scale_factor(&self) -> f64 {
        self.scale.get()
    }

    fn title(&self) -> String {
        self.title.borrow().clone()
    }

    fn set_title(&self, title: &str) {
        *self.title.borrow_mut() = title.to_owned();
    }

    fn refresh_rate(&self) -> Option<f32> {
        self.refresh_rate.get()
    }

    fn displays(&self) -> Vec<DisplayInfo> {
        let [pw, ph] = self.physical_size.get();
        let scale = self.scale.get() as f32;
        vec![DisplayInfo::new("主屏幕", [0.0, 0.0], [pw as f32 / scale, ph as f32 / scale], scale).primary(true)]
    }
}

/// iOS 窗口宿主这一半：提交渲染帧、外观与状态栏同步、文字输入协议与无障碍读屏接驳
pub(super) struct IosHostWindow {
    pub input_latency: Option<crate::InputLatency>,
    pub handle: WindowHandle,
    pub native: Rc<IosNativeWindow>,
    pub sender: Sender<RenderMsg>,
    pub output: RefCell<OutputState>,
    pub background: Option<Color>,
    pub last_external: Cell<u64>,
    pub surface: Rc<crate::mobile::MobileSurface>,
    pub view: Retained<AureoleView>,
    pub view_controller: Retained<AureoleViewController>,
    pub ime: Cell<Option<ImeRequest>>,
    pub accessibility: IosAccessibility,
}

impl IosHostWindow {
    fn output(&self) -> WindowOutput<'_> {
        WindowOutput { state: &self.output, window: &*self.native, handle: self.handle }
    }

    /// 外观（深浅模式）变化时更新状态栏文字颜色与默认背景清屏色
    pub(super) fn apply_appearance(&self, _mode: AppearanceMode, appearance: Appearance) {
        self.view_controller.set_dark(appearance.is_dark());
        if self.background.is_none() {
            let background = crate::title_bar::clear_color(None, WindowMaterial::Opaque);
            let _ = self.sender.send(RenderMsg::Backdrop { transparent: false, background });
        }
    }
}

impl HostWindow for IosHostWindow {
    fn scale_factor(&self) -> f32 {
        self.native.scale_factor() as f32
    }

    fn submit(&self, now: f64, frame: Option<RenderFrame>) {
        if self.surface.suspended() {
            return;
        }
        let external = render::external_revision();
        let input = self.input_latency.as_ref().and_then(crate::InputLatency::submit);
        match frame {
            Some(RenderFrame { scene, supply, layers, atlas, caret, .. }) => {
                self.last_external.set(external);
                self.output().update(scene.as_ref().map(|s| s.list.extended), &self.sender);
                let _ = self.sender.send(RenderMsg::Frame { scene, supply, layers, atlas, caret, input });
            }
            None => {
                self.output().update(None, &self.sender);
                if external != self.last_external.get() {
                    self.last_external.set(external);
                    let _ = self.sender.send(RenderMsg::ExternalFrame(now, input));
                }
            }
        }
    }

    fn set_ime(&self, ime: Option<ImeRequest>) {
        if self.ime.replace(ime) != ime {
            self.view.apply_ime_request(ime);
        }
    }

    fn reset_ime(&self) {
        self.view.reset_ime();
    }

    fn wants_text_input_state(&self) -> bool {
        true
    }

    fn set_text_input_state(&self, state: Option<&TextInputState>, _client_changed: bool) {
        self.view.sync_text_input_state(state);
    }

    fn set_cursor(&self, _cursor: Cursor) {}

    fn accessibility(&self, update: TreeUpdate) {
        self.accessibility.update(update);
    }

    fn begin_drag_out(&self, request: DragOutRequest) {
        static LOGGED: std::sync::Once = std::sync::Once::new();
        LOGGED.call_once(|| {
            tracing::debug!("iOS 暂不支持把内容拖到应用外面，已忽略");
        });
        request.result.set(Some(false));
    }

    fn focus_changed(&self, focused: bool) {
        window::set_focused(self.handle, focused);
    }
}

/// iOS 上唯一打开的主窗口及其 UIKit 对象、渲染线程和帧时钟
pub(super) struct IosOpenWindow {
    pub handle: WindowHandle,
    pub native: Rc<IosNativeWindow>,
    pub pacer: RefCell<FramePacer>,
    pub host: Rc<WindowHost<IosHostWindow>>,
    pub scope: Scope,
    pub render_thread: RefCell<Option<JoinHandle<()>>>,
    pub touches: RefCell<TouchTracker>,
    pub surface: Rc<crate::mobile::MobileSurface>,
    pub scene: crate::mobile::SceneBinding,
    pub ui_window: Retained<UIWindow>,
    pub view: Retained<AureoleView>,
    pub _keyboard: KeyboardObserver,
    pub present_mode: render::PresentMode,
    pub max_frame_latency: u32,
    pub max_frame_rate: Cell<Option<f32>>,
}

impl IosOpenWindow {
    /// 干净关闭渲染线程与响应式作用域
    pub(super) fn shutdown(&self) {
        self.pacer.borrow_mut().stop();
        let _ = self.host.window().sender.send(RenderMsg::Quit);
        if let Some(thread) = self.render_thread.borrow_mut().take() {
            let _ = thread.join();
        }
        self.scope.dispose();
    }
}
