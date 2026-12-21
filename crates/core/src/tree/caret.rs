//! 插入点交给系统闪烁。
//!
//! 有焦点的输入框静置时，插入点每 0.53 秒换一次亮灭，每次都要画一帧；Metal 驱动在最后一次画完空闲约 1.1 秒才放掉它给
//! 画东西的进程分的那块内存（M4 Pro 上约 113 MB），所以一直占着。窗口能交给系统时（[`HostWindow::uses_system_caret`]），
//! 插入点刚从亮换成灭、画好了没有它的一帧、之后又没有别的帧要出时，把它交给渲染线程（[`CaretHandoff::Give`]）：
//! 渲染线程画好插入点那一小块交给系统闪烁，主线程不再为它的亮灭出帧。之后只要有一帧要交给渲染线程，就在这一帧收回来
//! （[`CaretHandoff::Take`]，渲染线程补画、系统停下，同时生效），这一刻插入点该亮时输入框重画一次，下一帧起插入点又画在
//! 显示列表里。渲染线程做不了、或者自己要画一帧时退回来（[`crate::host::Handback::return_caret`]），主线程接着自己闪
//! （同样是该亮时才重画）。
//!
//! [`HostWindow::uses_system_caret`]: crate::host::HostWindow::uses_system_caret

use super::Tree;
use crate::editor::EditorBlock;
use crate::host::{CaretHandoff, SystemCaret};
use crate::kinds::NextFrame;

impl Tree {
    /// 这一帧（时刻 `now`，`sending`：有东西要交给渲染线程）插入点要不要交给系统、收回来。`supported`：窗口能交给系统
    pub(crate) fn caret_handoff(&mut self, now: f64, sending: bool, supported: bool) -> Option<CaretHandoff> {
        if let Some(id) = self.caret_given {
            let returned = self.commit.handback().take_returned_caret();
            if !sending && !returned {
                return None;
            }
            // 收回来：输入框接着自己闪。这一刻该亮时重画一次，让插入点回到显示列表里（这一帧渲染线程补画）；
            // 该灭时显示列表本来就对，到点自己换亮
            self.caret_given = None;
            let (back, lit) = self.nodes.kind_mut::<EditorBlock>(id).map_or((None, false), |editor| editor.take_caret_back(now));
            if lit {
                self.paint.invalidate();
            }
            return sending.then(|| CaretHandoff::Take(back.map(|caret| self.system_caret(caret))));
        }
        if !supported || !sending {
            return None;
        }
        let id = self.router.focused()?;
        let offer = self.nodes.kind_mut::<EditorBlock>(id)?.offer_caret()?;
        // 之后还要接连出帧（动画、滚动）时不交：马上就要收回来
        self.nodes.kind_mut::<EditorBlock>(id)?.give_caret();
        if self.next_frame() == NextFrame::Continuous {
            if let Some(editor) = self.nodes.kind_mut::<EditorBlock>(id) {
                editor.take_caret_back(now);
            }
            return None;
        }
        self.caret_given = Some(id);
        Some(CaretHandoff::Give(self.system_caret(offer)))
    }

    /// 输入框给的插入点（图元、位置、闪烁的起点和周期）配上画它要的着色器特性
    fn system_caret(&self, (quad, index, epoch, period): (scene::Quad, u32, f64, f64)) -> SystemCaret {
        let features = self.paint.list().clip_features(quad.clip);
        SystemCaret { quad, index, features, epoch, period }
    }
}
