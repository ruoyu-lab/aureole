//! macOS、iOS 的钥匙串：通用密码项，服务名是应用的标识，账户名是键。
//!
//! macOS 上不签名、不带钥匙串权限的程序只能用登录钥匙串（不用数据保护钥匙串）：程序换了签名（重新编译）以后
//! 第一次读，系统会问用户允不允许；iOS 上每个应用有自己的一块，设备第一次解锁以后能读。

use std::ffi::c_void;

use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{Message, class, msg_send};
use objc2_foundation::{NSData, NSString};

use crate::PlatformError;

type CFTypeRef = *const c_void;

#[link(name = "Security", kind = "framework")]
unsafe extern "C" {
    static kSecClass: CFTypeRef;
    static kSecClassGenericPassword: CFTypeRef;
    static kSecAttrService: CFTypeRef;
    static kSecAttrAccount: CFTypeRef;
    static kSecValueData: CFTypeRef;
    static kSecReturnData: CFTypeRef;
    static kSecMatchLimit: CFTypeRef;
    static kSecMatchLimitOne: CFTypeRef;
    #[cfg(target_os = "ios")]
    static kSecAttrAccessible: CFTypeRef;
    #[cfg(target_os = "ios")]
    static kSecAttrAccessibleAfterFirstUnlock: CFTypeRef;
    fn SecItemCopyMatching(query: CFTypeRef, result: *mut CFTypeRef) -> i32;
    fn SecItemAdd(attributes: CFTypeRef, result: *mut CFTypeRef) -> i32;
    fn SecItemUpdate(query: CFTypeRef, attributes: CFTypeRef) -> i32;
    fn SecItemDelete(query: CFTypeRef) -> i32;
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    static kCFBooleanTrue: CFTypeRef;
}

const NOT_FOUND: i32 = -25300;
const USER_CANCELED: i32 = -128;
const AUTH_FAILED: i32 = -25293;
const INTERACTION_NOT_ALLOWED: i32 = -25308;

/// 系统给的常量当对象用（它们是和对象通用的 CoreFoundation 字符串、布尔值）
fn constant(value: CFTypeRef) -> &'static AnyObject {
    // SAFETY: 安全框架和 CoreFoundation 导出的常量在进程里一直有效，都是能当对象用的 CF 类型
    unsafe { &*value.cast::<AnyObject>() }
}

fn object<T: Message>(value: &T) -> &AnyObject {
    // SAFETY: 系统的对象类型都能当 `AnyObject` 用
    unsafe { &*(value as *const T).cast::<AnyObject>() }
}

/// 可变字典，键值都是对象
struct Query(Retained<AnyObject>);

impl Query {
    /// 找这个应用的这一条：类是通用密码，服务名、账户名
    fn item(service: &str, key: &str) -> Self {
        // SAFETY: `NSMutableDictionary` 的 `new` 返回空的可变字典
        let dict: Retained<AnyObject> = unsafe { msg_send![class!(NSMutableDictionary), new] };
        let query = Self(dict);
        // SAFETY: 读安全框架导出的常量
        unsafe {
            query.set(constant(kSecClass), constant(kSecClassGenericPassword));
            query.set(constant(kSecAttrService), object(&*NSString::from_str(service)));
            query.set(constant(kSecAttrAccount), object(&*NSString::from_str(key)));
        }
        query
    }

    fn set(&self, key: &AnyObject, value: &AnyObject) {
        // SAFETY: 往可变字典里放一对对象，字典留住它们
        let _: () = unsafe { msg_send![&*self.0, setObject: value, forKey: key] };
    }

    fn as_ref(&self) -> CFTypeRef {
        Retained::as_ptr(&self.0).cast()
    }
}

fn error(status: i32, what: &str) -> PlatformError {
    match status {
        USER_CANCELED | AUTH_FAILED => PlatformError::Denied(format!("{what}：用户没有允许").into()),
        INTERACTION_NOT_ALLOWED => PlatformError::Denied(format!("{what}：设备锁着，钥匙串现在读不了").into()),
        _ => PlatformError::System(format!("{what}：钥匙串返回 {status}").into()),
    }
}

pub(super) fn read(service: &str, key: &str) -> Result<Option<Vec<u8>>, PlatformError> {
    let query = Query::item(service, key);
    // SAFETY: 读安全框架导出的常量
    unsafe {
        query.set(constant(kSecReturnData), constant(kCFBooleanTrue));
        query.set(constant(kSecMatchLimit), constant(kSecMatchLimitOne));
    }
    let mut result: CFTypeRef = std::ptr::null();
    // SAFETY: 查询是有效的字典；成功时 `result` 是这次调用交给我们的数据对象（要释放）
    let status = unsafe { SecItemCopyMatching(query.as_ref(), &mut result) };
    match status {
        0 if !result.is_null() => {
            // SAFETY: 要了数据、只要一条时结果是数据对象，所有权交给我们
            let data = unsafe { Retained::from_raw(result.cast::<NSData>().cast_mut()) };
            Ok(data.map(|data| data.to_vec()))
        }
        0 | NOT_FOUND => Ok(None),
        status => Err(error(status, "读钥匙串")),
    }
}

pub(super) fn write(service: &str, key: &str, value: &[u8]) -> Result<(), PlatformError> {
    let query = Query::item(service, key);
    let data = NSData::with_bytes(value);
    // SAFETY: 都是对象做的字典
    let update: Retained<AnyObject> = unsafe { msg_send![class!(NSMutableDictionary), new] };
    let update = Query(update);
    // SAFETY: 读安全框架导出的常量
    unsafe { update.set(constant(kSecValueData), object(&*data)) };
    // SAFETY: 两个参数都是有效的字典
    let status = unsafe { SecItemUpdate(query.as_ref(), update.as_ref()) };
    if status != NOT_FOUND {
        return if status == 0 { Ok(()) } else { Err(error(status, "写钥匙串")) };
    }
    // 还没有这一条：加上
    // SAFETY: 读安全框架导出的常量
    unsafe {
        query.set(constant(kSecValueData), object(&*data));
        #[cfg(target_os = "ios")]
        query.set(constant(kSecAttrAccessible), constant(kSecAttrAccessibleAfterFirstUnlock));
    }
    // SAFETY: 属性是有效的字典，不要结果
    let status = unsafe { SecItemAdd(query.as_ref(), std::ptr::null_mut()) };
    if status == 0 { Ok(()) } else { Err(error(status, "写钥匙串")) }
}

pub(super) fn delete(service: &str, key: &str) -> Result<(), PlatformError> {
    let query = Query::item(service, key);
    // SAFETY: 查询是有效的字典
    let status = unsafe { SecItemDelete(query.as_ref()) };
    match status {
        0 | NOT_FOUND => Ok(()),
        status => Err(error(status, "删钥匙串里的一条")),
    }
}
