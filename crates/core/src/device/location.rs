//! 定位：设备此刻在哪，或者位置变了就告诉应用。

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use crate::oneshot::Done;
use crate::system::with_backend;

/// 一个位置（[`Location`]）
#[derive(Clone, Copy, Debug, PartialEq)]
#[non_exhaustive]
pub struct Position {
    /// 纬度（度，北正南负）
    pub latitude: f64,
    /// 经度（度，东正西负）
    pub longitude: f64,
    /// 水平精度：真实位置在这个半径（米）以内的把握大约是 68%
    pub accuracy: f64,
    /// 海拔（米）；不知道时是 `None`
    pub altitude: Option<f64>,
    /// 海拔的精度（米）
    pub altitude_accuracy: Option<f64>,
    /// 朝哪个方向走（度，正北是 0，顺时针）；没在动、不知道时是 `None`
    pub heading: Option<f64>,
    /// 速度（米每秒）
    pub speed: Option<f64>,
    /// 什么时候测的（可能比此刻早：系统给的上一次的位置）
    pub timestamp: SystemTime,
}

impl Position {
    /// 按纬度、经度、精度建，别的不知道，时间是此刻（测试、模拟用）
    pub fn new(latitude: f64, longitude: f64, accuracy: f64) -> Self {
        Self { latitude, longitude, accuracy, altitude: None, altitude_accuracy: None, heading: None, speed: None, timestamp: SystemTime::now() }
    }
}

/// 拿不到位置
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum LocationError {
    /// 用户没有允许、系统设置里关了定位：可以提示用户去设置里打开
    Denied,
    /// 这台设备、这个环境定不了位（没有定位服务；iOS 没写用途说明，Android 清单没声明权限）
    Unavailable(String),
    /// 等了 [`Location::timeout`] 还没有位置（在室内、信号不好）
    Timeout,
    /// 别的失败
    Failed(String),
}

impl std::fmt::Display for LocationError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Denied => f.write_str("没有允许用位置"),
            Self::Unavailable(reason) | Self::Failed(reason) => f.write_str(reason),
            Self::Timeout => f.write_str("等了很久还没有位置"),
        }
    }
}

impl std::error::Error for LocationError {}

/// 要什么样的位置（系统那一侧收到的）
#[derive(Clone, Copy, Debug, PartialEq)]
#[non_exhaustive]
pub struct LocationRequest {
    /// 精确的（几米）还是大概的（城市、街区）
    pub precise: bool,
    /// 移动超过多少米才告诉应用；`0` 是有新位置就告诉
    pub distance_filter: f64,
}

/// 有新位置、出错时系统那一侧调用（可能在别的线程上）
pub type OnLocation = Arc<dyn Fn(Result<Position, LocationError>) + Send + Sync>;

/// 定位：此刻在哪（[`Location::current`]），或者位置变了就告诉应用（[`Location::watch`]）。第一次用时系统问用户。
///
/// - iOS 要在打包设置的 `info-plist` 里写 `NSLocationWhenInUseUsageDescription`（问用户时显示的理由）
/// - Android 要在打包设置的 `android-permissions` 里写 `ACCESS_FINE_LOCATION`（精确的）或 `ACCESS_COARSE_LOCATION`（大概的），
///   用户可以只给大概的，这时位置就是大概的
/// - Windows 要在系统设置里允许桌面应用用位置；Linux 走 GeoClue
///
/// ```no_run
/// # async fn demo() {
/// use aureole::{Location, LocationError};
///
/// match Location::new().approximate().current().await {
///     Ok(here) => println!("{:.3}, {:.3}（±{:.0} 米）", here.latitude, here.longitude, here.accuracy),
///     Err(LocationError::Denied) => println!("去系统设置里允许用位置"),
///     Err(error) => println!("定不了位：{error}"),
/// }
/// # }
/// ```
#[derive(Clone, Debug)]
#[must_use = "要调 current() 或 watch() 才开始定位"]
pub struct Location {
    request: LocationRequest,
    timeout: Duration,
}

impl Default for Location {
    fn default() -> Self {
        Self::new()
    }
}

impl Location {
    /// 精确的位置，有新位置就告诉，`current` 最多等 30 秒
    pub fn new() -> Self {
        Self { request: LocationRequest { precise: true, distance_filter: 0.0 }, timeout: Duration::from_secs(30) }
    }

    /// 只要大概的位置（城市、街区）：省电，定得快，用户也更愿意给。天气、附近的店这类用它
    pub fn approximate(mut self) -> Self {
        self.request.precise = false;
        self
    }

    /// 移动超过多少米才告诉应用（[`Location::watch`] 用；省电）
    pub fn distance_filter(mut self, meters: f64) -> Self {
        self.request.distance_filter = meters.max(0.0);
        self
    }

    /// [`Location::current`] 最多等多久，过了是 [`LocationError::Timeout`]
    pub fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// 此刻的位置：拿到第一个就停。系统可能先给一个刚才的位置（看 [`Position::timestamp`]）
    pub async fn current(self) -> Result<Position, LocationError> {
        let request = self.request;
        let timeout = self.timeout;
        let id = Rc::new(Cell::new(None::<u32>));
        let started = id.clone();
        let mut timer = None;
        let result = crate::oneshot::wait(|done: Done<Result<Position, LocationError>>| {
            // 位置和超时谁先到算谁的
            let done = Arc::new(Mutex::new(Some(done)));
            let finish = {
                let done = done.clone();
                move |result| {
                    if let Some(done) = done.lock().unwrap_or_else(|e| e.into_inner()).take() {
                        done(result);
                    }
                }
            };
            let first = finish.clone();
            match start(request, Arc::new(first)) {
                Ok(watch) => started.set(Some(watch)),
                Err(error) => return finish(Err(error)),
            }
            timer = Some(crate::after(timeout, move || finish(Err(LocationError::Timeout))));
        })
        .await;
        if let Some(timer) = timer {
            timer.cancel();
        }
        if let Some(watch) = id.get() {
            stop(watch);
        }
        result
    }

    /// 位置变了就调用 `f`（在主线程上），直到返回的 [`LocationWatch`] 被丢掉或 [`LocationWatch::stop`]。
    /// 用户没允许、系统关了定位时 `f` 收到 [`LocationError::Denied`]；这个平台没有定位时马上返回错误
    pub fn watch(self, f: impl Fn(Result<Position, LocationError>) + 'static) -> Result<LocationWatch, LocationError> {
        let handle = NEXT_WATCH.with(|next| {
            let handle = next.get();
            next.set(handle + 1);
            handle
        });
        let main = crate::main_thread_sender();
        let on_update: OnLocation = Arc::new(move |result| {
            let _ = main.send(move || {
                let callback = WATCHES.with(|watches| watches.borrow().get(&handle).map(|(_, f)| f.clone()));
                if let Some(callback) = callback {
                    callback(result);
                }
            });
        });
        let id = start(self.request, on_update)?;
        WATCHES.with(|watches| watches.borrow_mut().insert(handle, (id, Rc::new(f))));
        Ok(LocationWatch { handle })
    }
}

/// 开着的位置更新：句柄 → 系统那一侧的编号、回调
type Watches = HashMap<u64, (u32, Rc<dyn Fn(Result<Position, LocationError>)>)>;

thread_local! {
    static WATCHES: RefCell<Watches> = RefCell::new(Watches::new());
    static NEXT_WATCH: Cell<u64> = const { Cell::new(1) };
}

fn start(request: LocationRequest, on_update: OnLocation) -> Result<u32, LocationError> {
    with_backend(|backend| backend.start_location(request, on_update)).unwrap_or_else(|| Err(LocationError::Unavailable("没有装上系统那一侧的实现".into())))
}

fn stop(id: u32) {
    let _ = with_backend(|backend| backend.stop_location(id));
}

/// 开着的位置更新（[`Location::watch`]）：丢掉就停（定位很费电，不用了就停）
#[must_use = "丢掉就停了：留着它，不要位置了再丢"]
#[derive(Debug)]
pub struct LocationWatch {
    handle: u64,
}

impl LocationWatch {
    /// 停掉（和丢掉一样）
    pub fn stop(self) {}
}

impl Drop for LocationWatch {
    fn drop(&mut self) {
        if let Some((id, _)) = WATCHES.with(|watches| watches.borrow_mut().remove(&self.handle)) {
            stop(id);
        }
    }
}
