//! 每个输入同时至多一个 GET。定位到新范围时撤销旧请求。支持 Range 时重试只请求尚未收到的后缀。

use std::io::{self, ErrorKind};
use std::ops::Range;
use std::sync::Arc;
use std::time::Duration;

use futures_util::StreamExt;
use http::header::{ACCEPT_ENCODING, CONTENT_ENCODING, CONTENT_LENGTH, CONTENT_RANGE, ETAG, IF_RANGE, LAST_MODIFIED, RANGE};
use http::{HeaderMap, HeaderValue, Request, StatusCode};
use tokio::time::{sleep, timeout};

use super::{Control, HttpTransport, NetworkInput, Transport};

fn invalid(message: impl Into<String>) -> io::Error { io::Error::new(ErrorKind::InvalidData, message.into()) }

pub(super) fn content_range(headers: &HeaderMap) -> io::Result<(Range<u64>, u64)> {
    fn parse(text: &str) -> Option<(Range<u64>, u64)> {
        let (unit, text) = text.split_once(' ')?;
        if !unit.eq_ignore_ascii_case("bytes") { return None; }
        let (range, total) = text.split_once('/')?;
        let (start, last) = range.split_once('-')?;
        let start = start.parse::<u64>().ok()?;
        let end = last.parse::<u64>().ok()?.checked_add(1)?;
        let total = total.parse::<u64>().ok()?;
        (start < end && end <= total).then_some((start..end, total))
    }
    headers.get(CONTENT_RANGE).and_then(|v| v.to_str().ok()).and_then(parse)
        .ok_or_else(|| invalid("206 缺少合法的 Content-Range"))
}

#[derive(Default)]
struct Entity {
    length: Option<u64>,
    validator: Option<HeaderValue>,
}

impl Entity {
    fn check(&mut self, headers: &HeaderMap, length: u64) -> io::Result<()> {
        let tag = headers.get(ETAG).filter(|v| !v.as_bytes().starts_with(b"W/")).or_else(|| headers.get(LAST_MODIFIED));
        if self.length.is_some_and(|n| n != length) || self.validator.as_ref().zip(tag).is_some_and(|(old, new)| old != new) {
            return Err(invalid("播放期间远程文件发生变化"));
        }
        self.length = Some(length);
        if self.validator.is_none() { self.validator = tag.cloned(); }
        Ok(())
    }
}

pub(super) async fn run(mut input: NetworkInput, control: &Control) -> io::Result<()> {
    let transport = match input.transport.take() {
        Some(t) => t,
        None => Arc::new(HttpTransport::standard(!input.headers.is_empty())?) as Arc<dyn Transport>,
    };
    let mut entity = Entity::default();
    loop {
        let (epoch, range) = {
            let state = control.lock();
            if state.closed || state.finished { return Ok(()); }
            (state.epoch, state.request(&input.options))
        };
        let Some(range) = range else {
            control.wake.notified().await;
            continue;
        };
        let mut job = Download { input: &input, control, transport: &*transport, entity: &mut entity, cursor: range.start, end: range.end };
        tokio::select! {
            biased;
            _ = superseded(control, epoch, &range) => continue,
            result = job.fetch() => {
                let mut state = control.lock();
                if !state.sequential() && state.epoch != epoch { continue; }
                if state.sequential() { return result; }
                // 投机预读耗尽重试预算时停止向前取。真正读到缺口再发起按需请求。
                if let Err(error) = result {
                    if state.wanted.is_some() || error.kind() == ErrorKind::InvalidData { return Err(error); }
                    state.frontier = None;
                } else {
                    state.complete(job.end);
                }
            }
        }
    }
}

// 顺序响应一旦开始，跳转只改变等待的位置，保留已经下载的前缀。
async fn superseded(control: &Control, epoch: u64, range: &Range<u64>) {
    loop {
        {
            let s = control.lock();
            if s.closed || s.finished || (!s.sequential() && (s.epoch != epoch || s.wanted.is_some_and(|at| !range.contains(&at)))) {
                return;
            }
        }
        control.wake.notified().await;
    }
}

struct Download<'a> {
    input: &'a NetworkInput,
    control: &'a Control,
    transport: &'a dyn Transport,
    entity: &'a mut Entity,
    cursor: u64,
    end: u64,
}

impl Download<'_> {
    async fn fetch(&mut self) -> io::Result<()> {
        let mut retries = 0;
        while self.cursor < self.end {
            match self.attempt().await {
                Ok(()) => {}
                Err(e) => {
                    if matches!(e.kind(), ErrorKind::InvalidData | ErrorKind::InvalidInput | ErrorKind::PermissionDenied)
                        || retries >= self.input.options.retries {
                        return Err(e);
                    }
                    sleep(Duration::from_millis(100 << retries.min(4))).await;
                    retries += 1;
                }
            }
        }
        Ok(())
    }

    async fn attempt(&mut self) -> io::Result<()> {
        let options = &self.input.options;
        let linear = self.control.lock().sequential();
        let mut request = Request::get(&self.input.url).body(()).map_err(|_| invalid("媒体地址不合法"))?;
        let headers = request.headers_mut();
        *headers = self.input.headers.clone();
        headers.insert(ACCEPT_ENCODING, HeaderValue::from_static("identity"));
        headers.remove(IF_RANGE);
        headers.remove(RANGE);
        if !linear {
            headers.insert(RANGE, HeaderValue::from_str(&format!("bytes={}-{}", self.cursor, self.end - 1)).map_err(invalid_header)?);
            if let Some(tag) = &self.entity.validator {
                headers.insert(IF_RANGE, tag.clone());
            }
        }
        let response = timeout(options.timeout, self.transport.send(request)).await.map_err(|_| ErrorKind::TimedOut)??;
        if self.cursor == 0 {
            self.control.lock().effective_url = response.extensions().get::<reqwest::Url>().cloned();
        }
        let headers = response.headers();
        if headers.get(CONTENT_ENCODING).is_some_and(|v| !v.as_bytes().eq_ignore_ascii_case(b"identity")) {
            return Err(invalid("压缩响应不能按媒体字节位置读取"));
        }
        let length = headers.get(CONTENT_LENGTH).map(|v| {
            v.to_str().ok().and_then(|s| s.parse::<u64>().ok()).ok_or_else(|| invalid("Content-Length 不合法"))
        }).transpose()?;
        let (mut at, until) = match response.status() {
            StatusCode::PARTIAL_CONTENT if !linear => {
                let (range, total) = content_range(headers)?;
                if range.start != self.cursor || range.end > self.end || length.is_some_and(|n| n != range.end - range.start) {
                    return Err(invalid("响应范围与请求不一致"));
                }
                self.entity.check(headers, total)?;
                self.end = self.end.min(total);
                self.control.lock().length = Some(total);
                self.control.publish();
                (range.start, Some(range.end))
            }
            StatusCode::OK if linear || self.entity.length.is_none() && self.cursor == 0 => {
                if options.spool_limit == 0 || length.is_some_and(|n| n > options.spool_limit) {
                    return Err(invalid("服务器不支持分段读取，超出顺序缓存上限"));
                }
                if let Some(length) = length {
                    if length < self.cursor { return Err(invalid("重连后文件长度改变")); }
                    self.entity.check(headers, length)?;
                }
                if !linear { self.control.open_spool()?; }
                self.control.lock().length = self.entity.length;
                self.control.publish();
                self.end = self.entity.length.unwrap_or(u64::MAX);
                (0, self.entity.length)
            }
            code if code.is_server_error() || matches!(code.as_u16(), 408 | 429) => {
                return Err(io::Error::other(format!("HTTP {code}")));
            }
            code => return Err(invalid(format!("不接受的媒体响应 HTTP {code}"))),
        };
        let sequential = response.status() == StatusCode::OK;
        let mut stream = response.into_body();
        let ahead = (options.block_size * (1 + options.read_ahead)) as u64;
        loop {
            // 已知大小的顺序响应也限制预读。反压期间不计网络超时，关闭仍由外层 select 取消。
            if sequential && until.is_some() {
                while at >= self.control.lock().consumed.saturating_add(ahead) {
                    self.control.progress.notified().await;
                }
            }
            let Some(chunk) = timeout(options.timeout, stream.next()).await.map_err(|_| ErrorKind::TimedOut)? else { break };
            let bytes = chunk?;
            let next = at.checked_add(bytes.len() as u64).ok_or_else(|| invalid("响应过大"))?;
            if until.is_some_and(|end| next > end) || until.is_none() && next > options.spool_limit {
                return Err(invalid("响应超过声明的长度或顺序缓存上限"));
            }
            if !bytes.is_empty() {
                self.control.append(at, &bytes)?;
                at = next;
                self.cursor = self.cursor.max(at);
            }
            if Some(at) == until { break; }
        }
        if at < self.cursor || until.is_some_and(|end| at < end) {
            return Err(io::Error::new(ErrorKind::UnexpectedEof, "媒体响应提前中断"));
        }
        if until.is_none() {
            self.end = at;
            self.control.lock().length = Some(at);
            self.control.publish();
        }
        Ok(())
    }
}

fn invalid_header(_: http::header::InvalidHeaderValue) -> io::Error { invalid("无效的请求范围") }
