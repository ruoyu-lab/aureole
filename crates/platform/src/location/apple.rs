//! macOS、iOS：`CoreLocation`。每个位置更新一个 `CLLocationManager` 和它的代理，都在主线程上（回调在主线程的运行循环里）。
//! 还没问过用户时先请求"使用期间"的授权，授权变了再开始；拒绝了就报 `Denied`。

use std::cell::RefCell;
use std::collections::HashMap;

use objc2::encode::{Encode, Encoding};
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, class, define_class, msg_send};
use objc2_foundation::{NSArray, NSObject, NSObjectProtocol};

use super::{Fix, LocationFailure, LocationRequest, OnFix};
use crate::PlatformError;

#[link(name = "CoreLocation", kind = "framework")]
unsafe extern "C" {
    static kCLLocationAccuracyBest: f64;
    static kCLLocationAccuracyReduced: f64;
}

/// `CLLocationCoordinate2D`
#[repr(C)]
#[derive(Clone, Copy)]
struct Coordinate {
    latitude: f64,
    longitude: f64,
}

// SAFETY: 和系统的结构一样：两个双精度数
unsafe impl Encode for Coordinate {
    const ENCODING: Encoding = Encoding::Struct("CLLocationCoordinate2D", &[f64::ENCODING, f64::ENCODING]);
}

/// `CLAuthorizationStatus`
const NOT_DETERMINED: i32 = 0;
const RESTRICTED: i32 = 1;
const DENIED: i32 = 2;
/// `kCLErrorDenied`
const ERROR_DENIED: isize = 1;
/// `kCLErrorLocationUnknown`：暂时没定到，系统会接着试
const ERROR_UNKNOWN: isize = 0;

struct Ivars {
    id: u32,
}

struct Watch {
    manager: Retained<AnyObject>,
    _delegate: Retained<Delegate>,
    on_fix: OnFix,
}

thread_local! {
    static WATCHES: RefCell<HashMap<u32, Watch>> = RefCell::new(HashMap::new());
    static NEXT_ID: std::cell::Cell<u32> = const { std::cell::Cell::new(1) };
}

fn report(id: u32, result: Result<Fix, LocationFailure>) {
    let on_fix = WATCHES.with(|watches| watches.borrow().get(&id).map(|watch| watch.on_fix.clone()));
    if let Some(on_fix) = on_fix {
        on_fix(result);
    }
}

/// 授权变了（包括第一次建好时）：允许了就开始，拒绝了就报告
fn authorization_changed(id: u32, manager: &AnyObject) {
    // SAFETY: 主线程上读授权状态
    let status: i32 = unsafe { msg_send![manager, authorizationStatus] };
    match status {
        NOT_DETERMINED => {}
        RESTRICTED | DENIED => report(id, Err(LocationFailure::Denied)),
        _ => {
            // SAFETY: 允许了：开始更新
            let _: () = unsafe { msg_send![manager, startUpdatingLocation] };
        }
    }
}

define_class!(
    // SAFETY: `NSObject` 可以子类化；只在主线程上由定位服务回调，没有自定义的 Drop
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = Ivars]
    #[name = "AureoleLocationDelegate"]
    struct Delegate;

    unsafe impl NSObjectProtocol for Delegate {}

    impl Delegate {
        #[unsafe(method(locationManagerDidChangeAuthorization:))]
        fn did_change_authorization(&self, manager: &AnyObject) {
            authorization_changed(self.ivars().id, manager);
        }

        #[unsafe(method(locationManager:didUpdateLocations:))]
        fn did_update(&self, _manager: &AnyObject, locations: &NSArray<AnyObject>) {
            if let Some(location) = locations.lastObject() {
                report(self.ivars().id, Ok(fix(&location)));
            }
        }

        #[unsafe(method(locationManager:didFailWithError:))]
        fn did_fail(&self, _manager: &AnyObject, error: &AnyObject) {
            // SAFETY: 读错误的代码和说明
            let (code, message) = unsafe {
                let code: isize = msg_send![error, code];
                let text: Option<Retained<objc2_foundation::NSString>> = msg_send![error, localizedDescription];
                (code, text.map(|t| t.to_string()).unwrap_or_default())
            };
            match code {
                ERROR_UNKNOWN => {}
                ERROR_DENIED => report(self.ivars().id, Err(LocationFailure::Denied)),
                _ => report(self.ivars().id, Err(LocationFailure::Failed(message))),
            }
        }
    }
);

/// 系统的位置换成 [`Fix`]：负的精度、方向、速度是"不知道"
fn fix(location: &AnyObject) -> Fix {
    // SAFETY: 读 `CLLocation` 的属性
    unsafe {
        let coordinate: Coordinate = msg_send![location, coordinate];
        let accuracy: f64 = msg_send![location, horizontalAccuracy];
        let altitude: f64 = msg_send![location, altitude];
        let vertical: f64 = msg_send![location, verticalAccuracy];
        let course: f64 = msg_send![location, course];
        let speed: f64 = msg_send![location, speed];
        let date: Retained<AnyObject> = msg_send![location, timestamp];
        let seconds: f64 = msg_send![&*date, timeIntervalSince1970];
        let known = |value: f64| (value >= 0.0).then_some(value);
        Fix {
            latitude: coordinate.latitude,
            longitude: coordinate.longitude,
            accuracy,
            altitude: known(vertical).map(|_| altitude),
            altitude_accuracy: known(vertical),
            heading: known(course),
            speed: known(speed),
            timestamp: seconds * 1000.0,
        }
    }
}

/// iOS 要在 Info.plist 写用途说明，不写时系统不问用户、也不给位置
#[cfg(target_os = "ios")]
fn usage_declared() -> bool {
    let key = objc2_foundation::NSString::from_str("NSLocationWhenInUseUsageDescription");
    objc2_foundation::NSBundle::mainBundle().objectForInfoDictionaryKey(&key).is_some()
}

pub(super) fn start(request: LocationRequest, on_fix: OnFix) -> Result<u32, PlatformError> {
    let mtm = MainThreadMarker::new().ok_or_else(|| PlatformError::System("定位要在主线程上开始".into()))?;
    #[cfg(target_os = "ios")]
    if !usage_declared() {
        return Err(PlatformError::Unsupported("定位要在打包设置的 info-plist 里写 NSLocationWhenInUseUsageDescription".into()));
    }
    let id = NEXT_ID.with(|next| {
        let id = next.get();
        next.set(id + 1);
        id
    });
    let delegate: Retained<Delegate> = {
        let delegate = Delegate::alloc(mtm).set_ivars(Ivars { id });
        // SAFETY: 父类 `NSObject` 的 `init`
        unsafe { msg_send![super(delegate), init] }
    };
    // SAFETY: 主线程上建定位管理器、设代理和精度；代理由 `Watch` 留住
    let manager: Retained<AnyObject> = unsafe {
        let manager: Retained<AnyObject> = msg_send![class!(CLLocationManager), new];
        let _: () = msg_send![&*manager, setDelegate: &*delegate];
        let accuracy = if request.precise { kCLLocationAccuracyBest } else { kCLLocationAccuracyReduced };
        let _: () = msg_send![&*manager, setDesiredAccuracy: accuracy];
        let filter = if request.distance_filter > 0.0 { request.distance_filter } else { -1.0 };
        let _: () = msg_send![&*manager, setDistanceFilter: filter];
        manager
    };
    WATCHES.with(|watches| watches.borrow_mut().insert(id, Watch { manager: manager.clone(), _delegate: delegate, on_fix }));
    // SAFETY: 读授权状态
    let status: i32 = unsafe { msg_send![&*manager, authorizationStatus] };
    if status == NOT_DETERMINED {
        // SAFETY: 没问过时请求"使用期间"的授权（结果经代理回来）
        let _: () = unsafe { msg_send![&*manager, requestWhenInUseAuthorization] };
    } else {
        authorization_changed(id, &manager);
    }
    Ok(id)
}

pub(super) fn stop(id: u32) {
    if let Some(watch) = WATCHES.with(|watches| watches.borrow_mut().remove(&id)) {
        // SAFETY: 主线程上停掉、解开代理
        unsafe {
            let _: () = msg_send![&*watch.manager, stopUpdatingLocation];
            let _: () = msg_send![&*watch.manager, setDelegate: std::ptr::null::<AnyObject>()];
        }
    }
}
