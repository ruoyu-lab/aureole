//! 开发窗口和离屏预览共用文件订阅。一次保存可以产生多条元数据和内容事件。
use std::collections::{HashMap, HashSet};
use std::hash::{DefaultHasher, Hasher};
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::Duration;
use notify::{Event, RecursiveMode, Watcher};
use super::Result;

pub(super) struct Changes {
    _watcher: notify::RecommendedWatcher,
    events: mpsc::Receiver<Event>,
    revisions: HashMap<PathBuf, u64>,
}

fn relevant(path: &Path, markup: bool) -> bool {
    path.file_name().is_some_and(|n| n == "Cargo.toml" || n == "Cargo.lock")
        || path.extension().is_some_and(|s| s == "rs" || markup && (s == "aur" || s == "aurs"))
}

// 仅比较收到通知的源文件，防止同一次保存跨越防抖时间甚至整个编译过程后再次触发。
fn changed(revisions: &mut HashMap<PathBuf, u64>, path: PathBuf) -> bool {
    if !std::fs::symlink_metadata(&path).is_ok_and(|meta| meta.is_file() && meta.len() <= 4 * 1024 * 1024) {
        revisions.remove(&path);
        return true;
    }
    let Ok(bytes) = std::fs::read(&path) else {
        revisions.remove(&path);
        return true;
    };
    let mut hasher = DefaultHasher::new();
    hasher.write(&bytes);
    let code = hasher.finish();
    revisions.insert(path, code) != Some(code)
}

impl Changes {
    // 编译通过后视图交还应用内热更新。下次编译出错时，不能用旧的视图指纹跳过修正。
    pub(super) fn resume_live_markup(&mut self) {
        self.revisions.retain(|path, _| relevant(path, false));
    }

    pub(super) fn pending(&mut self, markup: bool) -> Result<bool> {
        let mut paths = HashSet::new();
        loop {
            let delay = if paths.is_empty() { 200 } else { 35 };
            match self.events.recv_timeout(Duration::from_millis(delay)) {
                Ok(event) if !event.kind.is_access() => {
                    paths.extend(event.paths.into_iter().filter(|path| relevant(path, markup)));
                    if paths.is_empty() { return Ok(false); }
                }
                Ok(_) if paths.is_empty() => return Ok(false),
                Ok(_) => {}
                Err(mpsc::RecvTimeoutError::Timeout) => break,
                Err(mpsc::RecvTimeoutError::Disconnected) => return Err("文件监听意外中断".into()),
            }
        }
        let mut pending = false;
        for path in paths {
            pending |= changed(&mut self.revisions, path);
        }
        Ok(pending)
    }
}

pub(super) fn subscribe(root: &Path) -> Result<Changes> {
    let (tx, rx) = mpsc::channel();
    let mut watcher = notify::recommended_watcher(move |event: notify::Result<Event>| match event {
        Ok(event) => {
            let _ = tx.send(event);
        }
        Err(e) => eprintln!("文件监听错误，{e}"),
    })
    .map_err(|e| e.to_string())?;
    for (path, mode) in [(root.join("src"), RecursiveMode::Recursive), (root.to_owned(), RecursiveMode::NonRecursive)] {
        watcher.watch(&path, mode).map_err(|e| format!("无法监听 {}，{e}", path.display()))?;
    }
    let mut revisions = HashMap::new();
    for file in ["Cargo.toml", "Cargo.lock", "build.rs", "src/main.rs", "src/lib.rs"] {
        changed(&mut revisions, root.join(file));
    }
    Ok(Changes { _watcher: watcher, events: rx, revisions })
}
