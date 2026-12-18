//! 定位：设备此刻在哪（纬度、经度、精度，有时还有海拔、方向、速度）。
//!
//! - macOS、iOS：`CoreLocation`（`CLLocationManager`，主线程上建、回调在主线程）。iOS 要在 Info.plist 写
//!   `NSLocationWhenInUseUsageDescription`，第一次用时系统问用户
//! - Windows：`Windows.Devices.Geolocation`（系统设置里要允许桌面应用用位置）
//! - Linux：GeoClue2（D-Bus）
//! - Android：系统的 `LocationManager`（不依赖谷歌服务），在 `android.rs` 和框架的 Java 活动里；清单要声明定位权限
//!
//! 一次开始一个"位置更新"（编号），位置变了就回调，停掉为止；只要一次时调用方拿到第一个就停。

use std::sync::Arc;

use crate::PlatformError;

/// 要什么样的位置
#[derive(Clone, Copy, Debug, PartialEq)]
#[non_exhaustive]
pub struct LocationRequest {
    /// 要精确的位置（GPS，几米）；`false` 是大概的（城市、街区，省电，用户也更愿意给）
    pub precise: bool,
    /// 移动超过多少米才回调；`0` 是有新位置就回调
    pub distance_filter: f64,
}

impl Default for LocationRequest {
    fn default() -> Self {
        Self { precise: true, distance_filter: 0.0 }
    }
}

/// 一个位置
#[derive(Clone, Copy, Debug, PartialEq)]
#[non_exhaustive]
pub struct Fix {
    /// 纬度（度，北正南负）
    pub latitude: f64,
    /// 经度（度，东正西负）
    pub longitude: f64,
    /// 水平精度：真实位置在这个半径（米）以内的把握大约是 68%
    pub accuracy: f64,
    /// 海拔（米）
    pub altitude: Option<f64>,
    /// 海拔的精度（米）
    pub altitude_accuracy: Option<f64>,
    /// 朝哪个方向走（度，正北是 0，顺时针）
    pub heading: Option<f64>,
    /// 速度（米每秒）
    pub speed: Option<f64>,
    /// 什么时候测的（从 1970 年起的毫秒）
    pub timestamp: f64,
}

impl Fix {
    /// 按纬度、经度、精度建，别的没有，时间是此刻
    pub fn new(latitude: f64, longitude: f64, accuracy: f64) -> Self {
        let timestamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs_f64() * 1000.0).unwrap_or(0.0);
        Self { latitude, longitude, accuracy, altitude: None, altitude_accuracy: None, heading: None, speed: None, timestamp }
    }
}

/// 拿不到位置
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum LocationFailure {
    /// 用户没有允许、系统设置里关了定位
    Denied,
    /// 这台设备、这个环境定不了位（没有定位服务、应用没声明用途或权限）
    Unavailable(String),
    /// 别的失败
    Failed(String),
}

/// 有新位置或者出错时调用（可能在别的线程上）
pub type OnFix = Arc<dyn Fn(Result<Fix, LocationFailure>) + Send + Sync>;

#[cfg(any(target_os = "macos", target_os = "ios"))]
mod apple;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "windows")]
mod windows;

/// 开始位置更新，返回编号。在主线程上调用
pub(crate) fn start(request: LocationRequest, on_fix: OnFix) -> Result<u32, PlatformError> {
    #[cfg(any(target_os = "macos", target_os = "ios"))]
    return apple::start(request, on_fix);
    #[cfg(target_os = "windows")]
    return windows::start(request, on_fix);
    #[cfg(target_os = "linux")]
    return linux::start(request, on_fix);
    #[cfg(target_os = "android")]
    return crate::android::start_location(request, on_fix);
    #[allow(unreachable_code)]
    {
        let _ = (request, on_fix);
        Err(PlatformError::Unsupported("这个平台没有定位".into()))
    }
}

/// 停掉；不认识的编号什么都不做。在主线程上调用
pub(crate) fn stop(id: u32) {
    #[cfg(any(target_os = "macos", target_os = "ios"))]
    apple::stop(id);
    #[cfg(target_os = "windows")]
    windows::stop(id);
    #[cfg(target_os = "linux")]
    linux::stop(id);
    #[cfg(target_os = "android")]
    crate::android::stop_location(id);
    #[cfg(not(any(target_os = "macos", target_os = "ios", target_os = "windows", target_os = "linux", target_os = "android")))]
    let _ = id;
}
