//! AVKit 负责系统窗口和交互。原播放器继续解码，主线程按媒体时钟从同一队列向系统显示层交帧。

mod delegate;
mod frames;

use std::cell::{Cell, RefCell};
use std::ptr::{self, NonNull};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use block2::RcBlock;
use objc2::{DefinedClass, MainThreadMarker, msg_send};
use objc2::rc::{Allocated, Retained};
use objc2::runtime::{AnyClass, AnyObject};
use objc2_foundation::{NSDate, NSTimer};
use objc2_ui_kit::UIView;

use delegate::{Delegate, State};
use frames::Frames;
use crate::engine::Shared;
use crate::{MediaError, Player};

fn failure(why: &str) -> MediaError {
    MediaError::VideoOutput(why.into())
}

pub(crate) fn supported() -> bool {
    let Some(class) = AnyClass::get(c"AVPictureInPictureController") else { return false };
    let Some(layer) = AnyClass::get(c"AVSampleBufferDisplayLayer") else { return false };
    // SAFETY: 只在类存在时查询 AVKit 和 iOS 17 引入的样本渲染器。
    unsafe {
        let supported: bool = msg_send![class, isPictureInPictureSupported];
        supported && msg_send![layer, instancesRespondToSelector: objc2::sel!(sampleBufferRenderer)]
    }
}

struct Driver {
    controller: Retained<AnyObject>,
    delegate: Retained<Delegate>,
    frames: RefCell<Frames>,
    shared: RefCell<Arc<Shared>>,
    since: Instant,
    requested: Cell<bool>,
}

impl Driver {
    fn tick(&self, timer: &NSTimer) {
        let state = self.delegate.ivars();
        let Some(player) = (state.player)() else { return };
        let seeking = player.is_seeking();
        let rate = if player.is_playing() && !player.is_buffering() && !seeking { player.rate() } else { 0.0 };
        let result = self.frames.borrow_mut().update(&self.shared.borrow(), rate);
        let changed = match result {
            Ok(changed) => changed,
            Err(error) => return (state.finish)(Some(error)),
        };
        if !seeking {
            state.complete_skip();
        }
        // 系统暂停后只需低频检查是否有逐帧、跳转或恢复播放。
        if state.started.get() && !seeking && rate == 0.0 {
            timer.setFireDate(&NSDate::dateWithTimeIntervalSinceNow(0.1));
        }
        if !state.started.get() && self.since.elapsed() > Duration::from_secs(5) {
            return (state.finish)(Some(failure("系统未能进入画中画")));
        }
        // SAFETY: 控制器和两个代理都由 Driver 持有。等待首帧就绪，再且仅请求一次。
        unsafe {
            if changed {
                let _: () = msg_send![&*self.controller, invalidatePlaybackState];
            }
            if !self.requested.get() && msg_send![&*self.controller, isPictureInPicturePossible] {
                let ready: bool = msg_send![&*self.frames.borrow().layer, isReadyForDisplay];
                if ready {
                    self.requested.set(true);
                    let _: () = msg_send![&*self.controller, startPictureInPicture];
                }
            }
        }
    }
}

pub(crate) struct Session {
    driver: Rc<Driver>,
    timer: Retained<NSTimer>,
}

impl Session {
    pub(crate) fn new(
        host: &UIView,
        bounds: aureole_core::Rect,
        shared: Arc<Shared>,
        fps: f64,
        player: impl Fn() -> Option<Player> + 'static,
        finish: impl Fn(Option<MediaError>) + 'static,
    ) -> Result<Self, MediaError> {
        let marker = MainThreadMarker::new().ok_or_else(|| failure("请在主线程进入画中画"))?;
        let content = AnyClass::get(c"AVPictureInPictureControllerContentSource").ok_or_else(|| failure("系统没有画中画内容源"))?;
        let class = AnyClass::get(c"AVPictureInPictureController").ok_or_else(|| failure("系统没有画中画控制器"))?;
        super::audio_output::session::activate().map_err(|e| MediaError::AudioDevice(e.into()))?;
        let bounds = if bounds.width > 0.0 && bounds.height > 0.0 { super::route::frame(bounds) } else { host.bounds() };
        let frames = Frames::new(host, bounds)?;
        let delegate = Delegate::new(marker, State {
            player: Box::new(player),
            finish: Rc::new(finish),
            started: Cell::new(false),
            skipping: RefCell::new(None),
        });
        // SAFETY: 内容源使用已挂载的 AVSampleBufferDisplayLayer，代理与显示层的生存期覆盖控制器。
        let controller = unsafe {
            let source: Allocated<AnyObject> = msg_send![content, alloc];
            let source: Retained<AnyObject> = msg_send![source, initWithSampleBufferDisplayLayer: &*frames.layer, playbackDelegate: &*delegate];
            let controller: Allocated<AnyObject> = msg_send![class, alloc];
            let controller: Option<Retained<AnyObject>> = msg_send![controller, initWithContentSource: &*source];
            let controller = controller.ok_or_else(|| failure("无法初始化系统画中画"))?;
            let _: () = msg_send![&*controller, setDelegate: &*delegate];
            controller
        };
        let driver = Rc::new(Driver {
            controller, delegate, frames: RefCell::new(frames), shared: RefCell::new(shared), since: Instant::now(), requested: Cell::new(false),
        });
        let timer = Self::timer(&driver, fps);
        Ok(Self { driver, timer })
    }

    /// 保留系统窗口与代理，更换新条目的帧队列、时间基锚点和取帧频率。
    pub(crate) fn switch_source(&mut self, shared: Arc<Shared>, fps: f64) {
        self.driver.shared.replace(shared);
        self.driver.frames.borrow_mut().reset();
        self.timer.invalidate();
        self.timer = Self::timer(&self.driver, fps);
    }

    fn timer(driver: &Rc<Driver>, fps: f64) -> Retained<NSTimer> {
        // 应用进入后台后原窗口不再绘制。只在画中画期间使用主运行循环，定时器不持有会话。
        let weak = Rc::downgrade(driver);
        let block = RcBlock::new(move |timer: NonNull<NSTimer>| {
            if let Some(driver) = weak.upgrade() {
                // SAFETY: 运行循环在回调期间持有传入的定时器。
                driver.tick(unsafe { timer.as_ref() });
            }
        });
        // SAFETY: 主运行循环复制 block，退出时主动取消定时器。
        unsafe { NSTimer::scheduledTimerWithTimeInterval_repeats_block(1.0 / fps.clamp(24.0, 60.0), true, &block) }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.timer.invalidate();
        self.driver.delegate.ivars().complete_skip();
        // SAFETY: 先撤下弱代理，避免结束回调重入；控制器仍有效。
        unsafe {
            let _: () = msg_send![&*self.driver.controller, setDelegate: ptr::null_mut::<AnyObject>()];
            if self.driver.requested.get() {
                let _: () = msg_send![&*self.driver.controller, stopPictureInPicture];
            }
        }
    }
}
