//! 输入到呈现的测量。采样随显示列表或外部纹理帧一起走，渲染线程合帧时保留最新输入。

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const CAPACITY: usize = 512;

/// 一次实际调用窗口呈现接口的帧。所有时间来自同一单调时钟。
#[derive(Clone, Copy, Debug)]
#[non_exhaustive]
pub struct InputLatencySample {
    /// 最近一次输入的序号，可关联应用的帧标记。
    pub id: u64,
    /// 对应的输入时刻。
    pub input_at: Instant,
    /// 合并到这次呈现的输入数量，含最新一次。
    pub inputs: u32,
    /// 渲染线程直接采样时，从输入产生到消费的总等待时间。这种模式下主线程、排队和获取纹理三项为零。
    pub wait_for_sample: Option<Duration>,
    /// 从最新输入到主线程发送帧。
    pub main: Duration,
    /// 主线程发送帧到渲染线程接收。
    pub queued: Duration,
    /// 获取可呈现纹理时等待的时间，包含在总时间里。
    pub acquire: Duration,
    /// 接收帧到提交绘制，扣除获取纹理的等待时间。
    pub render: Duration,
    /// 提交绘制后，交给系统呈现所用时间，包含需要的主线程交接。
    pub present: Duration,
    /// 输入到呈现调用返回。显示合成、扫描输出和面板响应需要外部反馈。
    pub input_to_present: Duration,
}

impl InputLatencySample {
    /// 用同一时钟的实际显示时间补齐末段。允许显示反馈早于阻塞式呈现调用返回。
    pub fn input_to_display(&self, displayed: Instant) -> Option<Duration> {
        displayed.checked_duration_since(self.input_at)
    }
}

/// 每个窗口使用独立的探针。默认记录窗口输入。手柄、脚本或回放可用 [`Self::manual`]。
/// 只保留最近 512 帧，不等待 GPU，不改变窗口帧率。
#[derive(Clone, Debug, Default)]
pub struct InputLatency {
    mode: Mode,
    shared: Arc<Mutex<State>>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Mode {
    #[default]
    Window,
    Manual,
    Render,
}

#[derive(Default, Debug)]
struct State {
    id: u64,
    pending: Option<Mark>,
    samples: VecDeque<InputLatencySample>,
    sampled: Option<(Mark, Instant)>,
}

#[derive(Debug)]
struct Mark {
    id: u64,
    at: Instant,
    inputs: u32,
}

impl InputLatency {
    /// 采集窗口的键盘、鼠标、触摸及滚轮事件。
    pub fn new() -> Self {
        Self::default()
    }

    /// 只跟踪应用调用 [`Self::mark_input`] 标记的输入。
    pub fn manual() -> Self {
        Self { mode: Mode::Manual, ..Self::default() }
    }

    /// 用于获取交换链纹理后才读取输入的视口。只记录由 [`Self::sampled`] 确认消费的输入。
    pub fn late() -> Self {
        Self { mode: Mode::Render, ..Self::default() }
    }

    /// 在渲染回调消费最新输入时调用，传入随输入一起保存的单调时刻。
    /// 仅供 [`Self::late`]，忽略未来的时刻。每次提交只归属到最后一次采样。
    pub fn sampled(&self, input_at: Instant) {
        let now = Instant::now();
        if self.mode == Mode::Render && input_at <= now {
            let mut state = self.shared.lock().unwrap_or_else(|e| e.into_inner());
            state.id = state.id.wrapping_add(1);
            let inputs = state.sampled.as_ref().map_or(1, |(mark, _)| mark.inputs.saturating_add(1));
            state.sampled = Some((Mark { id: state.id, at: input_at, inputs }, now));
        }
    }

    pub(crate) fn late_probe(&self) -> Option<Self> {
        (self.mode == Mode::Render).then(|| self.clone())
    }

    pub(crate) fn consumed(&self) -> Option<FrameInput> {
        let (mark, at) = self.shared.lock().unwrap_or_else(|e| e.into_inner()).sampled.take()?;
        Some(FrameInput { probe: self.clone(), mark, sent: at, received: Some(at) })
    }

    /// 在输入进入应用时记录时间并返回序号。不会唤醒窗口或触发绘制。
    pub fn mark_input(&self) -> u64 {
        let at = Instant::now();
        let mut state = self.shared.lock().unwrap_or_else(|e| e.into_inner());
        state.id = state.id.wrapping_add(1);
        let inputs = state.pending.as_ref().map_or(1, |m| m.inputs.saturating_add(1));
        state.pending = Some(Mark { id: state.id, at, inputs });
        state.id
    }

    /// 按呈现顺序取走已完成样本。
    pub fn take(&self) -> Vec<InputLatencySample> {
        let mut state = self.shared.lock().unwrap_or_else(|e| e.into_inner());
        state.samples.drain(..).collect()
    }

    pub(crate) fn native(&self) {
        if self.mode == Mode::Window {
            self.mark_input();
        }
    }

    pub(crate) fn submit(&self) -> Option<Box<FrameInput>> {
        if self.mode == Mode::Render {
            return None;
        }
        let mark = self.shared.lock().unwrap_or_else(|e| e.into_inner()).pending.take()?;
        Some(Box::new(FrameInput { probe: self.clone(), mark, sent: Instant::now(), received: None }))
    }
}

pub(crate) struct FrameInput {
    probe: InputLatency,
    mark: Mark,
    sent: Instant,
    received: Option<Instant>,
}

impl FrameInput {
    pub(crate) fn receive(slot: &mut Option<Box<Self>>, incoming: Option<Box<Self>>) {
        if let Some(mut frame) = incoming {
            frame.received = Some(Instant::now());
            if let Some(previous) = slot {
                frame.mark.inputs = frame.mark.inputs.saturating_add(previous.mark.inputs);
            }
            *slot = Some(frame);
        }
    }

    pub(crate) fn presented(self, acquire: Duration, submitted: Instant, end: Instant) {
        let received = self.received.unwrap_or(self.sent);
        let late = self.probe.mode == Mode::Render;
        let acquire = if late { Duration::ZERO } else { acquire };
        let wait = self.sent.saturating_duration_since(self.mark.at);
        let sample = InputLatencySample {
            id: self.mark.id,
            input_at: self.mark.at,
            inputs: self.mark.inputs,
            wait_for_sample: late.then_some(wait),
            main: if late { Duration::ZERO } else { wait },
            queued: received.saturating_duration_since(self.sent),
            acquire,
            render: submitted.saturating_duration_since(received).saturating_sub(acquire),
            present: end.saturating_duration_since(submitted),
            input_to_present: end.saturating_duration_since(self.mark.at),
        };
        let mut state = self.probe.shared.lock().unwrap_or_else(|e| e.into_inner());
        if state.samples.len() == CAPACITY {
            state.samples.pop_front();
        }
        state.samples.push_back(sample);
    }
}
