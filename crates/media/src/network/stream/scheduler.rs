//! 一次打开只维护一个调度器。控制命令通过 watch 覆盖旧目标，取消整个旧分段请求。
//! 压缩分段按队列容量反压，直播清单刷新不受解码队列阻塞。

use std::ops::Range;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::{Duration, SystemTime};

use reqwest::Url;
use tokio::sync::{mpsc, watch};
use tokio::time::{Instant, sleep_until};

use super::abr::Controller;
use super::fetch::{Client, Part};
use super::manifest::{Catalog, Resource, Segment, Window, bad};
use super::{Demand, Entry, Result, dash, hls};
use crate::network::NetworkFormat;
use crate::{MediaError, Quality, StreamInfo, Variant};

pub(super) struct Bundle {
    pub main: Part,
    pub audio: Vec<Part>,
    pub tracks: Vec<(String, Option<String>)>,
    pub track: usize,
    pub window: Window,
    pub stream: StreamInfo,
    pub reset: bool,
    pub end: Duration,
}

#[derive(Default)]
pub(super) struct Status {
    pub window: Option<Window>,
    pub cached: Vec<Range<Duration>>,
    pub position: Duration,
}

pub(super) type Shared = Arc<Mutex<Status>>;
pub(super) fn lock(shared: &Shared) -> MutexGuard<'_, Status> { shared.lock().unwrap_or_else(PoisonError::into_inner) }
pub(super) type Delivery = (Demand, Result<Option<Bundle>>);

struct CachedSpan {
    range: Range<Duration>,
    resources: Vec<Weak<Resource>>,
}

pub(super) struct Scheduler {
    client: Client,
    url: Url,
    hls: bool,
    cat: Catalog,
    variants: Arc<[Variant]>,
    abr: Controller,
    shared: Shared,
    refresh: Option<Instant>,
    history: Vec<CachedSpan>,
    audio: Option<usize>,
}

impl Scheduler {
    pub async fn open(entry: Entry, shared: Shared) -> Result<Self> {
        let hls = entry.input.format == NetworkFormat::Hls;
        let client = Client::new(entry.input)?;
        let (url, body) = match entry.loaded {
            Some(pair) => pair,
            None => client.manifest(&client.origin).await?,
        };
        let cat = if hls { hls::parse(&url, &body)? } else { dash::parse(&url, &body, SystemTime::now())? };
        let variants = cat.variants();
        let abr = Controller::new(client.input.options.stream.initial_bandwidth);
        Ok(Self { client, url, hls, cat, variants, abr, shared, refresh: None, history: Vec::new(), audio: None })
    }

    fn window(&self) -> Result<Window> {
        self.cat.window(self.abr.current, self.audio, self.client.input.options.stream.live_delay)
    }

    async fn select(&mut self, index: usize, track: usize, force: bool) -> Result<()> {
        let audio = self.cat.audio_for(index).nth(track).or_else(|| self.cat.audio_for(index).next());
        if self.hls {
            let refresh = force || self.refresh.is_some() && (index != self.abr.current || audio != self.audio);
            hls::load(&self.client, &mut self.cat, self.abr.current, index, audio, refresh).await?;
        } else {
            let main = dash::load(&self.client, &mut self.cat.main[index]);
            let sound = async {
                if let Some(i) = audio { dash::load(&self.client, &mut self.cat.audio[i]).await?; }
                Ok(())
            };
            tokio::try_join!(main, sound)?;
        }
        if self.audio != audio {
            self.history.clear();
            lock(&self.shared).cached.clear();
        }
        self.audio = audio;
        self.abr.selected(index);
        let window = self.window()?;
        lock(&self.shared).window = Some(window);
        self.refresh = self.cat.refresh.map(|interval| Instant::now() + interval);
        Ok(())
    }

    async fn reload(&mut self, track: usize) -> Result<()> {
        if !self.hls {
            let (base, body) = self.client.manifest(&self.url).await?;
            let cat = dash::parse(&base, &body, SystemTime::now())?;
            self.variants = cat.variants();
            self.cat = cat;
        }
        self.select(self.abr.current.min(self.variants.len() - 1), track, true).await
    }

    async fn start(&mut self, quality: Quality, track: usize, position: Option<Duration>) -> Result<Duration> {
        if matches!(quality, Quality::Fixed(i) if i >= self.variants.len()) { return Err(bad("选定的清晰度不存在")); }
        let mut index = self.abr.choose(&self.variants, quality, Duration::ZERO, true);
        loop {
            match self.select(index, track, false).await {
                Err(MediaError::Network(_)) if index > 0 && !matches!(quality, Quality::Fixed(_)) => {
                    self.abr.failed();
                    index -= 1;
                }
                result => { result?; break; }
            }
        }
        let w = self.window()?;
        let at = position.or(w.live_target).unwrap_or(w.range.start);
        Ok(at.clamp(w.range.start, w.range.end.saturating_sub(Duration::from_nanos(1)).max(w.range.start)))
    }

    fn audio_parts(&self, segment: &Segment) -> impl Iterator<Item = &Segment> {
        let end = segment.end();
        self.audio.into_iter().flat_map(move |i| {
            let track = &self.cat.audio[i];
            &track.segments[track.index(segment.start)..]
        }).take_while(move |s| s.start < end).filter(|s| !s.gap)
    }

    async fn fetch(&self, segment: &Segment) -> Result<(Part, Vec<Part>)> {
        let limit = self.client.input.options.stream.segment_limit;
        let sound = async {
            let mut audio = Vec::new();
            let mut remaining = limit;
            for item in self.audio_parts(segment) {
                if audio.len() == 64 { return Err(bad("音视频分段跨度不匹配")); }
                let part = self.client.part(item, remaining).await?;
                remaining -= part.data.len();
                audio.push(part);
            }
            if self.audio.is_some() && audio.is_empty() { return Err(bad("缺少对应的音频分段")); }
            Ok(audio)
        };
        tokio::try_join!(self.client.part(segment, limit), sound)
    }

    fn record(&mut self, segment: &Segment, window: &Window) {
        self.history.retain(|span| span.range.end > window.range.start && span.range.start != segment.start
            && span.resources.iter().all(|r| r.strong_count() > 0));
        let parts = std::iter::once(segment).chain(self.audio_parts(segment));
        if let Some(resources) = self.client.resident(parts) {
            self.history.push(CachedSpan { range: segment.start..segment.end(), resources });
        }
        lock(&self.shared).cached = self.history.iter().map(|span| span.range.clone()).collect();
    }

    async fn next(&mut self, at: Duration, quality: Quality, track: usize, first: bool) -> Result<Option<Bundle>> {
        let ahead = at.saturating_sub(lock(&self.shared).position);
        let mut target = if first { self.abr.current } else { self.abr.choose(&self.variants, quality, ahead, false) };
        loop {
            let fixed = matches!(quality, Quality::Fixed(_));
            if target != self.abr.current && let Err(e) = self.select(target, track, false).await {
                if fixed || target == 0 { return Err(e); }
                target -= 1;
                self.abr.failed();
                continue;
            }
            let window = self.window()?;
            let main = &self.cat.main[target];
            let index = main.index(at.max(window.range.start));
            let Some(segment) = main.segments[index..].iter().find(|s| !s.gap).cloned() else { return Ok(None) };
            if segment.start >= window.range.end { return Ok(None); }
            let started = Instant::now();
            // 高档位耗尽当前缓冲之前放弃慢请求，最低档和手选档仍遵守用户设置的超时。
            let result = if target > 0 && !fixed {
                let deadline = ahead.max(segment.duration).clamp(Duration::from_millis(500), Duration::from_secs(15));
                match tokio::time::timeout(deadline, self.fetch(&segment)).await {
                    Ok(result) => result,
                    Err(_) => { self.abr.failed(); target -= 1; continue; }
                }
            } else {
                self.fetch(&segment).await
            };
            let (video, audio) = match result {
                Ok(parts) => parts,
                Err(MediaError::Network(_)) if target > 0 && !fixed => {
                    self.abr.failed();
                    target -= 1;
                    continue;
                }
                Err(e) => return Err(e),
            };
            let downloaded = video.downloaded + audio.iter().map(|p| p.downloaded).sum::<usize>();
            self.abr.sample(downloaded, started.elapsed());
            self.record(&segment, &window);
            let stream = StreamInfo {
                variants: self.variants.clone(), quality, current: target, bandwidth: self.abr.bandwidth(), live_target: window.live_target,
            };
            let tracks: Vec<_> = self.cat.audio_for(target).map(|i| {
                let a = &self.cat.audio[i];
                (a.id.clone(), a.language.clone())
            }).collect();
            let track = if !tracks.is_empty() && track >= tracks.len() { 0 } else { track };
            return Ok(Some(Bundle {
                main: video, audio, tracks, track, stream, window, reset: first || segment.discontinuity, end: segment.end(),
            }));
        }
    }

    pub async fn first(&mut self) -> Result<Bundle> {
        let quality = self.client.input.options.stream.quality;
        let at = self.start(quality, 0, None).await?;
        self.next(at, quality, 0, true).await?.ok_or_else(|| bad("清单为空"))
    }

    async fn play(&mut self, demand: &Demand, tx: &mpsc::Sender<Delivery>) -> Result<()> {
        let mut at = self.start(demand.quality, demand.track, demand.at).await?;
        let mut first = true;
        let mut waiting = false;
        let mut refreshed = false;
        loop {
            let due = self.refresh;
            tokio::select! {
                biased;
                _ = async { if let Some(t) = due { sleep_until(t).await; } }, if due.is_some() => {
                    self.reload(demand.track).await?;
                    waiting = false;
                }
                slot = tx.reserve(), if !waiting => {
                    let Ok(slot) = slot else { return Ok(()) };
                    match self.next(at, demand.quality, demand.track, first).await {
                        Ok(Some(bundle)) => {
                            refreshed = false;
                            at = bundle.end;
                            first = false;
                            slot.send((demand.clone(), Ok(Some(bundle))));
                        }
                        Ok(None) if self.refresh.is_some() => waiting = true,
                        Ok(None) => return Ok(()),
                        // 请求时分段可能刚刚过期。只额外刷新一次，不让永久错误无限重试。
                        Err(MediaError::Network(_)) if self.refresh.is_some() && !refreshed => {
                            self.reload(demand.track).await?;
                            refreshed = true;
                            let window = self.window()?;
                            if at < window.range.start { at = window.live_target.unwrap_or(window.range.start); }
                        }
                        Err(e) => return Err(e),
                    }
                }
            }
        }
    }
}

pub(super) async fn run(entry: Entry, shared: Shared, mut changes: watch::Receiver<Demand>, tx: mpsc::Sender<Delivery>) {
    let mut scheduler = match Scheduler::open(entry, shared).await {
        Ok(scheduler) => scheduler,
        Err(e) => {
            let demand = changes.borrow().clone();
            let _ = tx.send((demand, Err(e))).await;
            return;
        }
    };
    loop {
        let demand = changes.borrow_and_update().clone();
        tokio::select! {
            biased;
            result = changes.changed() => if result.is_err() { return; },
            result = scheduler.play(&demand, &tx) => {
                if tx.send((demand, result.map(|()| None))).await.is_err() { return; }
                if changes.changed().await.is_err() { return; }
            }
        }
    }
}
