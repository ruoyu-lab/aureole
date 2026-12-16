//! 把可能等待字节的解封装器隔离在有界生产者后面。播放线程只取已经完成的结果，
//! 始终能处理暂停、关闭和下一次跳转。每次定位更换接收端，旧帧和旧错误都不能进入新时间线。

use std::ops::Range;
use std::sync::Arc;
use std::time::Duration;
use std::sync::mpsc::{Receiver, Sender, SyncSender, TryRecvError, channel, sync_channel};

use super::cache::{Control, Reader};
use super::Timeline;
use crate::pipeline::FilePipeline;
use crate::{BufferPolicy, MediaError, MediaSource, MediaTime, SourceInfo, SourceItem};

/// 最多额外排两项，避免网络层积压已解码的大画面。
const AHEAD: usize = 2;

#[derive(Clone)]
pub(super) struct Output {
    sender: SyncSender<Reply>,
    consumer: std::thread::Thread,
}

impl Output {
    pub(super) fn channel() -> (Self, Receiver<Reply>) {
        let (sender, receiver) = sync_channel(AHEAD);
        (Self { sender, consumer: std::thread::current() }, receiver)
    }

    pub(super) fn send(&self, reply: Reply) -> Result<(), ()> {
        self.sender.send(reply).map_err(|_| ())?;
        self.consumer.unpark();
        Ok(())
    }
}

pub(super) enum Reply {
    Info(Box<SourceInfo>, Option<Timeline>),
    Item(Result<Option<SourceItem>, MediaError>),
}

struct Work {
    epoch: u64,
    position: MediaTime,
    track: Option<usize>,
    reported: Option<usize>,
    duration: Option<Duration>,
    discard: Option<MediaTime>,
    output: Output,
}

struct Remote {
    control: Arc<Control>,
    info: SourceInfo,
    timeline: Option<Timeline>,
    buffer: BufferPolicy,
    work: Sender<Work>,
    results: Receiver<Reply>,
    pending: Option<Work>,
    video_until: MediaTime,
    track: Option<usize>,
}

fn stopped() -> MediaError { MediaError::Network("网络解码任务已结束".into()) }

pub(super) fn open(reader: Arc<Reader>, buffer: BufferPolicy, control: Arc<Control>) -> Result<Box<dyn MediaSource>, MediaError> {
    let (output, results) = Output::channel();
    let (work, jobs) = channel();
    std::thread::Builder::new().name("aureole-media-decode".into()).spawn(move || {
        let mut source = match FilePipeline::open(reader.clone()) {
            Ok(source) => source,
            Err(e) => {
                let _ = output.send(Reply::Item(Err(e)));
                return;
            }
        };
        if output.send(Reply::Info(Box::new(source.info()), source.timeline())).is_err() { return; }
        produce(&mut source, &output);
        drop(output);
        while let Ok(first) = jobs.recv() {
            let job: Work = jobs.try_iter().last().unwrap_or(first);
            if reader.obsolete(job.epoch) { continue; }
            reader.begin(job.epoch);
            if let Some(index) = job.track && Some(index) != source.current_info().audio_track
                && let Err(error) = source.select_audio_track(index, job.position)
            {
                tracing::warn!("换不了声音轨：{error}");
            }
            // 上一次切轨的回执可能已被更新的跳转撤销。以接收端已知的轨道为准。
            if (source.current_info().audio_track != job.reported || job.track != job.reported || source.current_info().duration != job.duration)
                && job.output.send(Reply::Info(Box::new(source.info()), source.timeline())).is_err()
            {
                continue;
            }
            match source.seek(job.position) {
                Ok(start) => {
                    if let Some(before) = job.discard { source.discard_video_before(before); }
                    if job.output.send(Reply::Item(Ok(Some(SourceItem::Seeked(start))))).is_ok() {
                        produce(&mut source, &job.output);
                    }
                }
                Err(e) => { let _ = job.output.send(Reply::Item(Err(e))); }
            }
        }
    })?;
    let (info, timeline) = match results.recv().map_err(|_| stopped())? {
        Reply::Info(info, timeline) => (*info, timeline),
        Reply::Item(Err(e)) => return Err(e),
        _ => return Err(stopped()),
    };
    Ok(Box::new(Remote { control, timeline, track: info.audio_track, info, buffer, work, results, pending: None, video_until: MediaTime::MIN }))
}

fn produce(source: &mut FilePipeline, output: &Output) {
    loop {
        let result = source.next();
        let end = !matches!(result, Ok(Some(_)));
        let reply = match result {
            Ok(Some(SourceItem::InfoChanged)) => Reply::Info(Box::new(source.info()), source.timeline()),
            _ => Reply::Item(result),
        };
        if output.send(reply).is_err() || end { return; }
    }
}

impl MediaSource for Remote {
    fn info(&self) -> SourceInfo { self.info.clone() }
    fn buffer_policy(&self) -> Option<BufferPolicy> { Some(self.buffer) }

    fn buffered_ranges(&self) -> Vec<Range<Duration>> {
        self.timeline.as_ref().map_or_else(Vec::new, |map| map(&self.control.cached()))
    }

    fn next(&mut self) -> Result<Option<SourceItem>, MediaError> {
        // 合并同一轮命令里的多次定位，并在定位前收到精确跳转的解码提示。
        if let Some(job) = self.pending.take() {
            self.work.send(job).map_err(|_| stopped())?;
        }
        loop {
            match self.results.try_recv() {
                Ok(Reply::Item(result)) => {
                    if let Ok(Some(SourceItem::Video(frame))) = &result {
                        self.video_until = self.video_until.max(frame.time() + frame.duration());
                    }
                    return result;
                }
                Ok(Reply::Info(info, timeline)) => {
                    self.timeline = timeline;
                    self.track = info.audio_track;
                    if self.info != *info {
                        self.info = *info;
                        return Ok(Some(SourceItem::InfoChanged));
                    }
                }
                Err(TryRecvError::Empty) => return Ok(Some(SourceItem::Pending)),
                Err(TryRecvError::Disconnected) => return Err(stopped()),
            }
        }
    }

    fn seek(&mut self, position: MediaTime) -> Result<MediaTime, MediaError> {
        let epoch = self.control.supersede();
        let (output, results) = Output::channel();
        self.results = results;
        self.video_until = MediaTime::MIN;
        self.pending = Some(Work {
            epoch, position, track: self.track, reported: self.info.audio_track,
            duration: self.info.duration, discard: None, output,
        });
        Ok(position)
    }

    fn discard_video_before(&mut self, time: MediaTime) {
        if let Some(job) = &mut self.pending { job.discard = Some(time); }
    }

    fn select_audio_track(&mut self, index: usize, at: MediaTime) -> Result<(), MediaError> {
        if index >= self.info.audio_tracks.len() {
            return Err(MediaError::invalid("声音轨不存在"));
        }
        self.track = Some(index);
        // 引擎保留切轨前排好的画面，避免重新交付同一批帧。
        let until = self.video_until.max(at);
        self.seek(at)?;
        self.discard_video_before(until);
        self.video_until = until;
        Ok(())
    }
}

impl Drop for Remote {
    fn drop(&mut self) { self.control.close(); }
}
