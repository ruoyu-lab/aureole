//! 只处理资源，不感知具体清单格式。分段、初始化段和密钥共用传输、限额和缓存。
//! 清单必须按刷新周期重新请求，缓存命中和密钥请求不参与吞吐估计。

use std::cell::RefCell;
use std::collections::VecDeque;
use std::io;
use std::sync::{Arc, Weak};
use std::time::Duration;

use aes::cipher::{BlockDecryptMut, KeyIvInit, block_padding::Pkcs7};
use bytes::{Bytes, BytesMut};
use futures_util::StreamExt;
use http::header::{ACCEPT_ENCODING, CONTENT_ENCODING, CONTENT_LENGTH, HOST, IF_RANGE, RANGE};
use http::{HeaderValue, Request, StatusCode};
use reqwest::Url;
use tokio::time::{sleep, timeout};

use crate::MediaError;
use crate::network::{HttpTransport, NetworkInput, Transport, download::content_range};
use super::manifest::{Encryption, Resource, Segment, bad};
use super::{MAX_MANIFEST, Result};

pub(super) struct Client {
    pub input: NetworkInput,
    pub origin: Url,
    transport: Arc<dyn Transport>,
    cache: RefCell<Cache>,
}

#[derive(Default)]
struct Cache {
    entries: VecDeque<(Arc<Resource>, Option<u64>, Bytes)>,
    size: usize,
}

impl Cache {
    fn hit(&mut self, resource: &Resource, seq: Option<u64>) -> Option<Bytes> {
        let index = self.entries.iter().rposition(|(r, n, _)| **r == *resource && seq == *n)?;
        let entry = self.entries.remove(index)?;
        let data = entry.2.clone();
        self.entries.push_back(entry);
        Some(data)
    }

    fn put(&mut self, resource: &Resource, seq: Option<u64>, data: &Bytes, limit: usize) {
        if data.len() > limit || data.is_empty() { return; }
        while self.size > limit - data.len() || self.entries.len() >= 512 {
            let Some((_, _, old)) = self.entries.pop_front() else { break };
            self.size -= old.len();
        }
        self.entries.push_back((Arc::new(resource.clone()), seq, data.clone()));
        self.size += data.len();
    }
}

pub(super) struct Part {
    pub start: Duration,
    pub init: Bytes,
    pub data: Bytes,
    pub downloaded: usize,
}

fn invalid(msg: &str) -> io::Error { io::Error::new(io::ErrorKind::InvalidData, msg.to_string()) }
fn net(e: io::Error) -> MediaError { MediaError::Network(e.to_string().into()) }

impl Client {
    pub fn new(mut input: NetworkInput) -> Result<Self> {
        let transport = match input.transport.take() {
            Some(t) => t,
            None => Arc::new(HttpTransport::standard(!input.headers.is_empty()).map_err(net)?),
        };
        let origin = Url::parse(&input.url).map_err(|_| bad("入口地址不合法"))?;
        Ok(Self { input, transport, origin, cache: RefCell::default() })
    }

    pub async fn manifest(&self, url: &Url) -> Result<(Url, Bytes)> {
        self.request(&Resource::new(url.clone()), MAX_MANIFEST).await
    }

    pub async fn index(&self, resource: &Resource) -> Result<Bytes> {
        self.resource(resource, None, MAX_MANIFEST).await.map(|(bytes, _)| bytes)
    }

    /// 用弱引用跟踪一次回放需要的全部资源。淘汰任意一个就失效，不固定缓存数据。
    pub fn resident<'a>(&self, parts: impl Iterator<Item = &'a Segment>) -> Option<Vec<Weak<Resource>>> {
        let cache = self.cache.borrow();
        let mut entries = Vec::new();
        let mut add = |url: &Url, range: Option<&std::ops::Range<u64>>, seq| {
            let (entry, ..) = cache.entries.iter().rev().find(|(r, n, _)| *n == seq && r.range.as_ref() == range && r.url == *url)?;
            entries.push(Arc::downgrade(entry));
            Some(())
        };
        for s in parts {
            add(&s.resource.url, s.resource.range.as_ref(), Some(s.number))?;
            if let Some(key) = &s.encryption { add(&key.key, None, None)?; }
            if let Some(init) = &s.init {
                add(&init.resource.url, init.resource.range.as_ref(), None)?;
                if let Some(key) = &init.encryption { add(&key.key, None, None)?; }
            }
        }
        Some(entries)
    }

    async fn resource(&self, resource: &Resource, seq: Option<u64>, limit: usize) -> Result<(Bytes, usize)> {
        if let Some(data) = self.cache.borrow_mut().hit(resource, seq) {
            if data.len() > limit { return Err(bad("缓存资源越界")); }
            return Ok((data, 0));
        }
        let (_, data) = self.request(resource, limit).await?;
        self.cache.borrow_mut().put(resource, seq, &data, self.input.options.stream.cache_bytes);
        let size = data.len();
        Ok((data, size))
    }

    async fn decrypt(&self, data: Bytes, encryption: Option<&Encryption>) -> Result<Bytes> {
        let Some(encryption) = encryption else { return Ok(data) };
        let (key, _) = self.resource(&Resource::new(encryption.key.clone()), None, 16).await?;
        let mut buffer = BytesMut::from(data.as_ref());
        let cipher = cbc::Decryptor::<aes::Aes128>::new_from_slices(&key, &encryption.iv)
            .map_err(|_| bad("AES-128 密钥长度不正确"))?;
        let plain = cipher.decrypt_padded_mut::<Pkcs7>(&mut buffer).map_err(|_| bad("AES-128 分段解密失败"))?;
        let len = plain.len();
        buffer.truncate(len);
        Ok(buffer.freeze())
    }

    pub async fn part(&self, segment: &Segment, limit: usize) -> Result<Part> {
        let init = async {
            let Some(init) = &segment.init else { return Ok(Bytes::new()) };
            let (bytes, _) = self.resource(&init.resource, None, MAX_MANIFEST).await?;
            self.decrypt(bytes, init.encryption.as_ref()).await
        };
        let data = self.resource(&segment.resource, Some(segment.number), limit);
        let (init, (bytes, downloaded)) = tokio::try_join!(init, data)?;
        let data = self.decrypt(bytes, segment.encryption.as_ref()).await?;
        Ok(Part { init, data, start: segment.start, downloaded })
    }

    async fn request(&self, r: &Resource, limit: usize) -> Result<(Url, Bytes)> {
        let mut retries = 0;
        loop {
            match self.once(r, limit).await {
                Ok(data) => return Ok(data),
                Err(e) if matches!(e.kind(), io::ErrorKind::InvalidInput | io::ErrorKind::InvalidData | io::ErrorKind::PermissionDenied)
                    || retries >= self.input.options.retries => return Err(net(e)),
                Err(_) => {
                    sleep(Duration::from_millis(100 << retries.min(4))).await;
                    retries += 1;
                }
            }
        }
    }

    async fn once(&self, r: &Resource, limit: usize) -> io::Result<(Url, Bytes)> {
        let url = &r.url;
        if !matches!(url.scheme(), "http" | "https") && url.scheme() != self.origin.scheme()
            || self.origin.scheme() == "https" && url.scheme() != "https"
            || !url.username().is_empty() || url.password().is_some()
        {
            return Err(invalid("清单资源协议或凭据不合法"));
        }
        let mut req = Request::get(url.as_str()).body(()).map_err(|_| invalid("资源地址不合法"))?;
        let headers = req.headers_mut();
        if self.origin.scheme() == url.scheme() && self.origin.host() == url.host() && self.origin.port() == url.port() {
            *headers = self.input.headers.clone();
        }
        for header in [HOST, IF_RANGE, RANGE, CONTENT_LENGTH] { headers.remove(header); }
        headers.insert(ACCEPT_ENCODING, HeaderValue::from_static("identity"));
        if let Some(range) = &r.range {
            if range.is_empty() || range.end - range.start > limit as u64 { return Err(invalid("分段范围越界")); }
            let range = format!("bytes={}-{}", range.start, range.end - 1);
            headers.insert(RANGE, HeaderValue::from_str(&range).map_err(|_| invalid("无效的范围"))?);
        }
        let wait = self.input.options.timeout;
        let timed_out = |_| io::Error::from(io::ErrorKind::TimedOut);
        let response = timeout(wait, self.transport.send(req)).await.map_err(timed_out)??;
        let h = response.headers();
        let status = response.status();
        if status.is_server_error() || matches!(status.as_u16(), 408 | 429) {
            return Err(io::Error::other(format!("HTTP {status}")));
        }
        if h.get(CONTENT_ENCODING).is_some_and(|v| !v.as_bytes().eq_ignore_ascii_case(b"identity")) {
            return Err(invalid("分段响应经过了内容编码"));
        }
        let mut expected = h.get(CONTENT_LENGTH).map(|v| v.to_str().ok().and_then(|s| s.parse::<u64>().ok())
            .ok_or_else(|| invalid("无效的响应长度"))).transpose()?;
        let mut skip = 0;
        let mut take = None;
        match status {
            StatusCode::PARTIAL_CONTENT => {
                let (actual, total) = content_range(h)?;
                let size = actual.end - actual.start;
                if r.range.as_ref().is_some_and(|range| range != &actual) || r.range.is_none() && actual != (0..total)
                    || expected.is_some_and(|length| length != size) { return Err(invalid("分段响应范围不匹配")); }
                expected = Some(size);
            }
            StatusCode::OK => {
                if let Some(range) = &r.range {
                    if range.end > self.input.options.spool_limit || expected.is_some_and(|len| len < range.end) {
                        return Err(invalid("服务器忽略 Range，顺序读取超出限制"));
                    }
                    skip = range.start;
                    take = Some((range.end - range.start) as usize);
                }
            }
            _ => return Err(invalid(&format!("分段请求失败 HTTP {status}"))),
        }
        if take.is_none() && expected.is_some_and(|n| n > limit as u64) { return Err(invalid("资源超出字节上限")); }
        let base = response.extensions().get::<Url>().unwrap_or(url).clone();
        let mut stream = response.into_body();
        let capacity = take.unwrap_or_else(|| expected.unwrap_or(0).min(limit as u64) as usize);
        let mut data = BytesMut::with_capacity(capacity.min(256 << 10));
        while let Some(chunk) = timeout(wait, stream.next()).await.map_err(timed_out)? {
            let bytes = chunk?;
            let ignored = skip.min(bytes.len() as u64);
            skip -= ignored;
            let bytes = &bytes[ignored as usize..];
            let n = take.map_or(bytes.len(), |len| bytes.len().min(len - data.len()));
            if n > limit - data.len() { return Err(invalid("资源超出字节上限")); }
            data.extend_from_slice(&bytes[..n]);
            if Some(data.len()) == take { break; }
        }
        if data.is_empty() || take.map(|n| n as u64).or(expected).is_some_and(|n| n != data.len() as u64) {
            return Err(io::Error::from(io::ErrorKind::UnexpectedEof));
        }
        Ok((base, data.freeze()))
    }
}
