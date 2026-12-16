//! Windows 的系统集成：系统媒体传输控件（音量浮窗、锁屏上的"正在播放"，键盘和耳机的媒体键），电源请求（播放期间不睡）。
//!
//! 媒体传输控件挂在窗口上（取主线程当前的活动窗口）。按钮的事件在系统的线程上来，投回主线程再交给播放器。

use std::cell::RefCell;

use windows::Foundation::{TimeSpan, TypedEventHandler};
use windows::Media::{
    MediaPlaybackStatus, MediaPlaybackType, PlaybackPositionChangeRequestedEventArgs, SystemMediaTransportControls, SystemMediaTransportControlsButton,
    SystemMediaTransportControlsButtonPressedEventArgs, SystemMediaTransportControlsTimelineProperties,
};
use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND};
use windows::Win32::System::Power::{POWER_REQUEST_TYPE, PowerClearRequest, PowerCreateRequest, PowerRequestDisplayRequired, PowerRequestSystemRequired, PowerSetRequest};
use windows::Win32::System::Threading::{GetCurrentProcessId, POWER_REQUEST_CONTEXT_SIMPLE_STRING, REASON_CONTEXT, REASON_CONTEXT_0};
use windows::Win32::System::WinRT::ISystemMediaTransportControlsInterop;
use windows::Win32::UI::Input::KeyboardAndMouse::GetActiveWindow;
use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};
use windows_core::{HSTRING, PWSTR};

use crate::system::{NowPlayingInfo, RemoteCommand, RemoteHandlers};

/// 播放期间拿着：放视频时屏幕和电脑都不睡，只放声音时只让电脑不睡
pub(crate) struct KeepAwake {
    request: HANDLE,
    kinds: Vec<POWER_REQUEST_TYPE>,
}

impl KeepAwake {
    pub(crate) fn new(video: bool) -> Option<Self> {
        let mut reason: Vec<u16> = (if video { "正在放视频" } else { "正在放声音" }).encode_utf16().chain([0]).collect();
        let context = REASON_CONTEXT { Version: 0, Flags: POWER_REQUEST_CONTEXT_SIMPLE_STRING, Reason: REASON_CONTEXT_0 { SimpleReasonString: PWSTR(reason.as_mut_ptr()) } };
        // SAFETY: 说明文字在这一句里读完（系统复制）
        let request = unsafe { PowerCreateRequest(&context) }.ok()?;
        let kinds = if video { vec![PowerRequestSystemRequired, PowerRequestDisplayRequired] } else { vec![PowerRequestSystemRequired] };
        for kind in &kinds {
            // SAFETY: 请求句柄有效
            let _ = unsafe { PowerSetRequest(request, *kind) };
        }
        Some(Self { request, kinds })
    }
}

impl Drop for KeepAwake {
    fn drop(&mut self) {
        // SAFETY: 请求句柄是 new 里建的，只关一次
        unsafe {
            for kind in &self.kinds {
                let _ = PowerClearRequest(self.request, *kind);
            }
            let _ = CloseHandle(self.request);
        }
    }
}

thread_local! {
    /// 按钮交给谁（主线程上）：系统线程上来的事件投回主线程以后在这里找
    static HANDLERS: RefCell<Option<RemoteHandlers>> = const { RefCell::new(None) };
}

/// 在主线程上处理系统交来的按钮
fn deliver(cmd: RemoteCommand) {
    // 回调可以关闭或切换播放器，先释放 HANDLERS 的借用。
    if let Some(handle) = HANDLERS.with_borrow(|h| h.as_ref().map(|h| h.handle.clone())) {
        handle(cmd);
    }
}

/// 接管了系统的媒体传输控件；丢掉时撤掉事件、清掉显示的信息
pub(crate) struct NowPlayingCenter {
    controls: SystemMediaTransportControls,
    tokens: (i64, i64),
}

/// 这个进程的窗口：主线程上的活动窗口，没有时看前台窗口是不是我们的
fn our_window() -> Option<HWND> {
    // SAFETY: 只是查询窗口
    unsafe {
        let active = GetActiveWindow();
        if !active.is_invalid() {
            return Some(active);
        }
        let front = GetForegroundWindow();
        let mut pid = 0u32;
        GetWindowThreadProcessId(front, Some(&mut pid));
        (pid == GetCurrentProcessId() && !front.is_invalid()).then_some(front)
    }
}

impl NowPlayingCenter {
    pub(crate) fn install(handlers: RemoteHandlers) -> Option<Self> {
        let window = our_window()?;
        let interop = windows_core::factory::<SystemMediaTransportControls, ISystemMediaTransportControlsInterop>().ok()?;
        // SAFETY: 窗口是这个进程的
        let controls: SystemMediaTransportControls = unsafe { interop.GetForWindow(window) }.ok()?;
        let _ = controls.SetIsEnabled(true);
        let _ = controls.SetIsPlayEnabled(true);
        let _ = controls.SetIsPauseEnabled(true);
        let _ = controls.SetIsStopEnabled(true);
        HANDLERS.with_borrow_mut(|h| *h = Some(handlers));
        let sender = aureole_core::main_thread_sender();
        let buttons = sender.clone();
        let pressed = controls
            .ButtonPressed(&TypedEventHandler::<SystemMediaTransportControls, SystemMediaTransportControlsButtonPressedEventArgs>::new(move |_, args| {
                let Some(args) = args.as_ref() else { return Ok(()) };
                let cmd = match args.Button()? {
                    SystemMediaTransportControlsButton::Play => RemoteCommand::Play,
                    SystemMediaTransportControlsButton::Pause => RemoteCommand::Pause,
                    SystemMediaTransportControlsButton::Stop => RemoteCommand::Stop,
                    SystemMediaTransportControlsButton::Next => RemoteCommand::Next,
                    SystemMediaTransportControlsButton::Previous => RemoteCommand::Previous,
                    _ => return Ok(()),
                };
                buttons.send(move || deliver(cmd));
                Ok(())
            }))
            .unwrap_or(0);
        let position = controls
            .PlaybackPositionChangeRequested(&TypedEventHandler::<SystemMediaTransportControls, PlaybackPositionChangeRequestedEventArgs>::new(move |_, args| {
                let Some(args) = args.as_ref() else { return Ok(()) };
                // 100 纳秒为单位
                let secs = args.RequestedPlaybackPosition()?.Duration as f64 / 1e7;
                sender.send(move || deliver(RemoteCommand::SeekTo(secs)));
                Ok(())
            }))
            .unwrap_or(0);
        Some(Self { controls, tokens: (pressed, position) })
    }

    /// 更新显示的标题、时长、位置和播放状态
    pub(crate) fn update(&self, info: &NowPlayingInfo) {
        let c = &self.controls;
        let _ = c.SetIsNextEnabled(info.next);
        let _ = c.SetIsPreviousEnabled(info.previous);
        if let Ok(updater) = c.DisplayUpdater() {
            let _ = updater.SetType(MediaPlaybackType::Music);
            if let Ok(music) = updater.MusicProperties() {
                let _ = music.SetTitle(&HSTRING::from(info.title.as_deref().unwrap_or_default()));
                let _ = music.SetArtist(&HSTRING::from(info.artist.as_deref().unwrap_or_default()));
                let _ = music.SetAlbumTitle(&HSTRING::from(info.album.as_deref().unwrap_or_default()));
            }
            let _ = updater.Update();
        }
        let _ = c.SetPlaybackStatus(if info.playing { MediaPlaybackStatus::Playing } else { MediaPlaybackStatus::Paused });
        if let (Some(duration), Ok(timeline)) = (info.duration, SystemMediaTransportControlsTimelineProperties::new()) {
            let span = |secs: f64| TimeSpan { Duration: (secs * 1e7) as i64 };
            let _ = timeline.SetStartTime(span(0.0));
            let _ = timeline.SetMinSeekTime(span(0.0));
            let _ = timeline.SetEndTime(span(duration));
            let _ = timeline.SetMaxSeekTime(span(duration));
            let _ = timeline.SetPosition(span(info.position));
            let _ = c.UpdateTimelineProperties(&timeline);
        }
    }

    fn clear(&self) {
        if let Ok(updater) = self.controls.DisplayUpdater() {
            let _ = updater.ClearAll();
            let _ = updater.Update();
        }
        let _ = self.controls.SetPlaybackStatus(MediaPlaybackStatus::Closed);
    }
}

impl Drop for NowPlayingCenter {
    fn drop(&mut self) {
        let _ = self.controls.RemoveButtonPressed(self.tokens.0);
        let _ = self.controls.RemovePlaybackPositionChangeRequested(self.tokens.1);
        self.clear();
        let _ = self.controls.SetIsEnabled(false);
        HANDLERS.with_borrow_mut(|h| *h = None);
    }
}
