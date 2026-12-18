//! Aureole 的扫码和相机（试验性）：
//!
//! - **从图片里认码**（[`scan_codes`]、[`Scanner`]）：二维码、Data Matrix、Aztec、PDF417 和常见的条码（EAN、UPC、Code 128……），
//!   一张图里有几个都找出来。所有平台都有：选的照片、截图、剪贴板里的图都能认
//! - **相机画面**（[`camera_view`]、[`CameraController`]）：手机上系统的相机预览盖在元素的位置上，边看边认码、开手电筒、拍照。
//!   iOS 用 AVFoundation（系统自己认码），Android 用 Camera2（帧交给 [`Scanner`] 认）。桌面上没有相机画面
//!
//! 门面的 `camera` 特性把它放在 `aureole::camera` 下。
//!
//! ## 应用要声明的
//!
//! - iOS：打包设置的 `info-plist` 里写 `NSCameraUsageDescription`（问用户时显示的理由）
//! - Android：打包设置的 `android-permissions` 里写 `CAMERA`
//!
//! ```no_run
//! use aureole_camera::scan_codes;
//! # let bytes: Vec<u8> = Vec::new();
//! let picture = aureole::RgbaImage::from_encoded(&bytes).expect("是图片");
//! for code in scan_codes(&picture) {
//!     println!("{:?}：{}", code.format, code.text);
//! }
//! ```

mod frame;
mod scan;
mod view;

#[cfg_attr(target_os = "ios", path = "ios.rs")]
#[cfg_attr(target_os = "android", path = "android.rs")]
#[cfg_attr(not(any(target_os = "ios", target_os = "android")), path = "unsupported.rs")]
mod native;

pub use scan::{CodeFormat, ScannedCode, Scanner, scan_codes};
pub use view::{CameraController, CameraError, CameraFacing, CameraStatus, camera_view};
