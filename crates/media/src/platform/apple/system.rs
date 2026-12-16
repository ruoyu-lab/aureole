//! macOS、iOS 的系统集成："正在播放"（控制中心、锁屏、耳机和键盘的媒体键）和播放期间不让屏幕、电脑睡着。都在主线程上用。
//!
//! iOS 上的防休眠只管屏幕（放视频时关掉自动锁屏）：只放声音时锁屏照常，声音能不能接着响由应用的后台模式决定。

use std::ptr::NonNull;

use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
#[cfg(target_os = "macos")]
use objc2::runtime::{NSObjectProtocol, ProtocolObject};
use objc2_foundation::{NSDictionary, NSNumber, NSString};
#[cfg(target_os = "macos")]
use objc2_foundation::{NSActivityOptions, NSProcessInfo};
use objc2_media_player::{
    MPChangePlaybackPositionCommandEvent, MPMediaItemPropertyAlbumTitle, MPMediaItemPropertyArtist, MPMediaItemPropertyPlaybackDuration,
    MPMediaItemPropertyTitle, MPNowPlayingInfoCenter, MPNowPlayingInfoPropertyElapsedPlaybackTime, MPNowPlayingInfoPropertyPlaybackRate,
    MPRemoteCommand, MPRemoteCommandCenter, MPRemoteCommandEvent, MPRemoteCommandHandlerStatus,
};

#[cfg(target_os = "macos")]
use objc2_media_player::MPNowPlayingPlaybackState;

use crate::system::{NowPlayingInfo, RemoteCommand, RemoteHandlers};

/// 播放期间拿着：放视频时屏幕和电脑都不睡，只放声音时屏幕可以暗、电脑不睡
#[cfg(target_os = "macos")]
pub(crate) struct KeepAwake(Retained<ProtocolObject<dyn NSObjectProtocol>>);

#[cfg(target_os = "macos")]
impl KeepAwake {
    pub(crate) fn new(video: bool) -> Option<Self> {
        let options = if video {
            NSActivityOptions::IdleDisplaySleepDisabled | NSActivityOptions::IdleSystemSleepDisabled
        } else {
            NSActivityOptions::IdleSystemSleepDisabled
        };
        let reason = NSString::from_str(if video { "正在放视频" } else { "正在放声音" });
        Some(Self(NSProcessInfo::processInfo().beginActivityWithOptions_reason(options, &reason)))
    }
}

#[cfg(target_os = "macos")]
impl Drop for KeepAwake {
    fn drop(&mut self) {
        // SAFETY: 这个对象是 beginActivity 交出来的
        unsafe { NSProcessInfo::processInfo().endActivity(&self.0) };
    }
}

/// iOS：放视频期间关掉自动锁屏（几个播放器一起放时数着，最后一个停下才打开）；只放声音时不管
#[cfg(target_os = "ios")]
pub(crate) struct KeepAwake {
    video: bool,
}

#[cfg(target_os = "ios")]
thread_local! {
    static AWAKE_VIDEOS: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

#[cfg(target_os = "ios")]
fn set_idle_timer_disabled(disabled: bool) {
    let Some(mtm) = objc2::MainThreadMarker::new() else { return };
    objc2_ui_kit::UIApplication::sharedApplication(mtm).setIdleTimerDisabled(disabled);
}

#[cfg(target_os = "ios")]
impl KeepAwake {
    pub(crate) fn new(video: bool) -> Option<Self> {
        if video && AWAKE_VIDEOS.replace(AWAKE_VIDEOS.get() + 1) == 0 {
            set_idle_timer_disabled(true);
        }
        Some(Self { video })
    }
}

#[cfg(target_os = "ios")]
impl Drop for KeepAwake {
    fn drop(&mut self) {
        if self.video {
            let left = AWAKE_VIDEOS.get().saturating_sub(1);
            AWAKE_VIDEOS.set(left);
            if left == 0 {
                set_idle_timer_disabled(false);
            }
        }
    }
}

/// 接管了系统的"正在播放"：媒体键、控制中心的按钮交给 `handlers`。丢掉时撤掉按钮、清掉信息
pub(crate) struct NowPlayingCenter {
    targets: Vec<(Retained<MPRemoteCommand>, Retained<AnyObject>)>,
}

impl NowPlayingCenter {
    pub(crate) fn install(handlers: RemoteHandlers) -> Option<Self> {
        // SAFETY: 系统的单例；按钮的回调在主线程上调用（和我们用它的线程一样）
        let center = unsafe { MPRemoteCommandCenter::sharedCommandCenter() };
        let mut targets = Vec::new();
        let mut add = |command: Retained<MPRemoteCommand>, enabled: bool, make: fn(NonNull<MPRemoteCommandEvent>) -> Option<RemoteCommand>| {
            // SAFETY: 普通的属性设置
            unsafe { command.setEnabled(enabled) };
            let handle = handlers.handle.clone();
            let block = RcBlock::new(move |event: NonNull<MPRemoteCommandEvent>| match make(event) {
                Some(cmd) if handle(cmd) => MPRemoteCommandHandlerStatus::Success,
                _ => MPRemoteCommandHandlerStatus::CommandFailed,
            });
            // SAFETY: 回调只在主线程上调用；返回的对象留着，撤掉时用
            let target = unsafe { command.addTargetWithHandler(&block) };
            targets.push((command, target));
        };
        // SAFETY: 取系统的按钮对象
        unsafe {
            add(center.playCommand(), true, |_| Some(RemoteCommand::Play));
            add(center.pauseCommand(), true, |_| Some(RemoteCommand::Pause));
            add(center.togglePlayPauseCommand(), true, |_| Some(RemoteCommand::Toggle));
            add(center.stopCommand(), true, |_| Some(RemoteCommand::Stop));
            add(center.nextTrackCommand(), false, |_| Some(RemoteCommand::Next));
            add(center.previousTrackCommand(), false, |_| Some(RemoteCommand::Previous));
            add(Retained::into_super(center.changePlaybackPositionCommand()), true, |event| {
                // 这个按钮交来的事件就是"改播放位置"的事件；读它的属性
                let event = event.cast::<MPChangePlaybackPositionCommandEvent>().as_ref();
                Some(RemoteCommand::SeekTo(event.positionTime()))
            });
        }
        Some(Self { targets })
    }

    /// 更新控制中心里显示的标题、时长、位置和播放状态
    pub(crate) fn update(&self, info: &NowPlayingInfo) {
        let mut keys: Vec<&NSString> = Vec::new();
        let mut values: Vec<Retained<AnyObject>> = Vec::new();
        let mut put = |key: &'static NSString, value: Retained<AnyObject>| {
            keys.push(key);
            values.push(value);
        };
        let text = |s: &str| Retained::into_super(Retained::into_super(NSString::from_str(s)));
        let number = |n: f64| Retained::into_super(Retained::into_super(Retained::into_super(NSNumber::new_f64(n))));
        // SAFETY: 系统的常量字符串
        unsafe {
            if let Some(title) = &info.title {
                put(MPMediaItemPropertyTitle, text(title));
            }
            if let Some(artist) = &info.artist {
                put(MPMediaItemPropertyArtist, text(artist));
            }
            if let Some(album) = &info.album {
                put(MPMediaItemPropertyAlbumTitle, text(album));
            }
            if let Some(duration) = info.duration {
                put(MPMediaItemPropertyPlaybackDuration, number(duration));
            }
            put(MPNowPlayingInfoPropertyElapsedPlaybackTime, number(info.position));
            put(MPNowPlayingInfoPropertyPlaybackRate, number(if info.playing { info.rate } else { 0.0 }));
        }
        let dictionary = NSDictionary::from_retained_objects(&keys, &values);
        // SAFETY: 系统的单例；字典里的值类型是它认的（字符串、数字）
        unsafe {
            let commands = MPRemoteCommandCenter::sharedCommandCenter();
            commands.nextTrackCommand().setEnabled(info.next);
            commands.previousTrackCommand().setEnabled(info.previous);
            let center = MPNowPlayingInfoCenter::defaultCenter();
            center.setNowPlayingInfo(Some(&dictionary));
            // 播放状态只有 macOS 有；iOS 按信息里的速度（停着是零）判断
            #[cfg(target_os = "macos")]
            center.setPlaybackState(if info.playing { MPNowPlayingPlaybackState::Playing } else { MPNowPlayingPlaybackState::Paused });
        }
    }

    /// 清掉显示的信息（不占了）
    fn clear(&self) {
        // SAFETY: 系统的单例
        unsafe {
            let center = MPNowPlayingInfoCenter::defaultCenter();
            center.setNowPlayingInfo(None);
            #[cfg(target_os = "macos")]
            center.setPlaybackState(MPNowPlayingPlaybackState::Stopped);
        }
    }
}

impl Drop for NowPlayingCenter {
    fn drop(&mut self) {
        for (command, target) in self.targets.drain(..) {
            // SAFETY: `target` 是这个按钮的 addTargetWithHandler 交出来的
            unsafe { command.removeTarget(Some(&target)) };
        }
        self.clear();
    }
}
