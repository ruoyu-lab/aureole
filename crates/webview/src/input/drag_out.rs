//! 页面里开始的拖动拖出网页视图：交给系统，拖到应用外面（访达、桌面、别的应用）或者应用自己的别处
//! （框架的元素按拖进来的内容接收）。
//!
//! 页面开始拖时内核给出拖的内容（[`cef::DragData`]）：链接、选中的文字、图片（带着文件的内容）、页面里拖的文件。
//! 拖出视图的那一刻页面收到"离开"，内容换成框架的 [`DragOut`]（图片、文件的内容写进临时目录再当文件拖），
//! 交给元素种类在下一次更新里开始系统的拖动（[`aureole_core::kinds::UpdateContext::begin_drag_out`]）；
//! 系统的会话结束时（被接住、取消）告诉内核拖的那边结束了。平台不支持拖到应用外面（Linux）时直接结束。

use std::path::PathBuf;

use aureole::DragOut;
use cef::{CefString, CefStringList, ImplDragData};

/// 拖出去的图片、文件内容放在临时目录里这个进程自己的子目录：下次拖动时清掉上一次的（接收的程序可能还在读，不马上删）
fn scratch() -> Option<PathBuf> {
    let root = std::env::temp_dir().join(format!("aureole-webview-drag-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).ok()?;
    Some(root)
}

/// 拖的内容换成框架的：文字是链接的地址或者选中的文字，图片、文件的内容写成临时文件，页面里拖的本地文件原样给
pub(super) fn contents(data: &cef::DragData) -> DragOut {
    let mut out = DragOut::default();
    let text = |value: cef::CefStringUserfree| CefString::from(&value).to_string();
    if data.is_link() != 0 {
        out = out.with_text(text(data.link_url()));
    } else if data.is_fragment() != 0 {
        let fragment = text(data.fragment_text());
        if !fragment.is_empty() {
            out = out.with_text(fragment);
        }
    }
    let mut files = Vec::new();
    // 页面里拖的本地文件
    let mut paths = CefStringList::new();
    if data.file_paths(Some(&mut paths)) != 0 {
        files.extend(paths.into_iter().filter(|p| !p.is_empty()).map(PathBuf::from));
    }
    // 拖图片时内核带着它的内容和文件名：写成临时文件
    let name = text(data.file_name());
    if files.is_empty() && !name.is_empty() && let Some(dir) = scratch() {
        let file = dir.join(sanitize(&name));
        if let Some(mut writer) = cef::stream_writer_create_for_file(Some(&CefString::from(file.to_string_lossy().as_ref())))
            && data.file_contents(Some(&mut writer)) > 0
        {
            drop(writer);
            files.push(file);
        }
    }
    if !files.is_empty() {
        out = out.with_files(files);
    }
    // 内核给的图片是拖动时跟着指针的样子（链接、文字画成的图，图片的缩略图），不是内容：
    // 只在没有别的内容时给，不然接收的程序可能插进一张链接的截图
    if out.is_empty() && data.has_image() != 0 && let Some(image) = data.image().and_then(|image| crate::status::bitmap(&image, 1.0)) {
        out = out.with_image(image);
    }
    out
}

/// 页面给的文件名里去掉路径分隔符这类（只留名字）
fn sanitize(name: &str) -> String {
    let name: String = name.chars().map(|c| if matches!(c, '/' | '\\' | ':' | '\0') { '_' } else { c }).collect();
    if name.trim_matches('.').is_empty() { "dragged".into() } else { name }
}
