//! 画面输出只转移取帧权。窗口和系统回调都带着本次输出的编号，晚到的关闭不能打断下一次输出。

#[cfg(not(target_os = "ios"))]
mod desktop;

use std::cell::Cell;
use std::rc::Rc;

use aureole_core::DisplayInfo;
use reactive::{Signal, signal, untracked};
use runtime::WindowHandle;

use super::Player;
use crate::MediaError;

/// 画面的去向。声音、播放进度、解码器和字幕选择仍归原来的 [`Player`]。
#[derive(Clone, Debug, Default, PartialEq)]
pub enum VideoOutput {
    /// 播放器原来的画面元素，包含它的全屏模式
    #[default]
    Inline,
    /// 桌面置顶小窗，或 iOS 的系统画中画
    PictureInPicture,
    /// 已连接的另一块显示器（包括系统已连接为扩展显示器的无线屏幕）
    Display(DisplayInfo),
}

impl VideoOutput {
    /// 适合显示在选择菜单里的名字
    pub fn label(&self) -> String {
        match self {
            Self::Inline => "本窗口".into(),
            Self::PictureInPicture => "画中画".into(),
            Self::Display(d) if !d.name.is_empty() => d.name.clone(),
            Self::Display(d) => format!("显示器 {:.0} × {:.0}", d.size[0], d.size[1]),
        }
    }
}

#[derive(Clone, Copy)]
struct Host {
    window: WindowHandle,
    fullscreen: Signal<bool>,
    #[cfg(not(target_os = "ios"))]
    subtitles: bool,
}

pub(super) struct Outputs {
    host: Cell<Option<Host>>,
    serial: Cell<u64>,
    video: Signal<VideoOutput>,
    error: Signal<Option<MediaError>>,
    #[cfg(not(target_os = "ios"))]
    window: Cell<Option<WindowHandle>>,
    #[cfg(not(target_os = "ios"))]
    mounted: Cell<bool>,
    #[cfg(target_os = "ios")]
    bounds: Cell<aureole_core::Rect>,
    #[cfg(target_os = "ios")]
    pip: std::cell::RefCell<Option<crate::platform::apple::pip::Session>>,
}

impl Outputs {
    pub(super) fn new() -> Self {
        Self {
            host: Cell::new(None),
            serial: Cell::new(0),
            video: signal(VideoOutput::Inline),
            error: signal(None),
            #[cfg(not(target_os = "ios"))]
            window: Cell::new(None),
            #[cfg(not(target_os = "ios"))]
            mounted: Cell::new(false),
            #[cfg(target_os = "ios")]
            bounds: Cell::default(),
            #[cfg(target_os = "ios")]
            pip: std::cell::RefCell::new(None),
        }
    }

    fn release(&self) {
        self.serial.set(self.serial.get().wrapping_add(1));
        #[cfg(not(target_os = "ios"))]
        if let Some(window) = self.window.take() && window.is_open() {
            window.close();
        }
        #[cfg(target_os = "ios")]
        let _old = self.pip.take();
    }

    pub(super) fn reset(&self) {
        self.release();
        self.video.set_if_changed(VideoOutput::Inline);
        self.error.set_if_changed(None);
    }

    /// 队列内换源时保留挂载的窗口，等新条目报告轨道后决定是否收回画面。
    pub(super) fn switch_item(&self, keep: bool) {
        if !keep { self.reset(); }
        else { self.error.set_if_changed(None); }
    }

    pub(super) fn clear_audio_error(&self) {
        if matches!(self.error.get_untracked(), Some(MediaError::AudioDevice(_))) {
            self.error.set(None);
        }
    }

    pub(super) fn fail(&self, error: MediaError) {
        tracing::warn!("{error}");
        self.error.set(Some(error));
    }
}

impl Player {
    pub(super) fn connect_video_output(&self, info: &crate::SourceInfo) {
        if !info.has_video() { self.inner.outputs.reset(); }
        #[cfg(target_os = "ios")]
        if let Some(pip) = self.inner.outputs.pip.borrow_mut().as_mut()
            && let Some(shared) = self.inner.current.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone()
        {
            pip.switch_source(shared, info.frame_rate.filter(|v| v.is_finite()).unwrap_or(30.0));
        }
    }

    /// 当前画面输出。用户关掉小窗或外屏断开时自动变回 [`VideoOutput::Inline`]。
    pub fn video_output(&self) -> VideoOutput {
        self.inner.outputs.video.get()
    }

    /// 此刻可选的画面输出。设备列表是快照，建议在打开菜单时查询。未挂载画面或没有视频时为空。
    pub fn video_outputs(&self) -> Vec<VideoOutput> {
        let Some(host) = self.inner.outputs.host.get() else { return Vec::new() };
        if !host.window.is_open() || !self.inner.info.with(|i| i.as_ref().is_some_and(|i| i.has_video())) {
            return Vec::new();
        }
        #[cfg(not(target_os = "ios"))]
        { desktop::available(host.window) }
        #[cfg(target_os = "ios")]
        {
            let mut outputs = vec![VideoOutput::Inline];
            if crate::platform::apple::pip::supported() {
                outputs.push(VideoOutput::PictureInPicture);
            }
            outputs
        }
    }

    /// 转移画面，不重新打开媒体。传入 [`VideoOutput::Inline`] 收回。
    /// 返回成功表示已提交请求，异步失败时自动收回并写入 [`Self::output_error`]。
    pub fn set_video_output(&self, target: VideoOutput) -> Result<(), MediaError> {
        untracked(|| {
            let out = &self.inner.outputs;
            if target == VideoOutput::Inline {
                out.reset();
                return Ok(());
            }
            if out.video.get_untracked() == target {
                return Ok(());
            }
            if !self.video_outputs().contains(&target) {
                return Err(MediaError::VideoOutput("没有挂载视频画面或目标设备不可用".into()));
            }
            let host = out.host.get().ok_or_else(|| MediaError::VideoOutput("请先挂载画面元素".into()))?;
            let serial = out.serial.get().wrapping_add(1);
            #[cfg(not(target_os = "ios"))]
            let session = self.open_output_window(host, serial, &target);
            #[cfg(target_os = "ios")]
            let session = self.open_system_pip(host, serial)?;
            out.release();
            #[cfg(not(target_os = "ios"))]
            {
                out.mounted.set(false);
                out.window.set(Some(session));
            }
            #[cfg(target_os = "ios")]
            out.pip.replace(Some(session));
            reactive::batch(|| {
                out.error.set(None);
                host.fullscreen.set(false);
                out.video.set(target);
            });
            Ok(())
        })
    }

    /// 当前指定给本次播放的输出设备。`None` 跟随系统默认，队列内切换时沿用，重新打开队列或关闭时重置。
    pub fn audio_device(&self) -> Option<crate::AudioDevice> {
        self.inner.device.get()
    }

    /// 将声音切到 [`crate::audio_devices`] 中的一个端点，`None` 回到系统默认。
    /// 在播放线程上打开新设备，成功后 [`Self::audio_device`] 更新。失败保留原输出并报告 [`Self::output_error`]。
    pub fn set_audio_device(&self, device: Option<crate::AudioDevice>) {
        self.inner.outputs.clear_audio_error();
        self.send(crate::engine::session::Command::Device(device));
    }

    /// 最近一次输出设备的非致命错误。读取时会订阅变化，原播放状态由 [`Self::state`] 报告。
    pub fn output_error(&self) -> Option<MediaError> {
        self.inner.outputs.error.get()
    }

    pub(crate) fn return_video(&self) {
        self.inner.outputs.reset();
        if let Some(host) = self.inner.outputs.host.get() {
            host.window.focus();
        }
    }

    pub(crate) fn report_output_error(&self, error: MediaError) {
        self.inner.outputs.fail(error);
    }

    pub(crate) fn attach_video(&self, fullscreen: Signal<bool>, subtitles: bool) {
        let Some(window) = runtime::current_window() else { return };
        #[cfg(target_os = "ios")]
        let _ = subtitles;
        self.inner.outputs.host.set(Some(Host {
            window, fullscreen,
            #[cfg(not(target_os = "ios"))]
            subtitles,
        }));
        let weak = Rc::downgrade(&self.inner);
        reactive::effect(move || {
            if fullscreen.get() && let Some(inner) = weak.upgrade()
                && inner.outputs.video.get_untracked() != VideoOutput::Inline {
                inner.outputs.reset();
            }
        });
        #[cfg(not(target_os = "ios"))]
        self.watch_output_window();
        let weak = Rc::downgrade(&self.inner);
        reactive::on_cleanup(move || {
            if let Some(inner) = weak.upgrade() {
                inner.outputs.host.take();
                inner.outputs.reset();
            }
        });
    }

    #[cfg(target_os = "ios")]
    pub(crate) fn remember_bounds(&self, bounds: aureole_core::Rect) {
        self.inner.outputs.bounds.set(bounds);
    }

    #[cfg(target_os = "ios")]
    fn open_system_pip(&self, host: Host, serial: u64) -> Result<crate::platform::apple::pip::Session, MediaError> {
        let view = host.window.ui_view().ok_or_else(|| MediaError::VideoOutput("没有可用的画面窗口".into()))?;
        let shared = self.inner.current.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone().ok_or_else(|| MediaError::VideoOutput("播放器未打开".into()))?;
        let fps = self.info().and_then(|i| i.frame_rate).filter(|v| v.is_finite()).unwrap_or(30.0);
        let owner = Rc::downgrade(&self.inner);
        let close = owner.clone();
        crate::platform::apple::pip::Session::new(
            &view, self.inner.outputs.bounds.get(), shared, fps,
            move || owner.upgrade().filter(|i| i.outputs.serial.get() == serial).map(|inner| Player { inner }),
            move |error| {
                if let Some(inner) = close.upgrade() {
                    Player { inner }.finish_output(serial, error);
                }
            },
        )
    }

    fn finish_output(&self, serial: u64, error: Option<MediaError>) {
        let out = &self.inner.outputs;
        if out.serial.get() == serial {
            out.reset();
            if let Some(error) = error {
                out.fail(error);
            }
        }
    }
}
