//! 仅显式传入的 Markdown 文件可以写回，其他示例笔记始终只保存在内存里。
use std::fs::{self, OpenOptions};
use std::io::{self, Error, ErrorKind, Read, Seek, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

mod disk;
use disk::{open_regular, replace, same_file};

use aureole::Scope;
use aureole::prelude::*;

const LIMIT: usize = 1024 * 1024;

#[derive(Clone)]
pub(super) struct Snapshot {
    path: PathBuf,
    // 把不可变原文借给写入任务，编辑正文仍由独立的 Signal 持有。
    saved: Option<Arc<String>>,
}

impl Snapshot {
    pub(super) fn open(path: PathBuf) -> io::Result<Self> {
        if !path.extension().is_some_and(|ext| {
            ext.eq_ignore_ascii_case("md") || ext.eq_ignore_ascii_case("markdown")
        }) {
            return Err(Error::new(
                ErrorKind::InvalidInput,
                "请指定 .md 或 .markdown 文件",
            ));
        }
        let parent = path
            .parent()
            .ok_or_else(|| Error::new(ErrorKind::InvalidInput, "缺少父目录"))?;
        let path = fs::canonicalize(parent)?.join(path.file_name().unwrap());
        let saved = read(&path)?.map(Arc::new);
        Ok(Self { path, saved })
    }

    fn commit(mut self, text: String) -> io::Result<Self> {
        if self.saved.as_deref() == Some(&text) {
            // 原文未变也要核对路径、锁和实际字节，不能假定其他应用没改文件。
            self.check_parent()?;
            self.original(&text)?;
            return Ok(self);
        }
        self.prepare(&text)?.publish()?;
        self.saved = Some(Arc::new(text));
        Ok(self)
    }

    fn check_parent(&self) -> io::Result<()> {
        let parent = self.path.parent().expect("打开时已规范化路径");
        if fs::canonicalize(parent)? != parent {
            return Err(changed());
        }
        Ok(())
    }

    fn original(&self, expected: &str) -> io::Result<fs::File> {
        let mut file = open_regular(&self.path, true).map_err(|e| {
            if e.kind() == ErrorKind::NotFound {
                changed()
            } else {
                e
            }
        })?;
        lock(&file)?;
        let meta = file.metadata()?;
        if meta.permissions().readonly() {
            return Err(Error::new(ErrorKind::PermissionDenied, "文件只读"));
        }
        if meta.len() != expected.len() as u64
            || !draft_matches(&mut file, expected)
            || !same_file(&file, &self.path)?
        {
            return Err(changed());
        }
        Ok(file)
    }

    fn prepare<'a>(&'a self, text: &'a str) -> io::Result<Prepared<'a>> {
        validate(text)?;
        self.check_parent()?;
        let original = self
            .saved
            .as_ref()
            .map(|text| self.original(text))
            .transpose()?;
        // 同目录原子交换。每次新建私有目录，既不抢占未完成的草稿，也不给备份选用已存在的文件名。
        let dir = &mut fs::DirBuilder::new();
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(dir, 0o700);
        let mut attempt = 0_u64;
        let root = loop {
            let name = self
                .path
                .with_added_extension(format!("aureole-{}-{attempt}.pending", std::process::id()));
            match dir.create(&name) {
                Ok(()) => break name,
                Err(e) if e.kind() == ErrorKind::AlreadyExists => attempt += 1,
                Err(e) => return Err(e),
            }
        };
        let mut stage = Stage {
            path: root.join("draft"),
            root,
            cleanup: None,
        };
        let mut options = OpenOptions::new();
        options.write(true).read(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let mut draft = options.open(&stage.path)?;
        stage.cleanup = Some(stage.path.clone());
        lock(&draft)?;
        draft.write_all(text.as_bytes())?;
        if let Some(file) = &original {
            draft.set_permissions(file.metadata()?.permissions())?;
        }
        draft.sync_all()?;
        Ok(Prepared {
            snapshot: self,
            text,
            draft,
            original,
            stage,
        })
    }
}

struct Stage {
    path: PathBuf,
    root: PathBuf,
    // 仅删除已核验的草稿或旧件。异常中断、校验失败都要保留未知版本。
    cleanup: Option<PathBuf>,
}

impl Drop for Stage {
    fn drop(&mut self) {
        if let Some(path) = self.cleanup.take() {
            let _ = fs::remove_file(path);
        }
        let _ = fs::remove_dir(&self.root);
    }
}

struct Prepared<'a> {
    snapshot: &'a Snapshot,
    text: &'a str,
    draft: fs::File,
    original: Option<fs::File>,
    stage: Stage,
}

impl Prepared<'_> {
    fn publish(mut self) -> io::Result<()> {
        let path = &self.snapshot.path;
        // Unix 上文件锁不能阻止绕过锁的原地写入。用已锁定的句柄核对正文，再核对路径身份。
        if !draft_matches(&mut self.draft, self.text)
            || !same_file(&self.draft, &self.stage.path).unwrap_or(false)
        {
            self.stage.cleanup = None;
            return Err(Error::other("暂存文件已变化，请保留草稿并重试"));
        }
        let Some(old) = self.original else {
            // 首次保存永不覆盖竞争者刚创建的文件。
            fs::hard_link(&self.stage.path, path)?;
            if !draft_matches(&mut self.draft, self.text)
                || !disk::linked_pair(&self.draft, &self.stage.path, path).unwrap_or(false)
            {
                self.stage.cleanup = None;
                return Err(changed());
            }
            return Ok(());
        };
        // 普通 rename 会销毁最后一次检查与提交之间被外部编辑器替换进来的文件。
        // 持有新旧文件的锁，以交换实际换出的旧件为准，再决定是否接受此次保存。
        let conflict = || {
            Error::other(format!(
                "磁盘内容已变化，请保留草稿并检查冲突副本 {}",
                self.stage.root.display()
            ))
        };
        let backup = self.stage.root.join("original");
        // ReplaceFileW 独占打开替换件。保留原件的锁，记下草稿身份后仅关闭草稿句柄。
        // 此后即使系统调用失败，暂存路径也可能已换成另一份文件，不能按原路径盲删。
        #[cfg(windows)]
        let draft_id = {
            let id = disk::identity(&self.draft)?;
            self.stage.cleanup = None;
            drop(self.draft);
            id
        };
        #[cfg(not(windows))]
        let displaced = replace(path, &self.stage.path, &backup)?;
        #[cfg(windows)]
        let mut old = old;
        #[cfg(windows)]
        let displaced = {
            use windows_sys::Win32::Foundation::ERROR_SHARING_VIOLATION;
            let no_backup = || matches!(fs::symlink_metadata(&backup), Err(e) if e.kind() == ErrorKind::NotFound);
            let mut result = replace(path, &self.stage.path, &backup);
            // 仅在还没生成备份时等待短暂的共享冲突。锁不释放，每次重试重新核对原件与草稿。
            for delay in [2, 4, 8, 16, 32, 64] {
                if !matches!(&result, Err(e) if e.raw_os_error() == Some(ERROR_SHARING_VIOLATION as i32))
                {
                    break;
                }
                if !no_backup() {
                    return Err(conflict());
                }
                std::thread::sleep(std::time::Duration::from_millis(delay));
                let mut file = open_regular(&self.stage.path, false).map_err(|_| conflict())?;
                if disk::identity(&file)? != draft_id
                    || !draft_matches(&mut file, self.text)
                    || !same_file(&old, path).unwrap_or(false)
                    || !self
                        .snapshot
                        .saved
                        .as_deref()
                        .is_some_and(|v| draft_matches(&mut old, v))
                    || !no_backup()
                {
                    return Err(conflict());
                }
                drop(file);
                result = replace(path, &self.stage.path, &backup);
            }
            result.map_err(|e| if no_backup() { e } else { conflict() })?
        };
        self.stage.cleanup = None;
        let same_original = same_file(&old, &displaced).unwrap_or(false);
        drop(old);
        #[cfg(windows)]
        let mut draft = {
            let file = open_regular(path, true).map_err(|_| conflict())?;
            lock(&file).map_err(|_| conflict())?;
            if disk::identity(&file).map_err(|_| conflict())? != draft_id {
                return Err(conflict());
            }
            file
        };
        #[cfg(not(windows))]
        let mut draft = self.draft;
        let accepted = same_original
            && self
                .snapshot
                .saved
                .as_deref()
                .is_some_and(|v| path_matches(&displaced, v))
            && draft_matches(&mut draft, self.text);
        // 读两份正文时，外部程序仍可能原子改写目标。最后再核对一次路径身份。
        if !same_file(&draft, path).unwrap_or(false) {
            return Err(conflict());
        }
        if accepted {
            self.stage.cleanup = Some(displaced);
            return Ok(());
        }
        // 另一个写入者可能再次改变路径。只在目标仍是本次草稿时尝试还原；
        // 还原时也保留实际换出的文件，避免第三份内容随清理丢失。
        if let Ok(rolled) = replace(path, &displaced, &self.stage.root.join("rollback")) {
            drop(draft);
            if path_matches(&rolled, self.text) {
                self.stage.cleanup = Some(rolled);
                return Err(changed());
            }
        }
        Err(conflict())
    }
}

fn path_matches(path: &Path, text: &str) -> bool {
    open_regular(path, false).is_ok_and(|mut file| {
        draft_matches(&mut file, text) && same_file(&file, path).unwrap_or(false)
    })
}

// 提交前和交换后各核对一次，逐块比较，不额外分配整份文档。
fn draft_matches(file: &mut fs::File, text: &str) -> bool {
    if file.rewind().is_err() {
        return false;
    }
    let mut buf = [0; 32 * 1024];
    for chunk in text.as_bytes().chunks(buf.len()) {
        let part = &mut buf[..chunk.len()];
        if file.read_exact(part).is_err() || part != chunk {
            return false;
        }
    }
    // 前缀一致但有追加也必须拒绝。
    matches!(file.read(&mut buf[..1]), Ok(0))
}

fn changed() -> Error {
    Error::other("磁盘内容已变化，请保留草稿并重新打开")
}

fn lock(file: &fs::File) -> io::Result<()> {
    file.try_lock().map_err(|e| match e {
        fs::TryLockError::WouldBlock => {
            Error::new(ErrorKind::WouldBlock, "其他应用正在保存，请稍后重试")
        }
        fs::TryLockError::Error(e) => e,
    })
}

fn read(path: &Path) -> io::Result<Option<String>> {
    match open_regular(path, false) {
        Ok(mut file) => read_text(&mut file).map(Some),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

fn read_text(file: &mut fs::File) -> io::Result<String> {
    let bytes = file.metadata()?.len();
    if bytes > LIMIT as u64 {
        return Err(Error::new(
            ErrorKind::InvalidData,
            "仅支持 1 MiB 以内的 UTF-8 文本",
        ));
    }
    let mut text = String::with_capacity(bytes as usize + 1);
    file.take(LIMIT as u64 + 1).read_to_string(&mut text)?;
    validate(&text)?;
    Ok(text)
}

fn validate(text: &str) -> io::Result<()> {
    if text.len() > LIMIT || text.contains('\0') {
        return Err(Error::new(
            ErrorKind::InvalidData,
            "仅支持 1 MiB 以内的 UTF-8 文本",
        ));
    }
    Ok(())
}

#[derive(Clone, Copy)]
pub(super) struct Document {
    snapshot: Signal<Snapshot>,
    pub(super) body: Signal<String>,
    pub(super) saving: Signal<bool>,
    error: Signal<Option<String>>,
    queued: Signal<Option<String>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum CloseAction {
    Wait,
    ConfirmDiscard,
    Close,
}

impl Document {
    pub(super) fn close_action(self) -> CloseAction {
        if self.saving.get_untracked() {
            CloseAction::Wait
        } else if self.dirty() {
            CloseAction::ConfirmDiscard
        } else {
            CloseAction::Close
        }
    }

    pub(super) fn attach(snapshot: Snapshot, settings: super::Settings) -> Self {
        let title = snapshot
            .path
            .file_name()
            .unwrap()
            .to_string_lossy()
            .into_owned();
        let body = signal(snapshot.saved.as_deref().cloned().unwrap_or_default());
        let document = Self {
            snapshot: signal(snapshot),
            body,
            saving: signal(false),
            error: signal(None),
            queued: signal(None),
        };
        let note = super::Note {
            id: 0,
            title,
            preview: "本地 Markdown 文件".into(),
            edited: "本地".into(),
            starred: signal(false),
            body,
            document: Some(document),
        };
        settings
            .notes
            .update(|notes| notes.insert(0, super::Rc::new(note)));
        settings.select_note(0);
        document
    }

    pub(super) fn dirty(self) -> bool {
        self.snapshot.with(|s| {
            self.body
                .with(|v| s.saved.as_deref().map_or("", String::as_str) != v)
        })
    }

    pub(super) fn status(self) -> String {
        if self.saving.get() {
            if self.queued.with(Option::is_some) {
                "已排队，等待保存下一份草稿"
            } else {
                "正在保存…"
            }
            .to_owned()
        } else if let Some(error) = self.error.get() {
            error
        } else if self.dirty() {
            "尚未保存".to_owned()
        } else if self.snapshot.with(|s| s.saved.is_some()) {
            "已保存到本地".to_owned()
        } else {
            "保存后创建文件".to_owned()
        }
    }

    pub(super) fn save(self, owner: Scope) {
        let mut text = self.body.get_untracked();
        if self.saving.get_untracked() {
            // 只保留最近一次显式提交的草稿，后续键入不能搭便车写入磁盘。
            self.queued.set(Some(text));
            return;
        }
        self.saving.set(true);
        self.error.set(None);
        owner.run(|| {
            aureole::spawn_local(async move {
                loop {
                    let snapshot = self.snapshot.get_untracked();
                    let saved = aureole::spawn_blocking(move || snapshot.commit(text)).await;
                    let mut pending = None;
                    self.queued.update(|queued| pending = queued.take());
                    match saved {
                        Ok(Ok(next)) => {
                            self.snapshot.set(next);
                            if let Some(latest) = pending {
                                text = latest;
                                continue;
                            }
                        }
                        Ok(Err(error)) => self.error.set(Some(format!("保存失败：{error}"))),
                        Err(_) => self.error.set(Some("保存已取消，草稿仍在".into())),
                    }
                    // 发生冲突时停止本轮排队，不重新尝试覆盖外部修改。
                    break;
                }
                self.saving.set(false);
            })
        });
    }
}
