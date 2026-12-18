//! 相机画面：[`camera_view`] 元素和管它的 [`CameraController`]。
//!
//! 手机上系统的相机预览经框架的原生覆盖层盖在元素的位置上（和手机上的页面视图一样：圆角、透明度、变换对它无效，
//! 框架的浮层压不到它上面）。元素显示出来时开相机，卸载时停（交还相机给别的应用），再显示时重新开。
//! 开着认码时每认出一个码调一次 [`CameraController::on_code`] 的回调（同一个码在 [`CameraController::repeat_after`] 内不重复报）。

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::{Rc, Weak};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use aureole_core::kinds::{AvailableSpace, ElementKind, ElementPlacement, KindHooks, MeasureContext, PaintContext, UnmountContext};
use aureole_core::{Element, Rect};
use reactive::{Signal, signal};

use crate::native;
use crate::scan::{ScannedCode, Scanner};

/// 用哪个相机
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum CameraFacing {
    /// 后面的（扫码、拍东西）
    #[default]
    Back,
    /// 前面的（自拍、视频通话）
    Front,
}

/// 相机此刻怎么样（[`CameraController::status`]）
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub enum CameraStatus {
    /// 还没显示出来，或者正在开（第一次时系统在问用户）
    #[default]
    Idle,
    /// 开着，画面在动
    Running,
    /// 用户没有允许用相机：可以引导用户去系统设置里打开
    Denied,
    /// 这台设备、这个平台用不了（没有相机、模拟器、桌面上、没声明用途或权限）
    Unavailable(String),
    /// 开的时候出错了
    Failed(String),
}

/// 拍照失败（[`CameraController::capture`]）
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum CameraError {
    /// 相机没开着（画面还没显示、用户没允许、设备没有相机）
    NotRunning,
    /// 别的失败
    Failed(String),
}

impl std::fmt::Display for CameraError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotRunning => f.write_str("相机没开着"),
            Self::Failed(reason) => f.write_str(reason),
        }
    }
}

impl std::error::Error for CameraError {}

/// 系统那边交来的事（可能在别的线程上，转回主线程再交给控制器）
#[cfg_attr(not(any(target_os = "ios", target_os = "android")), allow(dead_code))]
pub(crate) enum Event {
    Status(CameraStatus),
    Code(ScannedCode),
    Captured(u64, Result<PathBuf, CameraError>),
}

/// 开相机要的设置
#[derive(Clone, Debug)]
pub(crate) struct Settings {
    pub facing: CameraFacing,
    pub scanner: Option<Scanner>,
    pub torch: bool,
}

type OnCode = Rc<dyn Fn(&ScannedCode)>;

/// 一次拍照：结果和等它的任务
#[derive(Default)]
struct Capture {
    result: Option<Result<PathBuf, CameraError>>,
    waker: Option<std::task::Waker>,
}

impl Capture {
    fn finish(slot: &RefCell<Capture>, result: Result<PathBuf, CameraError>) {
        let waker = {
            let mut capture = slot.borrow_mut();
            capture.result = Some(result);
            capture.waker.take()
        };
        if let Some(waker) = waker {
            waker.wake();
        }
    }
}

struct Inner {
    /// 覆盖层的编号，也是这个相机在系统那边的编号
    id: u64,
    settings: RefCell<Settings>,
    on_code: RefCell<Vec<OnCode>>,
    repeat_after: Cell<Duration>,
    /// 上一个报过的码和报的时间
    last: RefCell<Option<(String, Instant)>>,
    status: Signal<CameraStatus>,
    /// 系统那边开着
    started: Cell<bool>,
    /// 开不了（没允许、没有相机）：下次显示出来以前不再试
    failed: Cell<bool>,
    /// 元素此刻的位置（认码时把画面里的坐标换成元素里的；重新开相机时马上放过去）
    placement: Cell<Option<ElementPlacement>>,
    captures: RefCell<HashMap<u64, Rc<RefCell<Capture>>>>,
    next_capture: Cell<u64>,
}

thread_local! {
    /// 编号 → 控制器（系统那边交来的事按编号找）
    static CAMERAS: RefCell<HashMap<u64, Weak<Inner>>> = RefCell::new(HashMap::new());
}

/// 主线程的收件箱：系统交事来的线程上取不到，建控制器时在主线程上先取好
static MAIN: OnceLock<aureole_core::MainThreadSender> = OnceLock::new();

/// 在主线程上做 `f`（任何线程都能调；系统的回调转回来用）
#[cfg_attr(not(any(target_os = "ios", target_os = "android")), allow(dead_code))]
pub(crate) fn on_main(f: impl FnOnce() + Send + 'static) {
    if let Some(main) = MAIN.get() {
        let _ = main.send(f);
    }
}

/// 把系统那边交来的事转到主线程上，交给编号 `id` 的相机（任何线程都能调）
pub(crate) fn event(id: u64, event: Event) {
    let Some(main) = MAIN.get() else { return };
    let _ = main.send(move || {
        let camera = CAMERAS.with(|cameras| cameras.borrow().get(&id).and_then(Weak::upgrade));
        if let Some(camera) = camera {
            camera.handle(event);
        }
    });
}

/// 元素此刻的位置（认码的回调要把画面里的坐标换到元素里）
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub(crate) fn frame_of(id: u64) -> Option<Rect> {
    CAMERAS.with(|cameras| cameras.borrow().get(&id).and_then(Weak::upgrade)).and_then(|camera| camera.placement.get()).map(|placement| placement.frame)
}

impl Inner {
    fn handle(&self, event: Event) {
        match event {
            Event::Status(status) => {
                if matches!(status, CameraStatus::Denied | CameraStatus::Unavailable(_) | CameraStatus::Failed(_)) {
                    self.failed.set(true);
                    self.release();
                }
                self.status.set(status);
            }
            Event::Code(code) => {
                let repeat = self.last.borrow().as_ref().is_some_and(|(text, at)| *text == code.text && at.elapsed() < self.repeat_after.get());
                if repeat {
                    return;
                }
                *self.last.borrow_mut() = Some((code.text.clone(), Instant::now()));
                let handlers = self.on_code.borrow().clone();
                for handler in handlers {
                    handler(&code);
                }
            }
            Event::Captured(token, result) => {
                let slot = self.captures.borrow_mut().remove(&token);
                if let Some(slot) = slot {
                    Capture::finish(&slot, result);
                }
            }
        }
    }

    /// 开相机（元素显示出来时，在元素树更新的当中：不写信号）
    fn start(&self) {
        if !self.failed.get() && !self.started.replace(true) {
            native::start(self.id, self.settings.borrow().clone());
            // 换相机时元素没挪，不会再报位置：按上次的放过去
            if let Some(placement) = self.placement.get() {
                native::place(self.id, placement.frame, placement.visible);
            }
        }
    }

    /// 停相机、状态回到空闲（元素卸载时，在元素树更新的当中：状态经主线程的信箱改）
    fn stop(&self) {
        if self.release() {
            event(self.id, Event::Status(CameraStatus::Idle));
        }
    }

    /// 停相机，等着的拍照都结束；返回本来开没开着
    fn release(&self) -> bool {
        if !self.started.replace(false) {
            return false;
        }
        native::stop(self.id);
        let waiting: Vec<_> = self.captures.borrow_mut().drain().map(|(_, slot)| slot).collect();
        for slot in waiting {
            Capture::finish(&slot, Err(CameraError::NotRunning));
        }
        true
    }
}

impl Drop for Inner {
    fn drop(&mut self) {
        if self.started.get() {
            native::stop(self.id);
        }
        CAMERAS.with(|cameras| cameras.borrow_mut().remove(&self.id));
    }
}

/// 管一个相机画面：用哪个相机、认不认码、手电筒、拍照、此刻的状态。克隆的是同一个相机。在主线程上用
///
/// ```no_run
/// use aureole::prelude::*;
/// use aureole_camera::{CameraController, CameraStatus, CodeFormat, Scanner, camera_view};
///
/// let camera = CameraController::new()
///     .scan(Scanner::new().formats(&[CodeFormat::QrCode]))
///     .on_code(|code| println!("扫到：{}", code.text));
/// let status = camera.status();
/// column()
///     .child(camera_view(&camera).size(pct(100), 320))
///     .child(text(move || match status.get() {
///         CameraStatus::Denied => "去系统设置里允许用相机".into(),
///         CameraStatus::Unavailable(reason) => reason,
///         _ => String::new(),
///     }));
/// ```
#[derive(Clone)]
pub struct CameraController {
    inner: Rc<Inner>,
}

impl Default for CameraController {
    fn default() -> Self {
        Self::new()
    }
}

impl CameraController {
    /// 后面的相机，不认码，同一个码两秒内不重复报
    pub fn new() -> Self {
        MAIN.get_or_init(aureole_core::main_thread_sender);
        let inner = Rc::new(Inner {
            id: native::next_id(),
            settings: RefCell::new(Settings { facing: CameraFacing::Back, scanner: None, torch: false }),
            on_code: RefCell::new(Vec::new()),
            repeat_after: Cell::new(Duration::from_secs(2)),
            last: RefCell::new(None),
            status: signal(CameraStatus::Idle),
            started: Cell::new(false),
            failed: Cell::new(false),
            placement: Cell::new(None),
            captures: RefCell::new(HashMap::new()),
            next_capture: Cell::new(1),
        });
        CAMERAS.with(|cameras| cameras.borrow_mut().insert(inner.id, Rc::downgrade(&inner)));
        Self { inner }
    }

    /// 用哪个相机（显示出来以前设；显示以后换用 [`CameraController::set_facing`]）
    pub fn facing(self, facing: CameraFacing) -> Self {
        self.inner.settings.borrow_mut().facing = facing;
        self
    }

    /// 边看边认码，按 `scanner` 的设置认哪几种（显示出来以前设）
    pub fn scan(self, scanner: Scanner) -> Self {
        self.inner.settings.borrow_mut().scanner = Some(scanner);
        self
    }

    /// 认出一个码时调用（主线程上）；可以加几个
    pub fn on_code(self, f: impl Fn(&ScannedCode) + 'static) -> Self {
        self.inner.on_code.borrow_mut().push(Rc::new(f));
        self
    }

    /// 同一个码隔多久再报一次（对着一个码时一秒好几帧都认得出来）；默认两秒
    pub fn repeat_after(self, interval: Duration) -> Self {
        self.inner.repeat_after.set(interval);
        self
    }

    /// 此刻的状态：界面上按它显示"去设置里允许""这台设备没有相机"
    pub fn status(&self) -> Signal<CameraStatus> {
        self.inner.status
    }

    /// 开着时换相机（前后），画面跟着换
    pub fn set_facing(&self, facing: CameraFacing) {
        let changed = std::mem::replace(&mut self.inner.settings.borrow_mut().facing, facing) != facing;
        if changed && self.inner.started.get() {
            self.inner.stop();
            self.inner.start();
        }
    }

    /// 开、关手电筒（后面的相机有闪光灯时）
    pub fn set_torch(&self, on: bool) {
        self.inner.settings.borrow_mut().torch = on;
        if self.inner.started.get() {
            native::set_torch(self.inner.id, on);
        }
    }

    /// 拍一张照片，存成 JPEG 放在应用的临时目录里，交回路径。相机要开着（画面显示出来、用户允许了）
    pub async fn capture(&self) -> Result<PathBuf, CameraError> {
        if self.inner.status.get_untracked() != CameraStatus::Running {
            return Err(CameraError::NotRunning);
        }
        let token = self.inner.next_capture.replace(self.inner.next_capture.get() + 1);
        let slot = Rc::new(RefCell::new(Capture::default()));
        self.inner.captures.borrow_mut().insert(token, slot.clone());
        native::capture(self.inner.id, token);
        std::future::poll_fn(move |cx| {
            let mut capture = slot.borrow_mut();
            match capture.result.take() {
                Some(result) => std::task::Poll::Ready(result),
                None => {
                    capture.waker = Some(cx.waker().clone());
                    std::task::Poll::Pending
                }
            }
        })
        .await
    }
}

/// 元素默认的大小（没设大小时）
const DEFAULT_SIZE: [f32; 2] = [320.0, 240.0];

struct CameraView {
    camera: Rc<Inner>,
}

impl ElementKind for CameraView {
    fn name(&self) -> &'static str {
        "camera_view"
    }

    fn hooks(&self) -> KindHooks {
        KindHooks::PLACEMENT
    }

    fn measure(&mut self, _: &mut MeasureContext, known: [Option<f32>; 2], _: [AvailableSpace; 2]) -> [f32; 2] {
        [known[0].unwrap_or(DEFAULT_SIZE[0]), known[1].unwrap_or(DEFAULT_SIZE[1])]
    }

    /// 系统的画面盖在上面，框架这边不画
    fn paint(&mut self, _cx: &mut PaintContext) {}

    fn placed(&mut self, placement: ElementPlacement) {
        let first = self.camera.placement.replace(Some(placement)).is_none() || !self.camera.started.get();
        if placement.visible.is_some() && first {
            // 开的时候按此刻的位置放好
            self.camera.start();
        } else if self.camera.started.get() {
            native::place(self.camera.id, placement.frame, placement.visible);
        }
    }

    /// 卸载时停，交还相机；再显示出来时重新试
    fn unmount(&mut self, _cx: &mut UnmountContext) {
        self.camera.stop();
        self.camera.failed.set(false);
        self.camera.placement.set(None);
    }
}

/// 显示 `controller` 的相机画面的元素：手机上是盖在元素位置上的系统相机预览（见模块说明）。
/// 桌面上没有相机画面，`status` 是 [`CameraStatus::Unavailable`]
pub fn camera_view(controller: &CameraController) -> Element {
    Element::from_kind(CameraView { camera: controller.inner.clone() })
}
