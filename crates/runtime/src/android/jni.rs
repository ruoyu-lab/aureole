//! Java 活动（`org.aureole.AureoleActivity`，打包工具带进每个应用）调进来的本机方法，和收件箱。
//!
//! Java 的回调都在界面线程上。框架的主线程是另一条（应用的 `main` 在那里跑，`App::run` 在那里阻塞）：
//! 回调把事件放进收件箱（[`post`]）就返回，主线程在事件循环里取（[`wait`]）。
//! 例外两样要在界面线程上同步回答：表面没了（等渲染线程放下表面才能返回，不然系统收回以后渲染线程还在用），
//! 输入法问文字（问的是视图上的快照 [`TEXT`]，就地读写，改了的动作再放进收件箱）。

use std::collections::VecDeque;
use std::ffi::{c_char, c_int, c_void};
use std::ptr::NonNull;
use std::sync::mpsc::{SyncSender, sync_channel};
use std::sync::{Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use jni::JNIEnv;
use jni::objects::{JClass, JObject, JString};
use jni::sys::{jboolean, jfloat, jint, jintArray, jstring};

use aureole_core::ImePurpose;

use crate::text_snapshot::{TextEditAction, TextInputSnapshot, utf16_slice};
use crate::ios_touch::TouchPhase;

/// 表面没了等渲染线程放下表面的上限
const SURFACE_RELEASE_WAIT: Duration = Duration::from_secs(2);

/// `ANativeWindow`：系统给的表面，引用计数由我们自己拿一份
#[derive(Clone, Copy, Debug)]
pub(super) struct NativeWindowPtr(pub NonNull<c_void>);

// SAFETY: `ANativeWindow` 是带引用计数的系统对象，可以在线程间传递；我们拿着一份引用，主线程放下表面以后才放掉
unsafe impl Send for NativeWindowPtr {}

#[link(name = "android")]
unsafe extern "C" {
    fn ANativeWindow_fromSurface(env: *mut jni::sys::JNIEnv, surface: jni::sys::jobject) -> *mut c_void;
    fn ANativeWindow_release(window: *mut c_void);
}

/// 生命周期
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Lifecycle {
    Start,
    Resume,
    Pause,
    Stop,
    Destroy,
    LowMemory,
}

/// 界面线程交给主线程的事件
pub(super) enum Msg {
    /// 系统配置：屏幕密度（每逻辑像素几个物理像素）、深色、刷新率（减少动态效果直接交给平台层）
    Config { density: f32, dark: bool, refresh: f32 },
    /// 表面建好或改了大小（物理像素）
    Surface(NativeWindowPtr, [u32; 2]),
    /// 表面要没了：主线程让渲染线程放下表面，回话以后界面线程才放掉它
    SurfaceDestroyed(Option<NativeWindowPtr>, SyncSender<()>),
    /// 让开的边（物理像素，上右下左）和软键盘挡住底部的高度
    Insets { safe: [f32; 4], keyboard: f32 },
    /// 一批手指（编号、物理像素位置）
    Touch(TouchPhase, Vec<(usize, [f32; 2])>),
    /// 外接键盘、模拟器键盘的按键
    Key { down: bool, code: i32, unicode: u32, meta: i32, repeat: bool },
    /// 输入法改了文字
    Text(TextEditAction),
    /// 系统的返回（手势或按键）
    Back,
    /// 窗口得到、失去焦点
    Focus(bool),
    Lifecycle(Lifecycle),
    /// 点了应用登记的自定义协议的链接（启动时带来的，还是应用开着时来的）
    OpenUrl(String, bool),
    /// 别的应用分享过来的文字和文件
    Shared(Option<String>, Vec<std::path::PathBuf>),
    /// 读屏第一次要整棵无障碍树
    AccessibilityActivate,
    /// 读屏请求的动作
    AccessibilityAction(accesskit::ActionRequest),
}

struct Inbox {
    queue: VecDeque<Msg>,
    woken: bool,
}

static INBOX: Mutex<Inbox> = Mutex::new(Inbox { queue: VecDeque::new(), woken: false });
static ARRIVED: Condvar = Condvar::new();

fn inbox() -> MutexGuard<'static, Inbox> {
    INBOX.lock().unwrap_or_else(|e| e.into_inner())
}

/// 放进收件箱、叫醒主线程
pub(super) fn post(msg: Msg) {
    inbox().queue.push_back(msg);
    ARRIVED.notify_one();
}

/// 叫醒主线程（别的线程投递了工作，见核心的 `MainThreadWaker`）
pub(super) fn wake() {
    inbox().woken = true;
    ARRIVED.notify_one();
}

/// 帧时钟的线程等到刷新时叫醒主线程用的
pub(super) fn frame_waker() -> std::task::Waker {
    struct Wake;
    impl std::task::Wake for Wake {
        fn wake(self: std::sync::Arc<Self>) {
            wake();
        }
    }
    std::task::Waker::from(std::sync::Arc::new(Wake))
}

/// 主线程等：有事件、被叫醒或者到了 `deadline` 就返回收到的事件（可能是空的）
pub(super) fn wait(deadline: Option<Instant>) -> Vec<Msg> {
    let mut guard = inbox();
    loop {
        if !guard.queue.is_empty() || guard.woken {
            guard.woken = false;
            return guard.queue.drain(..).collect();
        }
        match deadline {
            None => guard = ARRIVED.wait(guard).unwrap_or_else(|e| e.into_inner()),
            Some(deadline) => {
                let now = Instant::now();
                if now >= deadline {
                    return Vec::new();
                }
                guard = ARRIVED.wait_timeout(guard, deadline - now).unwrap_or_else(|e| e.into_inner()).0;
            }
        }
    }
}

/// 视图上的文字快照：输入法在界面线程上同步问和改，主线程在核心推回新状态时更新（`None`：没有在输入文字）
pub(super) struct TextState {
    pub snapshot: TextInputSnapshot,
    pub purpose: ImePurpose,
}

pub(super) static TEXT: Mutex<Option<TextState>> = Mutex::new(None);

pub(super) fn text() -> MutexGuard<'static, Option<TextState>> {
    TEXT.lock().unwrap_or_else(|e| e.into_inner())
}

/// 主线程跑起来了没有：活动重建时（进程还在）不再起一次
static STARTED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn new_string(env: &mut JNIEnv, text: &str) -> jstring {
    env.new_string(text).map(|s| s.into_raw()).unwrap_or(std::ptr::null_mut())
}

fn read_string(env: &mut JNIEnv, text: &JString) -> String {
    env.get_string(text).map(String::from).unwrap_or_default()
}

/// 应用的目录（活动在起框架的主线程之前推来，进程里只一次）：私有的文件目录、缓存目录、资源解压到的目录。
/// 没设过的 `HOME`、`TMPDIR`、`XDG_*` 指到这两个目录：Android 上 `std::env::temp_dir()` 默认是应用写不了的
/// `/data/local/tmp`，找数据、缓存目录的库（框架自己的管线缓存也是）按这些变量找
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_aureole_AureoleActivity_nativeDirs(mut env: JNIEnv, _class: JClass, files: JString, cache: JString, resources: JString) {
    let (files, cache, resources) = (read_string(&mut env, &files), read_string(&mut env, &cache), read_string(&mut env, &resources));
    let vars = [("HOME", &files), ("TMPDIR", &cache), ("XDG_DATA_HOME", &files), ("XDG_CONFIG_HOME", &files), ("XDG_CACHE_HOME", &cache)];
    for (name, value) in vars {
        if !value.is_empty() && std::env::var_os(name).is_none() {
            // SAFETY: 在界面线程上、框架的主线程和应用的线程起来之前设；Java 那边不读这些环境变量
            unsafe { std::env::set_var(name, value) };
        }
    }
    if !resources.is_empty() {
        platform::android::set_resource_dir(resources.into());
    }
}

/// 系统的文件选择回来了：选好的文件（已经拷进缓存目录）、存文件用的临时文件；取消时是空的
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_aureole_AureoleActivity_nativeFileDialogDone(mut env: JNIEnv, _class: JClass, id: jint, paths: jni::objects::JObjectArray) {
    let count = env.get_array_length(&paths).unwrap_or(0);
    let mut list = Vec::new();
    for i in 0..count {
        if let Ok(path) = env.get_object_array_element(&paths, i) {
            list.push(std::path::PathBuf::from(read_string(&mut env, &JString::from(path))));
        }
    }
    platform::android::file_dialog_done(id, list);
}

/// 别的应用分享过来的（活动拷好了文件，在它的后台线程上）
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_aureole_AureoleActivity_nativeShared(mut env: JNIEnv, _class: JClass, text: JString, paths: jni::objects::JObjectArray) {
    let text = (!text.is_null()).then(|| read_string(&mut env, &text));
    let count = env.get_array_length(&paths).unwrap_or(0);
    let mut files = Vec::new();
    for i in 0..count {
        if let Ok(path) = env.get_object_array_element(&paths, i) {
            files.push(std::path::PathBuf::from(read_string(&mut env, &JString::from(path))));
        }
    }
    post(Msg::Shared(text, files));
}

/// 生物识别的结果回来了（系统的 `BiometricPrompt` 的回调，界面线程上）
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_aureole_AureoleActivity_nativeBiometricDone(mut env: JNIEnv, _class: JClass, id: jint, code: jint, message: JString) {
    let message = read_string(&mut env, &message);
    platform::android::biometric_done(id, code, message);
}

/// 定位交来的位置或错误（界面线程上）
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub extern "system" fn Java_org_aureole_AureoleActivity_nativeLocation(
    mut env: JNIEnv,
    _class: JClass,
    id: jint,
    code: jint,
    message: JString,
    latitude: jni::sys::jdouble,
    longitude: jni::sys::jdouble,
    accuracy: jni::sys::jdouble,
    altitude: jni::sys::jdouble,
    altitude_accuracy: jni::sys::jdouble,
    heading: jni::sys::jdouble,
    speed: jni::sys::jdouble,
    timestamp: jni::sys::jdouble,
) {
    let message = read_string(&mut env, &message);
    platform::android::location_update(id, code, message, latitude, longitude, accuracy, altitude, altitude_accuracy, heading, speed, timestamp);
}

/// 显示刷新了一次（界面线程上 `Choreographer` 的帧回调，帧时钟开着时才有）
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_aureole_AureoleActivity_nativeVsync(_env: JNIEnv, _class: JClass, frame_nanos: jni::sys::jlong, present_nanos: jni::sys::jlong) {
    platform::frame::vsync(frame_nanos, present_nanos);
}

/// 点了通知（`action` 是 -1）或它的第几个按钮。`current`：是这次运行发的
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_aureole_AureoleActivity_nativeNotification(mut env: JNIEnv, _class: JClass, id: jint, action: jint, data: JString, current: jboolean) {
    let data = read_string(&mut env, &data);
    platform::android::notification_tapped(id, action, data, current != 0);
}

/// 活动建好了：登记活动、推来系统配置；第一次时起框架的主线程，在上面跑应用的 `main`
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_aureole_AureoleActivity_nativeCreate(
    env: JNIEnv,
    _class: JClass,
    activity: JObject,
    density: jfloat,
    dark: jboolean,
    reduce_motion: jboolean,
    refresh: jfloat,
) {
    let (Ok(vm), Ok(global)) = (env.get_java_vm(), env.new_global_ref(&activity)) else { return };
    platform::android::set_activity(vm, global);
    platform::android::set_appearance(dark != 0, reduce_motion != 0);
    post(Msg::Config { density, dark: dark != 0, refresh });
    if STARTED.swap(true, std::sync::atomic::Ordering::AcqRel) {
        return;
    }
    // panic 的消息原本打到标准错误，Android 上没人收：也写进系统日志
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        crate::debug_log::logcat(tracing::Level::ERROR, &info.to_string());
        previous(info);
    }));
    let spawned = std::thread::Builder::new().name("main".into()).stack_size(8 << 20).spawn(|| {
        // 应用的 `main`（打包工具把应用的可执行文件按共享库链接，它在同一个库里）
        unsafe extern "C" {
            fn main(argc: c_int, argv: *const *const c_char) -> c_int;
        }
        let argv = [c"app".as_ptr(), std::ptr::null()];
        // SAFETY: 参数是以空指针结尾的字符串数组；`main` 是应用的入口，在这条线程上只调一次
        let code = unsafe { main(1, argv.as_ptr()) };
        tracing::info!("应用的 main 返回了（{code}），结束活动");
        platform::android::with_activity("aureoleFinish", |env, activity| env.call_method(activity, "aureoleFinish", "()V", &[]).map(|_| ()));
    });
    if let Err(e) = spawned {
        tracing::error!("起不了框架的主线程：{e}");
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_org_aureole_AureoleActivity_nativeConfig(
    _env: JNIEnv,
    _class: JClass,
    density: jfloat,
    dark: jboolean,
    reduce_motion: jboolean,
    refresh: jfloat,
) {
    platform::android::set_appearance(dark != 0, reduce_motion != 0);
    post(Msg::Config { density, dark: dark != 0, refresh });
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_org_aureole_AureoleActivity_nativeSurfaceChanged(env: JNIEnv, _class: JClass, surface: JObject, width: jint, height: jint) {
    // SAFETY: `env` 和 `surface` 是这次调用里有效的本地引用；返回的窗口带一份引用，由我们放掉
    let window = unsafe { ANativeWindow_fromSurface(env.get_raw(), surface.as_raw()) };
    let Some(window) = NonNull::new(window) else {
        tracing::warn!("表面换不成本机窗口");
        return;
    };
    post(Msg::Surface(NativeWindowPtr(window), [width.max(1) as u32, height.max(1) as u32]));
}

/// 表面要没了：等主线程让渲染线程放下它（最多 2 秒）。放掉每个表面拿着的引用由主线程做（[`release_window`]）。
/// 带上是哪个表面：系统有时先建好新活动、再拆旧活动，旧活动的表面没了不能停掉新表面
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_aureole_AureoleActivity_nativeSurfaceDestroyed(env: JNIEnv, _class: JClass, surface: JObject) {
    // SAFETY: 同 `nativeSurfaceChanged`；这份引用由主线程比对完放掉
    let window = NonNull::new(unsafe { ANativeWindow_fromSurface(env.get_raw(), surface.as_raw()) }).map(NativeWindowPtr);
    let (ack, done) = sync_channel(1);
    post(Msg::SurfaceDestroyed(window, ack));
    if done.recv_timeout(SURFACE_RELEASE_WAIT).is_err() {
        tracing::warn!("表面没了，等渲染线程放下它超时");
    }
}

/// 放掉一份本机窗口的引用
pub(super) fn release_window(window: NativeWindowPtr) {
    // SAFETY: 这份引用是 `ANativeWindow_fromSurface` 给的，只放一次
    unsafe { ANativeWindow_release(window.0.as_ptr()) };
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_org_aureole_AureoleActivity_nativeInsets(
    _env: JNIEnv,
    _class: JClass,
    top: jfloat,
    right: jfloat,
    bottom: jfloat,
    left: jfloat,
    keyboard: jfloat,
) {
    post(Msg::Insets { safe: [top, right, bottom, left], keyboard });
}

/// 一次触摸：`phase` 0 按下、1 移动、2 抬起、3 取消；编号和位置一一对应
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_aureole_AureoleActivity_nativeTouch(
    env: JNIEnv,
    _class: JClass,
    phase: jint,
    ids: jni::objects::JIntArray,
    xs: jni::objects::JFloatArray,
    ys: jni::objects::JFloatArray,
) {
    let phase = match phase {
        0 => TouchPhase::Began,
        1 => TouchPhase::Moved,
        2 => TouchPhase::Ended,
        _ => TouchPhase::Cancelled,
    };
    let len = env.get_array_length(&ids).unwrap_or(0).max(0) as usize;
    let (mut id, mut x, mut y) = (vec![0; len], vec![0.0; len], vec![0.0; len]);
    if env.get_int_array_region(&ids, 0, &mut id).is_err() || env.get_float_array_region(&xs, 0, &mut x).is_err() || env.get_float_array_region(&ys, 0, &mut y).is_err() {
        return;
    }
    let batch = (0..len).map(|i| (id[i].max(0) as usize, [x[i], y[i]])).collect();
    post(Msg::Touch(phase, batch));
}

/// 按键。返回要不要当成应用处理了（系统键交还系统）
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_aureole_AureoleActivity_nativeKey(
    _env: JNIEnv,
    _class: JClass,
    down: jboolean,
    code: jint,
    unicode: jint,
    meta: jint,
    repeat: jint,
) -> jboolean {
    if crate::android_keys::is_system_key(code) {
        return 0;
    }
    post(Msg::Key { down: down != 0, code, unicode: unicode.max(0) as u32, meta, repeat: repeat > 0 });
    1
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_org_aureole_AureoleActivity_nativeBack(_env: JNIEnv, _class: JClass) {
    post(Msg::Back);
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_org_aureole_AureoleActivity_nativeOpenUrl(mut env: JNIEnv, _class: JClass, url: JString, launch: jboolean) {
    let url = read_string(&mut env, &url);
    if !url.is_empty() {
        post(Msg::OpenUrl(url, launch != 0));
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_org_aureole_AureoleActivity_nativeFocus(_env: JNIEnv, _class: JClass, focused: jboolean) {
    post(Msg::Focus(focused != 0));
}

/// 生命周期：0 开始、1 继续、2 暂停、3 停止、4 销毁、5 内存紧张
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_aureole_AureoleActivity_nativeLifecycle(_env: JNIEnv, _class: JClass, event: jint) {
    let event = match event {
        0 => Lifecycle::Start,
        1 => Lifecycle::Resume,
        2 => Lifecycle::Pause,
        3 => Lifecycle::Stop,
        4 => Lifecycle::Destroy,
        _ => Lifecycle::LowMemory,
    };
    post(Msg::Lifecycle(event));
}

// ---- 输入法连接（界面线程上同步） ----

/// 改快照、把要交给核心的动作放进收件箱；没在输入文字时什么都不做
fn edit(f: impl FnOnce(&mut TextInputSnapshot) -> Vec<TextEditAction>) -> jboolean {
    let actions = {
        let mut guard = text();
        let Some(state) = guard.as_mut() else { return 0 };
        f(&mut state.snapshot)
    };
    for action in actions {
        post(Msg::Text(action));
    }
    1
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_org_aureole_AureoleActivity_nativeImeCompose(mut env: JNIEnv, _class: JClass, text: JString) -> jboolean {
    let text = read_string(&mut env, &text);
    edit(|s| vec![TextEditAction::Ime(s.apply_set_marked_text(&text, None))])
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_org_aureole_AureoleActivity_nativeImeCommit(mut env: JNIEnv, _class: JClass, text: JString) -> jboolean {
    let text = read_string(&mut env, &text);
    edit(|s| vec![s.apply_insert_text(&text)])
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_org_aureole_AureoleActivity_nativeImeFinish(_env: JNIEnv, _class: JClass) -> jboolean {
    edit(|s| s.apply_unmark_text().map(TextEditAction::Ime).into_iter().collect())
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_org_aureole_AureoleActivity_nativeImeDelete(_env: JNIEnv, _class: JClass, before: jint, after: jint) -> jboolean {
    edit(|s| s.apply_delete_surrounding(before.max(0) as usize, after.max(0) as usize).map(TextEditAction::Ime).into_iter().collect())
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_org_aureole_AureoleActivity_nativeImeSelect(_env: JNIEnv, _class: JClass, start: jint, end: jint) -> jboolean {
    let (a, b) = (start.max(0) as usize, end.max(0) as usize);
    edit(|s| {
        let len = s.utf16_len();
        vec![TextEditAction::Ime(s.apply_set_selection(a.min(b).min(len)..a.max(b).min(len)))]
    })
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_org_aureole_AureoleActivity_nativeImeRegion(_env: JNIEnv, _class: JClass, start: jint, end: jint) -> jboolean {
    let (a, b) = (start.max(0) as usize, end.max(0) as usize);
    edit(|s| {
        let len = s.utf16_len();
        s.apply_set_composing_region(a.min(b).min(len)..a.max(b).min(len)).into_iter().map(TextEditAction::Ime).collect()
    })
}

/// 输入法按了回车键位（"完成""前往""搜索"）
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_aureole_AureoleActivity_nativeImeEnter(_env: JNIEnv, _class: JClass) -> jboolean {
    edit(|_| vec![TextEditAction::Enter])
}

/// 输入法发来的删除键（有的输入法不用 `deleteSurroundingText`，直接发按键）
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_aureole_AureoleActivity_nativeImeBackspace(_env: JNIEnv, _class: JClass) -> jboolean {
    edit(|s| vec![s.apply_delete_backward()])
}

/// 插入点（选区开头）前最多 `n` 个 UTF-16 码元的文字
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_aureole_AureoleActivity_nativeImeTextBefore(mut env: JNIEnv, _class: JClass, n: jint) -> jstring {
    let text = text().as_ref().map(|t| {
        let at = t.snapshot.selection.start;
        utf16_slice(&t.snapshot.text, at.saturating_sub(n.max(0) as usize)..at).to_owned()
    });
    text.map_or(std::ptr::null_mut(), |t| new_string(&mut env, &t))
}

/// 插入点（选区末尾）后最多 `n` 个 UTF-16 码元的文字
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_aureole_AureoleActivity_nativeImeTextAfter(mut env: JNIEnv, _class: JClass, n: jint) -> jstring {
    let text = text().as_ref().map(|t| {
        let at = t.snapshot.selection.end;
        let end = at.saturating_add(n.max(0) as usize).min(t.snapshot.utf16_len());
        utf16_slice(&t.snapshot.text, at..end).to_owned()
    });
    text.map_or(std::ptr::null_mut(), |t| new_string(&mut env, &t))
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_org_aureole_AureoleActivity_nativeImeSelectedText(mut env: JNIEnv, _class: JClass) -> jstring {
    let text = text().as_ref().map(|t| utf16_slice(&t.snapshot.text, t.snapshot.selection.clone()).to_owned()).filter(|t| !t.is_empty());
    text.map_or(std::ptr::null_mut(), |t| new_string(&mut env, &t))
}

/// 快照的全文和位置：`[选区起, 选区止, 组字起, 组字止]`（没在组字时组字是 -1），没在输入文字时是 `null`。
/// 输入法连接建立时填 `EditorInfo` 的初始选区和抽取文字用
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_aureole_AureoleActivity_nativeImeState(env: JNIEnv, _class: JClass) -> jintArray {
    let state = text().as_ref().map(|t| {
        let s = &t.snapshot;
        let (cs, ce) = s.composing.clone().map_or((-1, -1), |c| (c.start as jint, c.end as jint));
        [s.selection.start as jint, s.selection.end as jint, cs, ce]
    });
    let Some(state) = state else { return std::ptr::null_mut() };
    let Ok(array) = env.new_int_array(4) else { return std::ptr::null_mut() };
    if env.set_int_array_region(&array, 0, &state).is_err() {
        return std::ptr::null_mut();
    }
    array.into_raw()
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_org_aureole_AureoleActivity_nativeImeText(mut env: JNIEnv, _class: JClass) -> jstring {
    let text = text().as_ref().map(|t| t.snapshot.text.clone());
    text.map_or(std::ptr::null_mut(), |t| new_string(&mut env, &t))
}
