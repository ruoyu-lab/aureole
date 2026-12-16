//! HTTP 渐进文件、HLS 和 DASH 共用传输、解码、时钟和播放控制。
//! [`NetworkFormat`] 控制入口识别，[`StreamOptions`] 控制分段预取、缓存、直播延迟和选档。
//! 传输接口使用流式响应；丢掉请求或响应流应当停止对应的工作。

mod cache;
mod download;
mod source;
mod transport;
mod stream;

use std::ops::Range;
use std::sync::Arc;
use std::time::Duration;

pub use bytes::Bytes;
pub use http::{HeaderMap, Request, Response};
pub use transport::{Body, HttpTransport, ResponseFuture, Transport, body};

use crate::{BufferPolicy, MediaError, MediaInput};
pub(crate) use cache::Control;
pub(crate) use stream::{open, probe};

pub(crate) type Timeline = Box<dyn Fn(&[Range<u64>]) -> Vec<Range<Duration>> + Send>;

/// 入口格式。自动模式按路径或文件头识别，也可以显式指定无扩展名的清单。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum NetworkFormat {
    /// 自动识别。
    #[default]
    Auto,
    /// 单个渐进下载的文件。
    Progressive,
    /// HLS 主清单或媒体清单。
    Hls,
    /// MPEG-DASH MPD。
    Dash,
}

/// 分段下载策略。限制针对一次打开，和渐进文件的分块缓存分开。
#[derive(Clone, Debug)]
pub struct StreamOptions {
    /// 初始清晰度策略。
    pub quality: crate::Quality,
    /// 冷启动时参考的可用带宽，单位 bit/s。未给出时从最低档起播。
    pub initial_bandwidth: Option<u64>,
    /// 直播目标距最新完整分段末尾的时间。未指定时采用清单建议。
    pub live_delay: Option<Duration>,
    /// 最多额外排队的压缩分段数（1 到 8）。
    pub prefetch: usize,
    /// 最近使用的压缩数据缓存上限，0 禁用。活动分段和解码队列单独计。
    pub cache_bytes: usize,
    /// 主分段的最大字节数。对应的独立音频段合计另有同样的限额。
    pub segment_limit: usize,
}

impl Default for StreamOptions {
    fn default() -> Self {
        Self {
            quality: crate::Quality::Auto, initial_bandwidth: None, live_delay: None,
            prefetch: 2, cache_bytes: 32 << 20, segment_limit: 64 << 20,
        }
    }
}

/// 每次打开的网络和缓存设置。渐进文件的分块缓存上限为 `block_size * cache_blocks` 字节，另有 HTTP 自身缓冲。
#[derive(Clone, Debug)]
pub struct NetworkOptions {
    /// 随机读取的分块字节数。小块节约跳转流量，大块减少请求次数。
    pub block_size: usize,
    /// 最多保留几块，按最近使用顺序淘汰。
    pub cache_blocks: usize,
    /// 一次请求在当前块之后再预取几块。
    pub read_ahead: usize,
    /// 服务端忽略 Range 时，匿名临时文件的字节上限。设为 0 禁止这种回退。
    pub spool_limit: u64,
    /// 等待响应头或下一块数据的超时时间。
    pub timeout: Duration,
    /// 单次读取发生暂时错误时最多重试几次。
    pub retries: u8,
    /// 播放开始和断流后的缓冲策略。
    pub buffer: BufferPolicy,
    /// HLS、DASH 的下载和选档策略。
    pub stream: StreamOptions,
}

impl Default for NetworkOptions {
    fn default() -> Self {
        Self {
            block_size: 256 * 1024,
            cache_blocks: 32,
            read_ahead: 3,
            spool_limit: 2 * 1024 * 1024 * 1024,
            timeout: Duration::from_secs(15),
            retries: 3,
            buffer: BufferPolicy::default(),
            stream: StreamOptions::default(),
        }
    }
}

impl NetworkOptions {
    fn validate(&self) -> Result<(), MediaError> {
        if !(4096..=16 * 1024 * 1024).contains(&self.block_size)
            || self.cache_blocks == 0 || self.cache_blocks > 4096 || self.read_ahead >= self.cache_blocks
            || self.block_size.checked_mul(self.cache_blocks).is_none()
            || !(1..=8).contains(&self.stream.prefetch) || self.stream.segment_limit == 0
            || self.timeout.is_zero() || self.timeout > Duration::from_secs(3600)
        {
            return Err(MediaError::Network("无效的分块、预读或超时设置".into()));
        }
        Ok(())
    }
}

/// 网络媒体。请求头、传输实现、缓存和预卷策略只影响本次打开。
#[derive(Clone)]
pub struct NetworkInput {
    url: String,
    format: NetworkFormat,
    headers: HeaderMap,
    pub(crate) options: NetworkOptions,
    transport: Option<Arc<dyn Transport>>,
}

impl NetworkInput {
    /// 使用默认 HTTP 客户端。构造时不联网。
    pub fn new(url: impl Into<String>) -> Self {
        Self { url: url.into(), format: NetworkFormat::Auto, headers: HeaderMap::new(), options: NetworkOptions::default(), transport: None }
    }

    /// 明确指定入口类型，适用于无后缀的动态地址。
    pub fn format(mut self, format: NetworkFormat) -> Self {
        self.format = format;
        self
    }

    /// 同源请求附带的请求头。Range、If-Range、Accept-Encoding 由引擎管理。
    pub fn headers(mut self, headers: HeaderMap) -> Self {
        self.headers = headers;
        self
    }

    /// 设置本次加载的策略。
    pub fn options(mut self, options: NetworkOptions) -> Self {
        self.options = options;
        self
    }

    /// 自定义传输，可复用应用的连接池、鉴权或测试服务。
    pub fn transport(mut self, transport: Arc<dyn Transport>) -> Self {
        self.transport = Some(transport);
        self
    }
}

impl From<NetworkInput> for MediaInput {
    fn from(input: NetworkInput) -> Self {
        Self::Network(Box::new(input))
    }
}
