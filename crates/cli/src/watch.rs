//! 开发窗口和离屏预览共用文件订阅。一次保存可以产生多条元数据和内容事件。
use std::collections::{HashMap, HashSet};
use std::hash::{DefaultHasher, Hasher};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};
use notify::{Event, RecursiveMode, Watcher};
use super::Result;

pub(super) struct Changes {
    _watcher: notify::RecommendedWatcher,
    events: mpsc::Receiver<()>,
    batch: Arc<Mutex<Batch>>,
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
    if revisions.len() >= PATH_LIMIT && !revisions.contains_key(&path) {
        revisions.clear();
    }
    revisions.insert(path, code) != Some(code)
}

impl Changes {
    // 编译通过后视图交还应用内热更新。下次编译出错时，不能用旧的视图指纹跳过修正。
    pub(super) fn resume_live_markup(&mut self) {
        self.revisions.retain(|path, _| relevant(path, false));
    }

    pub(super) fn pending(&mut self, markup: bool) -> Result<bool> {
        if !collect(&self.events)? { return Ok(false); }
        let batch = std::mem::take(&mut *self.batch.lock().unwrap_or_else(|e| e.into_inner()));
        if batch.rescan {
            self.revisions.clear();
            return Ok(true);
        }
        let mut pending = false;
        for path in batch.paths.into_iter().filter(|p| relevant(p, markup)) {
            pending |= changed(&mut self.revisions, path);
        }
        Ok(pending)
    }
}

// 编译可能持续数分钟。按路径合并待办，通道只负责唤醒，避免把每个原始系统事件都排队。
const PATH_LIMIT: usize = 512;

#[derive(Default)]
struct Batch {
    paths: HashSet<PathBuf>,
    rescan: bool,
}

impl Batch {
    fn push(&mut self, event: Event) -> bool {
        if self.rescan { return false; }
        if event.need_rescan() {
            self.paths.clear();
            self.rescan = true;
            return true;
        }
        if event.kind.is_access() { return false; }
        let mut matched = false;
        for path in event.paths.into_iter().filter(|p| relevant(p, true)) {
            matched = true;
            self.paths.insert(path);
            if self.paths.len() > PATH_LIMIT {
                self.paths.clear();
                self.rescan = true;
                break;
            }
        }
        matched
    }
}

// 首条相关通知后最多积攒 200 ms。编辑器或代码生成器连续写入也能触发重建。
fn collect(events: &mpsc::Receiver<()>) -> Result<bool> {
    let limit = Duration::from_millis(200);
    let mut first = true;
    let mut deadline = Instant::now() + limit;
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() { break; }
        let delay = if first { left } else { left.min(Duration::from_millis(35)) };
        match events.recv_timeout(delay) {
            Ok(()) if first => { first = false; deadline = Instant::now() + limit; }
            Ok(()) => {}
            Err(mpsc::RecvTimeoutError::Timeout) => break,
            Err(mpsc::RecvTimeoutError::Disconnected) => return Err("文件监听意外中断".into()),
        }
    }
    Ok(!first)
}

pub(super) fn subscribe(root: &Path) -> Result<Changes> {
    let (tx, rx) = mpsc::sync_channel(1);
    let batch = Arc::new(Mutex::new(Batch::default()));
    let pending = batch.clone();
    let mut watcher = notify::recommended_watcher(move |event: notify::Result<Event>| match event {
        Ok(event) => {
            if pending.lock().unwrap_or_else(|e| e.into_inner()).push(event) {
                let _ = tx.try_send(());
            }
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
    Ok(Changes { _watcher: watcher, events: rx, batch, revisions })
}
