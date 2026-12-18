//! 生物识别：用面容、指纹确认是机主本人（解锁存好的令牌、确认付款、打开私密内容前）。
//!
//! - macOS、iOS：`LocalAuthentication`（触控 ID、面容 ID）。iOS 用面容 ID 要在 Info.plist 写 `NSFaceIDUsageDescription`
//! - Windows：Windows Hello（面容、指纹，也可能是 PIN：Hello 自己决定，应用管不了）
//! - Android：系统的 `BiometricPrompt`（Android 9 起），在 `android.rs` 和框架的 Java 活动里
//! - Linux：没有统一的接口，是不可用
//!
//! 只确认"是不是机主"：系统不把指纹、面容交给应用。

/// 设备上能用的生物识别（录入了的）
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum BiometricKind {
    /// 面容（面容 ID、Android 的人脸）
    Face,
    /// 指纹（触控 ID）
    Fingerprint,
    /// 虹膜、视线（Vision Pro 的视线 ID）
    Iris,
    /// 说不清是哪种（Windows Hello）
    Other,
}

/// 一次确认
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct BiometricRequest {
    /// 系统的确认窗口上写的理由（"解锁你的账户"）
    pub reason: String,
    /// 认不出来、没录入时也可以输设备的密码（锁屏密码、PIN）
    pub allow_passcode: bool,
    /// 取消按钮的文字；`None` 用系统的
    pub cancel_label: Option<String>,
}

impl BiometricRequest {
    /// 按理由建，不许用密码代替，取消按钮用系统的
    pub fn new(reason: impl Into<String>) -> Self {
        Self { reason: reason.into(), allow_passcode: false, cancel_label: None }
    }

    /// 认不出来时也可以输设备的密码
    pub fn allow_passcode(mut self, allow: bool) -> Self {
        self.allow_passcode = allow;
        self
    }

    /// 取消按钮的文字
    pub fn cancel_label(mut self, label: impl Into<String>) -> Self {
        self.cancel_label = Some(label.into());
        self
    }
}

/// 没确认成
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum BiometricFailure {
    /// 用户取消了（或者系统打断了：来电话、切到别的应用）
    Canceled,
    /// 有硬件但没录入面容、指纹
    NotEnrolled,
    /// 错太多次，暂时锁住了（要先用密码解锁设备）
    Lockout,
    /// 这台设备、这个环境用不了（没有硬件、没设锁屏密码、应用没声明用途）
    Unavailable(String),
    /// 别的失败
    Failed(String),
}

/// 确认完时调用（可能在别的线程上）
pub type BiometricDone = Box<dyn FnOnce(Result<(), BiometricFailure>) + Send>;

#[cfg(any(target_os = "macos", target_os = "ios"))]
mod apple;
#[cfg(target_os = "windows")]
mod windows;

/// 能用的生物识别；没有硬件、没录入时是 `None`
pub(crate) fn kind() -> Option<BiometricKind> {
    #[cfg(any(target_os = "macos", target_os = "ios"))]
    return apple::kind();
    #[cfg(target_os = "windows")]
    return windows::kind();
    #[cfg(target_os = "android")]
    return crate::android::biometric_kind();
    #[allow(unreachable_code)]
    None
}

/// 弹出系统的确认，做完时调用 `done`
pub(crate) fn authenticate(request: BiometricRequest, done: BiometricDone) {
    #[cfg(any(target_os = "macos", target_os = "ios"))]
    return apple::authenticate(request, done);
    #[cfg(target_os = "windows")]
    return windows::authenticate(request, done);
    #[cfg(target_os = "android")]
    return crate::android::authenticate(request, done);
    #[allow(unreachable_code)]
    {
        let _ = request;
        done(Err(BiometricFailure::Unavailable("这个平台没有生物识别".into())));
    }
}
