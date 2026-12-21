//! 按实际读取的文件管理订阅。新文件先订阅再读，错过保存的窗口不会随依赖层级增大。
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;

use aureole_core::{CancelGuard, Element, Prop, StyleSheet};
use devtools::FileWatch;
use reactive::signal;

use super::{Graph, HotSession, ViewBindings, normalize, relative};
use crate::sheet::compile_sheet_with_resolver;

type Refresh = Box<dyn Fn(&ReadSet<'_>) -> Result<(), String>>;

pub(super) struct Watcher {
    refresh: Refresh,
    watches: RefCell<BTreeMap<PathBuf, CancelGuard<FileWatch>>>,
    active: RefCell<BTreeSet<PathBuf>>,
}

struct ReadSet<'a> {
    watcher: &'a Rc<Watcher>,
    latency: std::time::Duration,
    paths: RefCell<BTreeSet<PathBuf>>,
    sources: RefCell<BTreeMap<String, String>>,
}

impl Watcher {
    fn start(refresh: impl Fn(&ReadSet<'_>) -> Result<(), String> + 'static) -> Rc<Self> {
        let this = Rc::new(Self { refresh: Box::new(refresh), watches: RefCell::default(), active: RefCell::default() });
        this.run(std::time::Duration::ZERO);
        this
    }

    fn run(self: &Rc<Self>, latency: std::time::Duration) {
        let read = ReadSet { watcher: self, latency, paths: RefCell::default(), sources: RefCell::default() };
        let result = reactive::untracked(|| (self.refresh)(&read));
        let mut paths = read.paths.into_inner();
        match result {
            Ok(()) => self.active.borrow_mut().clone_from(&paths),
            Err(error) => {
                // 失败的候选图可能包含尚未创建的引用。两套都保留，修复任一文件即可重试。
                paths.extend(self.active.borrow().iter().cloned());
                tracing::warn!(%error, "热重载失败，保留上次成功的界面");
            }
        }
        self.watches.borrow_mut().retain(|path, _| paths.contains(path));
    }
}

impl ReadSet<'_> {
    fn read(&self, key: &str) -> Result<String, String> {
        if let Some(source) = self.sources.borrow().get(key) {
            return Ok(source.clone());
        }
        let file = Path::new(key);
        // 新建的多级目录也能恢复。先监视第一个尚不存在的目录，出现后向下移动。
        let mut watched = file;
        while let Some(parent) = watched.parent().filter(|p| !p.as_os_str().is_empty() && !p.exists()) {
            watched = parent;
        }
        self.paths.borrow_mut().insert(watched.to_owned());
        self.watcher.watches.borrow_mut().entry(watched.to_owned()).or_insert_with(|| {
            let weak = Rc::downgrade(self.watcher);
            let changed = move |delay| {
                if let Some(watcher) = weak.upgrade() {
                    watcher.run(delay);
                }
            };
            if watched == file { devtools::watch_changes(watched, changed) } else { devtools::watch_metadata(watched, move || changed(std::time::Duration::ZERO)) }
        });
        let source = std::fs::read_to_string(file).map_err(|e| format!("无法读取 `{key}`，{e}"))?;
        self.sources.borrow_mut().insert(key.to_owned(), source.clone());
        Ok(source)
    }

    fn resolve(&self, parent: &str, path: &str) -> Option<(String, String)> {
        let key = relative(parent, path);
        let text = self.read(&key).ok()?;
        Some((key, text))
    }
}

/// 视图宏的开发后端。编译时快照只在首次读取失败时作为保留画面使用。
pub fn watch_view(entry: &str, source: &str, dependencies: &[(&str, &str)], bindings: ViewBindings) -> Element {
    let mut session = match HotSession::new(entry, source, dependencies) {
        Ok(session) => session,
        Err(error) => {
            // 某些属性只有核心解析器能校验。初次加载也应继续订阅，
            // 让用户可以直接修复磁盘文件，无需重启。
            tracing::warn!(%error, "编译时快照不可用，等待有效的视图文件");
            HotSession::new(entry, "rect()", &[]).expect("空矩形是有效视图")
        }
    };
    let bindings = session.attach(bindings);
    let target = session.clone();
    let key = normalize(Path::new(entry));
    session.watcher = Some(Watcher::start(move |read| {
        let timer = aureole_core::host::FrameTimer::start();
        let graph = read.read(&key).and_then(|src| Graph::compile(&key, &src, &|parent, path| read.resolve(parent, path)));
        target.commit(graph, None, timer, read.latency).map(|_| ())
    }));
    session.mount(bindings)
}

/// 链式视图中的独立样式表与视图采用相同的依赖发现、替换与取消逻辑。
pub fn watch_sheet(entry: &str, initial: StyleSheet) -> Prop<StyleSheet> {
    let value = signal(initial);
    let key = normalize(Path::new(entry));
    let watcher = Watcher::start(move |read| {
        let src = read.read(&key)?;
        let compiled = compile_sheet_with_resolver(&src, &key, &|parent, path| read.resolve(parent, path))?;
        value.set(compiled.sheet);
        Ok(())
    });
    Prop::Dynamic(Box::new(move || {
        let _keep_alive = &watcher;
        value.get()
    }))
}
