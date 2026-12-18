//! iOS 的分享面板（`UIActivityViewController`）、照片选择（`PHPickerViewController`）、相机（`UIImagePickerController`）。
//!
//! - 分享：文字、网址、文件交给系统的分享面板，iPad 上从窗口中间弹出（要有锚点，不然系统直接结束应用）。
//! - 照片选择：不用读相册的权限；选好的每一张经 `NSItemProvider` 拿到文件（回调期间才有效），拷进临时目录
//!   （`$TMPDIR/aureole-picked-*/`）再一起交回。绑定库里的照片选择控制器只在 macOS 的特性下有，这里直接发消息。
//! - 相机：应用的 Info.plist 没写相机的用途说明（`NSCameraUsageDescription`）时不打开（系统会直接结束应用），
//!   没有相机（模拟器）时也马上交回空的。拍好的照片存成 JPEG 放进临时目录。

use std::cell::RefCell;
use std::panic::AssertUnwindSafe;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject};
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send};
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use objc2_foundation::{NSArray, NSBundle, NSDictionary, NSError, NSItemProvider, NSObject, NSObjectProtocol, NSString, NSURL, ns_string};
use objc2_ui_kit::{UIActivityViewController, UIImage, UIImagePickerController, UIImagePickerControllerOriginalImage, UIImagePickerControllerSourceType};

use crate::system::DialogDone;
use crate::{PlatformError, ShareContent};

#[link(name = "PhotosUI", kind = "framework")]
unsafe extern "C" {}

thread_local! {
    /// 开着的选择、相机的代理：系统只弱引用代理，这里留着到完成
    static OPEN: RefCell<Vec<Retained<NSObject>>> = const { RefCell::new(Vec::new()) };
}

fn keep(delegate: Retained<NSObject>) {
    OPEN.with(|open| open.borrow_mut().push(delegate));
}

fn release(delegate: &NSObject) {
    OPEN.with(|open| open.borrow_mut().retain(|d| !std::ptr::eq(&**d, delegate)));
}

/// 临时目录里一个新的子目录
fn new_temp_dir(prefix: &str) -> std::io::Result<PathBuf> {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let dir = std::env::temp_dir().join(format!("{prefix}-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
    std::fs::create_dir_all(&dir)?;
    Ok(dir)
}

/// 弹出系统的分享面板（要在主线程）
pub(crate) fn share(content: &ShareContent) -> Result<(), PlatformError> {
    let mtm = MainThreadMarker::new().ok_or_else(|| PlatformError::System("分享面板只能在主线程弹出".into()))?;
    let presenter = super::top_view_controller(mtm, None).ok_or_else(|| PlatformError::System("找不到能弹出分享面板的视图控制器".into()))?;
    let mut items: Vec<Retained<AnyObject>> = Vec::new();
    if let Some(text) = &content.text {
        items.push(Retained::into_super(Retained::into_super(NSString::from_str(text))));
    }
    if let Some(url) = content.url.as_deref().and_then(|url| NSURL::URLWithString(&NSString::from_str(url))) {
        items.push(Retained::into_super(Retained::into_super(url)));
    }
    for path in &content.files {
        if let Some(url) = NSURL::from_file_path(path) {
            items.push(Retained::into_super(Retained::into_super(url)));
        }
    }
    if items.is_empty() {
        return Err(PlatformError::System("没有能分享的内容".into()));
    }
    let items = NSArray::from_retained_slice(&items);
    // SAFETY: 分享的内容是字符串、网址对象，都是分享面板认的类型
    let controller = unsafe { UIActivityViewController::initWithActivityItems_applicationActivities(UIActivityViewController::alloc(mtm), &items, None) };
    // iPad 上分享面板是弹出框，要有锚点：放在窗口中间
    if let (Some(popover), Some(view)) = (controller.popoverPresentationController(), presenter.view()) {
        let bounds = view.bounds();
        popover.setSourceView(Some(&view));
        popover.setSourceRect(CGRect::new(CGPoint::new(bounds.size.width / 2.0, bounds.size.height / 2.0), CGSize::new(1.0, 1.0)));
    }
    presenter.presentViewController_animated_completion(&controller, true, None);
    Ok(())
}

struct PickerIvars {
    done: RefCell<Option<DialogDone>>,
    include_videos: bool,
}

define_class!(
    // SAFETY: `NSObject` 可以子类化；只在主线程由系统回调，没有自定义的 Drop
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = PickerIvars]
    #[name = "AureolePhotoPickerDelegate"]
    struct PhotoPickerDelegate;

    unsafe impl NSObjectProtocol for PhotoPickerDelegate {}

    impl PhotoPickerDelegate {
        /// `PHPickerViewControllerDelegate`：选好了（取消时是空数组）
        #[unsafe(method(picker:didFinishPicking:))]
        fn did_finish(&self, picker: &AnyObject, results: &NSArray<AnyObject>) {
            let _ = std::panic::catch_unwind(AssertUnwindSafe(|| self.finish(picker, results)));
        }
    }
);

impl PhotoPickerDelegate {
    fn finish(&self, picker: &AnyObject, results: &NSArray<AnyObject>) {
        // SAFETY: `picker` 是系统交来的照片选择控制器（`UIViewController`），在主线程上关掉它
        let _: () = unsafe { msg_send![picker, dismissViewControllerAnimated: true, completion: std::ptr::null::<AnyObject>()] };
        release(self);
        let Some(done) = self.ivars().done.borrow_mut().take() else { return };
        let providers: Vec<Retained<NSItemProvider>> = results
            .to_vec()
            .iter()
            // SAFETY: 结果是 `PHPickerResult`，`itemProvider` 返回它的内容提供者
            .map(|result| unsafe { msg_send![&**result, itemProvider] })
            .collect();
        if providers.is_empty() {
            return done(Vec::new());
        }
        let dir = match new_temp_dir("aureole-picked") {
            Ok(dir) => dir,
            Err(error) => {
                tracing::warn!("建不了放照片的临时目录：{error}");
                return done(Vec::new());
            }
        };
        // 每一张在系统的线程上拿到文件、拷过来；都好了按选的顺序交回
        let pending = Arc::new(Mutex::new((providers.len(), vec![None::<PathBuf>; providers.len()], Some(done))));
        for (index, provider) in providers.iter().enumerate() {
            let movie = ns_string!("public.movie");
            let kind = if self.ivars().include_videos && provider.hasItemConformingToTypeIdentifier(movie) { movie } else { ns_string!("public.image") };
            let (pending, dir) = (pending.clone(), dir.join(index.to_string()));
            let block = block2::RcBlock::new(move |url: *mut NSURL, _error: *mut NSError| {
                // SAFETY: 系统给的网址在回调期间有效，可能是空的（拿不到时）
                let copied = unsafe { url.as_ref() }.and_then(|url| url.to_file_path()).and_then(|source| {
                    let name = source.file_name()?.to_owned();
                    std::fs::create_dir_all(&dir).ok()?;
                    let target = dir.join(name);
                    std::fs::copy(&source, &target).ok().map(|_| target)
                });
                let mut state = pending.lock().unwrap_or_else(|e| e.into_inner());
                state.1[index] = copied;
                state.0 -= 1;
                if state.0 == 0
                    && let Some(done) = state.2.take()
                {
                    done(state.1.iter().flatten().cloned().collect());
                }
            });
            // SAFETY: 回调签名和系统要的一致（网址、错误，都可能是空的）
            let _ = unsafe { provider.loadFileRepresentationForTypeIdentifier_completionHandler(kind, &block) };
        }
    }
}

/// 系统的照片选择（要在主线程）
pub(crate) fn pick_photos(limit: usize, include_videos: bool, done: DialogDone) {
    let Some(mtm) = MainThreadMarker::new() else {
        tracing::warn!("照片选择只能在主线程弹出");
        return done(Vec::new());
    };
    let (Some(presenter), Some(config_class), Some(filter_class), Some(picker_class)) =
        (super::top_view_controller(mtm, None), AnyClass::get(c"PHPickerConfiguration"), AnyClass::get(c"PHPickerFilter"), AnyClass::get(c"PHPickerViewController"))
    else {
        tracing::warn!("弹不出照片选择");
        return done(Vec::new());
    };
    // SAFETY: 下面都是 PhotosUI 的公开接口，按文档的类型传参；对象在主线程上建、用
    unsafe {
        let config: Retained<AnyObject> = msg_send![config_class, new];
        let _: () = msg_send![&*config, setSelectionLimit: limit.max(1) as isize];
        // 兼容的格式（JPEG、H.264）：别的库、别的平台都读得了
        let _: () = msg_send![&*config, setPreferredAssetRepresentationMode: 2isize];
        let images: Retained<AnyObject> = msg_send![filter_class, imagesFilter];
        let filter = if include_videos {
            let videos: Retained<AnyObject> = msg_send![filter_class, videosFilter];
            let both = NSArray::from_retained_slice(&[images, videos]);
            let any: Retained<AnyObject> = msg_send![filter_class, anyFilterMatchingSubfilters: &*both];
            any
        } else {
            images
        };
        let _: () = msg_send![&*config, setFilter: &*filter];
        let picker: Retained<AnyObject> = msg_send![msg_send![picker_class, alloc], initWithConfiguration: &*config];
        let delegate = PhotoPickerDelegate::alloc(mtm).set_ivars(PickerIvars { done: RefCell::new(Some(done)), include_videos });
        let delegate: Retained<PhotoPickerDelegate> = msg_send![super(delegate), init];
        let _: () = msg_send![&*picker, setDelegate: &*delegate];
        keep(Retained::into_super(delegate));
        let _: () = msg_send![&*presenter, presentViewController: &*picker, animated: true, completion: std::ptr::null::<AnyObject>()];
    }
}

struct CameraIvars {
    done: RefCell<Option<DialogDone>>,
}

define_class!(
    // SAFETY: 同上
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = CameraIvars]
    #[name = "AureoleCameraDelegate"]
    struct CameraDelegate;

    unsafe impl NSObjectProtocol for CameraDelegate {}

    impl CameraDelegate {
        /// `UIImagePickerControllerDelegate`：拍好了
        #[unsafe(method(imagePickerController:didFinishPickingMediaWithInfo:))]
        fn did_finish(&self, picker: &UIImagePickerController, info: &NSDictionary<NSString, AnyObject>) {
            let _ = std::panic::catch_unwind(AssertUnwindSafe(|| {
                picker.dismissViewControllerAnimated_completion(true, None);
                release(self);
                // SAFETY: `UIImagePickerControllerOriginalImage` 是系统导出的不可变常量；值是 `UIImage`
                let image = info.objectForKey(unsafe { UIImagePickerControllerOriginalImage }).and_then(|object| object.downcast::<UIImage>().ok());
                let path = image.and_then(|image| image.jpeg_representation(0.9)).and_then(|data| {
                    let path = new_temp_dir("aureole-camera").ok()?.join("photo.jpg");
                    std::fs::write(&path, data.to_vec()).ok().map(|_| path)
                });
                if let Some(done) = self.ivars().done.borrow_mut().take() {
                    done(path.into_iter().collect());
                }
            }));
        }

        #[unsafe(method(imagePickerControllerDidCancel:))]
        fn did_cancel(&self, picker: &UIImagePickerController) {
            let _ = std::panic::catch_unwind(AssertUnwindSafe(|| {
                picker.dismissViewControllerAnimated_completion(true, None);
                release(self);
                if let Some(done) = self.ivars().done.borrow_mut().take() {
                    done(Vec::new());
                }
            }));
        }
    }
);

/// 系统的相机（要在主线程）
pub(crate) fn take_photo(done: DialogDone) {
    let Some(mtm) = MainThreadMarker::new() else {
        tracing::warn!("相机只能在主线程打开");
        return done(Vec::new());
    };
    if NSBundle::mainBundle().objectForInfoDictionaryKey(ns_string!("NSCameraUsageDescription")).is_none() {
        tracing::error!("应用的 Info.plist 没写相机的用途说明（NSCameraUsageDescription），不打开相机：在打包设置的 info-plist 里加上");
        return done(Vec::new());
    }
    if !UIImagePickerController::isSourceTypeAvailable(UIImagePickerControllerSourceType::Camera, mtm) {
        tracing::warn!("这台设备没有相机");
        return done(Vec::new());
    }
    let Some(presenter) = super::top_view_controller(mtm, None) else {
        tracing::warn!("找不到能打开相机的视图控制器");
        return done(Vec::new());
    };
    let picker = UIImagePickerController::new(mtm);
    picker.setSourceType(UIImagePickerControllerSourceType::Camera);
    let delegate = CameraDelegate::alloc(mtm).set_ivars(CameraIvars { done: RefCell::new(Some(done)) });
    // SAFETY: `NSObject::init` 没有参数，实例变量已写入
    let delegate: Retained<CameraDelegate> = unsafe { msg_send![super(delegate), init] };
    // SAFETY: 代理实现了相机要的两个方法（拍好、取消），导航控制器的代理方法都是可选的
    unsafe { picker.setDelegate(Some(&delegate)) };
    keep(Retained::into_super(delegate));
    presenter.presentViewController_animated_completion(&picker, true, None);
}
