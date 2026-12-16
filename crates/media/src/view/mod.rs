//! 画面元素：`video(&player)`。画面按 [`ImageFit`] 放进框里（框里其余部分透明），选了字幕轨时显示字幕，底部带一条朴素的控件
//! （播放暂停、时间、进度条、音量、设置、全屏）；`.controls(false)` 关掉，自己用基础控件搭（见示例）或者用组件包里的。
//!
//! 全屏：窗口切到全屏，画面连同字幕、控件挪到盖满窗口的一层上（原来的位置空着），退出时挪回来。
//!
//! 在放时跟着显示器刷新出帧；停着时不出帧（零功耗），暂停时跳转、逐帧由引擎叫它重画一次。

pub(crate) mod controls;
pub mod parts;
mod subtitle_layer;

use std::cell::Cell;
use std::rc::Rc;
use std::sync::{Arc, Mutex, PoisonError};

use aureole_core::{Color, Dismiss, Element, ElementMethods, ImageFit, IntoProp, Overlay, PointerEvent, Prop, Rect, Signal, View, rect, safe_area, window_size};
use reactive::{effect, signal, untracked};
use runtime::gpu_surface::{GpuSurfaceHandle, gpu_surface};

use self::controls::Scrub;
use crate::player::{Player, VideoOutput};
use crate::present::{Layout, VideoRenderer, fitted_size};

/// 播放器的画面元素。一个播放器同一时刻只挂一个画面元素（两个会抢帧）
pub fn video(player: &Player) -> VideoView {
    VideoView { player: player.clone(), fit: Prop::Static(ImageFit::Contain), controls: true, subtitles: true, fullscreen: None, mods: Vec::new() }
}

/// [`video`] 的建造者
pub struct VideoView {
    player: Player,
    fit: Prop<ImageFit>,
    controls: bool,
    subtitles: bool,
    fullscreen: Option<Signal<bool>>,
    mods: Vec<Box<dyn FnOnce(Element) -> Element>>,
}

impl VideoView {
    /// 画面怎么放进框里（默认 [`ImageFit::Contain`]：等比完整放进去，留白透明）
    pub fn fit(mut self, fit: impl IntoProp<ImageFit>) -> Self {
        self.fit = fit.into_prop();
        self
    }

    /// 要不要自带的控件条（默认要）。关掉以后只有画面，控件自己搭
    pub fn controls(mut self, controls: bool) -> Self {
        self.controls = controls;
        self
    }

    /// 要不要显示字幕（默认要；选了字幕轨才有，见 [`Player::set_subtitle_track`]）。关掉以后可用 [`Player::active_subtitles`] 自己画
    pub fn subtitles(mut self, subtitles: bool) -> Self {
        self.subtitles = subtitles;
        self
    }

    /// 全屏状态绑到 `fullscreen` 上：改它就进出全屏（控件关掉、自己搭按钮时用）；用户点全屏键、双击画面、按 Esc、
    /// 从系统里退出全屏时也写回它。不给时画面元素自己记着
    pub fn fullscreen(mut self, fullscreen: Signal<bool>) -> Self {
        self.fullscreen = Some(fullscreen);
        self
    }

    /// 生成元素
    pub fn build(self) -> Element {
        let Self { player, fit, controls, subtitles, fullscreen, mods } = self;
        let fullscreen = fullscreen.unwrap_or_else(|| signal(false));
        let fit: Rc<dyn Fn() -> ImageFit> = match fit {
            Prop::Static(fit) => Rc::new(move || fit),
            Prop::Dynamic(f) => Rc::from(f),
        };
        player.attach_video(fullscreen, subtitles);
        follow_window(fullscreen);
        let (local, away, remote) = (player.clone(), player.clone(), player.clone());
        let make = Rc::new(move |full: bool, wake: bool| stage(&player, fit.clone(), controls, subtitles, Some(fullscreen), full, wake));
        let inline = make.clone();
        // 第一次挂上时不亮控件；之后（退出全屏换回来）亮一下：指针多半就在画面上，只是换了元素收不到"进来"
        let first = Rc::new(Cell::new(true));
        // 全屏时盖满窗口的一层：黑底，画面、字幕、控件和原来一样排（同一个播放器同一时刻只有一个画面在取帧）
        // 外面再包一层：浮层的根元素会变成跟着内容长高的视口，画面这一层要作为有大小的子元素排进去，里面叠着的字幕、控件才有参照
        let full = Overlay::new(move || {
            rect().child(make(true, true).background(Color::BLACK).width(move || window_size()[0]).height(move || window_size()[1]))
        })
        .centered(true)
        .margin(0)
        .modal(true)
        // 只认 Esc：这一层盖满窗口，没有"外面"（手指点下全屏键、松开时打开的浮层也会收到一次"外面按下"）
        .on_dismiss(move |reason| {
            if reason == Dismiss::Escape {
                fullscreen.set(false);
            }
        });
        let mut el = rect()
            .child_when(move || !fullscreen.get() && local.video_output() == VideoOutput::Inline, move || inline(false, !first.replace(false)).inset(0))
            .child_when(move || away.video_output() != VideoOutput::Inline, move || controls::remote(&remote, controls))
            .overlay(fullscreen, full);
        for m in mods {
            el = m(el);
        }
        el
    }
}

/// 窗口跟着全屏状态：进全屏时把窗口切到全屏（本来就是全屏的不动，退出时也不动它）；用户从系统里退出了窗口的全屏时画面跟着退
fn follow_window(fullscreen: Signal<bool>) {
    let Some(window) = runtime::current_window() else { return };
    let we_did = signal(false);
    effect(move || {
        let on = fullscreen.get();
        untracked(|| {
            if on && !window.is_fullscreen() {
                window.set_fullscreen(true);
                we_did.set(true);
            } else if !on && we_did.get() {
                we_did.set(false);
                if window.is_fullscreen() {
                    window.set_fullscreen(false);
                }
            }
        });
    });
    effect(move || {
        if !window.is_fullscreen() && untracked(|| fullscreen.get() && we_did.get()) {
            we_did.set(false);
            fullscreen.set(false);
        }
    });
}

/// 新窗口只挂渲染层，不能再注册成原窗口。投给观众的那块屏幕不叠控件。
#[cfg(not(target_os = "ios"))]
pub(crate) fn detached_stage(player: &Player, pip: bool, subtitles: bool) -> Element {
    stage(player, Rc::new(|| ImageFit::Contain), pip, subtitles, None, false, pip)
}

/// 画面加上叠在上面的字幕、控件条。`full`：铺满窗口的那一层（全屏），字幕、控件让开系统的安全区（刘海、底部的指示条）；
/// `wake_controls`：挂上时先亮出控件（进出全屏），鼠标不动一会儿再收
fn stage(player: &Player, fit: Rc<dyn Fn() -> ImageFit>, controls: bool, subtitles: bool, fullscreen: Option<Signal<bool>>, full: bool, wake_controls: bool) -> Element {
    let player = player.clone();
    let (current, redraw) = player.screen();
    let layout = Arc::new(Mutex::new(Layout { fit: ImageFit::Contain, ..Layout::default() }));
    let handle = GpuSurfaceHandle::new();
    let (wake, scale) = (handle.clone(), handle.clone());
    redraw.set(Some(Box::new(move || wake.request_redraw())));

    let renderer = VideoRenderer::new(current, layout.clone());
    let (playing, info_source) = (player.clone(), player.clone());
    let fit_now = fit.clone();
    let surface = gpu_surface(renderer).handle(handle).continuous(move || playing.is_playing() && !playing.is_buffering()).prepare(move || {
        let fit = fit_now();
        let next = info_source.with_info(|info| Layout {
            fit,
            rotation: info.map_or(0, |i| i.rotation),
            display: info.and_then(|i| i.video_size),
        });
        *layout.lock().unwrap_or_else(PoisonError::into_inner) = next;
    });

    // 画面铺满框；字幕、控件条叠在上面，都贴着画面本身（上下、左右有黑边时不压到黑边上）
    let bounds = signal(Rect::default());
    #[cfg(target_os = "ios")]
    {
        let p = player.clone();
        effect(move || p.remember_bounds(bounds.get()));
    }
    let p = player.clone();
    // 显式坐标和位图必须跟随完整画面，包括 Cover 模式下被裁掉的部分。
    let picture_size = move || {
        let b = bounds.get();
        let frame = [b.width, b.height];
        let Some(size) = p.with_info(|i| i?.video_size) else { return frame };
        fitted_size(fit(), size, frame, scale.scale_factor())
    };
    let controls_size = picture_size.clone();
    let area: Rc<dyn Fn() -> [f32; 3]> = Rc::new(move || {
        let b = bounds.get();
        let [w, h] = controls_size();
        let (w, h) = (w.min(b.width), h.min(b.height));
        // 画面太窄时铺满框，按钮放得下
        let side = if w < controls::MIN_WIDTH { 0.0 } else { (b.width - w) / 2.0 };
        let area = [side, side, ((b.height - h) / 2.0).max(0.0)];
        if !full {
            return area;
        }
        let safe = safe_area();
        [area[0].max(safe.left), area[1].max(safe.right), area[2].max(safe.bottom)]
    });
    let hovered = signal(false);
    let scrub = Scrub::new(&player);
    let (show, show_sub) = (player.clone(), player.clone());
    let scrub_shown = scrub.clone();
    // 控件条出来时字幕往上让开
    let inside = signal(false);
    let lifted: Rc<dyn Fn() -> bool> = Rc::new(move || controls && controls::shown(&show, hovered, inside, &scrub_shown));
    let pointer = controls::PointerTracker::new(hovered, inside);
    let mut picture = surface.inset(0);
    if controls {
        // 鼠标点画面播放、暂停，双击进出全屏，播放状态不变（双击在第二次按下时切全屏、画面元素换掉，第二下的单击收不到，
        // 所以由它把第一下的播放、暂停还回去）；手指点画面叫出、收起控件，连点两下不切全屏。
        // 都只在画面这一层上：点控件上的按钮不算；点画面关掉弹出层的那一下只关它
        let (tap, click, double) = (pointer.clone(), pointer.clone(), pointer.clone());
        let (toggle, swallow, undo) = (player.clone(), scrub.clone(), player.clone());
        // 上一次单击之前在不在放：双击时照着还回去（不读此刻的状态：第一下的播放、暂停可能还没生效）
        let last = Rc::new(Cell::new(None::<bool>));
        let last_click = last.clone();
        picture = picture
            .on_click(move || {
                if click.is_touch() || swallow.click_closed_a_popup() {
                    return;
                }
                let was_playing = toggle.is_playing();
                last_click.set(Some(was_playing));
                if was_playing {
                    toggle.pause();
                } else {
                    toggle.play();
                }
            })
            .on_double_click(move || {
                if !double.is_touch() {
                    match last.take() {
                        Some(true) => undo.play(),
                        Some(false) => undo.pause(),
                        None => {}
                    }
                    if let Some(fullscreen) = fullscreen {
                        fullscreen.set(!fullscreen.get_untracked());
                    } else {
                        let _ = undo.set_video_output(VideoOutput::Inline);
                    }
                }
            })
            .on_pointer_down(move |e: &PointerEvent| tap.tap(e));
    }
    let mut el = rect().name("video-stage").clip(true).report_bounds(bounds).child(picture);
    if subtitles {
        el = el.child(subtitle_layer::layer(&show_sub, picture_size, bounds, lifted.clone(), full));
    }
    if controls {
        let (bar, scrub_bar) = (player, scrub.clone());
        if wake_controls {
            let pointer = pointer.clone();
            el = el.on_mount(move || pointer.wake());
        }
        el = pointer.attach(el).child(controls::waiting(&bar)).child_when(move || lifted(), move || controls::bar(&bar, &scrub_bar, area.clone(), fullscreen));
    }
    el
}

impl View for VideoView {
    fn into_element(self) -> Element {
        self.build()
    }
}

impl ElementMethods for VideoView {
    fn element(mut self, f: impl FnOnce(Element) -> Element + 'static) -> Self {
        self.mods.push(Box::new(f));
        self
    }
}
