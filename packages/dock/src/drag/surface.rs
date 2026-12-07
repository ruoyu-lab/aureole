//! 拖动中的跨窗口坐标：把手势所在窗口里的指针换到屏幕上、再换到别的窗口里，
//! 以及让跟着指针走的独立系统窗口贴在指针下（指针停到别的窗口的落点上时把那个窗口提到它前面）。
//!
//! 屏幕坐标一律指内容区（不含系统标题栏）的逻辑像素；能直接问系统时用实时的指针位置，
//! 拖着窗口自己移动时事件里的窗口坐标可能还是移动前的，用实时位置才不抖。

use aureole::{FrameClockKind, WindowHandle, current_window};

use crate::controller::Dock;
use crate::model::DockRect;

/// 停靠交互涉及的窗口载体：主工作台所在窗口，或某个独立系统窗口（按 [`PopoutWindow::id`](crate::PopoutWindow::id) 索引）。
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Surface {
    /// 主工作台所在窗口。
    Main,
    /// 独立系统窗口（携带窗口 ID）。
    Popout(String),
}

impl Dock {
    pub(crate) fn surface_window(&self, surface: &Surface) -> Option<WindowHandle> {
        match surface {
            Surface::Main => (*self.inner.main_window.borrow()).or_else(current_window),
            Surface::Popout(wid) => self.popout_window(wid),
        }
    }

    /// 当前平台是否支持「拖出窗口外立刻生成跟手独立窗并实时跨窗吸附」：
    /// Wayland 无法读写全局窗口坐标也不提供跨窗 Z 序/隐身，返回 `false` 走「预览提示 + 松手弹出」降级路径；
    /// 无头测试环境按 `aureole::capabilities().supports_pointer_position` 判断（`Platform::Linux` 走降级路径）。
    pub(crate) fn supports_live_popout_drag(&self) -> bool {
        let caps = aureole::capabilities();
        if caps.frame_clock == FrameClockKind::SurfaceFrame {
            return false;
        }
        if let Some(handle) = self.surface_window(&Surface::Main) {
            handle.content_position().is_some()
        } else {
            caps.supports_pointer_position
        }
    }

    /// 窗口此刻是否已最小化：最小化的窗口在拖拽中既不作为停靠落点，也不得被不抢焦点置前拉出。
    pub(crate) fn is_surface_minimized(&self, surface: &Surface) -> bool {
        self.surface_window(surface).is_some_and(WindowHandle::is_minimized)
    }

    /// 所有未最小化的停靠窗口，按屏幕上从前到后的叠放顺序排列（排除 `except_window`）。
    /// 真实窗口环境直接读取 `aureole::windows()` 的系统实时前后次序；无头测试环境优先使用测试覆盖序，
    /// 未覆盖时默认最新弹出的独立窗口在前、主窗口在后。
    /// 仅包含仍在当前布局中的独立窗口，避免刚收回、等待本帧批处理结束才关闭的临时窗口残留命中。
    pub(crate) fn ordered_surfaces(&self, except_window: Option<&str>) -> Vec<Surface> {
        let active_popouts: Vec<String> = self.inner.state.with_untracked(|s| s.popouts.iter().map(|p| p.id.clone()).collect());
        let mut out = Vec::new();
        let mut push = |surface: Surface| {
            if let Surface::Popout(wid) = &surface
                && (Some(wid.as_str()) == except_window || !active_popouts.iter().any(|id| id == wid))
            {
                return;
            }
            if self.is_surface_minimized(&surface) || out.contains(&surface) {
                return;
            }
            out.push(surface);
        };

        let os_windows = aureole::windows();
        if !os_windows.is_empty() {
            let main = self.surface_window(&Surface::Main);
            let popouts = self.inner.popout_windows.borrow();
            for handle in os_windows {
                if main == Some(handle) {
                    push(Surface::Main);
                } else if let Some((wid, _)) = popouts.iter().find(|(_, h)| **h == handle) {
                    push(Surface::Popout(wid.clone()));
                }
            }
            drop(popouts);
            return out;
        }

        for wid in active_popouts.iter().rev() {
            push(Surface::Popout(wid.clone()));
        }
        push(Surface::Main);
        out
    }

    /// 窗口内容区大小（逻辑像素）。
    pub(crate) fn surface_size(&self, surface: &Surface) -> [f32; 2] {
        match surface {
            Surface::Main => {
                let [mw, mh] = self.inner.main_size.get();
                if mw > 0.0 && mh > 0.0 {
                    [mw, mh]
                } else {
                    let root = self.inner.root_bounds.get_untracked();
                    [root.right(), root.bottom()]
                }
            }
            Surface::Popout(wid) => {
                if let Some(handle) = self.popout_window(wid) {
                    handle.size()
                } else {
                    let b = self.popout_bounds_of(wid);
                    [b.width, b.height]
                }
            }
        }
    }

    /// 屏幕坐标是否落在该窗口（含系统标题栏）的视觉范围内：用来按前后顺序遮挡盖在后面的窗口。
    pub(crate) fn surface_contains(&self, surface: &Surface, screen: [f32; 2]) -> bool {
        let [w, h] = self.surface_size(surface);
        if w <= 0.0 || h <= 0.0 {
            return false;
        }
        let p = self.screen_to_surface(surface, screen);
        let chrome = self.chrome_offset(self.surface_window(surface));
        p[0] >= -chrome[0] && p[0] <= w + chrome[0] && p[1] >= -chrome[1] && p[1] <= h
    }

    /// 屏幕坐标是否超出该窗口（含系统标题栏）视觉范围超过 `margin`：与 [`Self::surface_contains`] 几何互补，
    /// 保证系统标题栏高度大于 `margin` 时也绝不会出现"既算在窗内收回又算在窗外撕出"的震荡。
    pub(crate) fn outside_surface(&self, surface: &Surface, screen: [f32; 2], margin: f32) -> bool {
        let [w, h] = self.surface_size(surface);
        if w <= 0.0 || h <= 0.0 {
            return false;
        }
        let m = margin.max(0.0);
        let p = self.screen_to_surface(surface, screen);
        let chrome = self.chrome_offset(self.surface_window(surface));
        p[0] < -chrome[0] - m || p[0] > w + chrome[0] + m || p[1] < -chrome[1] - m || p[1] > h + m
    }

    /// 该窗口此刻在所有停靠窗口的系统叠放顺序里是否已经排在最前面（排除应用里其他非停靠置顶窗干扰；
    /// 无头测试未覆盖窗口序时按 `true` 处理，依赖状态机自己的 `raised` 记录）。
    pub(crate) fn is_surface_frontmost(&self, surface: &Surface) -> bool {
        if aureole::windows().is_empty() {
            return true;
        }
        self.ordered_surfaces(None).first() == Some(surface)
    }

    /// 窗口内容区左上角在屏幕上的位置。
    pub(crate) fn surface_origin(&self, surface: &Surface) -> [f32; 2] {
        if *surface == Surface::Main
            && let Some(origin) = self.inner.main_window_origin_override.get()
        {
            return origin;
        }
        let handle = self.surface_window(surface);
        if let Some(origin) = handle.and_then(WindowHandle::content_position) {
            return origin;
        }
        match surface {
            Surface::Main => handle.map_or([0.0, 0.0], WindowHandle::position),
            Surface::Popout(wid) => self
                .inner
                .state
                .with_untracked(|s| s.popouts.iter().find(|p| &p.id == wid).map(|p| [p.rect.x, p.rect.y]))
                .unwrap_or([0.0, 0.0]),
        }
    }

    /// 指针此刻在屏幕上的位置：`window_pos` 是事件里手势所在窗口的坐标，能问到实时位置时以实时的为准。
    pub(crate) fn cursor_screen(&self, gesture: &Surface, window_pos: [f32; 2]) -> [f32; 2] {
        let live = if self.inner.main_window_origin_override.get().is_some() {
            None
        } else {
            self.surface_window(gesture).and_then(WindowHandle::pointer_position)
        };
        let origin = self.surface_origin(gesture);
        let p = live.unwrap_or(window_pos);
        [origin[0] + p[0], origin[1] + p[1]]
    }

    /// 屏幕坐标换到某个窗口的窗口坐标。
    pub(crate) fn screen_to_surface(&self, surface: &Surface, screen: [f32; 2]) -> [f32; 2] {
        let origin = self.surface_origin(surface);
        [screen[0] - origin[0], screen[1] - origin[1]]
    }

    /// 窗口外框左上角到内容区左上角的偏移（系统标题栏的高度）：还没建好的窗口按主窗口的算，样式相同。
    fn chrome_offset(&self, handle: Option<WindowHandle>) -> [f32; 2] {
        let of = |h: WindowHandle| h.content_position().map(|c| [c[0] - h.position()[0], c[1] - h.position()[1]]);
        handle
            .and_then(of)
            .or_else(|| self.surface_window(&Surface::Main).and_then(of))
            .unwrap_or([0.0, 0.0])
    }

    /// 内容区左上角要放在屏幕 `content` 处时，窗口外框（[`aureole::Window::position`] 用的那个点）的位置。
    pub(crate) fn outer_for_content(&self, window_id: &str, content: [f32; 2]) -> [f32; 2] {
        let chrome = self.chrome_offset(self.popout_window(window_id));
        [content[0] - chrome[0], content[1] - chrome[1]]
    }

    /// 把独立窗口移到外框左上角 `outer`。
    pub(crate) fn move_popout_window(&self, window_id: &str, outer: [f32; 2]) {
        if let Some(handle) = self.popout_window(window_id) {
            handle.set_position(outer[0], outer[1]);
        }
    }

    /// 暂时藏起（或重新显示）独立窗口：拖到别的窗口的落点上时它消失，窗口还在原处、照常收到这次拖动的事件。
    pub(crate) fn cloak_popout_window(&self, window_id: &str, cloaked: bool) {
        if let Some(handle) = self.popout_window(window_id) {
            handle.set_cloaked(cloaked);
        }
    }

    /// 把窗口不抢焦点地放到最前面：指针停在它的落点上时盖住被拖着的窗口，预览不被挡；被拖的窗口一直留在屏幕上，
    /// 按下鼠标的窗口照常收到之后的移动和松手（挪到屏幕外的话系统可能不再把松手交给它，拖动就收不了尾）。
    /// 已最小化的窗口绝不置前，避免把最小化的主窗口或独立窗口重新拉出屏幕。
    pub(crate) fn raise_surface(&self, surface: &Surface) {
        if self.is_surface_minimized(surface) {
            return;
        }
        if let Some(handle) = self.surface_window(surface) {
            handle.raise();
        }
    }
}

/// 以屏幕上的点为内容区左上角、`size` 为大小的独立窗口矩形（外框坐标，存进布局）。
pub(crate) fn popout_rect_at(dock: &Dock, window_id: &str, content: [f32; 2], size: [f32; 2]) -> DockRect {
    let outer = dock.outer_for_content(window_id, content);
    DockRect::new(outer[0], outer[1], size[0], size[1])
}
