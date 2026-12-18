//! Windows：Windows Hello（`UserConsentVerifier`）。确认窗口挂在这个进程的窗口上（经 `IUserConsentVerifierInterop`），
//! 等它的结果会阻塞，在后台线程上做。Hello 自己决定用面容、指纹还是 PIN，应用管不了，所以种类是 `Other`、
//! 也总是允许 PIN（`allow_passcode` 不起作用），取消按钮的文字由系统定。

use windows::Security::Credentials::UI::{UserConsentVerificationResult, UserConsentVerifier, UserConsentVerifierAvailability};
use windows::Win32::Foundation::HWND;
use windows::Win32::System::WinRT::{IUserConsentVerifierInterop, RO_INIT_MULTITHREADED, RoInitialize};
use windows::core::HSTRING;
use windows_future::IAsyncOperation;

use super::{BiometricDone, BiometricFailure, BiometricKind, BiometricRequest};

fn availability() -> Option<UserConsentVerifierAvailability> {
    UserConsentVerifier::CheckAvailabilityAsync().ok()?.join().ok()
}

pub(super) fn kind() -> Option<BiometricKind> {
    (availability()? == UserConsentVerifierAvailability::Available).then_some(BiometricKind::Other)
}

pub(super) fn authenticate(request: BiometricRequest, done: BiometricDone) {
    // 确认窗口要挂在一个窗口上：这个进程此刻在前面的那个
    let window = crate::device::own_windows().into_iter().next().map(|hwnd| hwnd as usize);
    let work = move || {
        // SAFETY: 这个线程第一次用 WinRT，进多线程套间
        let _ = unsafe { RoInitialize(RO_INIT_MULTITHREADED) };
        match availability() {
            Some(UserConsentVerifierAvailability::Available) => {}
            Some(UserConsentVerifierAvailability::NotConfiguredForUser) => return done(Err(BiometricFailure::NotEnrolled)),
            Some(UserConsentVerifierAvailability::DeviceBusy) => return done(Err(BiometricFailure::Failed("Windows Hello 正忙".into()))),
            Some(_) | None => return done(Err(BiometricFailure::Unavailable("这台电脑没有设好 Windows Hello".into()))),
        }
        let message = HSTRING::from(request.reason.as_str());
        let operation: windows::core::Result<IAsyncOperation<UserConsentVerificationResult>> = match window {
            Some(hwnd) => windows::core::factory::<UserConsentVerifier, IUserConsentVerifierInterop>()
                // SAFETY: 窗口是这个进程的顶层窗口，句柄在确认期间有效
                .and_then(|interop| unsafe { interop.RequestVerificationForWindowAsync(HWND(hwnd as *mut std::ffi::c_void), &message) }),
            None => UserConsentVerifier::RequestVerificationAsync(&message),
        };
        let result = match operation.and_then(|operation| operation.join()) {
            Ok(result) => result,
            Err(error) => return done(Err(BiometricFailure::Failed(error.message()))),
        };
        done(match result {
            UserConsentVerificationResult::Verified => Ok(()),
            UserConsentVerificationResult::Canceled => Err(BiometricFailure::Canceled),
            UserConsentVerificationResult::RetriesExhausted => Err(BiometricFailure::Lockout),
            UserConsentVerificationResult::NotConfiguredForUser => Err(BiometricFailure::NotEnrolled),
            UserConsentVerificationResult::DeviceBusy => Err(BiometricFailure::Failed("Windows Hello 正忙".into())),
            _ => Err(BiometricFailure::Unavailable("这台电脑没有能用的 Windows Hello".into())),
        });
    };
    if let Err(error) = std::thread::Builder::new().name("aureole-hello".into()).spawn(work) {
        tracing::warn!("Windows Hello 的线程开不出来：{error}");
    }
}
