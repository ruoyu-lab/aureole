//! AVKit 的播放命令仍交给 Player，进度条使用原时间轴。每个跳转完成块恰好调用一次。

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use block2::{DynBlock, RcBlock};
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send};
use objc2::runtime::AnyObject;
use objc2_core_media::{CMTime, CMTimeRange, CMVideoDimensions, kCMTimePositiveInfinity};
use objc2_foundation::{NSError, NSObject, NSObjectProtocol};

use crate::platform::apple::video_toolbox::cm_time;
use crate::{MediaError, MediaTime, Player};

pub(super) struct State {
    pub player: Box<dyn Fn() -> Option<Player>>,
    pub finish: Rc<dyn Fn(Option<MediaError>)>,
    pub started: Cell<bool>,
    pub skipping: RefCell<Option<RcBlock<dyn Fn()>>>,
}

impl State {
    pub fn complete_skip(&self) {
        let done = self.skipping.take();
        if let Some(done) = done {
            done.call(());
        }
    }
}

define_class!(
    // SAFETY: AVKit 的两个画中画代理均在主线程回调。方法签名对应 AVPictureInPictureControllerDelegate
    // 和 AVPictureInPictureSampleBufferPlaybackDelegate，实例变量通过 set_ivars 初始化。
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = State]
    #[name = "AureolePictureInPictureDelegate"]
    pub(super) struct Delegate;

    unsafe impl NSObjectProtocol for Delegate {}

    impl Delegate {
        #[unsafe(method(pictureInPictureControllerDidStartPictureInPicture:))]
        fn started(&self, _: &AnyObject) {
            self.ivars().started.set(true);
        }

        #[unsafe(method(pictureInPictureControllerDidStopPictureInPicture:))]
        fn stopped(&self, _: &AnyObject) {
            let finish = self.ivars().finish.clone();
            finish(None);
        }

        #[unsafe(method(pictureInPictureController:failedToStartPictureInPictureWithError:))]
        fn failed(&self, _: &AnyObject, error: &NSError) {
            let finish = self.ivars().finish.clone();
            finish(Some(MediaError::VideoOutput(error.localizedDescription().to_string().into())));
        }

        #[unsafe(method(pictureInPictureController:restoreUserInterfaceForPictureInPictureStopWithCompletionHandler:))]
        fn restore(&self, _: &AnyObject, done: &DynBlock<dyn Fn(objc2::runtime::Bool)>) {
            done.call((objc2::runtime::Bool::new((self.ivars().player)().is_some()),));
        }

        #[unsafe(method(pictureInPictureController:setPlaying:))]
        fn playing(&self, _: &AnyObject, playing: bool) {
            if let Some(player) = (self.ivars().player)() {
                if playing { player.play() } else { player.pause() }
            }
        }

        #[unsafe(method(pictureInPictureControllerTimeRangeForPlayback:))]
        fn range(&self, _: &AnyObject) -> CMTimeRange {
            let duration = (self.ivars().player)().and_then(|p| p.duration());
            // SAFETY: 系统的不可变常量，未知时长的媒体按直播处理。
            let duration = duration.map_or_else(|| unsafe { kCMTimePositiveInfinity }, |d| cm_time(d.into()));
            CMTimeRange { start: cm_time(MediaTime::ZERO), duration }
        }

        #[unsafe(method(pictureInPictureControllerIsPlaybackPaused:))]
        fn paused(&self, _: &AnyObject) -> bool {
            (self.ivars().player)().is_none_or(|p| !p.is_playing())
        }

        #[unsafe(method(pictureInPictureController:didTransitionToRenderSize:))]
        fn resized(&self, _: &AnyObject, _: CMVideoDimensions) {}

        #[unsafe(method(pictureInPictureController:skipByInterval:completionHandler:))]
        fn skip(&self, _: &AnyObject, interval: CMTime, done: &DynBlock<dyn Fn()>) {
            let state = self.ivars();
            state.complete_skip();
            if let Some(player) = (state.player)() && interval.timescale > 0 {
                let target = MediaTime::from(player.position()) + MediaTime::from_rational(interval.value, interval.timescale as u32);
                state.skipping.replace(Some(done.copy()));
                player.seek(target.to_duration());
            } else {
                done.call(());
            }
        }
    }
);

impl Delegate {
    pub fn new(marker: MainThreadMarker, state: State) -> objc2::rc::Retained<Self> {
        let this = Self::alloc(marker).set_ivars(state);
        // SAFETY: NSObject 的无参数初始化方法。
        unsafe { msg_send![super(this), init] }
    }
}
