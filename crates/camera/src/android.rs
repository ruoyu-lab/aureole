//! Android：Camera2，在框架的 Java 活动里（`aureoleCamera*`）：预览经平台层的覆盖层盖在元素的位置上，
//! 认码时活动每秒交来约 8 帧灰度图（`nativeCameraFrame`），这里在后台线程上用 [`Scanner`] 认，上一帧还没认完时丢掉新来的；
//! 认出来的码的位置从画面里换到元素里（转正、铺满裁掉的部分、前面的相机左右镜像）。

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use aureole_core::Rect;
use jni::JNIEnv;
use jni::objects::{JByteArray, JClass, JString, JValue};
use jni::sys::{jboolean, jint, jlong};
use platform::android::with_activity;

use crate::frame::to_view;
use crate::scan::Scanner;
use crate::view::{CameraError, CameraFacing, CameraStatus, Event, Settings, event, frame_of, on_main};

/// 开着认码的相机：编号 → 认哪些、在不在认
type Scanners = HashMap<u64, (Scanner, Arc<AtomicBool>)>;

static SCANNERS: Mutex<Option<Scanners>> = Mutex::new(None);

fn with_scanners<R>(f: impl FnOnce(&mut Scanners) -> R) -> R {
    f(SCANNERS.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(HashMap::new))
}

/// 相机的编号就是它覆盖层的编号
pub(crate) fn next_id() -> u64 {
    platform::overlay::next_id()
}

pub(crate) fn start(id: u64, settings: Settings) {
    if let Some(scanner) = &settings.scanner {
        with_scanners(|scanners| scanners.insert(id, (scanner.clone(), Arc::new(AtomicBool::new(false)))));
    }
    let front = settings.facing == CameraFacing::Front;
    let started = with_activity("aureoleCameraStart", |env, activity| {
        let args = [JValue::Long(id as jlong), JValue::Bool(u8::from(front)), JValue::Bool(u8::from(settings.scanner.is_some())), JValue::Bool(u8::from(settings.torch))];
        env.call_method(activity, "aureoleCameraStart", "(JZZZ)V", &args).map(|_| ())
    });
    if started.is_none() {
        event(id, Event::Status(CameraStatus::Failed("开不了相机".into())));
    }
}

pub(crate) fn place(id: u64, frame: Rect, visible: Option<Rect>) {
    let rect = |r: Rect| [r.x, r.y, r.width, r.height];
    platform::overlay::place(id, rect(frame), visible.map(rect));
}

pub(crate) fn stop(id: u64) {
    with_scanners(|scanners| scanners.remove(&id));
    with_activity("aureoleCameraStop", |env, activity| env.call_method(activity, "aureoleCameraStop", "(J)V", &[JValue::Long(id as jlong)]).map(|_| ()));
}

pub(crate) fn set_torch(id: u64, on: bool) {
    with_activity("aureoleCameraTorch", |env, activity| {
        env.call_method(activity, "aureoleCameraTorch", "(JZ)V", &[JValue::Long(id as jlong), JValue::Bool(u8::from(on))]).map(|_| ())
    });
}

pub(crate) fn capture(id: u64, token: u64) {
    let asked = with_activity("aureoleCameraCapture", |env, activity| {
        env.call_method(activity, "aureoleCameraCapture", "(JJ)V", &[JValue::Long(id as jlong), JValue::Long(token as jlong)]).map(|_| ())
    });
    if asked.is_none() {
        event(id, Event::Captured(token, Err(CameraError::NotRunning)));
    }
}

/// 认码相机的状态（活动交来，相机自己的线程上）：0 开着，1 没允许，2 用不了，3 出错
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_aureole_AureoleActivity_nativeCameraStatus(mut env: JNIEnv, _class: JClass, id: jlong, code: jint, message: JString) {
    let message: String = env.get_string(&message).map(Into::into).unwrap_or_default();
    let status = match code {
        0 => CameraStatus::Running,
        1 => CameraStatus::Denied,
        2 => CameraStatus::Unavailable(message),
        _ => CameraStatus::Failed(message),
    };
    event(id as u64, Event::Status(status));
}

/// 一帧灰度图（相机自己的线程上）：没在认时拷一份，在后台线程上认
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_aureole_AureoleActivity_nativeCameraFrame(
    env: JNIEnv,
    _class: JClass,
    id: jlong,
    luma: JByteArray,
    width: jint,
    height: jint,
    rotation: jint,
    mirrored: jboolean,
) {
    let id = id as u64;
    let Some((scanner, busy)) = with_scanners(|scanners| scanners.get(&id).cloned()) else { return };
    if busy.swap(true, Ordering::AcqRel) {
        return;
    }
    let Ok(pixels) = env.convert_byte_array(&luma) else {
        busy.store(false, Ordering::Release);
        return;
    };
    let (width, height) = (width.max(0) as u32, height.max(0) as u32);
    let spawned = std::thread::Builder::new().name("aureole-scan".into()).spawn(move || {
        let codes = scanner.scan_luma(pixels, width, height);
        busy.store(false, Ordering::Release);
        if codes.is_empty() {
            return;
        }
        // 换坐标要元素此刻的大小（在主线程上读）
        on_main(move || {
            let view = frame_of(id).map(|frame| [frame.width, frame.height]).unwrap_or([width as f32, height as f32]);
            for mut code in codes {
                code.corners = code.corners.iter().map(|point| to_view(*point, [width as f32, height as f32], rotation, mirrored != 0, view)).collect();
                event(id, Event::Code(code));
            }
        });
    });
    if spawned.is_err() {
        tracing::warn!("认码的线程开不出来");
    }
}

/// 拍好了（相机自己的线程上）：路径或者错误
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_aureole_AureoleActivity_nativeCameraCaptured(mut env: JNIEnv, _class: JClass, id: jlong, token: jlong, path: JString, error: JString) {
    let mut text = |value: &JString| -> Option<String> { if value.is_null() { None } else { env.get_string(value).ok().map(Into::into) } };
    let result = match (text(&path), text(&error)) {
        (Some(path), _) => Ok(PathBuf::from(path)),
        (None, Some(error)) => Err(CameraError::Failed(error)),
        (None, None) => Err(CameraError::NotRunning),
    };
    event(id as u64, Event::Captured(token as u64, result));
}
