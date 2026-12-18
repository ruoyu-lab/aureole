//! Android：系统的网页组件（`android.webkit.WebView`），由框架的 Java 活动建好、放进它的布局，盖在画面上面。
//! 这里调活动上以 `aureoleWeb` 开头的方法（任何线程都能调，活动转到界面线程上做）；网页组件交来的事、
//! 自定义协议的请求经 `nativeWebEvent`、`nativeWebServe` 回来（系统的线程上）。

use jni::JNIEnv;
use jni::objects::{JClass, JObject, JObjectArray, JString, JValue};
use jni::sys::{jboolean, jint, jlong, jobjectArray};

use aureole_core::Rect;
use aureole_platform::android::with_activity;

use super::{Event, WebRequest, event, serve_blocking};

/// 怎么走（[`navigate`]）
pub(crate) enum Navigate {
    Reload,
    Stop,
    Back,
    Forward,
}

/// 调活动上的方法 `name`（`build` 里建参数、调用）
fn invoke(name: &str, build: impl FnOnce(&mut JNIEnv, &JObject) -> jni::errors::Result<()>) {
    with_activity(name, build);
}

pub(crate) fn create(id: u64, background: u32, url: &str, script: &str, _schemes: &[String]) {
    invoke("aureoleWebCreate", |env, activity| {
        let url = env.new_string(url)?;
        let script = env.new_string(script)?;
        let args = [JValue::Long(id as jlong), JValue::Int(background as i32), JValue::Object(&url), JValue::Object(&script)];
        env.call_method(activity, "aureoleWebCreate", "(JILjava/lang/String;Ljava/lang/String;)V", &args).map(|_| ())
    });
}

pub(crate) fn load(id: u64, url: &str) {
    invoke("aureoleWebLoad", |env, activity| {
        let url = env.new_string(url)?;
        env.call_method(activity, "aureoleWebLoad", "(JLjava/lang/String;)V", &[JValue::Long(id as jlong), JValue::Object(&url)]).map(|_| ())
    });
}

pub(crate) fn navigate(id: u64, how: Navigate) {
    let how = match how {
        Navigate::Reload => 0,
        Navigate::Stop => 1,
        Navigate::Back => 2,
        Navigate::Forward => 3,
    };
    invoke("aureoleWebNavigate", |env, activity| env.call_method(activity, "aureoleWebNavigate", "(JI)V", &[JValue::Long(id as jlong), JValue::Int(how)]).map(|_| ()));
}

/// 执行脚本，不要系统给的结果（结果经 `window.aureole` 的消息回来）
pub(crate) fn evaluate(id: u64, script: &str) {
    invoke("aureoleWebEvaluate", |env, activity| {
        let script = env.new_string(script)?;
        env.call_method(activity, "aureoleWebEvaluate", "(JLjava/lang/String;)V", &[JValue::Long(id as jlong), JValue::Object(&script)]).map(|_| ())
    });
}

/// 放到元素的位置上（框架的原生覆盖层，见 `aureole_platform::overlay`）
pub(crate) fn place(id: u64, frame: Rect, visible: Option<Rect>) {
    let rect = |r: Rect| [r.x, r.y, r.width, r.height];
    aureole_platform::overlay::place(id, rect(frame), visible.map(rect));
}

pub(crate) fn destroy(id: u64) {
    invoke("aureoleWebDestroy", |env, activity| env.call_method(activity, "aureoleWebDestroy", "(J)V", &[JValue::Long(id as jlong)]).map(|_| ()));
}

fn string(env: &mut JNIEnv, text: &JString) -> String {
    env.get_string(text).map(String::from).unwrap_or_default()
}

/// 网页组件交来的事（系统的界面线程上）
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_aureole_AureoleActivity_nativeWebEvent(mut env: JNIEnv, _class: JClass, id: jlong, kind: jint, text: JString, back: jboolean, forward: jboolean) {
    let text = string(&mut env, &text);
    let id = id as u64;
    match kind {
        0 => event(id, Event::Loading(text == "1")),
        1 => event(id, Event::Navigated { url: text, back: back != 0, forward: forward != 0 }),
        _ => event(id, Event::Script(text)),
    }
}

/// 自定义协议的请求（系统的线程上，要马上答复：在这里等应用答复）。答复是 {状态码, 类型, 响应头, 内容}；
/// 不是登记了的协议时是 null
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_aureole_AureoleActivity_nativeWebServe(mut env: JNIEnv, _class: JClass, url: JString, method: JString, headers: JObjectArray) -> jobjectArray {
    let url = string(&mut env, &url);
    let method = string(&mut env, &method);
    let mut pairs = Vec::new();
    let count = env.get_array_length(&headers).unwrap_or(0);
    for i in 0..count {
        if let Ok(item) = env.get_object_array_element(&headers, i) {
            pairs.push(string(&mut env, &JString::from(item)));
        }
    }
    let headers = pairs.chunks(2).filter(|p| p.len() == 2).map(|p| (p[0].clone(), p[1].clone())).collect();
    let Some(response) = serve_blocking(WebRequest { url, method, headers, body: None }) else { return std::ptr::null_mut() };
    let built = (|| -> jni::errors::Result<jobjectArray> {
        let answer = env.new_object_array(4, "java/lang/Object", JObject::null())?;
        let status = env.call_static_method("java/lang/Integer", "valueOf", "(I)Ljava/lang/Integer;", &[JValue::Int(i32::from(response.status))])?.l()?;
        env.set_object_array_element(&answer, 0, status)?;
        let mime = env.new_string(&response.mime_type)?;
        env.set_object_array_element(&answer, 1, mime)?;
        let header_array = env.new_object_array((response.headers.len() * 2) as i32, "java/lang/String", JObject::null())?;
        for (i, (name, value)) in response.headers.iter().enumerate() {
            let name = env.new_string(name)?;
            env.set_object_array_element(&header_array, (i * 2) as i32, name)?;
            let value = env.new_string(value)?;
            env.set_object_array_element(&header_array, (i * 2 + 1) as i32, value)?;
        }
        env.set_object_array_element(&answer, 2, header_array)?;
        let body = env.byte_array_from_slice(&response.body)?;
        env.set_object_array_element(&answer, 3, body)?;
        Ok(answer.into_raw())
    })();
    built.unwrap_or(std::ptr::null_mut())
}
