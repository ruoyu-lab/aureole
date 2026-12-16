//! iOS 文件选择与导出（`UIDocumentPickerViewController`）。
//!
//! 生命周期与路径可用性约定：
//! - **选文件（`OpenFile`）**：使用 `initForOpeningContentTypes:` 弹出系统文件选择器，按请求开启多选。
//!   用户选定后在 `startAccessingSecurityScopedResource` 作用域内把文件复制到应用临时目录
//!   （`$TMPDIR/aureole-picked/<序号>/<文件名>`），随即停止安全作用域访问，再把临时文件路径交给回调。
//!   这样做的好处是回调返回后应用仍可异步读取文件，且不会泄漏系统的安全作用域访问计数。
//! - **选文件夹（`OpenDirectory`）**：以 `UTTypeFolder` 打开，由于目录可能很大不做全量复制；
//!   在调用回调前开启安全作用域访问、回调结束后立即释放，因此选中的目录路径仅在回调执行期间有效。
//! - **存文件（`Save`）**：iOS 的文档选择器面向“导出已有文件”（`initForExportingURLs:asCopy:`）。
//!   若 `directory` + `file_name` 指向已存在的本地文件，直接导出该文件；否则先在应用临时目录创建一个空占位文件导出，
//!   导出完成后把系统返回的 URL 路径交给回调。

use std::cell::RefCell;
use std::panic::AssertUnwindSafe;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send};
use objc2_foundation::{NSArray, NSObject, NSObjectProtocol, NSString, NSURL};
use objc2_ui_kit::{UIDocumentPickerDelegate, UIDocumentPickerViewController};
use objc2_uniform_type_identifiers::{UTType, UTTypeFolder, UTTypeItem};
use raw_window_handle::HasWindowHandle;

use crate::system::{DialogDone, DialogKind, DialogOptions};

struct ActivePicker {
    controller: Retained<UIDocumentPickerViewController>,
    delegate: Retained<DocumentPickerDelegate>,
}

thread_local! {
    /// 当前正在展示的文档选择器，供取消和保持代理强引用使用
    static OPEN: RefCell<Vec<ActivePicker>> = const { RefCell::new(Vec::new()) };
}

struct DelegateIvars {
    kind: DialogKind,
    done: RefCell<Option<DialogDone>>,
}

define_class!(
    // SAFETY: `NSObject` 允许子类化，本代理仅在主线程由 UIKit 回调，无自定义 Drop
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = DelegateIvars]
    #[name = "AureoleDocumentPickerDelegate"]
    struct DocumentPickerDelegate;

    unsafe impl NSObjectProtocol for DocumentPickerDelegate {}

    unsafe impl UIDocumentPickerDelegate for DocumentPickerDelegate {
        #[unsafe(method(documentPicker:didPickDocumentsAtURLs:))]
        fn did_pick_urls(&self, controller: &UIDocumentPickerViewController, urls: &NSArray<NSURL>) {
            let _ = std::panic::catch_unwind(AssertUnwindSafe(|| {
                self.finish_with_urls(controller, urls);
            }));
        }

        #[unsafe(method(documentPickerWasCancelled:))]
        fn was_cancelled(&self, controller: &UIDocumentPickerViewController) {
            let _ = std::panic::catch_unwind(AssertUnwindSafe(|| {
                remove_active(controller);
                if let Some(done) = self.ivars().done.borrow_mut().take() {
                    done(Vec::new());
                }
            }));
        }
    }
);

impl DocumentPickerDelegate {
    fn new(mtm: MainThreadMarker, kind: DialogKind, done: DialogDone) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(DelegateIvars { kind, done: RefCell::new(Some(done)) });
        // SAFETY: `NSObject::init` 无参数，实例变量已写入
        unsafe { msg_send![super(this), init] }
    }

    fn finish_with_urls(&self, controller: &UIDocumentPickerViewController, urls: &NSArray<NSURL>) {
        remove_active(controller);
        let Some(done) = self.ivars().done.borrow_mut().take() else { return };
        match self.ivars().kind {
            DialogKind::OpenFile => {
                let urls = urls.to_vec();
                let mut picked = Vec::with_capacity(urls.len());
                for url in urls {
                    // SAFETY: 对系统文档选择器返回的 URL 成对调用安全作用域访问
                    let scoped = unsafe { url.startAccessingSecurityScopedResource() };
                    if let Some(src) = url.to_file_path() {
                        match copy_picked_file(&src) {
                            Ok(copied) => picked.push(copied),
                            Err(error) => {
                                tracing::warn!(path = %src.display(), "复制选中文件到临时目录失败：{error}");
                            }
                        }
                    }
                    if scoped {
                        // SAFETY: 与上面的 `startAccessingSecurityScopedResource` 成对释放
                        unsafe { url.stopAccessingSecurityScopedResource() };
                    }
                }
                done(picked);
            }
            DialogKind::OpenDirectory => {
                let urls = urls.to_vec();
                let mut scoped_urls: Vec<Retained<NSURL>> = Vec::with_capacity(urls.len());
                let mut paths = Vec::with_capacity(urls.len());
                for url in urls {
                    // SAFETY: 目录在回调执行期间开启安全作用域访问，下方无论是否 panic 均成对释放
                    if unsafe { url.startAccessingSecurityScopedResource() } {
                        scoped_urls.push(url.clone());
                    }
                    if let Some(path) = url.to_file_path() {
                        paths.push(path);
                    }
                }
                struct ScopeGuard(Vec<Retained<NSURL>>);
                impl Drop for ScopeGuard {
                    fn drop(&mut self) {
                        for url in &self.0 {
                            // SAFETY: 释放上面已成功开启的安全作用域访问
                            unsafe { url.stopAccessingSecurityScopedResource() };
                        }
                    }
                }
                let _guard = ScopeGuard(scoped_urls);
                done(paths);
            }
            DialogKind::Save => {
                let paths: Vec<PathBuf> = urls.to_vec().iter().filter_map(|url| url.to_file_path()).collect();
                done(paths);
            }
        }
    }
}

fn remove_active(controller: &UIDocumentPickerViewController) {
    OPEN.with(|list| {
        list.borrow_mut().retain(|item| !std::ptr::eq(&*item.controller, controller));
    });
}

fn unique_temp_dir(prefix: &str) -> PathBuf {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let seq = NEXT.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!("{prefix}-{}-{seq}", std::process::id()))
}

fn copy_picked_file(src: &Path) -> std::io::Result<PathBuf> {
    let dir = unique_temp_dir("aureole-picked");
    std::fs::create_dir_all(&dir)?;
    let name = src.file_name().unwrap_or_else(|| std::ffi::OsStr::new("file"));
    let dst = dir.join(name);
    std::fs::copy(src, &dst)?;
    Ok(dst)
}

fn prepare_export_source(options: &DialogOptions) -> std::io::Result<PathBuf> {
    let file_name = options
        .file_name
        .as_deref()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty() && !s.contains(['/', '\\']))
        .unwrap_or("untitled");
    if let Some(dir) = &options.directory {
        let candidate = dir.join(file_name);
        if candidate.is_file() {
            return Ok(candidate);
        }
    }
    let dir = unique_temp_dir("aureole-export");
    std::fs::create_dir_all(&dir)?;
    let path = dir.join(file_name);
    std::fs::write(&path, [])?;
    Ok(path)
}

fn content_types_for(options: &DialogOptions) -> Retained<NSArray<UTType>> {
    if options.kind == DialogKind::OpenDirectory {
        // SAFETY: `UTTypeFolder` 是系统导出的不可变常量
        let folder = unsafe { UTTypeFolder };
        return NSArray::from_slice(&[folder]);
    }
    let types: Vec<Retained<UTType>> = options
        .filters
        .iter()
        .flat_map(|f| &f.extensions)
        .filter_map(|ext| UTType::typeWithFilenameExtension(&NSString::from_str(ext.trim_start_matches('.'))))
        .collect();
    if types.is_empty() {
        // SAFETY: `UTTypeItem` 是系统导出的不可变常量
        let item = unsafe { UTTypeItem };
        NSArray::from_slice(&[item])
    } else {
        NSArray::from_retained_slice(&types)
    }
}

/// 弹出 iOS 文档选择器；不在主线程或找不到宿主视图控制器时立即以空列表完成回调
pub(crate) fn file_dialog(options: DialogOptions, parent: Option<&dyn HasWindowHandle>, done: DialogDone) {
    let Some(mtm) = MainThreadMarker::new() else {
        tracing::warn!("文件对话框只能在主线程打开");
        return done(Vec::new());
    };
    let Some(presenter) = super::top_view_controller(mtm, parent) else {
        tracing::warn!("找不到可用于弹出文档选择器的视图控制器");
        return done(Vec::new());
    };

    let controller = match options.kind {
        DialogKind::OpenFile | DialogKind::OpenDirectory => {
            let types = content_types_for(&options);
            let picker = UIDocumentPickerViewController::initForOpeningContentTypes(UIDocumentPickerViewController::alloc(mtm), &types);
            picker.setAllowsMultipleSelection(options.kind == DialogKind::OpenFile && options.multiple);
            picker
        }
        DialogKind::Save => {
            let export_path = match prepare_export_source(&options) {
                Ok(path) => path,
                Err(error) => {
                    tracing::warn!("准备导出临时文件失败：{error}");
                    return done(Vec::new());
                }
            };
            let Some(url) = NSURL::from_file_path(&export_path) else {
                tracing::warn!(path = %export_path.display(), "导出路径无法转为文件 URL");
                return done(Vec::new());
            };
            let urls = NSArray::from_retained_slice(&[url]);
            UIDocumentPickerViewController::initForExportingURLs_asCopy(UIDocumentPickerViewController::alloc(mtm), &urls, true)
        }
    };

    if let Some(dir) = options.directory.as_deref().and_then(NSURL::from_directory_path) {
        controller.setDirectoryURL(Some(&dir));
    }

    let delegate = DocumentPickerDelegate::new(mtm, options.kind, done);
    controller.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
    OPEN.with(|list| {
        list.borrow_mut().push(ActivePicker { controller: controller.clone(), delegate });
    });
    presenter.presentViewController_animated_completion(&controller, true, None);
}

/// 取消所有正在展示的文档选择器并返回关闭的数量
pub(crate) fn cancel_file_dialogs() -> usize {
    let active = OPEN.with(|list| std::mem::take(&mut *list.borrow_mut()));
    let count = active.len();
    for item in active {
        item.controller.dismissViewControllerAnimated_completion(false, None);
        if let Some(done) = item.delegate.ivars().done.borrow_mut().take() {
            done(Vec::new());
        }
    }
    count
}
