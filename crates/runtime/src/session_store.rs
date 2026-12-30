//! 按应用隔离的会话存档。两个槽位交替提交，显式选择要保存的文档和窗口。
//! 本地明文，禁止放入口令或令牌。校验和只用于发现意外损坏。
use crate::{Window, WindowHandle};
use aureole_core::DisplayInfo;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

const LIMIT: u64 = 16 * 1024 * 1024;

/// 用户明确选中的窗口布局。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Placement {
    /// 显示器名字。
    pub display: String,
    /// 窗口外沿左上角的逻辑坐标。
    pub position: [f32; 2],
    /// 内容区逻辑尺寸。
    pub size: [f32; 2],
}

impl Placement {
    /// 跟踪窗口打开时的有效尺寸。最小化或关闭后不保存零尺寸。
    pub fn capture(handle: WindowHandle) -> Option<Self> {
        let frame = Self {
            display: handle.current_display().map(|m| m.name).unwrap_or_default(),
            position: handle.position(),
            size: handle.size(),
        };
        (handle.is_open() && frame.valid()).then_some(frame)
    }

    fn valid(&self) -> bool {
        self.size.iter().all(|n| (1.0..=1_000_000.).contains(n))
            && self.position.iter().all(|n| n.is_finite())
    }

    /// 显示器移除、缩放改变时，把窗口约束在仍可见的桌面范围。没有屏幕信息时交给系统定位。
    pub fn fit(&self, displays: &[DisplayInfo]) -> Option<Self> {
        if !self.valid() {
            return None;
        }
        let screen = displays
            .iter()
            .filter(|d| {
                d.size.iter().all(|n| n.is_finite() && *n >= 1.)
                    && d.position.iter().all(|n| n.is_finite())
            })
            .max_by_key(|d| {
                (
                    !self.display.is_empty() && d.name == self.display,
                    (0..2).all(|i| {
                        (d.position[i]..d.position[i] + d.size[i]).contains(&self.position[i])
                    }),
                    d.primary,
                )
            })?;
        let size = std::array::from_fn(|i| self.size[i].min(screen.size[i]));
        let position = std::array::from_fn(|i| {
            self.position[i].clamp(
                screen.position[i],
                screen.position[i] + (screen.size[i] - size[i]),
            )
        });
        Some(Self {
            display: screen.name.clone(),
            position,
            size,
        })
    }

    /// 将存档应用到新窗口。传入当前显示器列表。
    pub fn restore(&self, window: Window, displays: &[DisplayInfo]) -> Window {
        if let Some(p) = self.fit(displays) {
            window
                .position(p.position[0], p.position[1])
                .size(p.size[0], p.size[1])
        } else if self.valid() {
            window.size(self.size[0], self.size[1])
        } else {
            window
        }
    }
}

/// 单个标签页的恢复信息。默认不保存内容。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Tab {
    /// 应用稳定的文档标识。
    pub id: String,
    /// 仅在应用明确选择后写入本地草稿。
    pub draft: Option<String>,
    /// 锚点与光标，按 UTF-8 字节计。
    pub selection: [usize; 2],
    /// 水平与垂直滚动位置。
    pub scroll: [f32; 2],
}

/// 同一次提交的工作台和业务状态。所有字段必须是应用主动收集的。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Session {
    /// 按稳定标识保存窗口。
    pub windows: BTreeMap<String, Placement>,
    /// 已打开的文档，按显示顺序排列。
    pub tabs: Vec<Tab>,
    /// 当前文档标识。
    pub active: Option<String>,
    /// 可选的停靠布局，由应用用对应的布局解码器校验。
    pub layout: Option<String>,
    /// 应用主动选择的少量文本状态。
    pub fields: BTreeMap<String, String>,
}

impl Session {
    fn valid(&self) -> bool {
        let mut ids = BTreeSet::new();
        self.windows.iter().all(|(k, w)| !k.is_empty() && w.valid())
            && self.tabs.iter().all(|t| {
                !t.id.is_empty()
                    && ids.insert(&t.id)
                    && t.scroll.iter().all(|n| n.is_finite())
                    && t.draft
                        .as_ref()
                        .is_none_or(|s| t.selection.iter().all(|n| s.is_char_boundary(*n)))
            })
            && self.active.as_ref().is_none_or(|k| ids.contains(k))
    }
}

/// 读取结果。应用可在使用旧槽位时向用户提示恢复。
#[derive(Debug)]
pub struct Restored {
    /// 完整可用的会话。
    pub session: Session,
    /// 使用的提交序号。
    pub revision: u64,
    /// 另一个槽位损坏或被应用拒绝。
    pub damaged: bool,
}

/// 只允许一个写入者。持有期间锁定当前应用的会话目录。
pub struct SessionStore {
    root: PathBuf,
    _lock: File,
    revision: u64,
    active: Option<usize>,
}

fn private_file(path: &Path) -> io::Result<File> {
    let mut opts = OpenOptions::new();
    opts.read(true).write(true).create(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    opts.open(path)
}

impl SessionStore {
    /// 打开应用专属目录，加载最新有效提交。首次使用返回空。两个槽位均损坏时报告错误。
    pub fn open(dir: impl AsRef<Path>) -> io::Result<(Self, Option<Restored>)> {
        Self::open_checked(dir, |_| true)
    }

    /// 让应用同时检查布局格式、当前账户和文档标识。校验未通过时尝试另一份存档。
    pub fn open_checked(
        dir: impl AsRef<Path>,
        accept: impl Fn(&Session) -> bool,
    ) -> io::Result<(Self, Option<Restored>)> {
        let root = dir.as_ref().to_path_buf();
        fs::create_dir_all(&root)?;
        let lock = private_file(&root.join("session.lock"))?;
        lock.try_lock()?;
        let mut store = Self {
            root,
            _lock: lock,
            revision: 0,
            active: None,
        };
        let mut session = None;
        let mut damaged = false;
        for i in 0..2 {
            match store.read(i) {
                Ok((revision, value)) if accept(&value) => {
                    if revision > store.revision {
                        store.revision = revision;
                        store.active = Some(i);
                        session = Some(value);
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e)
                    if e.kind() != io::ErrorKind::InvalidData
                        && e.kind() != io::ErrorKind::UnexpectedEof =>
                {
                    return Err(e);
                }
                _ => damaged = true,
            }
        }
        if damaged && session.is_none() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "找不到完整且有效的会话",
            ));
        }
        let revision = store.revision;
        Ok((
            store,
            session.map(|session| Restored {
                session,
                revision,
                damaged,
            }),
        ))
    }

    /// 监视应用明确选择的信号，变动停止指定时间后才组装快照。在主线程调用返回的闭包可立即请求保存。
    ///
    /// `observe` 只需读取文档修订号等廉价状态，首次执行不写盘。`snapshot` 在界面线程执行。
    /// 文件写入在后台串行完成，繁忙时只保留最新一份待写快照。队列清空后在界面线程报告最后一次写入结果。
    /// 需在窗口或组件的作用域内创建。释放作用域会取消尚未触发的保存，重要数据请在退出前等到成功回调。
    pub fn autosave(
        self,
        delay: std::time::Duration,
        observe: impl Fn() + 'static,
        snapshot: impl Fn() -> Session + 'static,
        finished: impl Fn(io::Result<u64>) + 'static,
    ) -> impl Fn() + Clone {
        use aureole_core::{Effect, Scope, after, spawn_blocking, spawn_local};
        use std::{
            cell::Cell,
            rc::Rc,
            sync::{Arc, Mutex},
        };
        let scope = Scope::new();
        let writer = Arc::new(Mutex::new(self));
        let pending = Rc::new(std::cell::RefCell::new(None));
        let dirty = Rc::new(Cell::new(false));
        let running = Rc::new(Cell::new(false));
        let snapshot = Rc::new(snapshot);
        let finished = Rc::new(finished);
        let save = {
            let dirty = dirty.clone();
            move || {
                dirty.set(false);
                pending.replace(Some(snapshot()));
                if running.replace(true) {
                    return;
                }
                let (pending, running, writer, finished) = (
                    pending.clone(),
                    running.clone(),
                    writer.clone(),
                    finished.clone(),
                );
                scope.run(|| {
                    spawn_local(async move {
                        while let Some(value) = pending.take() {
                            let store = writer.clone();
                            let result = spawn_blocking(move || {
                                store
                                    .lock()
                                    .map_err(|_| io::Error::other("会话写入已中断"))?
                                    .save(&value)
                            })
                            .await
                            .unwrap_or_else(|_| Err(io::Error::other("后台保存已取消")));
                            // 退出前可能又请求了一次保存，先完成待写快照，不能提前通知调用者关闭窗口。
                            if pending.borrow().is_none() {
                                finished(result);
                            }
                        }
                        running.set(false);
                    })
                });
            }
        };
        let trigger = save.clone();
        let mut first = true;
        Effect::new(move || {
            observe();
            if std::mem::take(&mut first) {
                return;
            }
            dirty.set(true);
            let (dirty, trigger) = (dirty.clone(), trigger.clone());
            after(delay, move || {
                if dirty.get() {
                    trigger();
                }
            });
        });
        save
    }

    fn slot(&self, i: usize) -> PathBuf {
        self.root.join(format!("session-{i}.bin"))
    }

    fn read(&self, i: usize) -> io::Result<(u64, Session)> {
        let mut bytes = Vec::new();
        File::open(self.slot(i))?
            .take(LIMIT + 1)
            .read_to_end(&mut bytes)?;
        let bad = || io::Error::new(io::ErrorKind::InvalidData, "会话数据损坏");
        if bytes.len() < 13
            || bytes.len() as u64 > LIMIT
            || crc32fast::hash(&bytes[4..]).to_le_bytes() != bytes[..4]
        {
            return Err(bad());
        }
        let revision = u64::from_le_bytes(bytes[4..12].try_into().map_err(|_| bad())?);
        let session: Session = serde_json::from_slice(&bytes[12..]).map_err(|_| bad())?;
        if revision == 0 || !session.valid() {
            return Err(bad());
        }
        Ok((revision, session))
    }

    /// 将完整快照写到另一个槽位，刷盘后再替换。阻塞文件操作建议交给后台线程串行执行。
    pub fn save(&mut self, session: &Session) -> io::Result<u64> {
        if !session.valid() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "会话中的窗口、文档或选区无效",
            ));
        }
        let revision = self
            .revision
            .checked_add(1)
            .ok_or_else(|| io::Error::other("会话序号耗尽"))?;
        let mut bytes = revision.to_le_bytes().to_vec();
        serde_json::to_writer(&mut bytes, session)?;
        if bytes.len() as u64 + 4 > LIMIT {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "会话超过 16 MiB",
            ));
        }
        let slot = if self.active == Some(0) { 1 } else { 0 };
        let tmp = self.root.join("session.pending");
        if let Err(e) = fs::remove_file(&tmp)
            && e.kind() != io::ErrorKind::NotFound
        {
            return Err(e);
        }
        let mut file = private_file(&tmp)?;
        file.write_all(&crc32fast::hash(&bytes).to_le_bytes())?;
        file.write_all(&bytes)?;
        file.sync_all()?;
        drop(file);
        fs::rename(tmp, self.slot(slot))?;
        self.active = Some(slot);
        self.revision = revision;
        #[cfg(unix)]
        File::open(&self.root)?.sync_all()?;
        Ok(revision)
    }
}
