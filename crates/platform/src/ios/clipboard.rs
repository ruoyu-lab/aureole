//! iOS 剪贴板实现（`UIPasteboard.generalPasteboard`）：支持读写纯文字与 PNG 图片。

use objc2::runtime::AnyObject;
use objc2_foundation::{NSArray, NSData, NSDictionary, NSString, ns_string};
use objc2_ui_kit::{UIImage, UIPasteboard};

use crate::PlatformError;
use crate::clipboard::{ClipFormat, ClipboardContent, RgbaImage, png_codec};

const TYPE_PNG: &str = "public.png";
const TYPE_UTF8_TEXT: &str = "public.utf8-plain-text";

pub(crate) fn read_text() -> Result<Option<String>, PlatformError> {
    let pasteboard = UIPasteboard::generalPasteboard();
    // SAFETY: `UIPasteboard::string` 返回当前剪贴板中的首个字符串或 `nil`
    let text = unsafe { pasteboard.string() };
    Ok(text.map(|s| s.to_string()))
}

pub(crate) fn write_text(text: &str) -> Result<(), PlatformError> {
    let pasteboard = UIPasteboard::generalPasteboard();
    let value = NSString::from_str(text);
    // SAFETY: `UIPasteboard::setString:` 接受不可变 `NSString` 并覆盖剪贴板文字
    unsafe { pasteboard.setString(Some(&value)) };
    Ok(())
}

pub(crate) fn formats() -> Result<Vec<ClipFormat>, PlatformError> {
    let pasteboard = UIPasteboard::generalPasteboard();
    let mut list = Vec::new();
    let png_type = NSString::from_str(TYPE_PNG);
    // SAFETY: `hasImages` / `hasStrings` 为只读查询属性
    let has_image = unsafe { pasteboard.hasImages() } || pasteboard.containsPasteboardTypes(&NSArray::from_retained_slice(&[png_type]));
    if has_image {
        list.push(ClipFormat::Image);
    }
    // SAFETY: `hasStrings` 为只读查询属性
    if unsafe { pasteboard.hasStrings() } {
        list.push(ClipFormat::Text);
    }
    Ok(list)
}

pub(crate) fn read_image() -> Result<Option<RgbaImage>, PlatformError> {
    let pasteboard = UIPasteboard::generalPasteboard();
    if let Some(data) = pasteboard.dataForPasteboardType(&NSString::from_str(TYPE_PNG)) {
        let bytes = data.to_vec();
        return png_codec::decode_png(&bytes).map(Some);
    }
    // 剪贴板里可能是 JPEG、HEIC 或应用放进去的 UIImage：先通过 UIImage 转成 PNG 再解码
    // SAFETY: `UIPasteboard::image` 返回剪贴板上的首个图片或 `nil`
    let Some(image) = (unsafe { pasteboard.image() }) else {
        return Ok(None);
    };
    let Some(png_data) = image.png_representation() else {
        return Err(PlatformError::System("系统没能把剪贴板图片转成 PNG".into()));
    };
    let bytes = png_data.to_vec();
    png_codec::decode_png(&bytes).map(Some)
}

pub(crate) fn write(content: &ClipboardContent) -> Result<(), PlatformError> {
    if !content.files.is_empty() {
        tracing::debug!("iOS 剪贴板不支持直接写入本地文件路径列表，已忽略文件项");
    }
    if !content.custom.is_empty() {
        tracing::debug!("iOS 剪贴板暂不支持应用自定义格式，已忽略自定义项");
    }
    let png_bytes = content.image.as_ref().map(png_codec::encode_png).transpose()?;

    let pasteboard = UIPasteboard::generalPasteboard();
    match (png_bytes, content.text.as_deref()) {
        (Some(bytes), Some(text)) => {
            let png_data = NSData::with_bytes(&bytes);
            let ns_text = NSString::from_str(text);
            let keys: [&NSString; 2] = [ns_string!("public.png"), ns_string!("public.utf8-plain-text")];
            let values: [&AnyObject; 2] = [png_data.as_ref(), ns_text.as_ref()];
            let item = NSDictionary::from_slices(&keys, &values);
            let items = NSArray::from_retained_slice(&[item]);
            // SAFETY: `items` 为单个字典，键为 UTI 字符串、值为对应的 `NSData` 和 `NSString`
            unsafe { pasteboard.setItems(&items) };
        }
        (Some(bytes), None) => {
            let png_data = NSData::with_bytes(&bytes);
            if let Some(image) = UIImage::imageWithData(&png_data) {
                // SAFETY: 写入合法 `UIImage` 对象，便于其他 iOS 应用直接粘贴图片
                unsafe { pasteboard.setImage(Some(&image)) };
            } else {
                pasteboard.setData_forPasteboardType(&png_data, &NSString::from_str(TYPE_PNG));
            }
        }
        (None, Some(text)) => {
            let value = NSString::from_str(text);
            // SAFETY: `setString:` 接受有效的 `NSString`
            unsafe { pasteboard.setString(Some(&value)) };
        }
        (None, None) => {
            let empty: objc2::rc::Retained<NSArray<NSDictionary<NSString, AnyObject>>> = NSArray::new();
            // SAFETY: 写入空数组清空系统剪贴板
            unsafe { pasteboard.setItems(&empty) };
        }
    }
    let _ = TYPE_UTF8_TEXT;
    Ok(())
}
