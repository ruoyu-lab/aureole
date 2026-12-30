//! 画面元素自带的朴素控件：画面底部一层由透明渐到深色的暗角，上面一条细进度条横贯整宽（指上去变粗、出圆点、
//! 显示指着的时间），下面一排：左边播放键和时间，右边设置、音量、全屏。音量在喇叭正上方弹出一根竖条（底下的小喇叭静音）；
//! 设置是一列窄菜单：倍速、音轨、章节、字幕、播放设备点进去在原地换成下一级，循环播放是一个开关；有章节时进度条上标出每章的分界。两个都是悬停稍等弹出、点按钮马上弹出并钉住（见 [`Popup`]）。颜色、弹出层的圆角见 [`super::parts`]。
//! 拖进度条时先暂停，画面精确地跟着手走（始终是准确的那一帧，不闪关键帧），松手以后原来在放就接着放。
//! 指针在画面上动着、暂停时指针在画面上、正在拖进度条或者开着弹出层时显示；指针离开画面，或者在放时停着不动一会儿（全屏时常这样）收起；显示、收起都渐变。
//! 核心的控件默认都不带动画，只有这一个例外：播放器的控件跟着指针一会儿出来一会儿收起，硬切太突兀。
//!
//! 尺寸从按钮推出来：圆形按钮直径 [`BUTTON`]、图标 [`ICON`]，按钮到画面左、右、下三边都是 [`EDGE`]；
//! 进度条和按钮这一排一样宽（两头和最外面的按钮圆对齐），按钮的悬停底色是和按钮一样大的圆，很淡。

mod outputs;
mod subtitles;
mod quality;
mod queue;

use std::cell::Cell;
use std::rc::Rc;
use std::time::Duration;

use aureole_core::theme::tone;
use super::parts;
use aureole_core::{
    Align, Color, ColorSpace, Direction, Dismiss, Element, Gradient, Justify, KeyEvent, Overlay, Placement, PointerEvent, PointerKind, Property, Role, Shadow, Signal, Style, Tween, VectorPath,
    View, HitTest,
    column, deg, scroll_y_fit, ms, path, pct, rect, row, sleep, spawn_local, text, Rect, TextAlign,
};
use controls::{Slider, button};
use reactive::{effect, signal, untracked};

use crate::player::{PlaybackState, Player};

/// 圆形按钮的直径
const BUTTON: f32 = 32.0;
/// 按钮里的图标
const ICON: f32 = 20.0;
/// 按钮、进度条到画面左、右、下三边的距离
const EDGE: f32 = 8.0;
/// 进度条和按钮这一排之间
const GAP: f32 = 2.0;
/// 暗角往上多铺这么高（从透明渐变过来，字和图标后面才够暗）
const SCRIM: f32 = 48.0;
/// 进度条（连同上下的留白）的高
const SEEK_HEIGHT: f32 = 16.0;
/// 弹出层（音量、设置菜单）离按钮多远：越过进度条再空 6，不压在进度条上
const POP_GAP: f32 = SEEK_HEIGHT + GAP + 6.0;
/// 指针放到设置、喇叭上等多久才弹出（划过去不弹）
const POPUP_OPEN: Duration = Duration::from_millis(250);
/// 指针离开按钮和弹出层以后等多久才收（从按钮移到弹出层上、稍微出界不收）
const POPUP_CLOSE: Duration = Duration::from_millis(300);
/// 控件淡入、淡出用多久（毫秒）：出来快一点，收起慢一点
const FADE_IN_MS: u32 = 160;
const FADE_OUT_MS: u32 = 280;
/// 指针停着不动这么久，在放时控件收起
const IDLE: Duration = Duration::from_millis(1500);
/// 画面比这还窄时控件铺满整个框（不然按钮放不下）
pub(crate) const MIN_WIDTH: f32 = 280.0;
/// 菜单列表至多九行。小窗还要给面板边距、返回行和分隔线留空间。
fn list_height() -> f32 {
    let row = parts::MENU_ROW;
    let available = aureole_core::window_size()[1] - 2.0 * (EDGE + parts::MENU_PADDING) - row - SEPARATOR;
    available.clamp(row, 9.0 * row)
}

const SEPARATOR: f32 = 7.0;

/// 设置里的倍速选项（从慢到快）
const RATES: [f64; 6] = [0.5, 0.75, 1.0, 1.25, 1.5, 2.0];

const PLAY: &str = "M8 5.5v13a1 1 0 0 0 1.5.86l10.5-6.5a1 1 0 0 0 0-1.72L9.5 4.64A1 1 0 0 0 8 5.5z";
const PAUSE: &str = "M7 5h3.5v14H7zM13.5 5H17v14h-3.5z";
const SPEAKER: &str = "M3 9h3.5L11 5v14l-4.5-4H3z M14 8.6a4.8 4.8 0 0 1 0 6.8l-1.1-1.1a3.2 3.2 0 0 0 0-4.6z M16.6 6a8.5 8.5 0 0 1 0 12l-1.1-1.1a6.9 6.9 0 0 0 0-9.8z";
const MUTED: &str = "M3 9h3.5L11 5v14l-4.5-4H3z M14.3 9.7l1.4-1.4 5 5-1.4 1.4z M14.3 14.3l5-5 1.4 1.4-5 5z";
const ENTER_FULLSCREEN: &str = "M4 9.5V4h5.5v2H6v3.5zM14.5 4H20v5.5h-2V6h-3.5zM20 14.5V20h-5.5v-2H18v-3.5zM9.5 20H4v-5.5h2V18h3.5z";
const EXIT_FULLSCREEN: &str = "M7.5 4h2v5.5H4v-2h3.5zM14.5 4h2v3.5H20v2h-5.5zM14.5 14.5H20v2h-3.5V20h-2zM4 14.5h5.5V20h-2v-3.5H4z";
/// 菜单里的小图标（16×16）：往右的箭头、往左的箭头、对勾
const CHEVRON: &str = "M6.2 3.2 11 8l-4.8 4.8-1.1-1.1L8.8 8 5.1 4.3z";
const BACK: &str = "M9.8 3.2 5 8l4.8 4.8 1.1-1.1L7.2 8l3.7-3.7z";
const CHECK: &str = "M2.9 8.3 4 7.2l2.4 2.4 5.6-5.6 1.1 1.1-6.7 6.7z";

/// 时间写成 `分:秒`（一小时以上 `时:分:秒`）
pub(crate) fn clock(d: Duration) -> String {
    let s = d.as_secs();
    if s >= 3600 { format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60) } else { format!("{}:{:02}", s / 60, s % 60) }
}

/// 进度条和"正在拖"的状态：放在画面元素那一层（控件条收起、再显示时不丢）
#[derive(Clone)]
pub(crate) struct Scrub {
    /// 0 到 1
    progress: Signal<f32>,
    pub(crate) dragging: Signal<bool>,
    /// 开始拖的时候在放：松手以后接着放
    resume: Signal<bool>,
    /// 设置面板开着（开着时控件不收起）
    pub(crate) menu: Signal<bool>,
    /// 指针在控件条上（停着不动也不收起）
    pub(crate) over_bar: Signal<bool>,
    /// 音量条弹出着（开着时控件不收起）
    pub(crate) volume: Signal<bool>,
    /// 弹出层（菜单、音量条）最近一次因为点了外面而关掉的时候：紧跟着的那次点击只是关它，不切换播放
    dismissed: Rc<Cell<Option<std::time::Instant>>>,
}

/// 直播进度条的零点是当前回看窗口的起点，和点播共用同一套几何与手势。
fn timeline(player: &Player) -> Option<(Duration, Duration)> {
    player.with_info(|info| {
        let info = info?;
        if (info.is_live || info.stream.is_some()) && let Some(ranges) = &info.seekable {
            let window = ranges.first()?;
            let length = window.end.saturating_sub(window.start);
            return (!length.is_zero()).then_some((window.start, length));
        }
        info.duration.filter(|d| !info.is_live && !d.is_zero()).map(|d| (Duration::ZERO, d))
    })
}

fn time_at(player: &Player, ratio: f32) -> Duration {
    timeline(player).map_or(Duration::ZERO, |(start, len)| start.saturating_add(len.mul_f32(ratio.clamp(0.0, 1.0))))
}

impl Scrub {
    /// 进度条跟着播放位置走；拖的时候听手的
    pub(crate) fn new(player: &Player) -> Self {
        let (progress, dragging, resume) = (signal(0.0f32), signal(false), signal(false));
        let p = player.clone();
        effect(move || {
            let ratio = timeline(&p).map_or(0.0, |(start, len)| p.position().saturating_sub(start).div_duration_f32(len));
            if !dragging.get_untracked() {
                progress.set(ratio.clamp(0.0, 1.0));
            }
        });
        Self { progress, dragging, resume, menu: signal(false), over_bar: signal(false), volume: signal(false), dismissed: Rc::default() }
    }

    /// 点外面关掉了弹出层
    fn dismissed_by_click(&self) {
        self.dismissed.set(Some(std::time::Instant::now()));
    }

    /// 这次点画面是不是刚才关弹出层的那一下（是的话不切换播放）
    pub(crate) fn click_closed_a_popup(&self) -> bool {
        self.dismissed.take().is_some_and(|at| at.elapsed() < Duration::from_millis(500))
    }

    /// 拖动中：第一次动时先暂停（按住不动时画面停在那里），然后精确地跟着手跳（上一次还没解出来时不打断，见 [`Player::scrub`]）
    fn moved(&self, player: &Player, to: Duration) {
        if !self.dragging.get_untracked() {
            self.dragging.set(true);
            let playing = player.is_playing();
            self.resume.set(playing);
            if playing {
                player.pause();
            }
        }
        player.scrub(to);
    }

    /// 松手：落在那一刻，原来在放就接着放（引擎等那一帧解出来再走）
    fn released(&self, player: &Player, to: Duration) {
        player.finish_scrub(to);
        if self.resume.get_untracked() {
            player.play();
        }
        self.resume.set(false);
        self.dragging.set(false);
    }
}

/// 一个圆形图标按钮：透明底，悬停、按下时很淡的一层白（暗角上看是浅浅的灰，深浅色系统都一样）
fn icon_button(icon: impl Fn() -> &'static str + 'static, name: impl Fn() -> String + 'static, on_click: impl Fn() + 'static) -> Element {
    let style = Style::new()
        .size(BUTTON, BUTTON)
        .padding(0)
        .radius(control_radius(BUTTON / 2.0))
        .border(0, Color::TRANSPARENT)
        .background(Color::TRANSPARENT)
        .color(Color::WHITE)
        .align(Align::Center)
        .justify(Justify::Center);
    let style = hover_look(style);
    let glyph = path(move || VectorPath::svg(icon()).view_box(0.0, 0.0, 24.0, 24.0)).size(ICON, ICON).shrink(0);
    button(glyph).style(&style).shrink(0).accessibility_role(Role::Button).accessibility_name(name).on_click(on_click)
}

/// 设置菜单、音量条共用的开法：指针放到按钮上稍等才弹出，离开按钮和弹出层稍等才收；点按钮马上弹出并且钉住
/// （指针离开也不收，再点一次按钮、点外面、按 Esc、打开另一个时才关）。两个同一时间只开一个
#[derive(Clone)]
pub(crate) struct Popup {
    open: Signal<bool>,
    /// 另一个弹出层：这个打开时把它关掉
    other: Signal<bool>,
    /// 点按钮打开的：指针离开不收
    pinned: Rc<Cell<bool>>,
    /// 指针在按钮、弹出层上（进出各数一次）
    inside: Rc<Cell<u32>>,
    /// 正拖着弹出层里的东西（音量条）：不收
    holding: Rc<Cell<bool>>,
    /// 等着的开、关：新的一次让旧的作废
    pending: Rc<Cell<u64>>,
}

impl Popup {
    pub(crate) fn new(open: Signal<bool>, other: Signal<bool>) -> Self {
        let (pinned, inside) = (Rc::new(Cell::new(false)), Rc::new(Cell::new(0)));
        let (unpin, forget) = (pinned.clone(), inside.clone());
        // 不管怎么关的（点外面、Esc、另一个打开了）：下次再开不是钉住的；弹出层拆掉时指针可能还在上面、等不到离开，从头数
        effect(move || {
            if !open.get() {
                unpin.set(false);
                forget.set(0);
            }
        });
        Self { open, other, pinned, inside, holding: Rc::default(), pending: Rc::default() }
    }

    fn show(&self) {
        self.open.set(true);
        self.other.set(false);
    }

    fn hide(&self) {
        self.pending.set(self.pending.get() + 1);
        self.pinned.set(false);
        self.open.set(false);
    }

    /// `delay` 以后做 `f`，中间又有开、关就作废
    fn later(&self, delay: Duration, f: impl FnOnce(&Popup) + 'static) {
        let ticket = self.pending.get() + 1;
        self.pending.set(ticket);
        let me = self.clone();
        spawn_local(async move {
            sleep(delay).await;
            if me.pending.get() == ticket {
                f(&me);
            }
        });
    }

    /// 指针进了按钮或者弹出层
    pub(crate) fn enter(&self) {
        self.inside.set(self.inside.get() + 1);
        if self.open.get_untracked() {
            // 正要收：不收了
            self.pending.set(self.pending.get() + 1);
        } else {
            self.later(POPUP_OPEN, |me| {
                if me.inside.get() > 0 {
                    me.show();
                }
            });
        }
    }

    /// 指针离开了按钮或者弹出层
    pub(crate) fn leave(&self) {
        self.inside.set(self.inside.get().saturating_sub(1));
        if !self.open.get_untracked() {
            // 还没弹出来：不弹了
            self.pending.set(self.pending.get() + 1);
            return;
        }
        if self.pinned.get() || self.holding.get() {
            return;
        }
        self.later(POPUP_CLOSE, |me| {
            if me.inside.get() == 0 && !me.pinned.get() && !me.holding.get() {
                me.hide();
            }
        });
    }

    /// 点了按钮：没钉住就马上弹出并钉住，钉住了就关掉
    pub(crate) fn click(&self) {
        if self.open.get_untracked() && self.pinned.get() {
            self.hide();
        } else {
            self.pending.set(self.pending.get() + 1);
            self.pinned.set(true);
            self.show();
        }
    }

    /// 开始、结束拖弹出层里的东西；松手时指针已经不在上面就照常收
    fn hold(&self, holding: bool) {
        self.holding.set(holding);
        if !holding && self.inside.get() == 0 && !self.pinned.get() {
            self.later(POPUP_CLOSE, |me| {
                if me.inside.get() == 0 && !me.pinned.get() {
                    me.hide();
                }
            });
        }
    }

    /// 指针进出按钮、弹出层时调用的处理器
    fn hover(&self) -> impl Fn(bool) + Clone + 'static {
        let me = self.clone();
        move |h: bool| if h { me.enter() } else { me.leave() }
    }

    /// 浮层要关（点了外面、按了 Esc）
    fn dismissed(&self, reason: Dismiss, scrub: &Scrub) {
        if reason == Dismiss::Outside {
            scrub.dismissed_by_click();
        }
        self.hide();
    }
}

/// 控件该不该因为指针出来：鼠标在画面上时 `inside` 为真；最近动过时 `active` 为真，停着不动 [`IDLE`] 到两倍 [`IDLE`]
/// 以后变假（只用一个计时的任务，指针动得再勤也不多开）。触摸没有悬停：点一下画面叫出来、再点一下收起，过一会儿自己收
#[derive(Clone)]
pub(crate) struct PointerTracker {
    active: Signal<bool>,
    inside: Signal<bool>,
    poke: Rc<dyn Fn()>,
    /// 最近一次是手指（手指抬起时不算指针离开）
    touch: Rc<Cell<bool>>,
}

impl PointerTracker {
    pub(crate) fn new(active: Signal<bool>, inside: Signal<bool>) -> Self {
        let (moved, waiting) = (Rc::new(Cell::new(false)), Rc::new(Cell::new(false)));
        let poke = Rc::new(move || {
            active.set(true);
            moved.set(true);
            if waiting.replace(true) {
                return;
            }
            let (moved, waiting) = (moved.clone(), waiting.clone());
            spawn_local(async move {
                loop {
                    sleep(IDLE).await;
                    if !active.get_untracked() || !moved.replace(false) {
                        break;
                    }
                }
                waiting.set(false);
                active.set(false);
            });
        });
        Self { active, inside, poke, touch: Rc::new(Cell::new(false)) }
    }

    /// 挂在整个画面元素上：鼠标动了就出来，离开就收。进来时不管：手指按下时也先报"进来"，
    /// 鼠标进来总是跟着一次移动
    pub(crate) fn attach(&self, el: Element) -> Element {
        let (hover, moved, down) = (self.clone(), self.clone(), self.clone());
        el.on_pointer_down_capture(move |e: &PointerEvent| {
            let touch = e.device == PointerKind::Touch;
            down.touch.set(touch);
            if touch {
                down.inside.set(false);
            }
        })
        .on_hover(move |h: bool| {
            if !h && !hover.touch.get() {
                hover.active.set(false);
                hover.inside.set(false);
            }
        })
        .on_pointer_move(move |e: &PointerEvent| {
            moved.touch.set(e.device == PointerKind::Touch);
            if e.device != PointerKind::Touch {
                moved.inside.set(true);
                (moved.poke)();
            }
        })
    }

    /// 亮出控件，鼠标不动一会儿再收（进出全屏换了画面元素时）
    pub(crate) fn wake(&self) {
        (self.poke)();
    }

    /// 最近一次按下的是手指
    pub(crate) fn is_touch(&self) -> bool {
        self.touch.get()
    }

    /// 手指点了画面（不是控件）：没出来就叫出来，出来了就收起
    pub(crate) fn tap(&self, e: &PointerEvent) {
        if e.device != PointerKind::Touch {
            return;
        }
        if self.active.get_untracked() {
            self.active.set(false);
        } else {
            (self.poke)();
        }
    }
}

/// 控件条
/// `area`：控件放在框里的哪块（到左、右、下边的距离），贴着画面本身
pub(crate) fn bar(player: &Player, scrub: &Scrub, area: Rc<dyn Fn() -> [f32; 3]>, fullscreen: Option<Signal<bool>>) -> Element {
    let (p_icon, p_name, p_click) = (player.clone(), player.clone(), player.clone());
    let play = icon_button(
        move || if p_icon.is_playing() { PAUSE } else { PLAY },
        move || if p_name.is_playing() { "暂停".into() } else { "播放".into() },
        move || p_click.toggle(),
    )
    .name("video-play");

    // 拖的时候显示手的位置（跳关键帧时引擎报的是关键帧的时间，不跟着它闪）
    let (p, progress, dragging) = (player.clone(), scrub.progress, scrub.dragging);
    let shown_at = move || if dragging.get() { time_at(&p, progress.get()) } else { p.position() };
    let (p, at) = (player.clone(), shown_at.clone());
    let time = text(move || match p.live_edge() {
        Some(edge) => format!("−{}", clock(edge.saturating_sub(at()))),
        None => format!("{} / {}", clock(at()), p.duration().map_or_else(|| "--:--".into(), clock)),
    })
    // 等宽数字：走动时宽度不变，旁边的东西不抖
    .font_size(13)
    .tabular_numbers(true)
    .color(Color::WHITE)
    .shrink(0)
    .padding_x(EDGE / 2.0);

    // 有章节时时间后面跟着这一章的名字（窄了截掉）
    let (p, at) = (player.clone(), shown_at.clone());
    let has_chapter = move || {
        let position = at();
        p.with_info(|i| i.is_some_and(|i| crate::player::chapter_at(&i.chapters, position).is_some()))
    };
    let p = player.clone();
    let chapter = move || chapter_title(&p, shown_at());
    let chapter_label = move || {
        let chapter = chapter.clone();
        text(move || format!("· {}", chapter().unwrap_or_default()))
            .font_size(13)
            .color(Color::rgba(255, 255, 255, 0.72))
            .max_lines(1)
            .shrink(1)
            .min_width(0)
            .padding_right(EDGE / 2.0)
            .name("video-chapter")
    };
    let time = row().align(Align::Center).shrink(1).min_width(0).child(time).child_when(has_chapter, chapter_label);

    let seek = seek_bar(player, scrub);

    // 右边：设置、音量、全屏。设置菜单挂在这一组上，右边和最右边的全屏键对齐、从按钮上方长出来
    let menu = scrub.menu;
    let (menu_popup, volume_popup) = (Popup::new(scrub.menu, scrub.volume), Popup::new(scrub.volume, scrub.menu));
    let settings = {
        let popup = menu_popup.clone();
        icon_button(gear, || "设置".into(), move || popup.click()).name("video-settings").on_hover(menu_popup.hover())
    };
    let full = if let Some(fullscreen) = fullscreen {
        icon_button(
            move || if fullscreen.get() { EXIT_FULLSCREEN } else { ENTER_FULLSCREEN },
            move || if fullscreen.get() { "退出全屏".into() } else { "全屏".into() },
            move || fullscreen.set(!fullscreen.get_untracked()),
        )
        .name("video-fullscreen")
    } else {
        let p = player.clone();
        icon_button(|| EXIT_FULLSCREEN, || "返回原窗口".into(), move || p.return_video())
            .name("video-return")
    };
    let right = row().name("video-right").align(Align::Center).child(settings).child(volume(player, scrub, &volume_popup)).child(full).overlay(
        menu,
        Overlay::new({
            let (player, popup) = (player.clone(), menu_popup.clone());
            move || settings_menu(&player, &popup)
        })
        .placement(Placement::top().end())
        .offset(POP_GAP)
        .auto_focus(true)
        .on_dismiss({
            let scrub = scrub.clone();
            move |reason| menu_popup.dismissed(reason, &scrub)
        }),
    );

    let (faded_in, over_bar) = (signal(false), scrub.over_bar);
    let (live, jump) = (player.clone(), player.clone());
    let buttons = row().align(Align::Center).child(play).child(time)
        .child_when(move || live.live_edge().is_some(), move || {
            let go = jump.clone();
            button("直播").name("video-live").height(BUTTON).padding_x(EDGE)
                .accessibility_name(|| "回到直播".to_string())
                .on_click(move || { go.go_live(); go.play(); })
        })
        .child(rect().grow(1)).child(right);

    // 暗角：上面透明，往下渐深（按 sRGB 插值，过渡看起来均匀）
    // 框架在线性光里混合半透明色：黑色要很不透明才压得住雪地、天空这种亮画面
    let scrim = Gradient::linear(deg(180.0), [(0.0, Color::rgba(0, 0, 0, 0.0)), (0.4, Color::rgba(0, 0, 0, 0.6)), (1.0, Color::rgba(0, 0, 0, 0.9))])
        .color_space(ColorSpace::Srgb);
    column()
        .name("video-controls")
        .inset_left({
            let area = area.clone();
            move || area()[0]
        })
        .inset_right({
            let area = area.clone();
            move || area()[1]
        })
        .inset_bottom(move || area()[2])
        .padding_top(SCRIM)
        .padding_x(EDGE)
        .padding_bottom(EDGE)
        .gap(GAP)
        .background(scrim)
        // 显示、收起都渐变：挂上以后从透明淡入，收起时原地淡出再卸载（淡出期间不接指针）
        .opacity(move || if faded_in.get() { 1.0 } else { 0.0 })
        .transition(Property::Opacity, Tween::new(ms(FADE_IN_MS)).ease_out())
        .exit_with(Property::Opacity, 0.0, Tween::new(ms(FADE_OUT_MS)).ease_in_out())
        .on_mount(move || faded_in.set(true))
        .on_hover(move |h: bool| over_bar.set(h))
        .child(seek)
        .child(buttons)
}

fn control_radius(radius: f32) -> f32 {
    if aureole_core::theme::is_unstyled() { 0.0 } else { radius }
}

/// 按钮悬停、按下的样子：很淡的一层白，图标还是白的
fn hover_look(style: Style) -> Style {
    if aureole_core::theme::is_unstyled() { return style; }
    style.hovered(|s| s.background(Color::rgba(255, 255, 255, 0.1))).pressed(|s| s.background(Color::rgba(255, 255, 255, 0.16)))
}

/// 齿轮图标：外圈八个齿，中间一个反方向画的圆（挖空）
fn gear() -> &'static str {
    static GEAR: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    GEAR.get_or_init(|| {
        let (outer, inner, teeth) = (10.0f32, 7.6f32, 8);
        let mut d = String::new();
        for i in 0..teeth * 4 {
            // 每个齿四个点：齿根、齿顶、齿顶、齿根
            let a = (i as f32 / (teeth * 4) as f32 + 0.5 / (teeth * 4) as f32) * std::f32::consts::TAU;
            let r = if i % 4 == 1 || i % 4 == 2 { outer } else { inner };
            let (x, y) = (12.0 + r * a.cos(), 12.0 + r * a.sin());
            d.push_str(&format!("{}{x:.2} {y:.2}", if i == 0 { "M" } else { "L" }));
        }
        d.push_str("Z M12 8.8a3.2 3.2 0 1 0 0 6.4a3.2 3.2 0 1 0 0-6.4Z");
        d
    })
}

/// 只有持续的等待才显示，短暂的预卷和本地拖动不会闪烁。
pub(super) fn waiting(player: &Player) -> Element {
    let p = player.clone();
    rect().inset(0).hit_test(HitTest::None).align(Align::Center).justify(Justify::Center)
        .child_when(move || p.is_buffering(), || {
            let shown = signal(false);
            spawn_local(async move {
                sleep(Duration::from_millis(200)).await;
                shown.set(true);
            });
            text("缓冲中…").font_size(13).color(Color::WHITE)
                .padding(EDGE).radius(control_radius(EDGE)).background(Color::rgba(0, 0, 0, 0.68))
                .opacity(move || if shown.get() { 1.0 } else { 0.0 })
                .name("video-buffering")
        })
}

/// 进度条：平时 3 像素细，指上去、拖的时候变粗到 5、出圆点，上方显示指着的时间。
/// 拖动时先暂停，画面精确跟手（见 [`Scrub`]）
fn seek_bar(player: &Player, scrub: &Scrub) -> Element {
    // 章节的分界：进度条上一道窄缝（开头那章不画），跟着进度条变粗；圆点盖着的那道不画
    let (p_marks, progress) = (player.clone(), scrub.progress);
    let marks = move || -> Vec<u32> {
        let Some(total) = p_marks.duration().filter(|d| !d.is_zero()) else { return Vec::new() };
        p_marks.with_info(|i| {
            let Some(info) = i else { return Vec::new() };
            info.chapters.iter()
                .map(|c| c.start.as_secs_f32() / total.as_secs_f32())
                .filter(|r| *r > 0.001 && *r < 0.999)
                .map(|r| (r * 10000.0) as u32)
                .collect()
        })
    };
    let (hover, pointer, bounds) = (signal(false), signal(0.0f32), signal(Rect::default()));
    let dragging = scrub.dragging;
    let active = move || hover.get() || dragging.get();
    let at = {
        let p = player.clone();
        move |ratio: f32| time_at(&p, ratio)
    };
    let (p1, p2, at1, at2, at3, s1, s2) = (player.clone(), player.clone(), at.clone(), at.clone(), at, scrub.clone(), scrub.clone());
    let track = move || if active() { 5.0f32 } else { 3.0 };
    let square = aureole_core::theme::is_unstyled();
    let radius = move || if square { 0.0 } else { track() / 2.0 };
    let slider = Slider::new(scrub.progress)
        .track_style(
            &Style::new()
                .height(track)
                .radius(radius)
                .background(Color::rgba(255, 255, 255, 0.32)),
        )
        .fill_style(&Style::new().radius(radius).extend(&parts::SEEK_FILL.style()))
        .thumb_style(&Style::new().border(0, Color::TRANSPARENT).extend(&parts::SEEK_THUMB.style()).opacity(move || if active() { 1.0 } else { 0.0 }))
        .on_change(move |v: f32| s1.moved(&p1, at1(v)))
        .on_commit(move |v: f32| s2.released(&p2, at2(v)))
        .into_element()
        .name("video-seek")
        .width(pct(100))
        .accessibility_name(|| "播放进度".to_string());
    // 指着的时间：小标签跟着指针，不出画面两头；有章节时上面一行是那一章的名字（标签跟着字变宽）。
    // 拖着圆点时指针被滑条抓走了，标签改跟圆点（拖到哪一章就显示哪一章）
    const TIP: f32 = 60.0;
    let tip_x = move || if dragging.get() { progress.get() * bounds.get().width } else { pointer.get() };
    let p_tip = player.clone();
    let tip = move || {
        let (at, p) = (at3.clone(), p_tip.clone());
        let size = signal(Rect { width: TIP, ..Rect::default() });
        text(move || {
            let t = at(tip_x() / bounds.get().width.max(1.0));
            match chapter_title(&p, t) {
                Some(name) => format!("{}\n{}", shorten(&name, 16), clock(t)),
                None => clock(t),
            }
        })
        .font_size(12)
        .tabular_numbers(true)
        .color(Color::WHITE)
        .background(Color::rgba(0, 0, 0, 0.72))
        .radius(control_radius(4.))
        .padding_y(2)
        .padding_x(6)
        .min_width(TIP)
        .text_align(TextAlign::Center)
        .report_bounds(size)
        .inset_bottom(20)
        .inset_left(move || {
            let w = size.get().width.max(TIP);
            (tip_x() - w / 2.0).clamp(0.0, (bounds.get().width - w).max(0.0))
        })
        .name("video-seek-tip")
    };
    let p_cache = player.clone();
    let spans = move || -> Vec<(u32, u32)> {
        let Some((start, total)) = timeline(&p_cache) else { return Vec::new() };
        let unit = |d: Duration| (d.saturating_sub(start).min(total).div_duration_f64(total) * 10000.0).round() as u32;
        p_cache.buffered_ranges().into_iter().map(|r| (unit(r.start), unit(r.end))).filter(|(a, b)| a < b).collect()
    };
    let cached = move |list: Vec<(u32, u32)>| {
        let mut layer = rect().inset(0).hit_test(HitTest::None);
        for (a, b) in list {
            layer = layer.child(rect()
                .name("video-buffered")
                .inset_left(move || bounds.get().width * (a as f32 / 10000.0))
                .width(move || bounds.get().width * ((b - a) as f32 / 10000.0))
                .inset_top(move || (bounds.get().height - track()) / 2.0)
                .height(track)
                .radius(radius)
                .background(Color::rgba(255, 255, 255, 0.36)));
        }
        layer
    };
    let notches = move |list: Vec<u32>| {
        let mut layer = rect().inset_left(0).inset_top(0).width(pct(100)).height(pct(100)).hit_test(HitTest::None);
        for r in list {
            let ratio = r as f32 / 10000.0;
            let x = move || ratio * bounds.get().width;
            layer = layer.child(
                rect()
                    .width(2)
                    .height(track)
                    .inset_left(move || x() - 1.0)
                    .inset_top(move || (bounds.get().height - track()) / 2.0)
                    .background(Color::rgba(0, 0, 0, 0.55))
                    .opacity(move || if active() && (x() - progress.get() * bounds.get().width).abs() < 7.0 { 0.0 } else { 1.0 }),
            );
        }
        layer.name("video-chapter-marks")
    };
    rect()
        .width(pct(100))
        .report_bounds(bounds)
        .on_hover(move |h: bool| hover.set(h))
        .on_pointer_move_capture(move |e: &PointerEvent| pointer.set(e.position[0]))
        .child_keyed(spans, cached)
        .child(slider)
        .child_keyed(marks, notches)
        .child_when(active, tip)
}

/// `at` 在哪一章：那一章给人看的名字；没有章节时 `None`
fn chapter_title(player: &Player, at: Duration) -> Option<String> {
    player.with_info(|info| {
        let chapters = &info?.chapters;
        let i = crate::player::chapter_at(chapters, at)?;
        Some(chapters[i].label(i))
    })
}

/// 太长的名字截掉，末尾加省略号（按字数）
fn shorten(name: &str, max: usize) -> String {
    if name.chars().count() <= max { name.to_string() } else { name.chars().take(max - 1).chain(['…']).collect() }
}

/// 喇叭：指针放上去稍等，正上方弹出一根竖的音量条（和喇叭的中心对齐，没有描边），点喇叭马上弹出并钉住（见 [`Popup`]）。
/// 音量条下面一个小喇叭，点它静音、再点恢复
fn volume(player: &Player, scrub: &Scrub, popup: &Popup) -> Element {
    let open = scrub.volume;
    let (icon, name) = (player.clone(), player.clone());
    let speaker = {
        let popup = popup.clone();
        icon_button(
            move || if icon.is_muted() || icon.volume() <= 0.0 { MUTED } else { SPEAKER },
            move || if name.is_muted() { "音量（静音了）".into() } else { "音量".into() },
            move || popup.click(),
        )
    }
    .name("video-speaker")
    .on_hover(popup.hover());

    let (player, content_popup) = (player.clone(), popup.clone());
    let content = move || {
        let level = signal(untracked(|| if player.is_muted() { 0.0 } else { player.volume() }));
        let (p, start, end) = (player.clone(), content_popup.clone(), content_popup.clone());
        let slider = Slider::new(level)
            .direction(Direction::Column)
            .track_style(&Style::new().width(4).radius(control_radius(2.)).background(tone(|p| p.track)))
            .fill_style(&Style::new().radius(control_radius(2.)).extend(&parts::VOLUME_FILL.style()))
            .thumb_style(&Style::new().border(0, Color::TRANSPARENT).extend(&parts::VOLUME_THUMB.style()))
            .on_change(move |v: f32| {
                start.hold(true);
                p.set_volume(v);
                p.set_muted(v <= 0.0);
            })
            .on_commit(move |_: f32| end.hold(false))
            .into_element()
            .name("video-volume")
            .width(16)
            .height(80)
            .accessibility_name(|| "音量".to_string());
        // 静音：小喇叭，深浅色跟着系统；静音后音量条显示零，恢复后回到原来的
        let (m_icon, m_name, m_click) = (player.clone(), player.clone(), player.clone());
        let mute = button(path(move || VectorPath::svg(if m_icon.is_muted() { MUTED } else { SPEAKER }).view_box(0.0, 0.0, 24.0, 24.0)).size(18, 18).shrink(0))
            .style(
                &Style::new()
                    .size(24, 24)
                    .padding(0)
                    .radius(control_radius(12.))
                    .border(0, Color::TRANSPARENT)
                    .background(Color::TRANSPARENT)
                    .color(tone(|p| p.text))
                    .align(Align::Center)
                    .justify(Justify::Center)
                    .hovered(|s| s.background(tone(|p| p.fill)))
                    .pressed(|s| s.background(tone(|p| p.fill_pressed))),
            )
            .accessibility_role(Role::Button)
            .accessibility_name(move || if m_name.is_muted() { "取消静音".to_string() } else { "静音".to_string() })
            .on_click(move || {
                let muted = !m_click.is_muted();
                m_click.set_muted(muted);
                level.set(if muted { 0.0 } else { m_click.volume() });
            })
            .into_element()
            .name("video-mute");
        let shown = signal(false);
        column()
            .name("video-volume-popup")
            .style(&parts::VOLUME.style())
            .width(32)
            .padding_top(12)
            .padding_bottom(4)
            .gap(4)
            .align(Align::Center)
            .on_hover(content_popup.hover())
            .child(slider)
            .child(mute)
            .opacity(move || if shown.get() { 1.0 } else { 0.0 })
            .transition(Property::Opacity, Tween::new(ms(FADE_IN_MS)).ease_out())
            .exit(Property::Opacity, 0.0)
            .on_mount(move || shown.set(true))
    };
    let (scrub, dismiss) = (scrub.clone(), popup.clone());
    speaker.overlay(open, Overlay::new(content).placement(Placement::top().center()).offset(POP_GAP).on_dismiss(move |reason| dismiss.dismissed(reason, &scrub)))
}

/// 设置菜单现在是哪一页
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Page {
    Main,
    Rate,
    Quality,
    Audio,
    Chapters,
    Subtitles,
    Outputs,
    Queue,
}

/// 菜单里 14×14 的小图标
fn small_icon(d: &'static str, color: impl Fn() -> Color + 'static) -> Element {
    path(move || VectorPath::svg(d).view_box(0.0, 0.0, 16.0, 16.0)).size(14, 14).shrink(0).color(color)
}

/// 菜单的一行：左边名字，右边 `trailing`（当前的值、箭头、对勾、开关）。整行可点，悬停时垫一层浅底
fn menu_item(label: impl Into<String>, trailing: Element) -> Element {
    row()
        .style(&parts::MENU_ITEM.style())
        .padding_left(8)
        .padding_right(6)
        .gap(6)
        .align(Align::Center)
        .focusable(true)
        .accessibility_role(Role::MenuItem)
        .child(text(label.into()).font_size(12).max_lines(1).grow(1).shrink(1).min_width(0))
        .child(trailing)
}

/// 右边是当前的值和一个往右的箭头（点了进下一级）
fn drill(value: impl Fn() -> String + 'static) -> Element {
    row()
        .gap(2)
        .align(Align::Center)
        .child(text(value).font_size(12).tabular_numbers(true).color(tone(|p| p.muted)))
        .child(small_icon(CHEVRON, tone(|p| p.muted)))
}

/// 选中的打勾（强调色）；没选中的位置空着，文字不挪
fn check(selected: impl Fn() -> bool + 'static) -> Element {
    small_icon(CHECK, tone(|p| p.accent)).opacity(move || if selected() { 1.0 } else { 0.0 })
}

/// 下一级最上面的一行：往左的箭头和这一级的名字，点了回去
fn back_item(label: &'static str, page: Signal<Page>) -> Element {
    row()
        .style(&parts::MENU_ITEM.style())
        .padding_left(4)
        .padding_right(6)
        .gap(2)
        .align(Align::Center)
        .focusable(true)
        .accessibility_role(Role::MenuItem)
        .accessibility_name(move || format!("返回（{label}）"))
        .child(small_icon(BACK, tone(|p| p.muted)))
        .child(text(label).font_size(12).font_weight(600.0))
        .on_click(move || page.set(Page::Main))
}

fn separator() -> Element {
    column().padding_x(parts::MENU_PADDING).padding_y((SEPARATOR - 1.0) / 2.0).child(rect().height(1).background(tone(|p| p.line)))
}

/// 开关的样子（整行可点，开关本身只是显示）：开着是强调色
fn toggle_look(on: impl Fn() -> bool + Clone + 'static) -> Element {
    let knob = on.clone();
    rect()
        .width(26)
        .height(16)
        .radius(8)
        .shrink(0)
        .background(move || if on() { tone(|p| p.accent)() } else { tone(|p| p.track)() })
        .child(
            rect()
                .size(12, 12)
                .radius(6)
                .background(Color::WHITE)
                .shadow(Shadow::new(0.0, 1.0, 2.0, Color::rgba(0, 0, 0, 0.25)))
                .inset_top(2)
                .inset_left(move || if knob() { 12.0 } else { 2.0 }),
        )
}

fn rate_label(rate: f64) -> String {
    if (rate - 1.0).abs() < 1e-6 { "正常".into() } else { format!("{rate}×") }
}

/// 设置：一列窄菜单（宽度固定），倍速、字幕点进去在原地换成下一级（高度变，宽度不变），循环播放是开关。
/// 颜色跟着系统的深浅色，圆角跟着外观的面板圆角
fn settings_menu(player: &Player, popup: &Popup) -> Element {
    let page = signal(Page::Main);
    let player = player.clone();
    let shown = signal(false);
    let close = popup.clone();
    let output_popup = popup.clone();
    column()
        .name("video-settings-panel")
        .style(&parts::MENU.style())
        .on_hover(popup.hover())
        .child_keyed(
            move || page.get(),
            move |current: Page| match current {
                Page::Main => scroll_y_fit(main_page(&player, page))
                    .max_height(|| list_height() + parts::MENU_ROW + SEPARATOR),
                Page::Queue => queue::page(&player, page),
                Page::Rate => rate_page(&player, page),
                Page::Quality => quality::page(&player, page),
                Page::Audio => audio_page(&player, page),
                Page::Chapters => chapters_page(&player, page),
                Page::Subtitles => subtitles::page(&player, page),
                Page::Outputs => outputs::page(&player, page, &output_popup),
            },
        )
        // 浮层的出现、消失和控件一样渐变
        .opacity(move || if shown.get() { 1.0 } else { 0.0 })
        .transition(Property::Opacity, Tween::new(ms(FADE_IN_MS)).ease_out())
        .exit(Property::Opacity, 0.0)
        .on_mount(move || shown.set(true))
        .on_key_down(move |e: &KeyEvent| {
            if e.is("Escape") {
                // 在下一级时先回第一级，再按一次关掉
                if page.get_untracked() == Page::Main {
                    close.hide();
                } else {
                    page.set(Page::Main);
                }
                e.stop_propagation();
            }
        })
}

/// 第一级：倍速、音轨（不止一条时）、章节（有的时候）、字幕、循环播放
fn main_page(player: &Player, page: Signal<Page>) -> Element {
    let (rate, subs) = (player.clone(), player.clone());
    let (audio, chapters) = (player.clone(), player.clone());
    let (available, variants) = (player.clone(), player.clone());
    column()
        .child_when(move || available.stream_info().is_some_and(|s| s.variants.len() > 1), move || quality::entry(&variants, page))
        .child(menu_item("倍速", drill(move || rate_label(rate.rate()))).name("video-menu-rate").on_click(move || page.set(Page::Rate)))
        .child_when(
            {
                let p = player.clone();
                move || p.audio_tracks().len() > 1
            },
            move || {
                let audio = audio.clone();
                menu_item(
                    "音轨",
                    drill(move || {
                        let tracks = audio.audio_tracks();
                        audio.audio_track().and_then(|i| tracks.get(i).map(|t| t.label(i))).unwrap_or_default()
                    }),
                )
                .name("video-menu-audio")
                .on_click(move || page.set(Page::Audio))
            },
        )
        .child_when(
            {
                let p = player.clone();
                move || p.with_info(|i| i.is_some_and(|i| !i.chapters.is_empty()))
            },
            move || {
                let chapters = chapters.clone();
                menu_item("章节", drill(move || chapter_title(&chapters, chapters.position()).unwrap_or_default()))
                    .name("video-menu-chapters")
                    .on_click(move || page.set(Page::Chapters))
            },
        )
        .child(
            menu_item(
                "字幕",
                drill(move || subtitles::label(&subs)),
            )
            .name("video-menu-subtitles")
            .on_click(move || page.set(Page::Subtitles)),
        )
        .child(outputs::entry(player, page))
        .child(queue::entry(player, page))
}

/// 画面已移走，原窗口保留进度、暂停、换轨和收回操作，不再创建 GPU 表面。
pub(super) fn remote(player: &Player, controls: bool) -> Element {
    let p = player.clone();
    let label = text(move || format!("正在使用{}", p.video_output().label()))
        .color(Color::WHITE).font_size(14).max_lines(1);
    let panel = column().name("video-remote").inset(0).background(Color::BLACK)
        .align(Align::Center).justify(Justify::Center).child(label);
    if !controls {
        return panel;
    }
    let scrub = Scrub::new(player);
    panel.padding_bottom(SEEK_HEIGHT + BUTTON + GAP + EDGE)
        .child(bar(player, &scrub, Rc::new(|| [0.0; 3]), None))
}

fn rate_page(player: &Player, page: Signal<Page>) -> Element {
    column().child(back_item("倍速", page)).child(separator()).children(RATES.iter().copied().map(|rate| {
        let (p1, p2) = (player.clone(), player.clone());
        menu_item(rate_label(rate), check(move || (p1.rate() - rate).abs() < 1e-6))
            .name(format!("video-rate-{rate}"))
            .on_click(move || {
                p2.set_rate(rate);
                page.set(Page::Main);
            })
    }))
}

/// 音轨：每条一行，正在放的打勾；点了换过去、回到第一级
fn audio_page(player: &Player, page: Signal<Page>) -> Element {
    column().child(back_item("音轨", page)).child(separator()).children(player.audio_tracks().iter().enumerate().map(|(i, track)| {
        let (p1, p2) = (player.clone(), player.clone());
        menu_item(track.label(i), check(move || p1.audio_track() == Some(i))).name(format!("video-audio-{i}")).on_click(move || {
            p2.set_audio_track(i);
            page.set(Page::Main);
        })
    }))
}

/// 章节：每章一行，右边是开始的时间，现在这一章的名字是强调色；点了跳过去、回到第一级。章多时这一级可以滚
fn chapters_page(player: &Player, page: Signal<Page>) -> Element {
    let rows = column().children(player.chapters().iter().enumerate().map(|(i, chapter)| {
        let (p1, p2, start) = (player.clone(), player.clone(), chapter.start);
        let current = move || p1.chapter() == Some(i);
        row()
            .style(&parts::MENU_ITEM.style())
            .padding_left(8)
            .padding_right(6)
            .gap(6)
            .align(Align::Center)
            .focusable(true)
            .accessibility_role(Role::MenuItem)
            .child(text(chapter.label(i)).font_size(12).max_lines(1).grow(1).shrink(1).min_width(0).color(move || if current() { tone(|p| p.accent)() } else { tone(|p| p.text)() }))
            .child(text(clock(start)).font_size(12).tabular_numbers(true).shrink(0).color(tone(|p| p.muted)))
            .name(format!("video-chapter-{i}"))
            .on_click(move || {
                p2.seek(start);
                page.set(Page::Main);
            })
    }));
    column().child(back_item("章节", page)).child(separator()).child(scroll_y_fit(rows).max_height(list_height))
}

/// 控件条什么时候显示：打开了东西，并且鼠标最近在画面上动过（停着时鼠标在画面上就一直显示），或者正在拖、开着菜单和音量条；
/// 鼠标离开画面就收（停着也收）
pub(crate) fn shown(player: &Player, active: Signal<bool>, inside: Signal<bool>, scrub: &Scrub) -> bool {
    let state = player.state();
    state != PlaybackState::Empty
        && (active.get()
            || (inside.get() && state != PlaybackState::Playing)
            || scrub.dragging.get()
            || scrub.menu.get()
            || scrub.volume.get()
            || scrub.over_bar.get())
}
