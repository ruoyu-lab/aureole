//! 分享扩展交来的东西（打包设置的 `share-target`）。系统的分享面板里选了这个应用时，运行的是打包工具放进应用里的分享扩展
//! （单独的小程序）：它把分享的文字、文件放进应用组的共享目录 `AureoleShared/<编号>/`（文件在 `<第几个>/<原来的名字>`），
//! 最后写 `manifest.plist`（`text`、`files`）。应用回到前面时 [`take`] 取走：文件挪进应用自己的临时目录，那一份删掉。
//!
//! 应用组是 `group.<包标识符>`，打包工具写在 Info.plist 的 `AureoleAppGroup` 里；没有时（没声明 `share-target`）什么都不做。

use std::path::{Path, PathBuf};

use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{class, msg_send};
use objc2_foundation::{NSArray, NSBundle, NSString, NSURL};

/// 一次分享
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Shared {
    /// 分享的文字（网址也在这里）
    pub text: Option<String>,
    /// 分享的文件，已经在应用自己的临时目录里
    pub files: Vec<PathBuf>,
}

/// 应用组的共享目录；没声明 `share-target`、没有应用组的权限时是 `None`
fn container() -> Option<PathBuf> {
    let key = NSString::from_str("AureoleAppGroup");
    let group = NSBundle::mainBundle().objectForInfoDictionaryKey(&key)?.downcast::<NSString>().ok()?;
    // SAFETY: 读文件管理器给的应用组目录
    let url: Option<Retained<NSURL>> = unsafe {
        let manager: Retained<AnyObject> = msg_send![class!(NSFileManager), defaultManager];
        msg_send![&*manager, containerURLForSecurityApplicationGroupIdentifier: &*group]
    };
    url?.path().map(|path| PathBuf::from(path.to_string()))
}

/// 读扩展写的清单：文字、文件（相对这次分享的目录）
fn manifest(path: &Path) -> Option<(Option<String>, Vec<String>)> {
    let url = NSURL::fileURLWithPath(&NSString::from_str(&path.to_string_lossy()));
    // SAFETY: 读属性列表文件，是字典时取两个键
    unsafe {
        let dictionary: Option<Retained<AnyObject>> = msg_send![class!(NSDictionary), dictionaryWithContentsOfURL: &*url];
        let dictionary = dictionary?;
        let text: Option<Retained<NSString>> = msg_send![&*dictionary, objectForKey: &*NSString::from_str("text")];
        let files: Option<Retained<NSArray<NSString>>> = msg_send![&*dictionary, objectForKey: &*NSString::from_str("files")];
        let text = text.map(|t| t.to_string()).filter(|t| !t.is_empty());
        let files = files.map(|list| list.to_vec().iter().map(|name| name.to_string()).collect()).unwrap_or_default();
        Some((text, files))
    }
}

/// 取走扩展交来的、写完了的分享（没写完的留着下次取）
pub fn take() -> Vec<Shared> {
    let Some(container) = container() else { return Vec::new() };
    let inbox = container.join("AureoleShared");
    let Ok(entries) = std::fs::read_dir(&inbox) else { return Vec::new() };
    let mut taken = Vec::new();
    for entry in entries.flatten() {
        let dir = entry.path();
        let Some((text, names)) = manifest(&dir.join("manifest.plist")) else { continue };
        let target = std::env::temp_dir().join("aureole-shared").join(entry.file_name());
        let mut files = Vec::new();
        for name in names {
            // 只认这次分享的目录里面的：不许有 `..`、绝对路径
            let relative = Path::new(&name);
            if !relative.components().all(|part| matches!(part, std::path::Component::Normal(_))) {
                continue;
            }
            let (from, to) = (dir.join(relative), target.join(relative));
            let Some(parent) = to.parent() else { continue };
            if std::fs::create_dir_all(parent).is_ok() && (std::fs::rename(&from, &to).is_ok() || std::fs::copy(&from, &to).is_ok()) {
                files.push(to);
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
        taken.push(Shared { text, files });
    }
    taken
}
