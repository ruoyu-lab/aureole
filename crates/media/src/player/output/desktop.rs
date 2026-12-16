//! 桌面画中画和外屏都复用原来的渲染器、字幕层和帧队列。仅投外屏时检查热拔插。

use std::rc::Rc;
use std::time::Duration;

use aureole_core::{Color, DisplayInfo, Element, KeyEvent, every, rect};
use reactive::{effect, untracked};
use runtime::{Window, WindowHandle};

use super::{Host, Player, VideoOutput};
use crate::MediaError;

pub(super) fn available(window: WindowHandle) -> Vec<VideoOutput> {
    let mut outputs = vec![VideoOutput::Inline, VideoOutput::PictureInPicture];
    if let Some(current) = window.current_display() {
        outputs.extend(runtime::displays().into_iter().filter(|d| d != &current).map(VideoOutput::Display));
    }
    outputs
}

/// 控制条最小宽度约束短边，按视频宽高比给初始大小，竖屏也不超出桌面。
fn pip_size([w, h]: [u32; 2], screen: [f32; 2]) -> [f32; 2] {
    let ratio = w.max(1) as f32 / h.max(1) as f32;
    let width = (screen[0] * 0.28).clamp(320.0, 560.0);
    let height = (width / ratio).clamp(160.0, (screen[1] * 0.6).max(160.0));
    [(height * ratio).clamp(crate::view::controls::MIN_WIDTH, width), height]
}

impl Player {
    pub(super) fn watch_output_window(&self) {
        // 窗口建不起来也会从登记表移除。观察者归原画面，和临时的设置菜单无关。
        let weak = Rc::downgrade(&self.inner);
        effect(move || {
            let Some(inner) = weak.upgrade() else { return };
            let out = &inner.outputs;
            let _ = out.video.get();
            if let Some(window) = out.window.get() && !window.is_open() {
                let error = (!out.mounted.get()).then(|| MediaError::VideoOutput("未能创建播放窗口".into()));
                let serial = out.serial.get();
                Player { inner }.finish_output(serial, error);
            }
        });
    }

    pub(super) fn open_output_window(&self, host: Host, serial: u64, target: &VideoOutput) -> WindowHandle {
        let display = match target {
            VideoOutput::Display(display) => Some(display.clone()),
            _ => None,
        };
        let screen = display.clone();
        let weak = Rc::downgrade(&self.inner);
        let window = Window::new(move || {
            let Some(inner) = weak.upgrade() else { return rect() };
            let player = Player { inner };
            if player.inner.outputs.serial.get() != serial {
                return rect();
            }
            player.output_view(serial, screen, host.subtitles)
        })
        .background(Color::BLACK);
        if let Some(display) = display {
            let [x, y] = display.position;
            window.title("投屏").active(false).position(x, y).size(display.size[0], display.size[1]).decorations(false).open()
        } else {
            let monitor = host.window.current_display();
            let size = self.info().and_then(|i| i.video_size).unwrap_or([16, 9]);
            let [w, h] = pip_size(size, monitor.as_ref().map_or([1440.0, 900.0], |d| d.size));
            let mut window = window.title("画中画").always_on_top(true).size(w, h).min_size(crate::view::controls::MIN_WIDTH, 144);
            if let Some(d) = monitor {
                let [x, y] = d.position;
                let inset = d.size[1] * 0.06;
                window = window.position(x + (d.size[0] - w - inset).max(0.0), y + inset);
            }
            window.open()
        }
    }

    fn output_view(&self, serial: u64, display: Option<DisplayInfo>, subtitles: bool) -> Element {
        let Some(window) = runtime::current_window() else { return rect() };
        self.inner.outputs.mounted.set(true);
        let pip = display.is_none();
        if let Some(display) = display {
            if !window.set_fullscreen_on(&display) {
                self.finish_output(serial, Some(MediaError::VideoOutput("显示器已断开".into())));
                return rect();
            }
            let p = self.clone();
            every(Duration::from_secs(1), move || {
                if !runtime::displays().contains(&display) {
                    p.finish_output(serial, Some(MediaError::VideoOutput("投屏已断开".into())));
                } else if !window.is_fullscreen() {
                    p.finish_output(serial, None);
                }
            });
        }
        let p = self.clone();
        let close = self.clone();
        // 收回后即刻卸下渲染器，无须等窗口系统走完关闭流程。
        rect()
            .child_when(
                {
                    let weak = Rc::downgrade(&self.inner);
                    move || weak.upgrade().is_some_and(|inner| {
                        inner.outputs.video.try_get().is_some_and(|v| v != VideoOutput::Inline) && inner.outputs.serial.get() == serial
                    })
                },
                move || crate::view::detached_stage(&p, pip, subtitles).inset(0),
            )
            .on_key_down(move |e: &KeyEvent| {
                if e.is("Escape") {
                    untracked(|| close.finish_output(serial, None));
                    e.stop_propagation();
                }
            })
    }
}
