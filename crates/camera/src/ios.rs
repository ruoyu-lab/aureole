//! iOS：AVFoundation。会话（`AVCaptureSession`）接相机输入、拍照输出，认码时再接元数据输出（系统自己认码，回调在主线程）；
//! 预览层铺满一个视图，视图经平台层的原生覆盖层盖在元素的位置上。开、停会话会阻塞，在后台线程上。
//! 绑定库没有 iOS 的 AVFoundation，直接发消息、链接框架。

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::ffi::c_void;

use aureole_core::Rect;
use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, Bool};
use objc2::{AnyThread, DefinedClass, MainThreadMarker, MainThreadOnly, class, define_class, msg_send};
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use objc2_foundation::{NSArray, NSData, NSObject, NSObjectProtocol, NSString};
use objc2_ui_kit::UIView;
use platform::overlay::Overlay;

use crate::scan::{CodeFormat, ScannedCode};
use crate::view::{CameraError, CameraFacing, CameraStatus, Event, Settings, event, on_main};

#[link(name = "AVFoundation", kind = "framework")]
unsafe extern "C" {
    static AVMediaTypeVideo: &'static NSString;
    static AVCaptureDeviceTypeBuiltInWideAngleCamera: &'static NSString;
    static AVLayerVideoGravityResizeAspectFill: &'static NSString;
    static AVCaptureSessionPresetHigh: &'static NSString;
    static AVMetadataObjectTypeQRCode: &'static NSString;
    static AVMetadataObjectTypeDataMatrixCode: &'static NSString;
    static AVMetadataObjectTypeAztecCode: &'static NSString;
    static AVMetadataObjectTypePDF417Code: &'static NSString;
    static AVMetadataObjectTypeEAN13Code: &'static NSString;
    static AVMetadataObjectTypeEAN8Code: &'static NSString;
    static AVMetadataObjectTypeUPCECode: &'static NSString;
    static AVMetadataObjectTypeCode128Code: &'static NSString;
    static AVMetadataObjectTypeCode39Code: &'static NSString;
    static AVMetadataObjectTypeCode93Code: &'static NSString;
    static AVMetadataObjectTypeCodabarCode: &'static NSString;
    static AVMetadataObjectTypeInterleaved2of5Code: &'static NSString;
}

#[link(name = "System", kind = "dylib")]
unsafe extern "C" {
    /// 主队列（`dispatch_get_main_queue()` 是取它的地址）
    static _dispatch_main_q: c_void;
}

/// 码的种类和系统的元数据类型（UPC-A 系统当成前面补 0 的 EAN-13 报）
fn metadata_types() -> [(CodeFormat, &'static NSString); 12] {
    // SAFETY: AVFoundation 导出的常量在进程里一直有效
    unsafe {
        [
            (CodeFormat::QrCode, AVMetadataObjectTypeQRCode),
            (CodeFormat::DataMatrix, AVMetadataObjectTypeDataMatrixCode),
            (CodeFormat::Aztec, AVMetadataObjectTypeAztecCode),
            (CodeFormat::Pdf417, AVMetadataObjectTypePDF417Code),
            (CodeFormat::Ean13, AVMetadataObjectTypeEAN13Code),
            (CodeFormat::Ean8, AVMetadataObjectTypeEAN8Code),
            (CodeFormat::UpcE, AVMetadataObjectTypeUPCECode),
            (CodeFormat::Code128, AVMetadataObjectTypeCode128Code),
            (CodeFormat::Code39, AVMetadataObjectTypeCode39Code),
            (CodeFormat::Code93, AVMetadataObjectTypeCode93Code),
            (CodeFormat::Codabar, AVMetadataObjectTypeCodabarCode),
            (CodeFormat::Itf, AVMetadataObjectTypeInterleaved2of5Code),
        ]
    }
}

struct Camera {
    overlay: Overlay,
    session: Retained<AnyObject>,
    device: Retained<AnyObject>,
    preview: Retained<AnyObject>,
    photo: Retained<AnyObject>,
    _metadata: Option<Retained<MetadataDelegate>>,
    photo_delegates: HashMap<u64, Retained<PhotoDelegate>>,
}

thread_local! {
    static CAMERAS: RefCell<HashMap<u64, Camera>> = RefCell::new(HashMap::new());
    /// 在等用户允许的：允许以前停了的不再开
    static WAITING: RefCell<HashSet<u64>> = RefCell::new(HashSet::new());
}

/// 相机的编号就是它覆盖层的编号
pub(crate) fn next_id() -> u64 {
    platform::overlay::next_id()
}

/// 只在后台线程上用一下的对象（会话的开、停可以在别的线程上调）
struct Shared(Retained<AnyObject>);
// SAFETY: `AVCaptureSession` 的 `startRunning`、`stopRunning` 可以在任何线程上调用，苹果建议放到后台
unsafe impl Send for Shared {}

struct MetadataIvars {
    id: u64,
}

define_class!(
    // SAFETY: `NSObject` 可以子类化；元数据的回调设在主队列上，没有自定义的 Drop
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = MetadataIvars]
    #[name = "AureoleCameraMetadataDelegate"]
    struct MetadataDelegate;

    unsafe impl NSObjectProtocol for MetadataDelegate {}

    impl MetadataDelegate {
        #[unsafe(method(captureOutput:didOutputMetadataObjects:fromConnection:))]
        fn did_output(&self, _output: &AnyObject, objects: &NSArray<AnyObject>, _connection: &AnyObject) {
            let id = self.ivars().id;
            let Some(preview) = CAMERAS.with(|cameras| cameras.borrow().get(&id).map(|camera| camera.preview.clone())) else { return };
            for object in objects.to_vec() {
                if let Some(code) = code(&preview, &object) {
                    event(id, Event::Code(code));
                }
            }
        }
    }
);

/// 系统认出来的一个码：种类、文字，位置换成预览层（也就是元素）里的
fn code(preview: &AnyObject, object: &AnyObject) -> Option<ScannedCode> {
    // SAFETY: 读 `AVMetadataMachineReadableCodeObject` 的属性；换坐标用预览层的方法
    unsafe {
        let kind: Retained<NSString> = msg_send![object, type];
        let text: Option<Retained<NSString>> = msg_send![object, stringValue];
        let format = metadata_types().into_iter().find(|(_, name)| **name == *kind).map(|(format, _)| format).unwrap_or(CodeFormat::Other);
        let mut code = ScannedCode::new(text?.to_string(), format);
        let moved: Option<Retained<AnyObject>> = msg_send![preview, transformedMetadataObjectForMetadataObject: object];
        if let Some(moved) = moved {
            let bounds: CGRect = msg_send![&*moved, bounds];
            let (x, y, w, h) = (bounds.origin.x as f32, bounds.origin.y as f32, bounds.size.width as f32, bounds.size.height as f32);
            code.corners = vec![[x, y], [x + w, y], [x + w, y + h], [x, y + h]];
        }
        Some(code)
    }
}

struct PhotoIvars {
    id: u64,
    token: u64,
}

define_class!(
    // SAFETY: `NSObject` 可以子类化；拍照的回调可能在系统的队列上，只用到线程安全的东西，没有自定义的 Drop
    #[unsafe(super(NSObject))]
    #[ivars = PhotoIvars]
    #[name = "AureoleCameraPhotoDelegate"]
    struct PhotoDelegate;

    unsafe impl NSObjectProtocol for PhotoDelegate {}

    impl PhotoDelegate {
        #[unsafe(method(captureOutput:didFinishProcessingPhoto:error:))]
        fn did_finish(&self, _output: &AnyObject, photo: &AnyObject, error: Option<&AnyObject>) {
            let (id, token) = (self.ivars().id, self.ivars().token);
            let result = match error {
                // SAFETY: 读错误的说明
                Some(error) => Err(CameraError::Failed(unsafe {
                    let text: Option<Retained<NSString>> = msg_send![error, localizedDescription];
                    text.map(|t| t.to_string()).unwrap_or_default()
                })),
                None => {
                    // SAFETY: 照片编好的 JPEG（HEIF 时系统按设置给）
                    let data: Option<Retained<NSData>> = unsafe { msg_send![photo, fileDataRepresentation] };
                    match data {
                        Some(data) => {
                            let path = std::env::temp_dir().join(format!("aureole-camera-{id}-{token}.jpg"));
                            std::fs::write(&path, data.to_vec()).map(|()| path).map_err(|e| CameraError::Failed(format!("存不了照片：{e}")))
                        }
                        None => Err(CameraError::Failed("系统没有给照片的数据".into())),
                    }
                }
            };
            event(id, Event::Captured(token, result));
            on_main(move || {
                CAMERAS.with(|cameras| {
                    if let Some(camera) = cameras.borrow_mut().get_mut(&id) {
                        camera.photo_delegates.remove(&token);
                    }
                });
            });
        }
    }
);

/// iOS 要在 Info.plist 写用途说明，不写时系统直接结束应用
fn usage_declared() -> bool {
    let key = NSString::from_str("NSCameraUsageDescription");
    objc2_foundation::NSBundle::mainBundle().objectForInfoDictionaryKey(&key).is_some()
}

fn status(id: u64, status: CameraStatus) {
    event(id, Event::Status(status));
}

pub(crate) fn start(id: u64, settings: Settings) {
    if !usage_declared() {
        return status(id, CameraStatus::Unavailable("用相机要在打包设置的 info-plist 里写 NSCameraUsageDescription".into()));
    }
    // SAFETY: 读相机的授权状态
    let authorization: isize = unsafe { msg_send![class!(AVCaptureDevice), authorizationStatusForMediaType: AVMediaTypeVideo] };
    match authorization {
        // 允许了
        3 => configure(id, &settings),
        // 还没问过：问，回来以后在主线程上开
        0 => {
            WAITING.with(|waiting| waiting.borrow_mut().insert(id));
            let answered = RcBlock::new(move |granted: Bool| {
                let settings = settings.clone();
                on_main(move || {
                    if !WAITING.with(|waiting| waiting.borrow_mut().remove(&id)) {
                        return;
                    }
                    if granted.as_bool() { configure(id, &settings) } else { status(id, CameraStatus::Denied) }
                });
            });
            // SAFETY: 请求授权，回调由系统拷走、在别的队列上调
            let _: () = unsafe { msg_send![class!(AVCaptureDevice), requestAccessForMediaType: AVMediaTypeVideo, completionHandler: &*answered] };
        }
        _ => status(id, CameraStatus::Denied),
    }
}

/// 建会话、接输入输出、建预览，放进覆盖层，在后台开
fn configure(id: u64, settings: &Settings) {
    let Some(mtm) = MainThreadMarker::new() else { return };
    let position: isize = match settings.facing {
        CameraFacing::Front => 2,
        _ => 1,
    };
    // SAFETY: 都是 AVFoundation、UIKit 的公开接口，按文档的类型传参，在主线程上
    let built = unsafe {
        let device: Option<Retained<AnyObject>> =
            msg_send![class!(AVCaptureDevice), defaultDeviceWithDeviceType: AVCaptureDeviceTypeBuiltInWideAngleCamera, mediaType: AVMediaTypeVideo, position: position];
        let Some(device) = device else { return status(id, CameraStatus::Unavailable("这台设备没有相机".into())) };
        let mut error: *mut AnyObject = std::ptr::null_mut();
        let input: Option<Retained<AnyObject>> = msg_send![class!(AVCaptureDeviceInput), deviceInputWithDevice: &*device, error: &mut error];
        let Some(input) = input else { return status(id, CameraStatus::Failed("接不上相机".into())) };
        let session: Retained<AnyObject> = msg_send![class!(AVCaptureSession), new];
        let _: () = msg_send![&*session, setSessionPreset: AVCaptureSessionPresetHigh];
        let _: () = msg_send![&*session, addInput: &*input];
        let photo: Retained<AnyObject> = msg_send![class!(AVCapturePhotoOutput), new];
        let can_add: bool = msg_send![&*session, canAddOutput: &*photo];
        if can_add {
            let _: () = msg_send![&*session, addOutput: &*photo];
        }
        let metadata = settings.scanner.as_ref().map(|scanner| {
            let output: Retained<AnyObject> = msg_send![class!(AVCaptureMetadataOutput), new];
            let _: () = msg_send![&*session, addOutput: &*output];
            let delegate: Retained<MetadataDelegate> = msg_send![super(MetadataDelegate::alloc(mtm).set_ivars(MetadataIvars { id })), init];
            let main = (&raw const _dispatch_main_q).cast::<AnyObject>();
            let _: () = msg_send![&*output, setMetadataObjectsDelegate: &*delegate, queue: main];
            // 只要应用要的、这台设备认得的种类
            let available: Retained<NSArray<NSString>> = msg_send![&*output, availableMetadataObjectTypes];
            let available = available.to_vec();
            let wanted: Vec<&NSString> =
                metadata_types().into_iter().filter(|(format, name)| scanner.accepts(*format) && available.iter().any(|a| **a == **name)).map(|(_, name)| name).collect();
            let wanted = NSArray::from_slice(&wanted);
            let _: () = msg_send![&*output, setMetadataObjectTypes: &*wanted];
            delegate
        });
        let preview: Retained<AnyObject> = msg_send![class!(AVCaptureVideoPreviewLayer), layerWithSession: &*session];
        let _: () = msg_send![&*preview, setVideoGravity: AVLayerVideoGravityResizeAspectFill];
        let view = UIView::new(mtm);
        let layer: Retained<AnyObject> = msg_send![&*view, layer];
        let _: () = msg_send![&*layer, addSublayer: &*preview];
        Some((device, session, photo, metadata, preview, view))
    };
    let Some((device, session, photo, metadata, preview, view)) = built else { return };
    let Some(overlay) = Overlay::new(mtm, &view) else { return status(id, CameraStatus::Failed("找不到框架的窗口".into())) };
    CAMERAS.with(|cameras| {
        cameras.borrow_mut().insert(id, Camera { overlay, session: session.clone(), device, preview, photo, _metadata: metadata, photo_delegates: HashMap::new() })
    });
    if settings.torch {
        set_torch(id, true);
    }
    let shared = Shared(session);
    let spawned = std::thread::Builder::new().name("aureole-camera".into()).spawn(move || {
        let session = shared;
        // SAFETY: 开会话会阻塞，在后台线程上
        let _: () = unsafe { msg_send![&*session.0, startRunning] };
        status(id, CameraStatus::Running);
    });
    if spawned.is_err() {
        status(id, CameraStatus::Failed("相机的线程开不出来".into()));
    }
}

/// 界面的方向对应的预览转角：竖着 90 度，横着按哪边朝上 0 或 180 度
fn rotation_angle(view: &UIView) -> f64 {
    // SAFETY: 读视图所在窗口场景的界面方向
    let orientation: isize = unsafe {
        let window: Option<Retained<AnyObject>> = msg_send![view, window];
        let Some(window) = window else { return 90.0 };
        let scene: Option<Retained<AnyObject>> = msg_send![&*window, windowScene];
        let Some(scene) = scene else { return 90.0 };
        msg_send![&*scene, interfaceOrientation]
    };
    match orientation {
        // 倒竖、左横（Home 键在左）、右横
        2 => 270.0,
        4 => 180.0,
        3 => 0.0,
        _ => 90.0,
    }
}

pub(crate) fn place(id: u64, frame: Rect, visible: Option<Rect>) {
    let rect = |r: Rect| [r.x, r.y, r.width, r.height];
    CAMERAS.with(|cameras| {
        let cameras = cameras.borrow();
        let Some(camera) = cameras.get(&id) else { return };
        camera.overlay.place(rect(frame), visible.map(rect));
        let bounds = CGRect::new(CGPoint::new(0.0, 0.0), CGSize::new(f64::from(frame.width), f64::from(frame.height)));
        let angle = rotation_angle(camera.overlay.content());
        // SAFETY: 预览层铺满视图，画面的转角跟着界面的方向
        unsafe {
            let _: () = msg_send![&*camera.preview, setFrame: bounds];
            let connection: Option<Retained<AnyObject>> = msg_send![&*camera.preview, connection];
            if let Some(connection) = connection {
                let supported: bool = msg_send![&*connection, isVideoRotationAngleSupported: angle];
                if supported {
                    let _: () = msg_send![&*connection, setVideoRotationAngle: angle];
                }
            }
        }
    });
}

pub(crate) fn stop(id: u64) {
    WAITING.with(|waiting| waiting.borrow_mut().remove(&id));
    let Some(camera) = CAMERAS.with(|cameras| cameras.borrow_mut().remove(&id)) else { return };
    camera.overlay.remove();
    let shared = Shared(camera.session);
    let _ = std::thread::Builder::new().name("aureole-camera".into()).spawn(move || {
        let session = shared;
        // SAFETY: 停会话会阻塞，在后台线程上
        let _: () = unsafe { msg_send![&*session.0, stopRunning] };
    });
}

pub(crate) fn set_torch(id: u64, on: bool) {
    CAMERAS.with(|cameras| {
        let cameras = cameras.borrow();
        let Some(camera) = cameras.get(&id) else { return };
        // SAFETY: 锁住相机的设置、开关手电筒、解锁（没有手电筒的相机不动）
        unsafe {
            let has_torch: bool = msg_send![&*camera.device, hasTorch];
            if !has_torch {
                return;
            }
            let mut error: *mut AnyObject = std::ptr::null_mut();
            let locked: bool = msg_send![&*camera.device, lockForConfiguration: &mut error];
            if locked {
                let _: () = msg_send![&*camera.device, setTorchMode: isize::from(on)];
                let _: () = msg_send![&*camera.device, unlockForConfiguration];
            }
        }
    });
}

pub(crate) fn capture(id: u64, token: u64) {
    let started = CAMERAS.with(|cameras| {
        let mut cameras = cameras.borrow_mut();
        let Some(camera) = cameras.get_mut(&id) else { return false };
        let delegate: Retained<PhotoDelegate> = {
            let delegate = PhotoDelegate::alloc().set_ivars(PhotoIvars { id, token });
            // SAFETY: 父类 `NSObject` 的 `init`
            unsafe { msg_send![super(delegate), init] }
        };
        // SAFETY: 按默认设置拍一张，结果经代理回来；代理由相机留住到结果回来
        unsafe {
            let settings: Retained<AnyObject> = msg_send![class!(AVCapturePhotoSettings), photoSettings];
            let _: () = msg_send![&*camera.photo, capturePhotoWithSettings: &*settings, delegate: &*delegate];
        }
        camera.photo_delegates.insert(token, delegate);
        true
    });
    if !started {
        event(id, Event::Captured(token, Err(CameraError::NotRunning)));
    }
}
