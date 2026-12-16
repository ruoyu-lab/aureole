//! 窗口表面怎么呈现：呈现方式（垂直同步、低延迟、立即呈现）以及改窗口大小时画面和窗口一起变。
//!
//! macOS 上有两件事（别的平台什么都不做）：
//! - [`keep_surface_contents_unscaled`]：新的一帧到之前，层里的旧画面不拉伸（系统默认拉伸到新的大小，
//!   内容先被拉变形，下一帧又弹回来）；
//! - [`set_surface_present_in_transaction`]：这一帧的呈现进系统动画事务，由调用线程的 `Queue::present` 提交。
//!   主线程在窗口改大小的回调里呈现，新画面和新的窗口大小在同一个事务里生效。
//!   当窗口采用 [`PresentMode::Immediate`] 时，`CAMetalLayer.displaySyncEnabled` 为 `false`；改窗口大小的那一帧
//!   仍临时打开 `presentsWithTransaction` 进系统事务（CoreAnimation 的事务提交优先级高于 `displaySyncEnabled`），
//!   改完大小后的下一帧再关掉它恢复立即呈现，因此低延迟 / 立即呈现下调整大小照样与窗口同步。

/// 窗口表面的呈现方式（桌面窗口默认 [`PresentMode::Vsync`]）。
///
/// 底层 `wgpu::PresentMode` 会按窗口表面实际支持的能力解析，不支持时自动退回：
/// - [`Self::Vsync`]（默认）：`Fifo`（垂直同步，无撕裂、低功耗）；
/// - [`Self::LowLatency`]：优先 `Mailbox`（三缓冲覆盖旧帧，无撕裂、低延迟），不支持时退回 `Fifo`；
/// - [`Self::Immediate`]：优先 `Immediate`（不等垂直同步立即上屏，延迟最低，可能撕裂；搭配
///   `gpu_surface(...).continuous(true).uncapped(true)` 可超过屏幕刷新率），不支持时依次退回 `Mailbox`、`Fifo`。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum PresentMode {
    /// 垂直同步（默认）：按显示器刷新节拍呈现（`Fifo`），无撕裂
    #[default]
    Vsync,
    /// 低延迟：优先 `Mailbox`（最新帧覆盖尚未上屏的旧帧），不支持时退回 `Fifo`
    LowLatency,
    /// 立即呈现：优先 `Immediate`（不等待垂直同步），不支持时依次退回 `Mailbox`、`Fifo`
    Immediate,
}

impl PresentMode {
    /// 按窗口表面报告的能力挑选最终的 `wgpu::PresentMode`
    pub fn resolve(self, caps: &wgpu::SurfaceCapabilities) -> wgpu::PresentMode {
        let pick = |prefs: &[wgpu::PresentMode]| -> wgpu::PresentMode {
            prefs
                .iter()
                .copied()
                .find(|m| caps.present_modes.contains(m))
                .or_else(|| caps.present_modes.first().copied())
                .unwrap_or(wgpu::PresentMode::Fifo)
        };
        match self {
            Self::Vsync => pick(&[wgpu::PresentMode::Fifo]),
            Self::LowLatency => pick(&[wgpu::PresentMode::Mailbox, wgpu::PresentMode::Fifo]),
            Self::Immediate => pick(&[wgpu::PresentMode::Immediate, wgpu::PresentMode::Mailbox, wgpu::PresentMode::Fifo]),
        }
    }
}

/// 窗口交换链最大在途帧延迟的默认档位（与桌面默认行为一致）
pub const DEFAULT_MAX_FRAME_LATENCY: u32 = 2;

/// 将最大帧延迟限制在合法范围 `1..=3` 内（底层驱动还会按硬件支持范围再裁剪，例如 Metal 最高为 2）
pub const fn clamp_max_frame_latency(latency: u32) -> u32 {
    if latency < 1 {
        1
    } else if latency > 3 {
        3
    } else {
        latency
    }
}

/// 新的一帧到之前，层里的旧画面保持原来的大小，贴着左上角，不拉伸
pub fn keep_surface_contents_unscaled(surface: &wgpu::Surface<'_>) {
    #[cfg(target_os = "macos")]
    with_layer(surface, |layer| {
        // SAFETY: 这个常量是系统框架导出的，进程的整个生命周期都有效
        layer.setContentsGravity(unsafe { objc2_quartz_core::kCAGravityTopLeft });
    });
    #[cfg(not(target_os = "macos"))]
    let _ = surface;
}

/// 之后取到的表面纹理，`Queue::present` 时进调用线程的系统动画事务（并等命令排上队）。
/// 只影响设了之后取的纹理；不是这一帧要同步时关掉：平时走系统的呈现队列，不挡调用线程
pub fn set_surface_present_in_transaction(surface: &wgpu::Surface<'_>, on: bool) {
    #[cfg(target_os = "macos")]
    with_layer(surface, |layer| layer.setPresentsWithTransaction(on));
    #[cfg(not(target_os = "macos"))]
    let _ = (surface, on);
}

/// 不在主线程上呈现了一张进事务的纹理（主线程等不及先走了）：这个线程没有运行循环替它提交事务，手动提交
pub fn flush_surface_transaction() {
    #[cfg(target_os = "macos")]
    objc2_quartz_core::CATransaction::flush();
}

#[cfg(target_os = "macos")]
fn with_layer(surface: &wgpu::Surface<'_>, f: impl FnOnce(&objc2_quartz_core::CAMetalLayer)) {
    // SAFETY: 只在这个调用里用底层的表面，不改它的所有权，也不让它活过这个调用。层的这些属性可以在任何线程上设
    let hal = unsafe { surface.as_hal::<wgpu::hal::api::Metal>() };
    if let Some(hal) = hal {
        f(&hal.render_layer().lock());
    }
}
