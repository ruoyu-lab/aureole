//! 把应用给的响应（[`WebResponse`]）交给内核：内核的资源处理器（`ResourceHandler`）。
//!
//! - 能晚点再给：内核来要的时候还没有响应的，先让它等着（`open` 里不马上处理，留下回调），应用给了再叫它继续
//!   （[`Slot::fill`]，在任何线程上）；
//! - 边读边给：文件、应用给的数据流按内核每次要的大小读，不整个读进内存；
//! - 按范围给：请求带着 `Range: bytes=a-b`、内容是字节或文件、状态是 200 的，回 206 和那一段的长度、`Content-Range`，
//!   内容读到 b 为止；开头的 a 个字节由内核跳过（它按请求的范围调 `skip`，文件直接挪读的位置）。视频、音频拖进度条要；
//!   范围不对时 416。字节、文件的响应都带 `Accept-Ranges: bytes`，告诉页面能按范围要；
//! - 重定向：3xx 带着 `Location` 的让内核跳过去。

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::os::raw::c_int;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use cef::rc::Rc as _;
use cef::{
    Callback, CefString, ImplCallback, ImplRequest, ImplResourceHandler, ImplResponse, Request, ResourceHandler, ResourceReadCallback, ResourceSkipCallback, Response,
    WrapResourceHandler, wrap_resource_handler,
};

use super::message::{Body, WebResponse, content_type};

/// 交给内核的响应：现在的，或者晚点给的
#[derive(Clone)]
pub(crate) struct Slot {
    state: Arc<Mutex<SlotState>>,
}

#[derive(Default)]
struct SlotState {
    /// 应用给的响应（还没给时 `None`；内核来要头、跳过、读的时候变成 `prepared`）
    response: Option<WebResponse>,
    /// 准备好给内核的
    prepared: Option<Prepared>,
    /// 内核来要过了、在等：应用给了以后叫它继续
    waiting: Option<Callback>,
    /// 请求的范围（`Range` 头）
    range: Option<String>,
    /// 内核不要了
    canceled: bool,
}

/// 准备好给内核的响应：内核先要头还是先跳过（按范围要的时候）不一定，哪个先来都从这里拿
struct Prepared {
    status: u16,
    mime_type: String,
    headers: Vec<(String, String)>,
    /// 给内核的长度（按范围给的是那一段的；数据流不知道）
    length: Option<u64>,
    reader: Option<Reader>,
}

impl SlotState {
    /// 应用给的响应准备好（打开文件、量长度）；还没给时 `None`
    fn prepare(&mut self) -> Option<&mut Prepared> {
        if self.prepared.is_none() {
            let WebResponse { mut status, mime_type, headers, body } = self.response.take()?;
            let (reader, total) = match body {
                Body::Bytes(data) => {
                    let total = data.len() as u64;
                    (Some(Reader::Bytes { end: data.len(), data, at: 0 }), Some(total))
                }
                Body::File(path) => match File::open(&path).and_then(|file| Ok((file.metadata()?.len(), file))) {
                    Ok((total, file)) => (Some(Reader::File { file, left: total }), Some(total)),
                    Err(error) => {
                        tracing::warn!(path = %path.display(), "读不了要给的文件：{error}");
                        status = 404;
                        (None, Some(0))
                    }
                },
                Body::Stream(reader) => (Some(Reader::Stream(reader)), None),
            };
            let mut headers = headers;
            let mut reader = reader;
            let mut length = total;
            if let (Some(total), true) = (total, status == 200 && reader.is_some()) {
                headers.push(("Accept-Ranges".into(), "bytes".into()));
                match self.range.as_deref().and_then(|range| parse_range(range, total)) {
                    Some(Ok((start, end))) => {
                        status = 206;
                        headers.push(("Content-Range".into(), format!("bytes {start}-{}/{total}", end - 1)));
                        length = Some(end - start);
                        // 开头由内核跳过，这里只管读到哪为止
                        reader = reader.map(|reader| reader.until(end));
                    }
                    Some(Err(())) => {
                        status = 416;
                        headers.push(("Content-Range".into(), format!("bytes */{total}")));
                        length = Some(0);
                        reader = None;
                    }
                    None => {}
                }
            }
            self.prepared = Some(Prepared { status, mime_type, headers, length, reader });
        }
        self.prepared.as_mut()
    }
}

/// 请求的范围（`bytes=a-b`、`bytes=a-`、`bytes=-n`）落在 `total` 个字节里的那一段 `[开始, 结束)`；
/// 写法不对、有好几段的按没要范围（`None`）；要的段在内容外面时是 `Some(Err)`
fn parse_range(header: &str, total: u64) -> Option<Result<(u64, u64), ()>> {
    let spec = header.trim().strip_prefix("bytes=")?.trim();
    if spec.contains(',') {
        return None;
    }
    let (start, end) = spec.split_once('-')?;
    let (start, end) = (start.trim(), end.trim());
    let range = match (start.is_empty(), end.is_empty()) {
        // 最后 n 个字节
        (true, false) => {
            let n: u64 = end.parse().ok()?;
            if n == 0 {
                return Some(Err(()));
            }
            (total.saturating_sub(n), total)
        }
        (false, _) => {
            let start: u64 = start.parse().ok()?;
            let end = if end.is_empty() { total } else { end.parse::<u64>().ok()?.saturating_add(1).min(total) };
            (start, end)
        }
        (true, true) => return None,
    };
    Some(if range.0 < range.1 { Ok(range) } else { Err(()) })
}

fn lock(state: &Mutex<SlotState>) -> MutexGuard<'_, SlotState> {
    state.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Slot {
    /// 还没有响应的：应用之后 [`Slot::fill`]
    pub(crate) fn pending() -> Self {
        Self { state: Arc::new(Mutex::new(SlotState::default())) }
    }

    /// 已经有响应的
    pub(crate) fn ready(response: WebResponse) -> Self {
        let slot = Self::pending();
        lock(&slot.state).response = Some(response);
        slot
    }

    /// 给内核的资源处理器
    pub(crate) fn handler(&self) -> ResourceHandler {
        Served::new(self.clone())
    }

    /// 给出响应（只算第一次）：内核在等的叫它继续
    pub(crate) fn fill(&self, response: WebResponse) {
        let waiting = {
            let mut state = lock(&self.state);
            if state.response.is_some() || state.prepared.is_some() || state.canceled {
                return;
            }
            state.response = Some(response);
            state.waiting.take()
        };
        // 放开锁再叫：内核可能马上来要响应头
        if let Some(waiting) = waiting {
            waiting.cont();
        }
    }
}

/// 正在给的内容
enum Reader {
    Bytes { data: Vec<u8>, at: usize, end: usize },
    File { file: File, left: u64 },
    Stream(Box<dyn Read + Send>),
}

impl Reader {
    fn read(&mut self, out: &mut [u8]) -> usize {
        match self {
            Self::Bytes { data, at, end } => {
                let count = (*end - *at).min(out.len());
                out[..count].copy_from_slice(&data[*at..*at + count]);
                *at += count;
                count
            }
            Self::File { file, left } => {
                let want = (*left).min(out.len() as u64) as usize;
                let count = file.read(&mut out[..want]).unwrap_or(0);
                *left -= count as u64;
                count
            }
            Self::Stream(reader) => loop {
                match reader.read(out) {
                    Ok(count) => break count,
                    Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(error) => {
                        tracing::warn!("读应用给的数据流出错：{error}");
                        break 0;
                    }
                }
            },
        }
    }
}

/// 响应头：状态、类型、别的头、重定向。返回内容的长度（不知道时 -1）和要跳去的地址
fn headers(state: &mut SlotState, response: &mut Response) -> (i64, Option<String>) {
    let Some(prepared) = state.prepare() else {
        response.set_status(500);
        return (0, None);
    };
    let (mime, charset) = content_type(&prepared.mime_type);
    response.set_mime_type(Some(&CefString::from(mime)));
    if let Some(charset) = charset {
        response.set_charset(Some(&CefString::from(charset)));
    }
    let set = |name: &str, value: &str| response.set_header_by_name(Some(&CefString::from(name)), Some(&CefString::from(value)), 1);
    let mut redirect = None;
    for (name, value) in &prepared.headers {
        set(name, value);
        if (300..400).contains(&prepared.status) && name.eq_ignore_ascii_case("location") {
            redirect = Some(value.clone());
        }
    }
    response.set_status(c_int::from(prepared.status));
    (prepared.length.map_or(-1, |t| t as i64), redirect)
}

impl Reader {
    /// 只读到第 `end` 个字节为止（从内容的开头算）
    fn until(self, end: u64) -> Self {
        match self {
            Self::Bytes { data, at, .. } => Self::Bytes { end: (end as usize).min(data.len()), data, at },
            Self::File { file, left } => Self::File { file, left: left.min(end) },
            stream @ Self::Stream(_) => stream,
        }
    }

    /// 跳过 `count` 个字节，返回跳过了几个：文件挪读的位置，字节挪下标，数据流读了丢掉
    fn skip(&mut self, count: u64) -> u64 {
        match self {
            Self::Bytes { at, end, .. } => {
                let skipped = count.min((*end - *at) as u64);
                *at += skipped as usize;
                skipped
            }
            Self::File { file, left } => {
                let skipped = count.min(*left);
                if file.seek(SeekFrom::Current(skipped as i64)).is_err() {
                    return 0;
                }
                *left -= skipped;
                skipped
            }
            Self::Stream(_) => {
                let mut buffer = [0u8; 16 * 1024];
                let mut skipped = 0;
                while skipped < count {
                    let want = ((count - skipped) as usize).min(buffer.len());
                    let read = self.read(&mut buffer[..want]);
                    if read == 0 {
                        break;
                    }
                    skipped += read as u64;
                }
                skipped
            }
        }
    }
}

wrap_resource_handler! {
    struct Served {
        slot: Slot,
    }

    impl ResourceHandler {
        fn open(&self, request: Option<&mut Request>, handle_request: Option<&mut c_int>, callback: Option<&mut Callback>) -> c_int {
            let mut state = lock(&self.slot.state);
            state.range = request
                .map(|request| CefString::from(&request.header_by_name(Some(&CefString::from("Range")))).to_string())
                .filter(|range| !range.is_empty());
            let ready = state.response.is_some();
            if !ready {
                // 还没有：等应用给了再继续
                state.waiting = callback.map(|callback| callback.clone());
            }
            if let Some(handle) = handle_request {
                *handle = c_int::from(ready);
            }
            1
        }

        fn response_headers(&self, response: Option<&mut Response>, response_length: Option<&mut i64>, redirect_url: Option<&mut CefString>) {
            let Some(response) = response else { return };
            let (length, redirect) = headers(&mut lock(&self.slot.state), response);
            if let Some(out) = response_length {
                *out = length;
            }
            if let (Some(out), Some(url)) = (redirect_url, redirect) {
                *out = CefString::from(url.as_str());
            }
        }

        fn skip(&self, bytes_to_skip: i64, bytes_skipped: Option<&mut i64>, _callback: Option<&mut ResourceSkipCallback>) -> c_int {
            let mut state = lock(&self.slot.state);
            let reader = state.prepare().and_then(|prepared| prepared.reader.as_mut());
            let skipped = reader.map_or(0, |reader| reader.skip(bytes_to_skip.max(0) as u64));
            if let Some(out) = bytes_skipped {
                // 一个都跳不过去时按出错（-2 是内核的"失败"）
                *out = if skipped > 0 || bytes_to_skip == 0 { skipped as i64 } else { -2 };
            }
            c_int::from(skipped > 0 || bytes_to_skip == 0)
        }

        fn read(&self, data_out: *mut u8, bytes_to_read: c_int, bytes_read: Option<&mut c_int>, _callback: Option<&mut ResourceReadCallback>) -> c_int {
            let mut state = lock(&self.slot.state);
            let reader = state.prepare().and_then(|prepared| prepared.reader.as_mut());
            let count = match (reader, data_out.is_null(), bytes_to_read > 0) {
                (Some(reader), false, true) => {
                    // SAFETY: 内核保证 `data_out` 至少有 `bytes_to_read` 个字节可写
                    let out = unsafe { std::slice::from_raw_parts_mut(data_out, bytes_to_read as usize) };
                    reader.read(out)
                }
                _ => 0,
            };
            if let Some(read) = bytes_read {
                *read = count as c_int;
            }
            // 读完了返回 0：响应结束
            c_int::from(count > 0)
        }

        fn cancel(&self) {
            let mut state = lock(&self.slot.state);
            state.canceled = true;
            state.response = None;
            state.prepared = None;
            state.waiting = None;
        }
    }
}
