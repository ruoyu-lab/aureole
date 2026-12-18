//! 开发工具的插件：装上以后，开发工具的窗口（`cargo devtools`）能连上这个应用，
//! 查看和现场修改界面、看事件、动画、帧和信号。
//!
//! 代理在 `aureole-devtools` 里；这里把窗口的钩子接给它：每帧结束、窗口系统的指针（点选元素）和输入（时间线）。
//! 窗口打开时由运行时直接告诉代理（要交元素树的句柄，它不进公开接口），渲染线程每帧的分段由渲染线程自己交。
//! 性能页的读数要问系统和渲染器：这里把读法装给代理（[`perf_reading`]）。

use devtools::agent;
#[cfg(not(target_os = "android"))]
use devtools::agent::PointerInput;
use devtools::perf::{self, Reading, ThreadReading};
#[cfg(not(target_os = "android"))]
use winit::event::{ElementState, WindowEvent};
#[cfg(not(target_os = "android"))]
use winit::keyboard::{Key, NamedKey};

use crate::app::App;
use crate::plugin::{PlatformEvent, Plugin};

/// 让开发工具的窗口能连上这个应用。开发时才装（`devtools` 特性），发布的应用里没有这些代码。
///
/// 代理只在本机回环地址上监听，连接要带发现文件里的令牌；没有工具连着时只多每帧一次判断，也不唤醒主线程。
///
/// ```no_run
/// # use aureole::prelude::*;
/// # fn app() -> impl View { rect() }
/// App::new(app).plugin(aureole::devtools::DevtoolsPlugin).run();
/// ```
#[derive(Clone, Copy, Debug, Default)]
pub struct DevtoolsPlugin;

impl Plugin for DevtoolsPlugin {
    fn build(&self, app: App) -> App {
        if let Err(error) = agent::start(app_name()) {
            tracing::warn!("开发工具的代理没有启动，工具窗口连不上：{error}");
            return app;
        }
        // 性能页：按线程读 CPU 时间、内存、显存；模拟慢的 CPU 时按这个线程用的 CPU 时间算一段活用了多久
        perf::set_source(platform::threads::current_thread_id(), perf_reading);
        perf::set_thread_clock(platform::threads::thread_cpu_time);
        app.on_frame_end(|frame| {
            if let Some(stats) = &frame.stats {
                agent::frame_end(frame.window.raw(), stats.laid_out, stats.repainted);
            }
        })
        .on_platform_event(platform_event)
        .on_exit(agent::stop)
    }
}

/// 性能页的一次读数（在代理的后台线程上）
fn perf_reading() -> Reading {
    let threads = platform::threads::threads().into_iter().map(|t| ThreadReading { id: t.id, name: t.name, cpu: t.cpu }).collect();
    let usage = crate::performance::usage();
    let vram = crate::performance::gpu_memory();
    let gpu = render::active_adapter();
    let system = platform::gpu_usage::memory(gpu.as_ref().map_or("", |g| g.name.as_str()));
    Reading {
        memory: usage.footprint.or(usage.resident),
        threads,
        vram: [vram.atlases, vram.images, vram.offscreen, vram.cache, vram.buffers],
        vram_system: system.map(|m| m.used),
        vram_budget: system.and_then(|m| m.budget),
        gpu_busy: platform::gpu_usage::busy(),
        adapter: gpu.map(|g| g.to_string()).unwrap_or_default(),
    }
}

fn app_name() -> String {
    std::env::current_exe().ok().and_then(|path| Some(path.file_stem()?.to_string_lossy().into_owned())).unwrap_or_else(|| "应用".to_owned())
}

/// Android 上没有窗口库，宿主不发窗口系统事件
#[cfg(target_os = "android")]
fn platform_event(_event: &PlatformEvent) {}

#[cfg(not(target_os = "android"))]
fn platform_event(event: &PlatformEvent) {
    let Some(raw) = event.raw().downcast_ref::<WindowEvent>() else { return };
    let input = match raw {
        WindowEvent::CursorMoved { position, .. } => PointerInput::Moved(position.x as f32, position.y as f32),
        WindowEvent::MouseInput { state: ElementState::Pressed, .. } => PointerInput::Pressed,
        WindowEvent::MouseInput { state: ElementState::Released, .. } => PointerInput::Released,
        WindowEvent::CursorEntered { .. } | WindowEvent::CursorLeft { .. } | WindowEvent::MouseWheel { .. } | WindowEvent::Touch(_) => PointerInput::Other,
        WindowEvent::KeyboardInput { event: key, .. } => {
            if key.state == ElementState::Pressed && key.logical_key == Key::Named(NamedKey::Escape) {
                agent::cancel_pick();
            }
            agent::input_seen();
            return;
        }
        WindowEvent::Focused(_) | WindowEvent::Ime(_) | WindowEvent::DroppedFile(_) | WindowEvent::HoveredFile(_) => {
            agent::input_seen();
            return;
        }
        _ => return,
    };
    agent::input_seen();
    if agent::pointer(event.window().raw(), input) {
        event.stop_propagation();
    }
}
