//! 移动窗口的表面恢复。系统前后台和原生绘制表面的生存期不一定同步。
use std::cell::Cell;
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Default)]
enum Surface {
    #[default]
    Ready,
    Detached,
    Retry { at: Instant, attempt: usize },
}

#[derive(Default)]
pub(crate) struct MobileSurface {
    state: Cell<Surface>,
    background: Cell<Option<bool>>,
    inactive: Cell<bool>,
    // Android 窗口焦点独立于 Activity 的暂停和恢复，系统弹窗不会总触发 onPause。
    #[cfg(target_os = "android")]
    blurred: Cell<bool>,
}

impl MobileSurface {
    pub(crate) fn background(&self) -> bool {
        self.background.get() == Some(true)
    }

    fn interactive(&self) -> bool {
        #[cfg(target_os = "android")]
        if self.blurred.get() { return false; }
        !self.inactive.get()
    }

    /// 窗口与 Activity 的回调顺序不固定，只在有效焦点发生变化时发出通知。
    pub(crate) fn set_active(&self, active: bool) -> bool {
        let before = self.interactive();
        self.inactive.set(!active);
        before != self.interactive()
    }

    #[cfg(target_os = "android")]
    pub(crate) fn set_focused(&self, focused: bool) -> bool {
        let before = self.interactive();
        self.blurred.set(!focused);
        before != self.interactive()
    }

    pub(crate) fn accepts_input(&self) -> bool {
        self.interactive() && !self.background() && !self.suspended()
    }

    /// 过滤重复通知。切后台后旧表面的重试截止时间立即失效。
    pub(crate) fn transition(&self, background: bool) -> bool {
        if self.background.replace(Some(background)) == Some(background) { return false; }
        if background && matches!(self.state.get(), Surface::Retry { .. }) {
            self.state.set(Surface::Detached);
        }
        true
    }

    pub(crate) fn suspended(&self) -> bool {
        !matches!(self.state.get(), Surface::Ready)
    }

    /// 返回是否需要向渲染线程发出一次暂停请求。
    pub(crate) fn detach(&self) -> bool {
        matches!(self.state.replace(Surface::Detached), Surface::Ready)
    }

    pub(crate) fn deadline(&self) -> Option<Instant> {
        match self.state.get() {
            Surface::Retry { at, .. } if !self.background() => Some(at),
            _ => None,
        }
    }

    /// 创建、配置并把新表面交给渲染线程都成功，才恢复显示时钟。
    pub(crate) fn restore(&self, now: Instant, install: impl FnOnce() -> bool) -> bool {
        if self.background() || !self.suspended() {
            return false;
        }
        let attempt = match self.state.get() {
            Surface::Retry { at, .. } if now < at => return false,
            Surface::Retry { attempt, .. } => attempt,
            _ => 0,
        };
        if install() {
            self.state.set(Surface::Ready);
            return true;
        }
        // 系统可能在图层准备好之前发送前台事件。耗尽重试后等下次有效的表面或前台事件。
        if let Some(&ms) = [32, 100, 250, 500, 1000].get(attempt) {
            self.state.set(Surface::Retry { at: now + Duration::from_millis(ms), attempt: attempt + 1 });
        } else {
            self.state.set(Surface::Detached);
            tracing::error!("多次重建绘制表面失败，等待系统重新提供表面");
        }
        false
    }
}

// Android 的 SurfaceHolder 每次创建都会分配递增编号。同代可调尺寸，销毁后不可重装。
#[cfg(target_os = "android")]
#[derive(Default)]
pub(crate) struct SurfaceGeneration {
    last: i64,
    live: bool,
}

#[cfg(target_os = "android")]
impl SurfaceGeneration {
    pub(crate) fn accept(&mut self, id: i64) -> bool {
        if id <= 0 || id < self.last || (id == self.last && !self.live) { return false; }
        self.last = id;
        self.live = true;
        true
    }

    pub(crate) fn destroy(&mut self, id: i64) {
        if id >= self.last {
            self.last = id;
            self.live = false;
        }
    }
}

/// 系统只在物理边距变化时才保证重新通知。缩放变化时仍须重算逻辑边距。
#[cfg(target_os = "android")]
pub(crate) fn logical_insets((safe, keyboard): ([f32; 4], f32), scale: f32) -> (aureole_core::Insets, f32) {
    let logical = |px: f32| if px.is_finite() { (px / scale).max(0.) } else { 0. };
    let [top, right, bottom, left] = safe.map(logical);
    (aureole_core::Insets { top, right, bottom, left }, logical(keyboard))
}

#[cfg(any(target_os = "ios", target_os = "android"))]
pub(crate) fn install(
    native: &dyn crate::native_window::NativeWindow,
    shared: &crate::session::SharedGpu,
    extended: bool,
    present_mode: render::PresentMode,
    latency: u32,
    sender: &std::sync::mpsc::Sender<crate::render_thread::RenderMsg>,
) -> bool {
    use crate::render_thread::{self, RenderMsg};
    let Some(gpu) = shared.gpu() else { return false };
    let viewport = crate::native_window::physical_viewport(native.inner_size(), native.scale_factor());
    let surface = match native.create_surface(shared.instance()) {
        Ok(surface) => surface,
        Err(error) => {
            tracing::warn!("重建绘制表面失败：{error}");
            return false;
        }
    };
    let caps = surface.get_capabilities(&gpu.adapter);
    let Some(config) = render_thread::surface_config(&caps, viewport, extended, false, present_mode, latency) else { return false };
    // iOS 要在主线程配置 CAMetalLayer。
    render_thread::configure(&surface, &gpu.device, &config);
    sender.send(RenderMsg::Resume { surface, caps, config, viewport }).is_ok()
}

/// 单窗口宿主的场景归属。UIKit 可以先接入新场景，再送达上个场景的失活通知。
/// 只比较对象身份，不保留旧场景，也不通过编号访问对象。
#[cfg(target_os = "ios")]
pub(crate) struct SceneBinding(Cell<Option<usize>>);

#[cfg(target_os = "ios")]
impl SceneBinding {
    pub(crate) fn new(scene: usize) -> Self {
        Self(Cell::new(Some(scene)))
    }

    pub(crate) fn owns(&self, scene: usize) -> bool {
        self.0.get() == Some(scene)
    }

    pub(crate) fn disconnect(&self, scene: usize) -> bool {
        if !self.owns(scene) { return false; }
        self.0.set(None);
        true
    }

    pub(crate) fn reconnect(&self, scene: usize) -> bool {
        if self.0.get().is_some() { return false; }
        self.0.set(Some(scene));
        true
    }
}
