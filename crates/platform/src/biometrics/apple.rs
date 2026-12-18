//! macOS、iOS：`LocalAuthentication` 的 `LAContext`。确认的回调在系统的队列上。

use std::sync::Mutex;

use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, Bool};
use objc2::{class, msg_send};
use objc2_foundation::NSString;

use super::{BiometricDone, BiometricFailure, BiometricKind, BiometricRequest};

#[link(name = "LocalAuthentication", kind = "framework")]
unsafe extern "C" {}

/// `LAPolicyDeviceOwnerAuthenticationWithBiometrics`
const BIOMETRICS: isize = 1;
/// `LAPolicyDeviceOwnerAuthentication`：生物识别，不行时输设备密码
const BIOMETRICS_OR_PASSCODE: isize = 2;

fn context() -> Retained<AnyObject> {
    // SAFETY: `LAContext` 的 `new` 返回新的上下文
    unsafe { msg_send![class!(LAContext), new] }
}

/// 能不能按这个策略确认；不能时是系统的错误码
fn can_evaluate(context: &AnyObject, policy: isize) -> Result<(), isize> {
    let mut error: *mut AnyObject = std::ptr::null_mut();
    // SAFETY: 问上下文能不能按策略确认；不能时 `error` 是自动释放的错误对象
    let can: bool = unsafe { msg_send![context, canEvaluatePolicy: policy, error: &mut error] };
    if can {
        return Ok(());
    }
    // SAFETY: 错误对象活着（自动释放池里）
    Err(if error.is_null() { 0 } else { unsafe { msg_send![&*error, code] } })
}

fn biometry_type(context: &AnyObject) -> Option<BiometricKind> {
    // SAFETY: 问过 `canEvaluatePolicy` 以后读硬件的种类
    let kind: isize = unsafe { msg_send![context, biometryType] };
    match kind {
        1 => Some(BiometricKind::Fingerprint),
        2 => Some(BiometricKind::Face),
        4 => Some(BiometricKind::Iris),
        _ => None,
    }
}

pub(super) fn kind() -> Option<BiometricKind> {
    let context = context();
    can_evaluate(&context, BIOMETRICS).ok()?;
    biometry_type(&context)
}

/// 系统的错误码换成失败的原因
fn failure(code: isize, message: String) -> BiometricFailure {
    match code {
        // 用户取消、系统打断、应用取消、用户点了"输入密码"（不许用密码时）
        -2 | -4 | -9 | -3 => BiometricFailure::Canceled,
        -7 => BiometricFailure::NotEnrolled,
        -8 => BiometricFailure::Lockout,
        -5 => BiometricFailure::Unavailable("设备没设锁屏密码".into()),
        -6 => BiometricFailure::Unavailable("这台设备没有能用的生物识别".into()),
        -1 => BiometricFailure::Failed("没有认出来".into()),
        _ => BiometricFailure::Failed(if message.is_empty() { format!("系统返回 {code}") } else { message }),
    }
}

/// iOS 用面容 ID 要在 Info.plist 写用途说明，不写时系统不让用
#[cfg(target_os = "ios")]
fn usage_declared(context: &AnyObject) -> bool {
    if biometry_type(context) != Some(BiometricKind::Face) {
        return true;
    }
    let key = NSString::from_str("NSFaceIDUsageDescription");
    objc2_foundation::NSBundle::mainBundle().objectForInfoDictionaryKey(&key).is_some()
}

pub(super) fn authenticate(request: BiometricRequest, done: BiometricDone) {
    let context = context();
    let policy = if request.allow_passcode { BIOMETRICS_OR_PASSCODE } else { BIOMETRICS };
    if let Err(code) = can_evaluate(&context, policy) {
        return done(Err(failure(code, String::new())));
    }
    #[cfg(target_os = "ios")]
    if !usage_declared(&context) {
        return done(Err(BiometricFailure::Unavailable("用面容 ID 要在打包设置的 info-plist 里写 NSFaceIDUsageDescription".into())));
    }
    // SAFETY: 设上下文的按钮文字：不许用密码时不显示"输入密码"
    unsafe {
        if !request.allow_passcode {
            let _: () = msg_send![&*context, setLocalizedFallbackTitle: &*NSString::from_str("")];
        }
        if let Some(label) = &request.cancel_label {
            let _: () = msg_send![&*context, setLocalizedCancelTitle: &*NSString::from_str(label)];
        }
    }
    // 回调在系统的队列上，只会来一次；上下文要活到那时
    let done = Mutex::new(Some(done));
    let keep = context.clone();
    let reply = RcBlock::new(move |success: Bool, error: *mut AnyObject| {
        let _ = &keep;
        let Some(done) = done.lock().unwrap_or_else(|e| e.into_inner()).take() else { return };
        if success.as_bool() {
            return done(Ok(()));
        }
        let (code, message) = if error.is_null() {
            (0, String::new())
        } else {
            // SAFETY: 回调期间错误对象活着
            unsafe {
                let code: isize = msg_send![&*error, code];
                let text: Option<Retained<NSString>> = msg_send![&*error, localizedDescription];
                (code, text.map(|t| t.to_string()).unwrap_or_default())
            }
        };
        done(Err(failure(code, message)));
    });
    let reason = NSString::from_str(&request.reason);
    // SAFETY: 弹出系统的确认，回调由系统拷走
    let _: () = unsafe { msg_send![&*context, evaluatePolicy: policy, localizedReason: &*reason, reply: &*reply] };
}
