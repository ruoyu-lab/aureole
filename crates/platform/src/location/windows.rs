//! Windows：`Windows.Devices.Geolocation.Geolocator`。先问访问权限（等结果会阻塞，在后台线程上），允许了再挂
//! 位置变了、状态变了两个事件；事件在系统的线程上来。系统设置里关了定位、没允许桌面应用用位置时是 `Denied`。

use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, Ordering};

use windows::Devices::Geolocation::{GeolocationAccessStatus, Geolocator, PositionAccuracy, PositionChangedEventArgs, PositionStatus, StatusChangedEventArgs};
use windows::Foundation::TypedEventHandler;
use windows::Win32::System::WinRT::{RO_INIT_MULTITHREADED, RoInitialize};

use super::{Fix, LocationFailure, LocationRequest, OnFix};
use crate::PlatformError;

struct Watch {
    locator: Geolocator,
    position_token: i64,
    status_token: i64,
}

/// 开着的位置更新；还在问权限的是 `None`（问完发现已经停了就不挂事件）
static WATCHES: Mutex<Option<HashMap<u32, Option<Watch>>>> = Mutex::new(None);
static NEXT_ID: AtomicU32 = AtomicU32::new(1);

fn watches() -> std::sync::MutexGuard<'static, Option<HashMap<u32, Option<Watch>>>> {
    WATCHES.lock().unwrap_or_else(|e| e.into_inner())
}

/// 从 1601 年起的百纳秒换成从 1970 年起的毫秒
fn unix_millis(universal: i64) -> f64 {
    (universal - 116_444_736_000_000_000) as f64 / 10_000.0
}

fn fix(args: &PositionChangedEventArgs) -> windows::core::Result<Fix> {
    let coordinate = args.Position()?.Coordinate()?;
    let point = coordinate.Point()?.Position()?;
    let optional = |value: windows::core::Result<windows::Foundation::IReference<f64>>| value.ok().and_then(|v| v.Value().ok()).filter(|v| v.is_finite());
    let altitude_accuracy = optional(coordinate.AltitudeAccuracy());
    Ok(Fix {
        latitude: point.Latitude,
        longitude: point.Longitude,
        accuracy: coordinate.Accuracy()?,
        altitude: altitude_accuracy.map(|_| point.Altitude),
        altitude_accuracy,
        heading: optional(coordinate.Heading()),
        speed: optional(coordinate.Speed()),
        timestamp: unix_millis(coordinate.Timestamp()?.UniversalTime),
    })
}

fn begin(id: u32, request: LocationRequest, on_fix: OnFix) -> windows::core::Result<()> {
    if Geolocator::RequestAccessAsync()?.join()? != GeolocationAccessStatus::Allowed {
        on_fix(Err(LocationFailure::Denied));
        return Ok(());
    }
    let locator = Geolocator::new()?;
    locator.SetDesiredAccuracy(if request.precise { PositionAccuracy::High } else { PositionAccuracy::Default })?;
    locator.SetMovementThreshold(request.distance_filter.max(0.0))?;
    let on_position = on_fix.clone();
    let position_token = locator.PositionChanged(&TypedEventHandler::<Geolocator, PositionChangedEventArgs>::new(move |_, args| {
        if let Some(args) = args.as_ref() {
            on_position(fix(args).map_err(|error| LocationFailure::Failed(error.message())));
        }
        Ok(())
    }))?;
    let status_token = locator.StatusChanged(&TypedEventHandler::<Geolocator, StatusChangedEventArgs>::new(move |_, args| {
        match args.as_ref().and_then(|args| args.Status().ok()) {
            Some(PositionStatus::Disabled) => on_fix(Err(LocationFailure::Denied)),
            Some(PositionStatus::NotAvailable) => on_fix(Err(LocationFailure::Unavailable("这台电脑定不了位".into()))),
            _ => {}
        }
        Ok(())
    }))?;
    let mut map = watches();
    match map.as_mut().and_then(|map| map.get_mut(&id)) {
        Some(slot) => *slot = Some(Watch { locator, position_token, status_token }),
        // 问权限期间已经停了
        None => {
            let _ = locator.RemovePositionChanged(position_token);
            let _ = locator.RemoveStatusChanged(status_token);
        }
    }
    Ok(())
}

pub(super) fn start(request: LocationRequest, on_fix: OnFix) -> Result<u32, PlatformError> {
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    watches().get_or_insert_with(HashMap::new).insert(id, None);
    let spawned = std::thread::Builder::new().name("aureole-location".into()).spawn(move || {
        // SAFETY: 这个线程第一次用 WinRT，进多线程套间
        let _ = unsafe { RoInitialize(RO_INIT_MULTITHREADED) };
        if let Err(error) = begin(id, request, on_fix.clone()) {
            on_fix(Err(LocationFailure::Failed(error.message())));
        }
    });
    spawned.map(|_| id).map_err(|error| PlatformError::System(format!("定位的线程开不出来：{error}").into()))
}

pub(super) fn stop(id: u32) {
    let watch = watches().as_mut().and_then(|map| map.remove(&id)).flatten();
    if let Some(watch) = watch {
        let _ = watch.locator.RemovePositionChanged(watch.position_token);
        let _ = watch.locator.RemoveStatusChanged(watch.status_token);
    }
}
