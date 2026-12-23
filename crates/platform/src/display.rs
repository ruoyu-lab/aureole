//! Windows：窗口所在的显示器（DXGI 的适配器和输出）。
//!
//! - 接在哪块 GPU 上（[`display_adapter`]）：渲染先用这块，画好的画面不用跨显卡拷过去；
//! - 颜色能力（[`display_color`]）：系统启用了广色域或 HDR 时，合成器按扩展范围（scRGB）合成，
//!   比 SDR 白亮的颜色、广色域的颜色才显示得出来。余量是显示器的最高亮度比系统设置里 SDR 内容的亮度。

use std::ffi::c_void;

use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Dxgi::Common::DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020;
use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIAdapter1, IDXGIFactory1, IDXGIOutput, IDXGIOutput6};
use windows::Win32::Graphics::Gdi::{MONITOR_DEFAULTTONEAREST, MonitorFromWindow};
use windows::core::Interface;
use windows_sys::Win32::Devices::Display::{DISPLAYCONFIG_DEVICE_INFO_HEADER, DISPLAYCONFIG_PATH_TARGET_INFO, DisplayConfigGetDeviceInfo};

use crate::{DisplayAdapter, DisplayColor};

/// scRGB 的 1.0 是 80 尼特；系统的 SDR 白点亮度按它的千分之一报
const SCRGB_WHITE_NITS: f32 = 80.0;

/// 驱动窗口所在显示器的适配器；不是 Win32 窗口、找不到（显示器接在 DXGI 列不出的虚拟显卡上）时是 `None`
pub(crate) fn display_adapter(window: &dyn HasWindowHandle) -> Option<DisplayAdapter> {
    let (adapter, _) = find_output(window)?;
    // SAFETY: 适配器是刚列出来的 COM 对象
    let desc = unsafe { adapter.GetDesc1() }.ok()?;
    Some(DisplayAdapter { vendor: desc.VendorId, device: desc.DeviceId })
}

/// DXGI 能识别 HDR，但普通 SDR 和开启自动颜色管理的广色域 SDR 都可能报同一个色彩空间。
pub(crate) fn display_color(window: &dyn HasWindowHandle) -> Option<DisplayColor> {
    let (_, output) = find_output(window)?;
    let output: IDXGIOutput6 = output.cast().ok()?;
    // SAFETY: 输出是刚列出来的 COM 对象，GetDesc1 只写返回的结构体
    let desc = unsafe { output.GetDesc1() }.ok()?;
    let hdr = desc.ColorSpace == DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020;
    let target = display_target(&desc.DeviceName);
    if hdr {
        return Some(hdr_display_color(true, desc.MaxLuminance, target.as_ref().and_then(sdr_white_nits)));
    }
    Some(sdr_display_color(target.as_ref().and_then(active_color_mode)))
}

/// WinGDI.h 的 DISPLAYCONFIG_GET_ADVANCED_COLOR_INFO_2。只读当前生效的模式，
/// 支持某个模式、用户选过某个模式都不意味着它正在生效。
fn active_color_mode(target: &DISPLAYCONFIG_PATH_TARGET_INFO) -> Option<u32> {
    const GET_ADVANCED_COLOR_INFO_2: i32 = 15;
    #[repr(C)]
    struct AdvancedColorInfo {
        header: DISPLAYCONFIG_DEVICE_INFO_HEADER,
        flags: u32,
        encoding: i32,
        bits_per_channel: u32,
        active_color_mode: u32,
    }
    let mut info = AdvancedColorInfo {
        header: target_header::<AdvancedColorInfo>(target, GET_ADVANCED_COLOR_INFO_2),
        flags: 0,
        encoding: 0,
        bits_per_channel: 0,
        active_color_mode: 0,
    };
    // SAFETY: 首字段是请求头，大小覆盖整个栈上结构。系统不支持此查询时不采用返回值。
    (unsafe { DisplayConfigGetDeviceInfo(&mut info.header) } == 0).then_some(info.active_color_mode)
}

fn sdr_display_color(mode: Option<u32>) -> DisplayColor {
    const MODE_WCG: u32 = 1;
    DisplayColor { wide_gamut: mode == Some(MODE_WCG), ..DisplayColor::SDR }
}

/// 显示器的 HDR 开没开、最高亮度、系统设置里 SDR 内容的亮度（尼特）换成颜色能力。HDR 开着时合成器的色域是 BT.2020，
/// 广色域的颜色显示得出来；SDR 亮度读不到时按 scRGB 的白（80 尼特）算，余量至少是 1
fn hdr_display_color(hdr: bool, max_nits: f32, sdr_white_nits: Option<f32>) -> DisplayColor {
    if !hdr {
        return DisplayColor::SDR;
    }
    let white = sdr_white_nits.filter(|n| n.is_finite() && *n > 0.0).unwrap_or(SCRGB_WHITE_NITS);
    let headroom = if max_nits.is_finite() { (max_nits / white).max(1.0) } else { 1.0 };
    DisplayColor { wide_gamut: true, headroom, potential_headroom: headroom }
}

/// 窗口所在显示器对应的 DXGI 适配器和输出
fn find_output(window: &dyn HasWindowHandle) -> Option<(IDXGIAdapter1, IDXGIOutput)> {
    let RawWindowHandle::Win32(handle) = window.window_handle().ok()?.as_raw() else { return None };
    // SAFETY: MonitorFromWindow 只读窗口的位置，句柄无效时按 MONITOR_DEFAULTTONEAREST 返回最近的显示器；
    // DXGI 的工厂、适配器、输出是普通的 COM 调用，不需要先初始化 COM，对象出了作用域就放掉
    unsafe {
        let monitor = MonitorFromWindow(HWND(handle.hwnd.get() as *mut c_void), MONITOR_DEFAULTTONEAREST);
        let factory: IDXGIFactory1 = CreateDXGIFactory1().ok()?;
        let mut adapter_index = 0;
        while let Ok(adapter) = factory.EnumAdapters1(adapter_index) {
            adapter_index += 1;
            let mut output_index = 0;
            while let Ok(output) = adapter.EnumOutputs(output_index) {
                output_index += 1;
                if output.GetDesc().is_ok_and(|desc| desc.Monitor == monitor) {
                    return Some((adapter, output));
                }
            }
        }
    }
    None
}

/// 按 DXGI 输出的完整 GDI 设备名，在当前显示配置里找到对应的目标。
fn display_target(device: &[u16; 32]) -> Option<DISPLAYCONFIG_PATH_TARGET_INFO> {
    use windows_sys::Win32::Devices::Display::{
        DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME,
        DISPLAYCONFIG_MODE_INFO, DISPLAYCONFIG_PATH_INFO, DISPLAYCONFIG_SOURCE_DEVICE_NAME,
        GetDisplayConfigBufferSizes, QDC_ONLY_ACTIVE_PATHS, QueryDisplayConfig,
    };
    let (mut path_count, mut mode_count) = (0u32, 0u32);
    // SAFETY: 两个计数是调用方的变量
    if unsafe { GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut path_count, &mut mode_count) } != 0 {
        return None;
    }
    let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); path_count as usize];
    let mut modes = vec![DISPLAYCONFIG_MODE_INFO::default(); mode_count as usize];
    // SAFETY: 两个数组按上面要的大小分配，计数和数组一致；不要拓扑编号，传空指针
    let queried =
        unsafe { QueryDisplayConfig(QDC_ONLY_ACTIVE_PATHS, &mut path_count, paths.as_mut_ptr(), &mut mode_count, modes.as_mut_ptr(), std::ptr::null_mut()) };
    if queried != 0 {
        return None;
    }
    for path in &paths[..(path_count as usize).min(paths.len())] {
        let mut source = DISPLAYCONFIG_SOURCE_DEVICE_NAME {
            header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
                r#type: DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME,
                size: size_of::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>() as u32,
                adapterId: path.sourceInfo.adapterId,
                id: path.sourceInfo.id,
            },
            viewGdiDeviceName: [0; 32],
        };
        // SAFETY: 请求包的头写好了类型和整个结构体的大小，系统只写这个结构体
        if unsafe { DisplayConfigGetDeviceInfo(&mut source.header) } == 0 && same_device_name(&source.viewGdiDeviceName, device) {
            return Some(path.targetInfo);
        }
    }
    None
}

fn same_device_name(a: &[u16; 32], b: &[u16; 32]) -> bool {
    let len = |s: &[u16; 32]| s.iter().position(|&c| c == 0).unwrap_or(s.len());
    a[0] != 0 && a[..len(a)] == b[..len(b)]
}

fn target_header<T>(target: &DISPLAYCONFIG_PATH_TARGET_INFO, kind: i32) -> DISPLAYCONFIG_DEVICE_INFO_HEADER {
    DISPLAYCONFIG_DEVICE_INFO_HEADER { r#type: kind, size: size_of::<T>() as u32, adapterId: target.adapterId, id: target.id }
}

/// 系统设置里这台显示器上 SDR 内容的亮度（尼特）。
fn sdr_white_nits(target: &DISPLAYCONFIG_PATH_TARGET_INFO) -> Option<f32> {
    use windows_sys::Win32::Devices::Display::{DISPLAYCONFIG_DEVICE_INFO_GET_SDR_WHITE_LEVEL, DISPLAYCONFIG_SDR_WHITE_LEVEL};
    let mut white = DISPLAYCONFIG_SDR_WHITE_LEVEL {
        header: target_header::<DISPLAYCONFIG_SDR_WHITE_LEVEL>(target, DISPLAYCONFIG_DEVICE_INFO_GET_SDR_WHITE_LEVEL),
        SDRWhiteLevel: 0,
    };
    // SAFETY: 请求头指定完整结构体大小，系统只写栈上的 white。
    (unsafe { DisplayConfigGetDeviceInfo(&mut white.header) } == 0).then_some(white.SDRWhiteLevel as f32 / 1000.0 * SCRGB_WHITE_NITS)
}
