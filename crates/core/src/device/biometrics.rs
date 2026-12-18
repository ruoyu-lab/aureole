//! 生物识别：用面容、指纹确认是机主本人。

use crate::oneshot::Done;
use crate::system::with_backend;

/// 设备上能用的生物识别（[`Biometrics::available`]）
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum BiometricKind {
    /// 面容（面容 ID、Android 的人脸）
    Face,
    /// 指纹（触控 ID）
    Fingerprint,
    /// 虹膜、视线
    Iris,
    /// 说不清是哪种（Windows Hello：面容、指纹或 PIN 由系统决定）
    Other,
}

/// 没确认成（[`Biometrics::authenticate`]）
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum BiometricError {
    /// 用户取消了（或者系统打断了：来电话、切到别的应用）
    Canceled,
    /// 有硬件但没录入面容、指纹：可以提示用户去系统设置里录入，或者改用密码登录
    NotEnrolled,
    /// 错太多次，暂时锁住了
    Lockout,
    /// 这台设备、这个平台用不了（没有硬件、没设锁屏密码、iOS 没写面容 ID 的用途说明、Linux）
    Unavailable(String),
    /// 别的失败
    Failed(String),
}

impl std::fmt::Display for BiometricError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Canceled => f.write_str("取消了"),
            Self::NotEnrolled => f.write_str("还没有录入面容或指纹"),
            Self::Lockout => f.write_str("错太多次，暂时锁住了"),
            Self::Unavailable(reason) | Self::Failed(reason) => f.write_str(reason),
        }
    }
}

impl std::error::Error for BiometricError {}

/// 一次确认（系统那一侧收到的）
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct BiometricRequest {
    /// 系统的确认窗口上写的理由
    pub reason: String,
    /// 认不出来、没录入时也可以输设备的密码
    pub allow_passcode: bool,
    /// 取消按钮的文字；`None` 用系统的
    pub cancel_label: Option<String>,
}

/// 确认完时的回调
pub type BiometricDone = Done<Result<(), BiometricError>>;

/// 用面容、指纹确认是机主本人：解锁存好的令牌、确认付款、打开私密内容之前。系统只告诉应用"是不是"，
/// 不交出面容、指纹。macOS、iOS（面容 ID 要在 `info-plist` 里写 `NSFaceIDUsageDescription`）、Windows（Windows Hello）、
/// Android 9 起有；Linux 没有。
///
/// 常和 [`crate::Secrets`] 搭配：令牌放在安全存储里，读之前先确认。
///
/// ```no_run
/// # async fn demo() {
/// use aureole::{BiometricError, Biometrics, Secrets};
///
/// match Biometrics::new("解锁你的账户").allow_passcode(true).authenticate().await {
///     Ok(()) => {
///         let token = Secrets::get("token").await;
///     }
///     Err(BiometricError::Canceled) => {}
///     Err(error) => eprintln!("确认不了：{error}"),
/// }
/// # }
/// ```
#[derive(Clone, Debug)]
#[must_use = "要调 authenticate() 才弹出确认"]
pub struct Biometrics {
    request: BiometricRequest,
}

impl Biometrics {
    /// 按理由建（写在系统的确认窗口上：说清楚为什么要确认）
    pub fn new(reason: impl Into<String>) -> Self {
        Self { request: BiometricRequest { reason: reason.into(), allow_passcode: false, cancel_label: None } }
    }

    /// 认不出来、没录入时也可以输设备的密码（锁屏密码、PIN）。默认不许：只认面容、指纹。
    /// Windows Hello 总是可以用 PIN
    pub fn allow_passcode(mut self, allow: bool) -> Self {
        self.request.allow_passcode = allow;
        self
    }

    /// 取消按钮的文字；不设时用系统的（Windows 上由系统定）
    pub fn cancel_label(mut self, label: impl Into<String>) -> Self {
        self.request.cancel_label = Some(label.into());
        self
    }

    /// 弹出系统的确认，等用户认完
    pub async fn authenticate(self) -> Result<(), BiometricError> {
        let request = self.request;
        crate::oneshot::wait(|done: BiometricDone| {
            let mut done = Some(done);
            let _ = with_backend(|backend| {
                if let Some(done) = done.take() {
                    backend.authenticate(request, done);
                }
            });
            if let Some(done) = done {
                done(Err(BiometricError::Unavailable("没有装上系统那一侧的实现".into())));
            }
        })
        .await
    }

    /// 这台设备上能用的生物识别（有硬件、录入了）；没有时是 `None`。界面上按它显示"用面容解锁"还是"用指纹解锁"。
    /// 会问系统：不要每帧调用
    pub fn available() -> Option<BiometricKind> {
        with_backend(|backend| backend.biometric_kind()).flatten()
    }
}
