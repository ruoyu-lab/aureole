//! Android 的系统集成。
//!
//! 运行时的 Android 宿主启动时登记 Java 虚拟机和活动对象（[`set_activity`]）。剪贴板、打开网址、触感、语言、省电模式
//! 都调活动上以 `aureole` 开头的方法（经 JNI，任何线程都能调：用到时把线程挂到虚拟机上）。
//! 深浅色和减少动态效果由宿主在系统配置变化时推过来（[`set_appearance`]），经和桌面相同的设置监听通知运行时。

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicI8, AtomicI32, Ordering};
use std::sync::{Mutex, OnceLock, RwLock};

use jni::JavaVM;
use jni::objects::{GlobalRef, JObject, JString, JValue};

use crate::backend::Haptic;
use crate::system::{DialogDone, DialogKind, DialogOptions, SettingsChanged};
use crate::{NotificationActivation, NotificationRequest, NotificationResponse, OnNotificationActivation, OnNotificationResponse, PlatformError};

static VM: OnceLock<JavaVM> = OnceLock::new();
/// 现在的活动：系统重建活动（进程还在）时换成新的
static ACTIVITY: RwLock<Option<GlobalRef>> = RwLock::new(None);
/// -1 还没推过来，0 浅色，1 深色
static DARK: AtomicI8 = AtomicI8::new(-1);
/// 0 关，1 开
static REDUCE_MOTION: AtomicI8 = AtomicI8::new(0);
static WATCHERS: Mutex<Vec<SettingsChanged>> = Mutex::new(Vec::new());

/// 打包时带上的资源解压到的目录（活动启动时推来，见 [`set_resource_dir`]）
static RESOURCES: OnceLock<std::path::PathBuf> = OnceLock::new();

/// 宿主登记资源解压到的目录（活动第一次启动、每次更新以后从安装包的 `assets/aureole-resources` 解压过去）
pub fn set_resource_dir(dir: std::path::PathBuf) {
    let _ = RESOURCES.set(dir);
}

pub(crate) fn resource_dir() -> Option<std::path::PathBuf> {
    RESOURCES.get().cloned()
}

/// 开始（`true`）、停止要显示同步的帧回调（帧时钟开着时要，暂停时不要：没事做时不唤醒任何线程）
pub(crate) fn request_vsync(active: bool) {
    with_activity("aureoleVsync", |env, activity| env.call_method(activity, "aureoleVsync", "(Z)V", &[JValue::Bool(u8::from(active))]).map(|_| ()));
}

/// Java 虚拟机的指针（读屏的适配器用它自己那一版 JNI 绑定接上同一个虚拟机）
pub fn java_vm_pointer() -> Option<*mut std::ffi::c_void> {
    VM.get().map(|vm| vm.get_java_vm_pointer().cast())
}

/// 活动现在画画面的视图（全局引用）
pub fn activity_view() -> Option<GlobalRef> {
    with_activity("aureoleView", |env, activity| {
        let view = env.call_method(activity, "aureoleView", "()Landroid/view/View;", &[])?.l()?;
        if view.is_null() {
            return Ok(None);
        }
        env.new_global_ref(view).map(Some)
    })
    .flatten()
}

/// 宿主登记 Java 虚拟机和活动对象（全局引用）。系统重建活动时再登记，换成新的
pub fn set_activity(vm: JavaVM, activity: GlobalRef) {
    let _ = VM.set(vm);
    *ACTIVITY.write().unwrap_or_else(|e| e.into_inner()) = Some(activity);
}

/// 只由系统界面线程在当前活动的 onDestroy 内同步调用。
/// 旧活动的销毁回调已由 Java 侧按对象身份过滤，不能在异步队列里清除新活动。
pub fn clear_activity() {
    let previous = ACTIVITY.write().unwrap_or_else(|e| e.into_inner()).take();
    drop(previous);
}

/// 宿主在启动和系统配置变化时推来深浅色、减少动态效果（系统设置里的"移除动画"）。变了时通知设置监听
pub fn set_appearance(dark: bool, reduce_motion: bool) {
    let before = DARK.swap(i8::from(dark), Ordering::AcqRel);
    let motion_before = REDUCE_MOTION.swap(i8::from(reduce_motion), Ordering::AcqRel);
    if before != -1 && (before != i8::from(dark) || motion_before != i8::from(reduce_motion)) {
        let watchers = WATCHERS.lock().unwrap_or_else(|e| e.into_inner());
        for watcher in watchers.iter() {
            watcher();
        }
    }
}

/// 在挂到虚拟机上的线程里调活动上的方法（运行时的宿主也用它：弹出软键盘、通知输入法）。
/// 没登记、Java 那边抛了异常时是 `None`（异常记进日志、清掉）
pub fn with_activity<R>(what: &str, f: impl FnOnce(&mut jni::JNIEnv, &JObject) -> jni::errors::Result<R>) -> Option<R> {
    let vm = VM.get()?;
    let activity = ACTIVITY.read().unwrap_or_else(|e| e.into_inner()).clone()?;
    let mut env = match vm.attach_current_thread_permanently() {
        Ok(env) => env,
        Err(e) => {
            tracing::warn!("{what}：线程挂不到 Java 虚拟机上：{e}");
            return None;
        }
    };
    // 长期附着的框架线程没有每次 Java 调用返回时的自动回收。
    // 一次调用一个局部引用帧，要跨调用保存的对象由调用方显式转为全局引用。
    match env.with_local_frame(16, |env| f(env, activity.as_obj())) {
        Ok(value) => Some(value),
        Err(e) => {
            if env.exception_check().unwrap_or(false) {
                let _ = env.exception_describe();
                let _ = env.exception_clear();
            }
            tracing::warn!("{what}：{e}");
            None
        }
    }
}

/// 调活动上返回字符串的方法（没有参数）；返回 `null` 时是 `None`
fn string_method(name: &str) -> Option<String> {
    with_activity(name, |env, activity| {
        let value = env.call_method(activity, name, "()Ljava/lang/String;", &[])?.l()?;
        if value.is_null() {
            return Ok(None);
        }
        let text: String = env.get_string(&JString::from(value))?.into();
        Ok(Some(text))
    })
    .flatten()
}

pub(crate) fn preferred_language() -> Option<String> {
    string_method("aureoleLanguage").filter(|l| !l.is_empty())
}

pub(crate) fn bundle_name() -> Option<String> {
    string_method("aureoleAppName").filter(|n| !n.is_empty())
}

pub(crate) fn is_low_power_mode() -> bool {
    with_activity("aureoleLowPower", |env, activity| env.call_method(activity, "aureoleLowPower", "()Z", &[])?.z()).unwrap_or(false)
}

pub(crate) fn open_url(url: &str) -> bool {
    with_activity("aureoleOpenUrl", |env, activity| {
        let url = env.new_string(url)?;
        env.call_method(activity, "aureoleOpenUrl", "(Ljava/lang/String;)Z", &[JValue::Object(&url)])?.z()
    })
    .unwrap_or(false)
}

/// 触感：活动按种类挑系统的触感常量（`HapticFeedbackConstants`），在它的视图上做
pub(crate) fn haptic(kind: Haptic) {
    let code = match kind {
        Haptic::Light => 0,
        Haptic::Medium => 1,
        Haptic::Heavy => 2,
        Haptic::Selection => 3,
        Haptic::Success => 4,
        Haptic::Warning => 5,
        Haptic::Error => 6,
    };
    with_activity("aureoleHaptic", |env, activity| env.call_method(activity, "aureoleHaptic", "(I)V", &[JValue::Int(code)]).map(|_| ()));
}

/// 屏幕常亮：窗口的常亮标志（活动转到界面线程上设）
pub(crate) fn set_keep_awake(on: bool) -> bool {
    with_activity("aureoleKeepAwake", |env, activity| env.call_method(activity, "aureoleKeepAwake", "(Z)V", &[JValue::Bool(u8::from(on))]).map(|_| ())).is_some()
}

/// 屏幕方向：活动要的方向（0 跟着设备，1 竖着，2 横着；都按传感器在两个方向里转）
pub(crate) fn set_orientation(orientation: crate::Orientation) -> bool {
    let how = match orientation {
        crate::Orientation::Portrait => 1,
        crate::Orientation::Landscape => 2,
        _ => 0,
    };
    with_activity("aureoleOrientation", |env, activity| env.call_method(activity, "aureoleOrientation", "(I)V", &[JValue::Int(how)]).map(|_| ())).is_some()
}

// ---------- 原生覆盖层 ----------

/// 把覆盖层放到元素的位置（活动的 `aureoleOverlayPlace`，转到界面线程上摆）；见 [`crate::overlay`]
pub(crate) fn place_overlay(id: u64, frame: [f32; 4], visible: Option<[f32; 4]>) {
    let shown = visible.is_some();
    let visible = visible.unwrap_or_default();
    with_activity("aureoleOverlayPlace", |env, activity| {
        let args = [
            JValue::Long(id as i64),
            JValue::Float(frame[0]),
            JValue::Float(frame[1]),
            JValue::Float(frame[2]),
            JValue::Float(frame[3]),
            JValue::Float(visible[0]),
            JValue::Float(visible[1]),
            JValue::Float(visible[2]),
            JValue::Float(visible[3]),
            JValue::Bool(u8::from(shown)),
        ];
        env.call_method(activity, "aureoleOverlayPlace", "(JFFFFFFFFZ)V", &args).map(|_| ())
    });
}

// ---------- 生物识别 ----------

/// 等结果的确认：编号 → 回调
static AUTHENTICATIONS: Mutex<Vec<(i32, crate::BiometricDone)>> = Mutex::new(Vec::new());
static NEXT_AUTHENTICATION: AtomicI32 = AtomicI32::new(1);

/// 能用的生物识别（活动看系统有哪些硬件、录入了没有：0 没有，1 面容，2 指纹，3 虹膜，4 别的）
pub(crate) fn biometric_kind() -> Option<crate::BiometricKind> {
    let kind = with_activity("aureoleBiometricKind", |env, activity| env.call_method(activity, "aureoleBiometricKind", "()I", &[])?.i())?;
    match kind {
        1 => Some(crate::BiometricKind::Face),
        2 => Some(crate::BiometricKind::Fingerprint),
        3 => Some(crate::BiometricKind::Iris),
        4 => Some(crate::BiometricKind::Other),
        _ => None,
    }
}

/// 系统的 `BiometricPrompt`（活动的 `aureoleAuthenticate`），结果经 [`biometric_done`] 回来
pub(crate) fn authenticate(request: crate::BiometricRequest, done: crate::BiometricDone) {
    let id = NEXT_AUTHENTICATION.fetch_add(1, Ordering::Relaxed);
    AUTHENTICATIONS.lock().unwrap_or_else(|e| e.into_inner()).push((id, done));
    let shown = with_activity("aureoleAuthenticate", |env, activity| {
        let reason = env.new_string(&request.reason)?;
        let cancel = match &request.cancel_label {
            Some(label) => JObject::from(env.new_string(label)?),
            None => JObject::null(),
        };
        let args = [JValue::Int(id), JValue::Object(&reason), JValue::Bool(u8::from(request.allow_passcode)), JValue::Object(&cancel)];
        env.call_method(activity, "aureoleAuthenticate", "(ILjava/lang/String;ZLjava/lang/String;)V", &args).map(|_| ())
    });
    if shown.is_none() {
        biometric_done(id, 4, "弹不出系统的确认".into());
    }
}

/// 确认的结果回来了（运行时的 JNI 入口调它）：0 成功，1 取消，2 没录入，3 锁住了，4 用不了，5 别的失败
pub fn biometric_done(id: i32, code: i32, message: String) {
    let done = {
        let mut pending = AUTHENTICATIONS.lock().unwrap_or_else(|e| e.into_inner());
        pending.iter().position(|(i, _)| *i == id).map(|at| pending.remove(at).1)
    };
    let Some(done) = done else { return };
    done(match code {
        0 => Ok(()),
        1 => Err(crate::BiometricFailure::Canceled),
        2 => Err(crate::BiometricFailure::NotEnrolled),
        3 => Err(crate::BiometricFailure::Lockout),
        4 => Err(crate::BiometricFailure::Unavailable(message)),
        _ => Err(crate::BiometricFailure::Failed(message)),
    });
}

// ---------- 定位 ----------

/// 开着的位置更新：编号 → 回调
static LOCATIONS: Mutex<Vec<(i32, crate::OnFix)>> = Mutex::new(Vec::new());
static NEXT_LOCATION: AtomicI32 = AtomicI32::new(1);

/// 系统的 `LocationManager`（活动的 `aureoleLocationStart`：先要权限，再在各个定位来源上挂监听），位置经 [`location_update`] 回来
pub(crate) fn start_location(request: crate::LocationRequest, on_fix: crate::OnFix) -> Result<u32, PlatformError> {
    let id = NEXT_LOCATION.fetch_add(1, Ordering::Relaxed);
    LOCATIONS.lock().unwrap_or_else(|e| e.into_inner()).push((id, on_fix));
    let started = with_activity("aureoleLocationStart", |env, activity| {
        let args = [JValue::Int(id), JValue::Bool(u8::from(request.precise)), JValue::Float(request.distance_filter.max(0.0) as f32)];
        env.call_method(activity, "aureoleLocationStart", "(IZF)V", &args).map(|_| ())
    });
    if started.is_none() {
        LOCATIONS.lock().unwrap_or_else(|e| e.into_inner()).retain(|(i, _)| *i != id);
        return Err(PlatformError::System("开始不了定位".into()));
    }
    Ok(id as u32)
}

pub(crate) fn stop_location(id: u32) {
    let id = id as i32;
    LOCATIONS.lock().unwrap_or_else(|e| e.into_inner()).retain(|(i, _)| *i != id);
    with_activity("aureoleLocationStop", |env, activity| env.call_method(activity, "aureoleLocationStop", "(I)V", &[JValue::Int(id)]).map(|_| ()));
}

/// 活动交来的位置或错误（运行时的 JNI 入口调它）。`code`：0 位置，1 没允许，2 用不了，3 别的失败；
/// 位置的可选值是 NaN 时是不知道
#[allow(clippy::too_many_arguments)]
pub fn location_update(id: i32, code: i32, message: String, latitude: f64, longitude: f64, accuracy: f64, altitude: f64, altitude_accuracy: f64, heading: f64, speed: f64, timestamp: f64) {
    let on_fix = LOCATIONS.lock().unwrap_or_else(|e| e.into_inner()).iter().find(|(i, _)| *i == id).map(|(_, f)| f.clone());
    let Some(on_fix) = on_fix else { return };
    let known = |value: f64| value.is_finite().then_some(value);
    on_fix(match code {
        0 => {
            let mut fix = crate::Fix::new(latitude, longitude, accuracy);
            fix.altitude = known(altitude);
            fix.altitude_accuracy = known(altitude_accuracy);
            fix.heading = known(heading);
            fix.speed = known(speed);
            fix.timestamp = timestamp;
            Ok(fix)
        }
        1 => Err(crate::LocationFailure::Denied),
        2 => Err(crate::LocationFailure::Unavailable(message)),
        _ => Err(crate::LocationFailure::Failed(message)),
    });
}

/// 安全存储：活动用 Keystore 里的密钥加密以后存在应用的私有设置里。Java 那边出错时（密钥用不了）这里是 `None`
fn secret_call<R>(what: &str, f: impl FnOnce(&mut jni::JNIEnv, &JObject) -> jni::errors::Result<R>) -> Result<R, PlatformError> {
    with_activity(what, f).ok_or_else(|| PlatformError::System(format!("{what}：Keystore 出错（详情在系统日志里）").into()))
}

pub(crate) fn read_secret(key: &str) -> Result<Option<Vec<u8>>, PlatformError> {
    secret_call("aureoleSecretRead", |env, activity| {
        let key = env.new_string(key)?;
        let value = env.call_method(activity, "aureoleSecretRead", "(Ljava/lang/String;)[B", &[JValue::Object(&key)])?.l()?;
        if value.is_null() {
            return Ok(None);
        }
        env.convert_byte_array(jni::objects::JByteArray::from(value)).map(Some)
    })
}

pub(crate) fn write_secret(key: &str, value: &[u8]) -> Result<(), PlatformError> {
    secret_call("aureoleSecretWrite", |env, activity| {
        let key = env.new_string(key)?;
        let value = env.byte_array_from_slice(value)?;
        env.call_method(activity, "aureoleSecretWrite", "(Ljava/lang/String;[B)V", &[JValue::Object(&key), JValue::Object(&value)]).map(|_| ())
    })
}

pub(crate) fn delete_secret(key: &str) -> Result<(), PlatformError> {
    secret_call("aureoleSecretDelete", |env, activity| {
        let key = env.new_string(key)?;
        env.call_method(activity, "aureoleSecretDelete", "(Ljava/lang/String;)V", &[JValue::Object(&key)]).map(|_| ())
    })
}

pub(crate) fn alert(title: &str, message: &str) {
    with_activity("aureoleAlert", |env, activity| {
        let title = env.new_string(title)?;
        let message = env.new_string(message)?;
        env.call_method(activity, "aureoleAlert", "(Ljava/lang/String;Ljava/lang/String;)V", &[JValue::Object(&title), JValue::Object(&message)]).map(|_| ())
    });
}

/// 进行中的文件选择：编号 -> 选完时的回调
static FILE_DIALOGS: Mutex<Vec<(i32, DialogDone)>> = Mutex::new(Vec::new());
static NEXT_FILE_DIALOG: AtomicI32 = AtomicI32::new(1);

/// 系统的文件选择（存储访问框架）。选的文件拷进缓存目录再交出路径（和 iOS 一样，回调以后照普通文件读）；
/// 存文件交出缓存目录里的一个空文件，应用写完关上时拷到用户选的位置。选文件夹：系统给的是内容地址、不是路径，不支持
pub(crate) fn file_dialog(options: DialogOptions, done: DialogDone) {
    let kind = match options.kind {
        DialogKind::OpenFile => 0,
        DialogKind::Save => 2,
        DialogKind::OpenDirectory => {
            tracing::warn!("Android 上选文件夹给不出路径，不支持");
            done(Vec::new());
            return;
        }
    };
    let id = NEXT_FILE_DIALOG.fetch_add(1, Ordering::Relaxed);
    let extensions: Vec<&str> = options.filters.iter().flat_map(|f| f.extensions.iter().map(String::as_str)).collect();
    FILE_DIALOGS.lock().unwrap_or_else(|e| e.into_inner()).push((id, done));
    let shown = with_activity("aureoleFileDialog", |env, activity| {
        let array = env.new_object_array(extensions.len() as i32, "java/lang/String", JObject::null())?;
        for (i, extension) in extensions.iter().enumerate() {
            let text = env.new_string(extension)?;
            env.set_object_array_element(&array, i as i32, text)?;
        }
        let name = match &options.file_name {
            Some(name) => JObject::from(env.new_string(name)?),
            None => JObject::null(),
        };
        let args = [JValue::Int(id), JValue::Int(kind), JValue::Bool(u8::from(options.multiple)), JValue::Object(&array), JValue::Object(&name)];
        env.call_method(activity, "aureoleFileDialog", "(IIZ[Ljava/lang/String;Ljava/lang/String;)V", &args).map(|_| ())
    });
    if shown.is_none() {
        file_dialog_done(id, Vec::new());
    }
}

/// 登记一个等结果的回调，调活动上的方法弹出；调不成时马上交回空的
fn start_picker(done: DialogDone, show: impl FnOnce(&mut jni::JNIEnv, &JObject, i32) -> jni::errors::Result<()>) {
    let id = NEXT_FILE_DIALOG.fetch_add(1, Ordering::Relaxed);
    FILE_DIALOGS.lock().unwrap_or_else(|e| e.into_inner()).push((id, done));
    if with_activity("选照片、拍照", |env, activity| show(env, activity, id)).is_none() {
        file_dialog_done(id, Vec::new());
    }
}

pub(crate) mod media {
    use super::*;
    use crate::ShareContent;

    /// 系统的照片选择：选好的拷进缓存目录再交出路径（见活动的 `aureolePickPhotos`）
    pub(crate) fn pick_photos(limit: usize, include_videos: bool, done: DialogDone) {
        let limit = i32::try_from(limit.max(1)).unwrap_or(i32::MAX);
        start_picker(done, |env, activity, id| {
            let args = [JValue::Int(id), JValue::Int(limit), JValue::Bool(u8::from(include_videos))];
            env.call_method(activity, "aureolePickPhotos", "(IIZ)V", &args).map(|_| ())
        });
    }

    /// 系统的相机：拍好的照片在缓存目录里
    pub(crate) fn take_photo(done: DialogDone) {
        start_picker(done, |env, activity, id| env.call_method(activity, "aureoleTakePhoto", "(I)V", &[JValue::Int(id)]).map(|_| ()));
    }

    /// 系统的分享选择：网址接在文字后面（另起一行），文件经内容地址交出去
    pub(crate) fn share(content: &ShareContent) -> Result<(), PlatformError> {
        let text = match (&content.text, &content.url) {
            (Some(text), Some(url)) => Some(format!("{text}\n{url}")),
            (text, url) => text.clone().or_else(|| url.clone()),
        };
        let paths: Vec<String> = content.files.iter().map(|p| p.to_string_lossy().into_owned()).collect();
        let shown = with_activity("aureoleShare", |env, activity| {
            let text = match &text {
                Some(text) => JObject::from(env.new_string(text)?),
                None => JObject::null(),
            };
            let title = match &content.title {
                Some(title) => JObject::from(env.new_string(title)?),
                None => JObject::null(),
            };
            let array = string_array(env, &paths)?;
            env.call_method(activity, "aureoleShare", "(Ljava/lang/String;[Ljava/lang/String;Ljava/lang/String;)Z", &[JValue::Object(&text), JValue::Object(&array), JValue::Object(&title)])?.z()
        });
        if shown == Some(true) { Ok(()) } else { Err(PlatformError::System("没能弹出分享".into())) }
    }
}

/// 活动交回选好的路径（取消时是空的）
pub fn file_dialog_done(id: i32, paths: Vec<PathBuf>) {
    let done = {
        let mut dialogs = FILE_DIALOGS.lock().unwrap_or_else(|e| e.into_inner());
        dialogs.iter().position(|(i, _)| *i == id).map(|at| dialogs.remove(at).1)
    };
    if let Some(done) = done {
        done(paths);
    }
}

/// 这次运行发的通知：编号 -> 点了时的回调
static NOTIFICATIONS: Mutex<Option<HashMap<i32, OnNotificationResponse>>> = Mutex::new(None);
static NEXT_NOTIFICATION: AtomicI32 = AtomicI32::new(0);
/// 以前的运行发的通知被点了交给谁；还没人接时先攒着（点通知启动应用时，活动比应用的 `main` 先收到）
static ACTIVATIONS: Mutex<(Option<OnNotificationActivation>, Vec<NotificationActivation>)> = Mutex::new((None, Vec::new()));

/// 发通知；`on_response` 是点了时的回调（只发不管时是 `None`）
pub(crate) fn show_notification(request: NotificationRequest, on_response: Option<OnNotificationResponse>) -> Result<(), PlatformError> {
    // 编号每次运行从一个随时间变的数开始：以前的运行发的同号通知还在通知栏里时不顶掉它
    let _ = NEXT_NOTIFICATION.compare_exchange(0, notification_base(), Ordering::AcqRel, Ordering::Relaxed);
    let id = NEXT_NOTIFICATION.fetch_add(1, Ordering::Relaxed);
    if let Some(on_response) = on_response {
        NOTIFICATIONS.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(HashMap::new).insert(id, on_response);
    }
    let sent = with_activity("aureoleNotify", |env, activity| {
        let title = env.new_string(&request.title)?;
        let body = env.new_string(&request.body)?;
        let data = env.new_string(&request.data)?;
        let actions = env.new_object_array(request.actions.len() as i32, "java/lang/String", JObject::null())?;
        for (i, action) in request.actions.iter().enumerate() {
            let text = env.new_string(action)?;
            env.set_object_array_element(&actions, i as i32, text)?;
        }
        let args = [JValue::Int(id), JValue::Object(&title), JValue::Object(&body), JValue::Object(&actions), JValue::Object(&data)];
        env.call_method(activity, "aureoleNotify", "(ILjava/lang/String;Ljava/lang/String;[Ljava/lang/String;Ljava/lang/String;)Z", &args)?.z()
    });
    if sent == Some(true) {
        Ok(())
    } else {
        if let Some(map) = NOTIFICATIONS.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
            map.remove(&id);
        }
        Err(PlatformError::System("发不了通知".into()))
    }
}

fn notification_base() -> i32 {
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.subsec_nanos() ^ d.as_secs() as u32);
    // 留出这次运行用的号，不碰到 0
    ((nanos & 0x7fff) as i32) << 12 | 1
}

/// 活动收到点了通知（`action` 是 -1 时点的通知本身）。`current`：是这次运行发的
pub fn notification_tapped(id: i32, action: i32, data: String, current: bool) {
    let response = if action < 0 { NotificationResponse::Click } else { NotificationResponse::Action(action as usize) };
    if current {
        let callback = NOTIFICATIONS.lock().unwrap_or_else(|e| e.into_inner()).as_mut().and_then(|map| map.remove(&id));
        if let Some(callback) = callback {
            callback(response);
            return;
        }
        if data.is_empty() {
            return;
        }
    }
    let activation = NotificationActivation::new(data, response);
    let mut activations = ACTIVATIONS.lock().unwrap_or_else(|e| e.into_inner());
    match &activations.0 {
        Some(listener) => listener(activation),
        None => activations.1.push(activation),
    }
}

pub(crate) fn listen_notification_activations(on_activation: OnNotificationActivation) {
    let mut activations = ACTIVATIONS.lock().unwrap_or_else(|e| e.into_inner());
    for activation in std::mem::take(&mut activations.1) {
        on_activation(activation);
    }
    activations.0 = Some(on_activation);
}

/// `paths` 换成 Java 的字符串数组
fn string_array<'local>(env: &mut jni::JNIEnv<'local>, items: &[String]) -> jni::errors::Result<jni::objects::JObjectArray<'local>> {
    let array = env.new_object_array(items.len() as i32, "java/lang/String", JObject::null())?;
    for (i, item) in items.iter().enumerate() {
        let text = env.new_string(item)?;
        env.set_object_array_element(&array, i as i32, text)?;
    }
    Ok(array)
}

/// Java 的字符串数组换成路径
fn paths_of(env: &mut jni::JNIEnv, array: JObject) -> jni::errors::Result<Vec<PathBuf>> {
    if array.is_null() {
        return Ok(Vec::new());
    }
    let array = jni::objects::JObjectArray::from(array);
    let mut paths = Vec::new();
    for i in 0..env.get_array_length(&array)? {
        let item = env.get_object_array_element(&array, i)?;
        let text: String = env.get_string(&JString::from(item))?.into();
        paths.push(PathBuf::from(text));
    }
    Ok(paths)
}

/// 交给别的应用的文件（剪贴板里的图片、分享、拍照）放在缓存目录的哪里
pub(crate) fn shared_dir() -> PathBuf {
    std::env::temp_dir().join("aureole-shared")
}

pub(crate) mod clipboard {
    use super::*;
    use crate::clipboard::{ClipFormat, ClipboardContent, RgbaImage, png_codec};

    /// 剪贴板里的文字（系统的剪贴板只在应用在前台、有焦点时给读）
    pub(crate) fn read_text() -> Result<Option<String>, PlatformError> {
        Ok(string_method("aureoleClipboardText"))
    }

    pub(crate) fn write_text(text: &str) -> Result<(), PlatformError> {
        write(&ClipboardContent { text: Some(text.to_owned()), ..ClipboardContent::default() })
    }

    /// 有哪几种：文件、图片、文字
    pub(crate) fn formats() -> Result<Vec<ClipFormat>, PlatformError> {
        let bits = with_activity("aureoleClipboardFormats", |env, activity| env.call_method(activity, "aureoleClipboardFormats", "()I", &[])?.i()).unwrap_or(0);
        let mut formats = Vec::new();
        if bits & 4 != 0 {
            formats.push(ClipFormat::Files);
        }
        if bits & 2 != 0 {
            formats.push(ClipFormat::Image);
        }
        if bits & 1 != 0 {
            formats.push(ClipFormat::Text);
        }
        Ok(formats)
    }

    /// 第一张图片：活动解码、存成 PNG，这里读回来、删掉临时文件
    pub(crate) fn read_image() -> Result<Option<RgbaImage>, PlatformError> {
        let Some(path) = string_method("aureoleClipboardImage") else { return Ok(None) };
        let bytes = std::fs::read(&path).map_err(|e| PlatformError::System(format!("读不了剪贴板的图片：{e}").into()));
        let _ = std::fs::remove_file(&path);
        png_codec::decode_png(&bytes?).map(Some)
    }

    /// 文件：活动拷进缓存目录再交出路径
    pub(crate) fn read_files() -> Result<Vec<PathBuf>, PlatformError> {
        Ok(with_activity("aureoleClipboardFiles", |env, activity| {
            let array = env.call_method(activity, "aureoleClipboardFiles", "()[Ljava/lang/String;", &[])?.l()?;
            paths_of(env, array)
        })
        .unwrap_or_default())
    }

    /// 放进去：图片存成 PNG 文件、和文件一起经内容地址给别的应用，文字另放一项。
    /// 带格式的文字只放它的纯文字，应用自己定的格式放不了
    pub(crate) fn write(content: &ClipboardContent) -> Result<(), PlatformError> {
        if content.rich_text.is_some() || !content.custom.is_empty() {
            tracing::debug!("Android 的剪贴板放不了带格式的文字和应用自己定的格式，只放别的");
        }
        let mut paths: Vec<String> = content.files.iter().map(|p| p.to_string_lossy().into_owned()).collect();
        if let Some(image) = &content.image {
            let bytes = png_codec::encode_png(image)?;
            let dir = shared_dir();
            std::fs::create_dir_all(&dir).map_err(|e| PlatformError::System(format!("建不了 {}：{e}", dir.display()).into()))?;
            let path = dir.join(format!("clipboard-{}.png", std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos())));
            std::fs::write(&path, bytes).map_err(|e| PlatformError::System(format!("写不了剪贴板的图片：{e}").into()))?;
            paths.insert(0, path.to_string_lossy().into_owned());
        }
        with_activity("aureoleSetClipboard", |env, activity| {
            let text = match &content.text {
                Some(text) => JObject::from(env.new_string(text)?),
                None => JObject::null(),
            };
            let array = string_array(env, &paths)?;
            env.call_method(activity, "aureoleSetClipboard", "(Ljava/lang/String;[Ljava/lang/String;)V", &[JValue::Object(&text), JValue::Object(&array)]).map(|_| ())
        })
        .ok_or_else(|| PlatformError::System("写不进剪贴板".into()))
    }
}

pub(crate) mod system_imp {
    use raw_window_handle::HasWindowHandle;

    use super::{DARK, Ordering, REDUCE_MOTION, WATCHERS};
    use crate::system::{DialogDone, DialogOptions, SettingsChanged};
    use crate::{NotificationRequest, OnNotificationActivation, OnNotificationResponse, PlatformError};

    pub fn file_dialog(options: DialogOptions, _parent: Option<&dyn HasWindowHandle>, done: DialogDone) {
        super::file_dialog(options, done);
    }

    pub fn cancel_file_dialogs() -> usize {
        0
    }

    pub fn open_url(url: &str) -> bool {
        super::open_url(url)
    }

    pub fn is_dark_mode() -> Option<bool> {
        match DARK.load(Ordering::Acquire) {
            -1 => None,
            v => Some(v == 1),
        }
    }

    pub fn is_motion_reduced() -> bool {
        REDUCE_MOTION.load(Ordering::Acquire) == 1
    }

    pub fn accent_color() -> Option<[u8; 3]> {
        None
    }

    pub fn is_panel_dark() -> Option<bool> {
        None
    }

    pub fn notification_available() -> bool {
        true
    }

    pub fn notify(title: &str, body: &str) -> Result<(), PlatformError> {
        super::show_notification(NotificationRequest::new(title, body, Vec::new()), None)
    }

    pub fn beep() -> Result<(), PlatformError> {
        Err(PlatformError::Unsupported("Android 没有系统提示音，请使用触感反馈".into()))
    }

    pub fn show_notification(request: NotificationRequest, on_response: OnNotificationResponse) -> Result<(), PlatformError> {
        super::show_notification(request, Some(on_response))
    }

    pub fn listen_notification_activations(on_activation: OnNotificationActivation) {
        super::listen_notification_activations(on_activation);
    }

    pub fn set_app_name(_name: &str) {}

    pub fn watch_settings(on_change: SettingsChanged) {
        WATCHERS.lock().unwrap_or_else(|e| e.into_inner()).push(on_change);
    }
}
