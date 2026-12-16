//! 每次定位更换有界输出队列。下载、解码和主线程都只接收本次定位的结果。

use std::ops::Range;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, RecvTimeoutError, TryRecvError};
use std::thread::{Builder, JoinHandle};
use std::time::Duration;
use tokio::sync::{mpsc, watch};

use super::scheduler::{self, Bundle, Delivery, Shared, lock};
use super::segment::Parts;
use super::{Control, Demand, Entry, Output, Result, runtime};
use crate::network::source::Reply;
use crate::pipeline::FilePipeline;
use crate::{BufferPolicy, MediaError, MediaSource, MediaTime, Quality, SourceInfo, SourceItem};

fn stopped() -> MediaError { MediaError::Network("分段任务已退出".into()) }

pub(super) fn open(entry: Entry, control: Arc<Control>) -> Result<Box<dyn MediaSource>> {
    let options = &entry.input.options;
    let buffer = options.buffer;
    let shared = Shared::default();
    let (output, results) = Output::channel();
    let (tx, rx) = mpsc::channel(options.stream.prefetch);
    let (changes, requests) = watch::channel(Demand { id: 0, at: None, quality: options.stream.quality, track: 0, output });
    let latest = requests.clone();
    let decoder = Builder::new().name("aureole-media-decode".into()).spawn(move || decode(latest, rx))?;
    let status = shared.clone();
    let owner = control.clone();
    let rt = runtime()?;
    Builder::new().name("aureole-media-stream".into()).spawn(move || {
        rt.block_on(async {
            tokio::select! {
                biased;
                _ = owner.cancel.notified() => {}
                _ = scheduler::run(entry, status, requests, tx) => {}
            }
        });
    })?;
    let mut stream = Stream {
        control, shared, changes, results, decoder, buffer,
        info: SourceInfo::default(), track: 0, quality: Quality::Auto,
    };
    loop {
        match stream.results.recv_timeout(Duration::from_millis(100)) {
            Ok(Reply::Info(info, _)) => {
                stream.info = *info;
                stream.quality = stream.info.stream.as_ref().map_or(Quality::Auto, |s| s.quality);
                stream.track = stream.info.audio_track.unwrap_or_default();
                return Ok(Box::new(stream));
            }
            Ok(Reply::Item(Err(e))) => return Err(e),
            Err(RecvTimeoutError::Timeout) if !stream.decoder.is_finished() && !stream.control.lock().closed => {}
            _ => return Err(stopped()),
        }
    }
}

fn decode(changes: watch::Receiver<Demand>, mut rx: mpsc::Receiver<Delivery>) {
    let mut pipeline = None;
    let mut current = None;
    while let Some((job, bundle)) = rx.blocking_recv() {
        if job.id != changes.borrow().id { continue; }
        let output = &job.output;
        match bundle {
            Ok(Some(bundle)) => {
                let first = current != Some(job.id);
                current = Some(job.id);
                if let Err(e) = decode_segment(&mut pipeline, &job, bundle, first, &changes) {
                    let _ = output.send(Reply::Item(Err(e)));
                }
            }
            Ok(None) => { let _ = output.send(Reply::Item(Ok(None))); }
            Err(e) => { let _ = output.send(Reply::Item(Err(e))); }
        }
    }
}

fn decode_segment(pipeline: &mut Option<FilePipeline>, job: &Demand, bundle: Bundle, first: bool, changes: &watch::Receiver<Demand>) -> Result<()> {
    let start = MediaTime::from(bundle.main.start);
    let end = MediaTime::from(bundle.end);
    let external = !bundle.audio.is_empty();
    let reset = bundle.reset;
    let window = bundle.window.clone();
    let demux = Box::new(Parts::open(bundle)?);
    let source = match pipeline {
        Some(p) => { p.advance(demux, reset)?; p }
        None => pipeline.insert(FilePipeline::from_demuxer(demux)?),
    };
    let report = |source: &FilePipeline| {
        let mut info = source.info();
        window.apply(&mut info);
        job.output.send(Reply::Info(Box::new(info), None))
    };
    if report(source).is_err() { return Ok(()); }
    if first && job.at.is_some() && job.output.send(Reply::Item(Ok(Some(SourceItem::Seeked(start))))).is_err() { return Ok(()); }
    while changes.borrow().id == job.id {
        let Some(mut item) = source.next()? else { break };
        if matches!(item, SourceItem::InfoChanged) {
            if report(source).is_err() { break; }
            continue;
        }
        if external && let SourceItem::Audio(ref mut audio) = item {
            if audio.time() < start {
                let frames = (start - audio.time()).to_rational(audio.sample_rate()).max(0) as usize;
                audio.trim_front(frames.min(audio.frames()));
            }
            audio.trim_end_at(end);
            if audio.frames() == 0 { continue; }
        }
        if job.output.send(Reply::Item(Ok(Some(item)))).is_err() { break; }
    }
    Ok(())
}

struct Stream {
    control: Arc<Control>,
    shared: Shared,
    changes: watch::Sender<Demand>,
    results: Receiver<Reply>,
    decoder: JoinHandle<()>,
    buffer: BufferPolicy,
    info: SourceInfo,
    track: usize,
    quality: Quality,
}

impl MediaSource for Stream {
    fn info(&self) -> SourceInfo { self.info.clone() }
    fn buffer_policy(&self) -> Option<BufferPolicy> { Some(self.buffer) }
    fn buffered_ranges(&self) -> Vec<Range<Duration>> { lock(&self.shared).cached.clone() }

    fn refresh(&mut self, position: MediaTime) -> bool {
        let mut status = lock(&self.shared);
        status.position = position.to_duration();
        let Some(window) = &status.window else { return false };
        if self.info.seekable.as_ref().and_then(|r| r.first()) == Some(&window.range) && self.info.duration == window.duration
            && self.info.stream.as_ref().and_then(|s| s.live_target) == window.live_target { return false; }
        window.apply(&mut self.info);
        true
    }

    fn next(&mut self) -> Result<Option<SourceItem>> {
        loop {
            match self.results.try_recv() {
                Ok(Reply::Item(item)) => return item,
                Ok(Reply::Info(mut info, _)) => {
                    if let Some(w) = &lock(&self.shared).window { w.apply(&mut info); }
                    if *info != self.info {
                        self.info = *info;
                        return Ok(Some(SourceItem::InfoChanged));
                    }
                }
                Err(TryRecvError::Empty) if !self.decoder.is_finished() => return Ok(Some(SourceItem::Pending)),
                Err(_) => return Err(stopped()),
            }
        }
    }

    fn seek(&mut self, position: MediaTime) -> Result<MediaTime> {
        let (output, results) = Output::channel();
        let id = self.changes.borrow().id.wrapping_add(1);
        let at = position.to_duration();
        self.results = results;
        self.changes.send(Demand { id, at: Some(at), output, track: self.track, quality: self.quality }).map_err(|_| stopped())?;
        Ok(position)
    }

    fn set_quality(&mut self, quality: Quality) -> Result<()> {
        if matches!(quality, Quality::Fixed(i) if self.info.stream.as_ref().is_none_or(|s| i >= s.variants.len())) {
            return Err(MediaError::invalid("清晰度不存在"));
        }
        self.quality = quality;
        Ok(())
    }

    fn select_audio_track(&mut self, index: usize, _: MediaTime) -> Result<()> {
        if index >= self.info.audio_tracks.len() { return Err(MediaError::invalid("音轨不存在")); }
        self.track = index;
        Ok(())
    }
}

impl Drop for Stream {
    fn drop(&mut self) { self.control.close(); }
}
