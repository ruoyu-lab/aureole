//! Android 的原生窗口（[`AndroidNativeWindow`]，系统给的表面）、窗口宿主这一半（[`AndroidHostWindow`]）和打开着的窗口。

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::mpsc::Sender;
use std::thread::JoinHandle;

use jni::objects::JValue;
use raw_window_handle::{
    AndroidDisplayHandle, AndroidNdkWindowHandle, DisplayHandle, HandleError, HasDisplayHandle, HasWindowHandle, RawDisplayHandle, RawWindowHandle,
    WindowHandle as RawWindowHandleRef,
};
use reactive::Scope;
use scene::Color;

use aureole_core::host::{DragOutRequest, HostWindow, RenderFrame, TreeUpdate, WindowHost};
use aureole_core::{Appearance, AppearanceMode, Cursor, DisplayInfo, ImeRequest, TextInputState};

use crate::display_color::OutputState;
use crate::text_snapshot::TextInputSnapshot;
use crate::ios_touch::TouchTracker;
use crate::native_window::NativeWindow;
use crate::pacing::FramePacer;
use crate::render_thread::RenderMsg;
use crate::session::WindowOutput;
use crate::window::{self, WindowHandle};

use super::jni::{NativeWindowPtr, text};
use crate::edit_queue::EditQueue;

/// 系统给的表面对 [`NativeWindow`] 的实现。表面会在进后台时没了、回来时换一个新的（`window` 跟着换）
pub(super) struct AndroidNativeWindow {
    window: Cell<Option<NativeWindowPtr>>,
    physical_size: Cell<[u32; 2]>,
    scale: Cell<f64>,
    refresh_rate: Cell<Option<f32>>,
    title: RefCell<String>,
}

impl AndroidNativeWindow {
    pub(super) fn new(window: NativeWindowPtr, physical_size: [u32; 2], scale: f64, refresh_rate: Option<f32>, title: String) -> Self {
        Self {
            window: Cell::new(Some(window)),
            physical_size: Cell::new(physical_size),
            scale: Cell::new(scale.max(0.5)),
            refresh_rate: Cell::new(refresh_rate),
            title: RefCell::new(title),
        }
    }

    pub(super) fn window(&self) -> Option<NativeWindowPtr> {
        self.window.get()
    }

    /// 换表面（`None`：没了）；返回原来那个，调用方放掉它的引用
    pub(super) fn replace_window(&self, window: Option<NativeWindowPtr>) -> Option<NativeWindowPtr> {
        self.window.replace(window)
    }

    /// 大小或缩放变了时更新，变了返回 `true`
    pub(super) fn update_metrics(&self, physical_size: [u32; 2], scale: f64) -> bool {
        let scale = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };
        let changed = self.physical_size.get() != physical_size || (self.scale.get() - scale).abs() > 1e-4;
        self.physical_size.set(physical_size);
        self.scale.set(scale);
        changed
    }

    pub(super) fn set_refresh_rate(&self, rate: Option<f32>) {
        self.refresh_rate.set(rate);
    }

    fn raw(&self) -> Result<RawWindowHandle, HandleError> {
        let window = self.window.get().ok_or(HandleError::Unavailable)?;
        Ok(RawWindowHandle::AndroidNdk(AndroidNdkWindowHandle::new(window.raw)))
    }
}

impl HasWindowHandle for AndroidNativeWindow {
    fn window_handle(&self) -> Result<RawWindowHandleRef<'_>, HandleError> {
        // SAFETY: 表面在我们拿着引用期间有效；没了以后 `raw` 报不可用
        Ok(unsafe { RawWindowHandleRef::borrow_raw(self.raw()?) })
    }
}

impl HasDisplayHandle for AndroidNativeWindow {
    fn display_handle(&self) -> Result<DisplayHandle<'_>, HandleError> {
        // SAFETY: `AndroidDisplayHandle` 不含指针
        Ok(unsafe { DisplayHandle::borrow_raw(RawDisplayHandle::Android(AndroidDisplayHandle::new())) })
    }
}

impl NativeWindow for AndroidNativeWindow {
    /// 表面在渲染线程放下 wgpu 的表面之前一直有效：表面没了时主线程先让渲染线程放下（`Suspend`），才放掉引用
    fn create_surface(&self, instance: &wgpu::Instance) -> Result<wgpu::Surface<'static>, wgpu::CreateSurfaceError> {
        instance.create_surface(SurfaceTarget(self.window.get()))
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

/// 交给 wgpu 建表面的：只装着表面的指针（没有表面时 wgpu 报拿不到句柄）
struct SurfaceTarget(Option<NativeWindowPtr>);

// SAFETY: 只读一个指针；表面的引用计数由主线程管
unsafe impl Sync for SurfaceTarget {}

impl HasWindowHandle for SurfaceTarget {
    fn window_handle(&self) -> Result<RawWindowHandleRef<'_>, HandleError> {
        let window = self.0.ok_or(HandleError::Unavailable)?;
        // SAFETY: 同 `AndroidNativeWindow::create_surface`
        Ok(unsafe { RawWindowHandleRef::borrow_raw(RawWindowHandle::AndroidNdk(AndroidNdkWindowHandle::new(window.raw))) })
    }
}

impl HasDisplayHandle for SurfaceTarget {
    fn display_handle(&self) -> Result<DisplayHandle<'_>, HandleError> {
        // SAFETY: `AndroidDisplayHandle` 不含指针
        Ok(unsafe { DisplayHandle::borrow_raw(RawDisplayHandle::Android(AndroidDisplayHandle::new())) })
    }
}

/// 调活动上的一个方法（`aureole` 开头的那几个）
fn call(name: &str, sig: &str, args: &[JValue]) {
    platform::android::with_activity(name, |env, activity| env.call_method(activity, name, sig, args).map(|_| ()));
}

/// 窗口宿主这一半：交渲染帧、外观、软键盘和输入法
pub(super) struct AndroidHostWindow {
    pub input_latency: Option<crate::InputLatency>,
    pub handle: WindowHandle,
    pub native: Rc<AndroidNativeWindow>,
    pub sender: Sender<RenderMsg>,
    pub output: RefCell<OutputState>,
    pub background: Option<Color>,
    pub last_external: Cell<u64>,
    pub surface: Rc<crate::mobile::MobileSurface>,
    pub ime: Cell<Option<ImeRequest>>,
    pub accessibility: super::accessibility::AndroidAccessibility,
}

impl AndroidHostWindow {
    fn output(&self) -> WindowOutput<'_> {
        WindowOutput { state: &self.output, window: &*self.native, handle: self.handle }
    }

    /// 深浅色变了：状态栏、导航栏的图标换深浅，默认的清屏色跟着换
    pub(super) fn apply_appearance(&self, _mode: AppearanceMode, appearance: Appearance) {
        call("aureoleSetDarkBars", "(Z)V", &[JValue::Bool(u8::from(appearance.is_dark()))]);
        if self.background.is_none() {
            let background = crate::title_bar::clear_color(None, platform::WindowMaterial::Opaque);
            let _ = self.sender.send(RenderMsg::Backdrop { transparent: false, background });
        }
    }
}

impl HostWindow for AndroidHostWindow {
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

    /// 输入框得到焦点：按用途弹出对应的软键盘；失去焦点：收起。
    /// 只是插入点挪了（组字、打字时每次都会）不能重启输入法：重启会让系统把正在组的字直接提交
    fn set_ime(&self, ime: Option<ImeRequest>) {
        let previous = self.ime.replace(ime);
        if previous.map(|r| r.purpose) == ime.map(|r| r.purpose) {
            return;
        }
        match ime {
            Some(request) => {
                text().get_or_insert_with(|| EditQueue::new(TextInputSnapshot::default()));
                let (input_type, options) = crate::android_keys::editor_info(request.purpose);
                call("aureoleShowKeyboard", "(II)V", &[JValue::Int(input_type), JValue::Int(options)]);
            }
            None => {
                *text() = None;
                call("aureoleHideKeyboard", "()V", &[]);
            }
        }
    }

    /// 核心要放掉组字（失去焦点、换了输入框）：清掉快照里的组字区，让输入法重新开始
    fn reset_ime(&self) {
        let changed = {
            let mut guard = text();
            match guard.as_mut().and_then(|state| state.snapshot.cleared_composing().map(|next| (state, next))) {
                Some((state, next)) => {
                    *state = EditQueue::new(next);
                    true
                }
                None => false,
            }
        };
        if changed {
            call("aureoleRestartInput", "()V", &[]);
        }
    }

    fn wants_text_input_state(&self) -> bool {
        true
    }

    /// 核心推来输入框此刻的文字和选区：和快照不一样时（应用改了文字、核心的结果和乐观改的不同）更新快照、通知输入法
    fn set_text_input_state(&self, state: Option<&TextInputState>, client_changed: bool) {
        if client_changed {
            // 核心先交文字再设 IME。打开键盘前就必须能读到已有文字，换焦点时旧连接立即失效。
            let snapshot = state.map(TextInputSnapshot::from_core).unwrap_or_default();
            *text() = Some(EditQueue::new(snapshot));
            if self.ime.get().is_some() {
                call("aureoleRestartInput", "()V", &[]);
            }
            return;
        }
        let (changed, selection) = {
            let mut guard = text();
            let Some(current) = guard.as_mut().filter(|q| q.idle()) else { return };
            let Some((next, sync)) = current.snapshot.diff_core(state) else { return };
            current.snapshot = next;
            let s = &current.snapshot;
            let (start, end) = s.composing.as_ref().map_or((-1, -1), |c| (c.start as i32, c.end as i32));
            (sync.text_changed, [s.selection.start as i32, s.selection.end as i32, start, end])
        };
        if changed {
            call("aureoleRestartInput", "()V", &[]);
        } else {
            call("aureoleUpdateSelection", "(IIII)V", &selection.map(JValue::Int));
        }
    }

    fn set_cursor(&self, _cursor: Cursor) {}

    fn accessibility(&self, update: TreeUpdate) {
        self.accessibility.update(update);
    }

    fn begin_drag_out(&self, request: DragOutRequest) {
        static LOGGED: std::sync::Once = std::sync::Once::new();
        LOGGED.call_once(|| tracing::debug!("Android 暂不支持把内容拖到应用外面，已忽略"));
        request.result.set(Some(false));
    }

    fn focus_changed(&self, focused: bool) {
        window::set_focused(self.handle, focused);
    }
}

/// 唯一的窗口：渲染线程、帧时钟、手指
pub(super) struct AndroidOpenWindow {
    pub handle: WindowHandle,
    pub native: Rc<AndroidNativeWindow>,
    pub pacer: RefCell<FramePacer>,
    pub host: Rc<WindowHost<AndroidHostWindow>>,
    pub scope: Scope,
    pub render_thread: RefCell<Option<JoinHandle<()>>>,
    pub touches: RefCell<TouchTracker>,
    pub surface: Rc<crate::mobile::MobileSurface>,
    pub present_mode: render::PresentMode,
    pub max_frame_latency: u32,
    pub max_frame_rate: Cell<Option<f32>>,
}

impl AndroidOpenWindow {
    pub(super) fn shutdown(&self) {
        self.pacer.borrow_mut().stop();
        let _ = self.host.window().sender.send(RenderMsg::Quit);
        if let Some(thread) = self.render_thread.borrow_mut().take() {
            let _ = thread.join();
        }
        self.scope.dispose();
    }
}
