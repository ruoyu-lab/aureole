//! 一个窗口一条队列。按窗口帧时钟取出一批，到宿主的普通输入入口分发。

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;

use aureole_core::host::{self, FrameReport, HostWindow, WindowHost};
use aureole_core::kinds::NextFrame;
use aureole_core::testing::Source;
use aureole_core::{GesturePhase, InputEvent, InputKind, MouseButton, WheelDelta};
use aureole_inline::InlineVec;

use crate::window::{self, WindowHandle};

/// 真窗口回放的一次输入，交给 [`replay_frame`]。先用 [`Self::MouseMove`] 指定窗口内的位置，
/// 按键、滚轮和手势沿用该位置。按着键移动即为拖动。滚动量为正时向右、向下滚动。
#[derive(Clone, Copy, Debug, PartialEq)]
#[non_exhaustive]
pub enum WindowInput {
    /// 移到窗口内容区的 (x, y)，逻辑像素。拖动时可以移到窗口外。
    MouseMove(f32, f32),
    /// 移出窗口。
    MouseLeave,
    /// 在当前位置按下。
    MouseDown(MouseButton),
    /// 在当前位置松开。
    MouseUp(MouseButton),
    /// 取消进行中的按压、拖动和手势。
    CancelPointer,
    /// 鼠标滚轮，按格计量，支持小数。
    Wheel {
        /// 横向、纵向格数。
        lines: [f32; 2],
    },
    /// 触控板精确滚动，保留起止和取消阶段。
    Trackpad {
        /// 手势阶段。
        phase: GesturePhase,
        /// 此次横向、纵向位移，逻辑像素。
        pixels: [f32; 2],
    },
    /// 触控板捏合。先发 Start，再发 Move，最后发 End 或 Cancel。
    Pinch {
        /// 手势阶段。
        phase: GesturePhase,
        /// 此次放大比例，0.1 表示放大 10%，-0.1 表示缩小 10%。起止阶段通常传 0。
        delta: f32,
    },
}

impl WindowInput {
    fn valid(self) -> bool {
        match self {
            Self::MouseMove(x, y) | Self::Wheel { lines: [x, y] } | Self::Trackpad { pixels: [x, y], .. } => x.is_finite() && y.is_finite(),
            Self::Pinch { delta, .. } => delta.is_finite(),
            _ => true,
        }
    }

    fn event(self, source: &mut Source) -> InputKind {
        match self {
            Self::MouseMove(x, y) => source.moved(Some([x, y])),
            Self::MouseLeave => source.moved(None),
            Self::MouseDown(button) => source.button(button, true),
            Self::MouseUp(button) => source.button(button, false),
            Self::CancelPointer => {
                let input = source.pointer_input(None);
                *source = Source::default();
                source.moved(input.position);
                InputKind::PointerCancel(input)
            }
            Self::Wheel { lines } => source.wheel(WheelDelta::Lines(lines), GesturePhase::Move),
            Self::Trackpad { phase, pixels } => source.wheel(WheelDelta::Pixels(pixels), phase),
            Self::Pinch { phase, delta } => InputKind::Pinch(source.gesture(delta, phase)),
        }
    }
}

/// 在应用主线程给指定窗口排一帧输入。每次调用占一帧，批内按顺序分发，空批等待一帧。
/// 从首次布局完成后的下一帧开始，在窗口推进布局和绘制前处理。可提前排好，也可在
/// [`crate::App::on_frame_end`] 里排下一帧。窗口关闭后未处理的输入一起丢弃。
///
/// 只进入当前应用的窗口宿主，不移动系统指针，不经过系统事件或 [`crate::App::on_platform_event`]。
/// 返回值表示是否成功排队。窗口不存在、在其他线程上或数值不是有限数时整批拒绝。
pub fn replay_frame(window: WindowHandle, inputs: impl IntoIterator<Item = WindowInput>) -> bool {
    let Some(playback) = window::playback(window) else { return false };
    let batch: Batch = inputs.into_iter().collect();
    if !batch.iter().all(|input| input.valid()) {
        return false;
    }
    let wake = playback.frames.borrow().is_empty() && !playback.ticking.get();
    playback.frames.borrow_mut().push_back(batch);
    if wake {
        window::wake();
    }
    true
}

type Batch = InlineVec<WindowInput, 2>;

#[derive(Default)]
pub(crate) struct Playback {
    frames: RefCell<VecDeque<Batch>>,
    ticking: Cell<bool>,
}

impl Playback {
    pub(crate) fn enter(&self) -> Tick<'_> {
        self.ticking.set(true);
        Tick(self)
    }

    pub(crate) fn dispatch<W: HostWindow>(&self, source: &mut Source, host: &WindowHost<W>) {
        // 先放开队列的借用，输入处理器可以继续排队。本帧只取这一批。
        let Some(batch) = self.frames.borrow_mut().pop_front() else { return };
        let now = host::clock::now_duration();
        for input in batch {
            host.input(InputEvent::new(now, input.event(source)));
        }
    }

    pub(crate) fn next(&self, mut report: FrameReport) -> FrameReport {
        if !self.frames.borrow().is_empty() {
            report.busy = true;
            report.next = NextFrame::Continuous;
        }
        report
    }
}

/// 在这个窗口的帧回调里追加输入时，直接通过帧结果续帧，避免每一步都叫醒所有窗口。
pub(crate) struct Tick<'a>(&'a Playback);

impl Drop for Tick<'_> {
    fn drop(&mut self) {
        self.0.ticking.set(false);
    }
}
