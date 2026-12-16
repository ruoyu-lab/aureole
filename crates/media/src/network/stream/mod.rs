//! 分段输入和渐进文件共用打开入口、传输、解码管线和有界交付队列。
//! 下载任务负责清单和压缩数据，系统解码器始终由一条专用线程持有。

mod abr;
mod dash;
mod fetch;
mod hls;
mod manifest;
mod scheduler;
mod segment;
mod worker;

use std::sync::Arc;
use std::time::Duration;
use bytes::Bytes;
use reqwest::Url;

use super::source::Output;
use super::cache::Reader;
use super::{Control, NetworkFormat, NetworkInput, source};
use crate::demux::{self, Demuxer};
use crate::{ByteSource, MediaError, MediaInfo, MediaSource, Quality};

type Result<T> = std::result::Result<T, MediaError>;
const MAX_MANIFEST: usize = 4 << 20;

struct Entry {
    input: NetworkInput,
    loaded: Option<(Url, Bytes)>,
}

#[derive(Clone)]
struct Demand {
    id: u64,
    at: Option<Duration>,
    track: usize,
    quality: Quality,
    output: Output,
}

enum Resolved {
    File(Arc<Reader>),
    Manifest(Box<Entry>),
}

fn resolve(mut input: NetworkInput, control: Arc<Control>) -> Result<Resolved> {
    input.options.validate()?;
    if input.format == NetworkFormat::Auto {
        let path = input.url.split(['?', '#']).next().unwrap_or_default();
        let ext = path.rsplit('.').next().unwrap_or_default();
        if ext.eq_ignore_ascii_case("m3u8") { input.format = NetworkFormat::Hls; }
        if ext.eq_ignore_ascii_case("mpd") { input.format = NetworkFormat::Dash; }
    }
    if matches!(input.format, NetworkFormat::Hls | NetworkFormat::Dash) {
        return Ok(Resolved::Manifest(Box::new(Entry { input, loaded: None })));
    }
    let reader = Reader::open(input.clone(), control.clone())?;
    if input.format == NetworkFormat::Auto && reader.len() <= MAX_MANIFEST as u64 {
        let source: &dyn ByteSource = &*reader;
        let head = source.read_vec(0, reader.len().min(256) as usize)?;
        let head = String::from_utf8_lossy(&head);
        let text = head.trim_start_matches('\u{feff}').trim_start();
        if text.starts_with("#EXTM3U") {
            input.format = NetworkFormat::Hls;
        } else if text.starts_with("<MPD") || text.starts_with("<?xml") || text.starts_with("<!--") {
            input.format = NetworkFormat::Dash;
        } else {
            return Ok(Resolved::File(reader));
        }
        let base = control.lock().effective_url.clone().or_else(|| Url::parse(&input.url).ok()).ok_or_else(|| manifest::bad("清单地址无效"))?;
        let body = source.read_vec(0, reader.len() as usize)?;
        return Ok(Resolved::Manifest(Box::new(Entry { input, loaded: Some((base, body.into())) })));
    }
    Ok(Resolved::File(reader))
}

pub(crate) fn open(input: NetworkInput, control: Arc<Control>) -> Result<Box<dyn MediaSource>> {
    let buffer = input.options.buffer;
    match resolve(input, control.clone())? {
        Resolved::File(reader) => source::open(reader, buffer, control),
        Resolved::Manifest(entry) => worker::open(*entry, control),
    }
}

fn runtime() -> Result<tokio::runtime::Runtime> {
    Ok(tokio::runtime::Builder::new_current_thread().enable_all().build()?)
}

pub(crate) fn probe(input: NetworkInput) -> Result<MediaInfo> {
    let control = Control::new(&input.options);
    match resolve(input, control)? {
        Resolved::File(reader) => Ok(demux::open(reader)?.info().clone()),
        Resolved::Manifest(entry) => std::thread::Builder::new().name("aureole-media-probe".into()).spawn(move || {
            runtime()?.block_on(async {
                let mut session = scheduler::Scheduler::open(*entry, Default::default()).await?;
                Ok(segment::Parts::open(session.first().await?)?.info().clone())
            })
        })?.join().map_err(|_| MediaError::Network("清单探测任务异常退出".into()))?,
    }
}
