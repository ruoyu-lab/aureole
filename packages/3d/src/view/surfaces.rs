//! 贴在 3D 表面上的 2D 界面（[`crate::Viewport3D::ui_surface`]）：射线打到哪个表面、换算成它的 UV，
//! 指针悬停、按下、拖动、滚轮都转给那块界面。
//!
//! 键盘：点到哪块界面，哪块得到键盘焦点（点到别处、视口失去焦点、在界面里没人处理的 Esc 时失去），
//! 视口收到的按键先给它；里面的输入框要文字输入时视口替它接系统的输入法（[`SurfaceKeyboard`]），
//! 候选框放在插入点投到屏幕上的位置。

use std::cell::Cell;
use std::ops::Range;
use std::rc::Rc;

use aureole::gpu::{GpuSurfaceHandle, SurfaceTextInput, UiTexture};
use aureole::{Cursor, ImePurpose, MouseButton, Rect};

use crate::camera::OrbitCamera;
use crate::math::{Ray, Vec2};
use crate::scene::{NodeId, Scene3D};

pub(crate) struct Surfaces {
    list: Vec<(NodeId, UiTexture)>,
    /// 指针正停在哪块上（换到别的块或离开时给原来那块发离开）
    hovered: Cell<Option<usize>>,
    /// 哪块有键盘焦点
    focused: Cell<Option<usize>>,
}

impl Surfaces {
    pub(crate) fn new(list: Vec<(NodeId, UiTexture)>) -> Self {
        Self { list, hovered: Cell::new(None), focused: Cell::new(None) }
    }

    /// 把键盘焦点给第 `idx` 块（`None` 是谁都不给）。返回界面要不要重画
    pub(crate) fn focus(&self, idx: Option<usize>) -> bool {
        let old = self.focused.replace(idx);
        if old == idx {
            return false;
        }
        let mut changed = false;
        if let Some(old) = old {
            changed |= self.list[old].1.set_focused(false);
        }
        if let Some(new) = idx {
            changed |= self.list[new].1.set_focused(true);
        }
        changed
    }

    /// 有键盘焦点的那块
    pub(crate) fn focused(&self) -> Option<&UiTexture> {
        self.focused.get().map(|i| &self.list[i].1)
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.list.is_empty()
    }

    /// 射线打到的第一个物体是某块界面时，返回它和打到的 UV（被别的物体挡住时不算）
    pub(crate) fn hit(&self, scene: &Scene3D, ray: Ray) -> Option<(usize, [f32; 2])> {
        if self.list.is_empty() {
            return None;
        }
        let hit = scene.pick_ray(ray)?;
        let idx = self.list.iter().position(|(node, _)| *node == hit.node)?;
        Some((idx, hit.uv.to_array()))
    }

    /// 打到这块界面时的 UV（拖动时指针移出表面就沿用上一次的）
    pub(crate) fn uv_on(&self, scene: &Scene3D, ray: Ray, idx: usize) -> Option<[f32; 2]> {
        scene.pick_ray(ray).filter(|hit| hit.node == self.list[idx].0).map(|hit| hit.uv.to_array())
    }

    /// 指针移到第 `idx` 块的 `uv` 上：换了块就先给原来那块发离开。返回界面要不要重画
    pub(crate) fn hover(&self, idx: usize, uv: [f32; 2]) -> bool {
        let mut changed = false;
        if let Some(old) = self.hovered.replace(Some(idx))
            && old != idx
        {
            changed |= self.list[old].1.pointer_leave();
        }
        changed |= self.list[idx].1.pointer_move(uv);
        changed || self.list[idx].1.is_animating()
    }

    /// 指针离开所有界面。返回要不要重画
    pub(crate) fn leave(&self) -> bool {
        match self.hovered.take() {
            Some(old) => self.list[old].1.pointer_leave() || self.list[old].1.is_animating(),
            None => false,
        }
    }

    /// 在第 `idx` 块上按下：左键按下时它先得到键盘焦点（里面的输入框按下就能打字）
    pub(crate) fn press(&self, idx: usize, uv: [f32; 2], button: MouseButton) {
        if button == MouseButton::Left {
            self.focus(Some(idx));
        }
        self.hover(idx, uv);
        let _ = self.list[idx].1.pointer_down(uv, button);
    }

    pub(crate) fn drag(&self, idx: usize, uv: [f32; 2]) {
        let _ = self.list[idx].1.pointer_move(uv);
    }

    pub(crate) fn release(&self, idx: usize, uv: [f32; 2], button: MouseButton) {
        let _ = self.list[idx].1.pointer_up(uv, button);
    }

    /// 拖动被打断：松开按键、离开
    pub(crate) fn cancel(&self, idx: usize, uv: [f32; 2], button: MouseButton) {
        let _ = self.list[idx].1.pointer_up(uv, button);
        let _ = self.list[idx].1.pointer_leave();
        self.hovered.set(None);
    }

    pub(crate) fn wheel(&self, idx: usize, uv: [f32; 2], dx: f32, dy: f32) {
        let _ = self.list[idx].1.wheel(uv, dx, dy);
    }

    pub(crate) fn cursor(&self, idx: usize) -> Cursor {
        self.list[idx].1.cursor()
    }

    /// 每帧前让各块界面跟上自己的信号；有块在播动画时返回 `true`
    pub(crate) fn sync(&self) -> bool {
        let mut animating = false;
        for (_, ui) in &self.list {
            let _ = ui.sync();
            animating |= ui.is_animating();
        }
        animating
    }
}

/// 视口替有焦点的那块界面接系统的输入法：里面的输入框有焦点时视口是文字输入目标，
/// 预编辑和提交转进去，插入点从界面坐标换算到表面上、再投到视口上
pub(crate) struct SurfaceKeyboard {
    pub(crate) surfaces: Rc<Surfaces>,
    pub(crate) scene: Scene3D,
    pub(crate) camera: OrbitCamera,
    pub(crate) handle: GpuSurfaceHandle,
}

impl SurfaceKeyboard {
    fn focused(&self) -> Option<(NodeId, &UiTexture)> {
        let i = self.surfaces.focused.get()?;
        let (node, ui) = &self.surfaces.list[i];
        Some((*node, ui))
    }

    /// 界面坐标里的一点投到视口上（逻辑像素）：界面坐标 → UV → 表面上的世界坐标 → 屏幕
    fn project(&self, node: NodeId, ui: &UiTexture, point: [f32; 2]) -> Option<[f32; 2]> {
        let [w, h] = ui.logical_size();
        let uv = Vec2::new(point[0] / w.max(1.0), point[1] / h.max(1.0));
        let world = self.scene.query().point_at_uv(node, uv)?;
        let size = self.handle.logical_size();
        self.camera.snapshot().world_to_screen(world, size).map(|p| [p.x, p.y])
    }
}

impl SurfaceTextInput for SurfaceKeyboard {
    fn wants_text_input(&self) -> bool {
        self.focused().is_some_and(|(_, ui)| ui.ime_request().is_some())
    }

    fn caret_area(&self) -> Rect {
        let empty = Rect { x: 0.0, y: 0.0, width: 0.0, height: 0.0 };
        let Some((node, ui)) = self.focused() else { return empty };
        let Some(request) = ui.ime_request() else { return empty };
        let a = request.area;
        // 表面可能是斜的、弯的：四个角都投过去，取外接的矩形
        let corners = [[a.x, a.y], [a.x + a.width, a.y], [a.x, a.y + a.height], [a.x + a.width, a.y + a.height]];
        let projected: Vec<[f32; 2]> = corners.iter().filter_map(|&c| self.project(node, ui, c)).collect();
        if projected.is_empty() {
            return empty;
        }
        let (mut min, mut max) = ([f32::INFINITY; 2], [f32::NEG_INFINITY; 2]);
        for p in &projected {
            min = [min[0].min(p[0]), min[1].min(p[1])];
            max = [max[0].max(p[0]), max[1].max(p[1])];
        }
        Rect { x: min[0], y: min[1], width: max[0] - min[0], height: max[1] - min[1] }
    }

    fn purpose(&self) -> ImePurpose {
        self.focused().and_then(|(_, ui)| ui.ime_request()).map_or(ImePurpose::Normal, |r| r.purpose)
    }

    fn set_preedit(&self, text: &str, cursor: Option<Range<usize>>) {
        if let Some((_, ui)) = self.focused() {
            let _ = ui.ime_preedit(text, cursor);
            self.handle.request_redraw();
        }
    }

    fn commit(&self, text: &str) {
        if let Some((_, ui)) = self.focused() {
            let _ = ui.ime_commit(text);
            self.handle.request_redraw();
        }
    }

    fn cancel_composition(&self) {
        self.set_preedit("", None);
    }
}
