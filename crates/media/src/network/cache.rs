//! 解封装按位置同步读取，网络任务按需向前取一段。命中只复制需要的字节，不经过任务队列。
//! 同一时刻只有一个解封装读取者。控制线程可随时撤销它的代次，同时唤醒网络等待和缓存等待。

use std::collections::VecDeque;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::ops::Range;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};

use tokio::sync::Notify;

use super::{NetworkInput, NetworkOptions, download};
use crate::{ByteSource, MediaError};

struct Block {
    start: u64,
    bytes: Vec<u8>,
}

struct Blocks {
    size: usize,
    limit: usize,
    entries: VecDeque<Block>,
}

impl Blocks {
    fn append(&mut self, mut at: u64, mut data: &[u8]) -> io::Result<()> {
        while !data.is_empty() {
            let index = (at % self.size as u64) as usize;
            let start = at - index as u64;
            let mut block = match self.entries.iter().position(|b| b.start == start) {
                Some(i) => self.entries.remove(i).unwrap(),
                None => {
                    if self.entries.len() == self.limit {
                        self.entries.pop_front();
                    }
                    Block { start, bytes: Vec::with_capacity(self.size) }
                }
            };
            if index > block.bytes.len() {
                return Err(io::Error::other("分块内容不连续"));
            }
            let count = (self.size - index).min(data.len());
            let overlap = block.bytes.len().saturating_sub(index).min(count);
            if block.bytes[index..index + overlap] != data[..overlap] {
                return Err(io::Error::new(io::ErrorKind::InvalidData, "重叠的媒体数据发生变化"));
            }
            block.bytes.extend_from_slice(&data[overlap..count]);
            self.entries.push_back(block);
            at += count as u64;
            data = &data[count..];
        }
        Ok(())
    }

    fn read(&mut self, offset: u64, dst: &mut [u8]) -> usize {
        let Some(i) = self.entries.iter().rposition(|b| offset >= b.start && offset - b.start < b.bytes.len() as u64) else {
            return 0;
        };
        let block = self.entries.remove(i).unwrap();
        let bytes = &block.bytes[(offset - block.start) as usize..];
        let n = dst.len().min(bytes.len());
        dst[..n].copy_from_slice(&bytes[..n]);
        self.entries.push_back(block);
        n
    }
}

/// 忽略 Range 的服务器只建一个顺序请求。文件句柄关闭即删除，读写位置互不依赖。
#[derive(Clone)]
struct Spool {
    file: Arc<Mutex<File>>,
    written: u64,
}

impl Spool {
    fn read(&self, offset: u64, dst: &mut [u8]) -> io::Result<()> {
        let mut file = self.file.lock().unwrap_or_else(PoisonError::into_inner);
        file.seek(SeekFrom::Start(offset))?;
        file.read_exact(dst)
    }

    // 重连后 200 只能从头读。逐段核对前缀，绝不覆盖已经交给解码器的内容。
    fn append(&self, at: u64, data: &[u8]) -> io::Result<()> {
        let mut file = self.file.lock().unwrap_or_else(PoisonError::into_inner);
        let seen = self.written.saturating_sub(at).min(data.len() as u64) as usize;
        file.seek(SeekFrom::Start(at))?;
        if seen > 0 {
            let mut scratch = [0; 8192];
            for part in data[..seen].chunks(scratch.len()) {
                file.read_exact(&mut scratch[..part.len()])?;
                if &scratch[..part.len()] != part {
                    return Err(io::Error::new(io::ErrorKind::InvalidData, "重连后顺序媒体内容发生变化"));
                }
            }
        }
        file.write_all(&data[seen..])
    }
}

pub(super) struct State {
    blocks: Blocks,
    spool: Option<Spool>,
    pub consumed: u64,
    // 下一个预读窗口从哪里开始。只有读进当前窗口的最后半块才启动它。
    pub frontier: Option<u64>,
    last_read: u64,
    pub length: Option<u64>,
    pub wanted: Option<u64>,
    pub epoch: u64,
    pub closed: bool,
    pub finished: bool,
    pub effective_url: Option<reqwest::Url>,
    error: Option<MediaError>,
}

impl State {
    pub fn sequential(&self) -> bool { self.spool.is_some() }

    pub fn request(&self, options: &NetworkOptions) -> Option<Range<u64>> {
        let size = options.block_size as u64;
        let (start, count) = match self.wanted {
            Some(offset) => (offset / size * size, options.read_ahead + 1),
            None => {
                let end = self.frontier?;
                if options.read_ahead == 0 || self.last_read > end || end - self.last_read > size / 2 { return None; }
                (end, options.read_ahead)
            }
        };
        let end = start.saturating_add(size * count as u64).min(self.length.unwrap_or(u64::MAX));
        // 跳走时会留下半块。回来时续读缺口，碰到已经缓存的后续块也不重复下载。
        let mut cursor = start;
        let mut limit = end;
        for block in &self.blocks.entries {
            if block.start == start {
                cursor += block.bytes.len() as u64;
            } else if block.start > start {
                limit = limit.min(block.start);
            }
        }
        (cursor < limit).then_some(cursor..limit)
    }

    pub fn complete(&mut self, end: u64) {
        if self.length.is_some_and(|len| end < len) {
            self.frontier = Some(end);
        } else {
            self.frontier = None;
        }
    }
}

pub(crate) struct Control {
    state: Mutex<State>,
    ready: Condvar,
    pub(super) wake: Notify,
    pub(super) cancel: Notify,
    pub(super) progress: Notify,
}

impl Control {
    pub(crate) fn new(options: &NetworkOptions) -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(State {
                blocks: Blocks { size: options.block_size, limit: options.cache_blocks, entries: VecDeque::new() },
                spool: None, consumed: 0, last_read: 0, frontier: None, length: None, wanted: Some(0), epoch: 0, closed: false, finished: false, effective_url: None, error: None,
            }),
            ready: Condvar::new(),
            wake: Notify::new(),
            cancel: Notify::new(),
            progress: Notify::new(),
        })
    }

    pub(super) fn open_spool(&self) -> io::Result<()> {
        let file = Arc::new(Mutex::new(tempfile::tempfile()?));
        self.lock().spool = Some(Spool { file, written: 0 });
        Ok(())
    }

    // 只有网络任务写。磁盘操作期间释放控制锁，换源、跳转和区间查询不等磁盘。
    pub(super) fn append(&self, at: u64, data: &[u8]) -> io::Result<()> {
        let mut state = self.lock();
        let end = at + data.len() as u64;
        if let Some(spool) = state.spool.clone() {
            drop(state);
            spool.append(at, data)?;
            state = self.lock();
            if let Some(s) = &mut state.spool { s.written = s.written.max(end); }
        } else {
            state.blocks.append(at, data)?;
        }
        if state.wanted.is_some_and(|offset| (at..end).contains(&offset)) {
            state.wanted = None;
        }
        drop(state);
        self.publish();
        Ok(())
    }

    /// 快照不改变 LRU 顺序。排序合并之后再交给容器的时间索引。
    pub(super) fn cached(&self) -> Vec<Range<u64>> {
        let mut ranges = {
            let state = self.lock();
            if let Some(spool) = &state.spool {
                return std::iter::once(0..spool.written).collect();
            }
            state.blocks.entries.iter().map(|b| b.start..b.start + b.bytes.len() as u64).collect::<Vec<_>>()
        };
        ranges.sort_unstable_by_key(|r| r.start);
        ranges.dedup_by(|next, prev| {
            if prev.end != next.start { return false; }
            prev.end = next.end;
            true
        });
        ranges
    }

    pub(super) fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(super) fn publish(&self) { self.ready.notify_all(); }

    pub(super) fn fail(&self, error: MediaError) {
        self.lock().error = Some(error);
        self.publish();
    }

    pub(crate) fn close(&self) {
        self.lock().closed = true;
        self.cancel.notify_one();
        self.publish();
        self.wake.notify_one();
    }

    pub(super) fn supersede(&self) -> u64 {
        let mut state = self.lock();
        state.wanted = None;
        state.frontier = None;
        state.last_read = 0;
        state.epoch = state.epoch.wrapping_add(1);
        self.publish();
        self.wake.notify_one();
        state.epoch
    }

    fn wait<'a>(&self, state: MutexGuard<'a, State>) -> MutexGuard<'a, State> {
        self.ready.wait(state).unwrap_or_else(PoisonError::into_inner)
    }
}

pub(crate) struct Reader {
    control: Arc<Control>,
    epoch: AtomicU64,
    len: u64,
}

impl Reader {
    pub(crate) fn open(input: NetworkInput, control: Arc<Control>) -> Result<Arc<Self>, MediaError> {
        input.options.validate()?;
        let owner = control.clone();
        std::thread::Builder::new().name("aureole-media-http".into()).spawn(move || {
            // 自定义传输即使意外退出，也要唤醒等响应头和等字节的线程。
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                tokio::runtime::Builder::new_current_thread().enable_all().build()
                    .and_then(|runtime| runtime.block_on(download::run(input, &owner)))
            })).unwrap_or_else(|_| Err(io::Error::other("网络任务异常退出")));
            if let Err(e) = result {
                owner.fail(MediaError::Network(e.to_string().into()));
            }
        })?;
        let mut state = control.lock();
        let len = loop {
            if state.closed { return Err(MediaError::Network("读取已取消".into())); }
            if let Some(e) = &state.error { return Err(e.clone()); }
            if let Some(len) = state.length { break len; }
            state = control.wait(state);
        };
        drop(state);
        Ok(Arc::new(Self { control, epoch: AtomicU64::new(0), len }))
    }

    pub fn obsolete(&self, epoch: u64) -> bool {
        let state = self.control.lock();
        state.closed || epoch != state.epoch
    }

    pub fn begin(&self, epoch: u64) {
        self.epoch.store(epoch, Ordering::Release);
    }
}

impl Drop for Reader {
    fn drop(&mut self) {
        self.control.lock().finished = true;
        self.control.wake.notify_one();
    }
}

impl ByteSource for Reader {
    fn len(&self) -> u64 { self.len }
    fn is_remote(&self) -> bool { true }

    fn read_exact_at(&self, mut offset: u64, mut dst: &mut [u8]) -> io::Result<()> {
        if offset > self.len || dst.len() as u64 > self.len - offset {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        let epoch = self.epoch.load(Ordering::Acquire);
        let mut state = self.control.lock();
        while !dst.is_empty() {
            if state.closed || epoch != state.epoch {
                return Err(io::ErrorKind::Interrupted.into());
            }
            let n = if let Some(spool) = state.spool.clone() {
                let n = spool.written.saturating_sub(offset).min(dst.len() as u64) as usize;
                if offset + n as u64 > state.consumed {
                    state.consumed = offset + n as u64;
                    self.control.progress.notify_one();
                }
                if n > 0 {
                    drop(state);
                    spool.read(offset, &mut dst[..n])?;
                    state = self.control.lock();
                }
                n
            } else {
                let n = state.blocks.read(offset, dst);
                state.last_read = offset + n as u64;
                if state.frontier.is_some_and(|end| end.saturating_sub(state.last_read) <= state.blocks.size as u64 / 2) {
                    self.control.wake.notify_one();
                }
                n
            };
            if n > 0 {
                offset += n as u64;
                dst = &mut dst[n..];
                continue;
            }
            if let Some(e) = &state.error { return Err(io::Error::other(e.clone())); }
            if state.wanted != Some(offset) {
                state.wanted = Some(offset);
                self.control.wake.notify_one();
            }
            state = self.control.wait(state);
        }
        Ok(())
    }
}
