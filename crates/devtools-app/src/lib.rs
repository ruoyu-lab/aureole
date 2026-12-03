//! Aureole 的开发工具窗口：另一个进程，本身也是一个 Aureole 应用。连上装了 `DevtoolsPlugin` 的应用，
//! 应用在它自己的窗口里照常用，这里不放应用的画面。左栏是结构或信号，检查器把选中的写成代码，下面一条时间线放着帧、
//! 输入、动画、信号的写。要指认一个元素，点"在应用里选取"到应用的窗口里点一下，应用自己画出框和标签。
//! 应用卡住时工具不跟着卡，也不干扰应用的性能测量。
//!
//! - [`model`]：界面看的状态。收到的消息改信号，要发的请求经 [`model::Model::send`]，不碰连接（测试不用连接）
//! - [`client`]：连接和找应用：后台线程读消息，投递回主线程
//! - [`code`]：写成代码：属性、曲线写成链式方法
//! - [`source`]：源码：读信号的名字，在编辑器里打开
//! - [`settings`]：记住窗口的位置和大小（按显示器分开记）、左栏的宽、时间线收没收起来
//! - [`ui`]：界面

pub mod client;
pub mod ansi;
pub mod color;
pub mod debug_value;
pub mod code;
pub mod model;
pub mod nested;
pub mod settings;
pub mod source;
pub mod ui;

use aureole::prelude::*;
use aureole::TitleBar;

/// 窗口的大小
pub const WINDOW_SIZE: [f32; 2] = [1200.0, 800.0];

/// 工具窗口的设置：内容铺满（自己画标题栏，红绿灯浮在左上角），跟着系统的深浅色
pub fn window(window: Window) -> Window {
    window
        .title("Aureole 开发工具")
        .size(WINDOW_SIZE[0], WINDOW_SIZE[1])
        .min_size(900, 560)
        .title_bar(TitleBar::Hidden)
        .title_bar_controls_position(12, 9)
        .background(ui::theme::window_color())
}

/// 打开的时候左栏看什么：环境变量 `AUREOLE_DEVTOOLS_LEFT`（`tree`、`signals`、`console`、`performance`），没有时是结构
pub const LEFT_VAR: &str = "AUREOLE_DEVTOOLS_LEFT";

/// 打开工具窗口：窗口先放在最后那个显示器上记下的位置和大小，左栏用记下的宽
pub fn run() {
    let page = match std::env::var(LEFT_VAR).as_deref() {
        Ok("signals") => Some(model::Left::Signals),
        Ok("console") => Some(model::Left::Console),
        Ok("performance") => Some(model::Left::Performance),
        _ => None,
    };
    let saved = settings::Settings::load();
    let first = saved.last_frame();
    App::new(move || {
        let model = model::Model::new();
        if let Some(page) = page {
            model.left.set(page);
        }
        client::keep_connected(model);
        let view = ui::root(model);
        remember(model, saved.clone());
        view
    })
    .window(move |w| {
        let w = window(w);
        match first {
            Some([x, y, width, height]) => w.position(x, y).size(width, height),
            None => w,
        }
    })
    .run();
}

/// 窗口开了以后：最后那个显示器没接着时换到接着的显示器上记过的位置；之后窗口挪了、改了大小、拖了分界线，
/// 停下来半秒存一次（按窗口所在的显示器记）
fn remember(model: model::Model, saved: settings::Settings) {
    let Some(handle) = aureole::current_window() else { return };
    if let Some([x, y, width, height]) = saved.frame_for(&settings::screens()) {
        handle.set_position(x, y);
        handle.set_size(width, height);
    }
    if let Some(width) = saved.left_width {
        model.left_width.set(width.max(160.0));
    }
    if let Some(width) = saved.signals_left_width {
        model.signals_left_width.set(width.max(160.0));
    }
    if let Some(width) = saved.console_left_width {
        model.console_left_width.set(width.max(160.0));
    }
    if let Some(shown) = saved.console_sidebar {
        model.console_sidebar.set(shown);
    }
    if let Some(shown) = saved.timeline {
        model.timeline_shown.set(shown);
    }
    let saved = stored_value(saved);
    let pending = stored_value(0_u64);
    Effect::new(move || {
        let [x, y] = handle.position();
        let [width, height] = handle.size();
        let left = model.left_width.get();
        let signals_left = model.signals_left_width.get();
        let console_left = model.console_left_width.get();
        let console_sidebar = model.console_sidebar.get();
        let timeline = model.timeline_shown.get();
        let n = pending.get() + 1;
        pending.set(n);
        aureole::after(std::time::Duration::from_millis(500), move || {
            if pending.get() != n {
                return;
            }
            saved.update(|s| {
                s.remember(&settings::screens(), [x, y, width, height]);
                s.left_width = Some(left);
                s.signals_left_width = Some(signals_left);
                s.console_left_width = Some(console_left);
                s.console_sidebar = Some(console_sidebar);
                s.timeline = Some(timeline);
            });
            saved.with(settings::Settings::save);
        });
    });
}
