//! 相册和拍照：手机上弹出系统的照片选择、相机，选好、拍好的照片拷进应用的缓存目录再交出路径。
//! 真正弹出由系统那一侧做（[`crate::host::SystemBackend::pick_photos`]、[`crate::host::SystemBackend::take_photo`]）。

use std::future::Future;
use std::path::PathBuf;

/// 交给系统那一侧的选照片请求
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct PhotoRequest {
    /// 最多选几张；1 是单选
    pub limit: usize,
    /// 视频也能选
    pub include_videos: bool,
}

/// 系统的照片选择，异步（选的时候界面照常运行）。
///
/// ```no_run
/// # use aureole::prelude::*;
/// # use aureole::PhotoPicker;
/// button("选照片").on_click(|| {
///     aureole::spawn_local(async {
///         let photos = PhotoPicker::new().limit(9).pick().await; // 取消时是空的
///         for path in photos {
///             let _ = path; // 已经在应用的缓存目录里，照普通文件读
///         }
///     });
/// });
/// ```
///
/// - iOS 是系统的照片选择器，Android 是系统的照片选择（Android 13 起；更早的系统是选文件里的图片），
///   不用应用申请读相册的权限。选好的照片拷进应用的缓存目录再交出路径，应用用完可以删。
/// - 桌面上是文件对话框，按图片（和视频）的扩展名过滤，交出原来的路径。
/// - 要在主线程调用，future 也只能在主线程等（不是 `Send`）
#[derive(Clone, Copy, Debug)]
pub struct PhotoPicker {
    request: PhotoRequest,
}

impl Default for PhotoPicker {
    fn default() -> Self {
        Self::new()
    }
}

impl PhotoPicker {
    /// 选一张照片（不含视频）
    pub fn new() -> Self {
        Self { request: PhotoRequest { limit: 1, include_videos: false } }
    }

    /// 最多选几张（至少 1）
    pub fn limit(mut self, limit: usize) -> Self {
        self.request.limit = limit.max(1);
        self
    }

    /// 视频也能选
    pub fn include_videos(mut self, include: bool) -> Self {
        self.request.include_videos = include;
        self
    }

    /// 弹出选择，返回的 future 在选好或取消时完成（取消是空的）
    pub fn pick(self) -> impl Future<Output = Vec<PathBuf>> {
        let request = self.request;
        crate::oneshot::wait(move |done| crate::system::pick_photos(request, done))
    }
}

/// 用相机拍一张照片：iOS、Android 上弹出系统的相机，拍好的照片放在应用的缓存目录里，交出路径；取消、
/// 没有相机、不支持（桌面）时是 `None`。iOS 上应用的 Info.plist 要写相机的用途说明（`NSCameraUsageDescription`，
/// 打包设置的 `info-plist` 里），没写时不打开相机、记一条错误（系统会直接结束没写的应用）。
/// 要在主线程调用，future 也只能在主线程等
pub fn take_photo() -> impl Future<Output = Option<PathBuf>> {
    let shot = crate::oneshot::wait(crate::system::take_photo);
    async move { shot.await.into_iter().next() }
}
