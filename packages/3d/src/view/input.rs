//! 视口的指针、键盘、滚轮、捏合：先问工具（[`ViewportTool`]），再问贴在表面上的 2D 界面，最后是框选和相机。
//!
//! 一个视口一份 [`ViewportInput`]，各个事件回调共用它（以前每个回调各自克隆一套状态）。

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use aureole::gpu::GpuSurfaceHandle;
use aureole::prelude::*;
use aureole::{Builtin, Key, Modifiers, NamedKey, Prop};

use crate::camera::{CameraMode, OrbitCamera};
use crate::math::{Aabb, Vec2};
use crate::picking::PickItem;
use crate::scene::{PickHit, Scene3D};
use crate::view::fly_keys::FlyKeyState;
use crate::view::surfaces::Surfaces;
use crate::view::tool::{Hover, ToolContext, ViewportTool};

pub(crate) type PickHandler = Box<dyn Fn(Option<PickHit>)>;
pub(crate) type BoxSelectHandler = Box<dyn Fn(Vec<PickItem>)>;

/// 按下以后在做什么
#[derive(Clone, Copy, Debug)]
enum Drag {
    None,
    /// 左键拖动转相机；没怎么动就松开算单击（拾取、双击聚焦）
    Orbit { last_win: [f32; 2], start_local: [f32; 2], moved_sq: f32, clicks: u32 },
    Pan { last_win: [f32; 2] },
    FlyLook { last_win: [f32; 2] },
    /// 第几个工具接手了这次拖拽
    Tool(usize),
    BoxSelect { start_local: [f32; 2], cur_local: [f32; 2] },
    /// 在第几块 2D 界面上按下的
    Surface { idx: usize, button: MouseButton, last_uv: [f32; 2] },
}

/// 单击和拖动的分界：按下到松开移动不到 4 个逻辑像素算单击
const CLICK_SLOP_SQ: f32 = 16.0;
/// 拖动多远才开始转相机（避免单击时手抖转一下）
const ORBIT_START_SQ: f32 = 4.0;

pub(crate) struct ViewportInput {
    pub(crate) scene: Scene3D,
    pub(crate) camera: OrbitCamera,
    pub(crate) handle: GpuSurfaceHandle,
    pub(crate) tools: Vec<Rc<dyn ViewportTool>>,
    pub(crate) surfaces: Rc<Surfaces>,
    pub(crate) on_pick: Option<PickHandler>,
    pub(crate) on_box_select: Option<BoxSelectHandler>,
    pub(crate) box_mode: Prop<bool>,
    pub(crate) interactive: bool,
    pub(crate) pointer_lock_on_fly: bool,
    pub(crate) cursor: Signal<Cursor>,
    pub(crate) marquee: Signal<Option<[f32; 4]>>,
    drag: Cell<Drag>,
    fly_keys: RefCell<FlyKeyState>,
}

impl ViewportInput {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        scene: Scene3D,
        camera: OrbitCamera,
        handle: GpuSurfaceHandle,
        tools: Vec<Rc<dyn ViewportTool>>,
        surfaces: Rc<Surfaces>,
        on_pick: Option<PickHandler>,
        on_box_select: Option<BoxSelectHandler>,
        box_mode: Prop<bool>,
        interactive: bool,
        pointer_lock_on_fly: bool,
    ) -> Self {
        Self {
            scene,
            camera,
            handle,
            tools,
            surfaces,
            on_pick,
            on_box_select,
            box_mode,
            interactive,
            pointer_lock_on_fly,
            cursor: signal(Cursor::Grab),
            marquee: signal(None),
            drag: Cell::new(Drag::None),
            fly_keys: RefCell::new(FlyKeyState::default()),
        }
    }

    /// 视口有了尺寸才能算射线
    fn size(&self) -> Option<[f32; 2]> {
        let size = self.handle.logical_size();
        (size[0] > 1.0 && size[1] > 1.0).then_some(size)
    }

    /// 相机动了：连续出帧直到停稳
    pub(crate) fn wake_camera(&self) {
        self.handle.set_continuous(true);
        self.handle.request_redraw();
    }

    /// 在指针位置给工具建一次上下文；工具要重画时叫视口重画
    fn with_tool_cx<R>(&self, position: [f32; 2], modifiers: Modifiers, f: impl FnOnce(&ToolContext<'_>) -> R) -> Option<R> {
        let size = self.size()?;
        let camera = self.camera.snapshot();
        let redraw = Cell::new(false);
        let cx = ToolContext::new(&self.scene, &camera, Vec2::new(position[0], position[1]), size, modifiers, &redraw);
        let result = f(&cx);
        if redraw.get() {
            self.handle.request_redraw();
        }
        Some(result)
    }

    fn ray_at(&self, position: [f32; 2]) -> Option<crate::math::Ray> {
        let size = self.size()?;
        Some(self.camera.snapshot().screen_to_ray(Vec2::new(position[0], position[1]), size))
    }

    pub(crate) fn pointer_down(&self, e: &PointerEvent) {
        let Some(button) = e.button else { return };
        match button {
            MouseButton::Left => {
                e.capture_pointer();
                // 1. 工具（变换手柄等）
                let taken = self.with_tool_cx(e.position, e.modifiers, |cx| self.tools.iter().position(|t| t.press(cx))).flatten();
                if let Some(i) = taken {
                    self.blur_surfaces();
                    self.drag.set(Drag::Tool(i));
                    self.cursor.set_if_changed(Cursor::Grabbing);
                    return;
                }
                // 2. 贴在表面上的 2D 界面：按下、拖动交给界面，相机不动；它得到键盘焦点
                if let Some((idx, uv)) = self.ray_at(e.position).and_then(|ray| self.surfaces.hit(&self.scene, ray)) {
                    self.surfaces.press(idx, uv, button);
                    self.drag.set(Drag::Surface { idx, button, last_uv: uv });
                    self.cursor.set_if_changed(self.surfaces.cursor(idx));
                    self.handle.request_redraw();
                    return;
                }
                // 点到了界面以外：界面失去键盘焦点，按键回到视口
                self.blur_surfaces();
                // 3. 框选：开着框选模式，或者有框选回调时按住 Ctrl / Cmd
                let explicit_box = match &self.box_mode {
                    Prop::Static(v) => *v,
                    Prop::Dynamic(f) => f(),
                };
                let modifier_box = self.on_box_select.is_some() && (e.modifiers.contains(Modifiers::CONTROL) || e.modifiers.contains(Modifiers::SUPER));
                if explicit_box || modifier_box {
                    self.drag.set(Drag::BoxSelect { start_local: e.position, cur_local: e.position });
                    self.marquee.set(Some([e.position[0], e.position[1], 0.0, 0.0]));
                    self.cursor.set_if_changed(Cursor::Crosshair);
                    return;
                }
                let orbit = Drag::Orbit { last_win: e.window_position, start_local: e.position, moved_sq: 0.0, clicks: e.clicks };
                if !self.interactive {
                    // 不能转相机时也要认单击（拾取回调）
                    self.drag.set(orbit);
                    return;
                }
                // 4. 相机：Shift 平移、飞行时环视、平时转
                if e.modifiers.contains(Modifiers::SHIFT) {
                    self.drag.set(Drag::Pan { last_win: e.window_position });
                } else if self.camera.mode() == CameraMode::Fly {
                    if self.pointer_lock_on_fly
                        && let Some(win) = current_window()
                    {
                        win.set_cursor_locked(true);
                    }
                    self.drag.set(Drag::FlyLook { last_win: e.window_position });
                } else {
                    self.drag.set(orbit);
                }
                self.cursor.set_if_changed(Cursor::Grabbing);
            }
            MouseButton::Right if self.interactive => {
                e.capture_pointer();
                e.prevent_builtin(Builtin::CONTEXT_MENU);
                let drag = if self.camera.mode() == CameraMode::Fly {
                    Drag::FlyLook { last_win: e.window_position }
                } else {
                    Drag::Pan { last_win: e.window_position }
                };
                self.drag.set(drag);
                self.cursor.set_if_changed(Cursor::Grabbing);
            }
            MouseButton::Middle if self.interactive => {
                e.capture_pointer();
                self.drag.set(Drag::Pan { last_win: e.window_position });
                self.cursor.set_if_changed(Cursor::Grabbing);
            }
            _ => {}
        }
    }

    pub(crate) fn pointer_move(&self, e: &PointerEvent) {
        let mut drag = self.drag.get();
        match &mut drag {
            Drag::None => self.hover(e),
            Drag::Surface { idx, last_uv, .. } => {
                if let Some(uv) = self.ray_at(e.position).and_then(|ray| self.surfaces.uv_on(&self.scene, ray, *idx)) {
                    *last_uv = uv;
                }
                self.surfaces.drag(*idx, *last_uv);
                self.cursor.set_if_changed(self.surfaces.cursor(*idx));
                self.handle.request_redraw();
            }
            Drag::Tool(i) => {
                let tool = Rc::clone(&self.tools[*i]);
                self.with_tool_cx(e.position, e.modifiers, |cx| tool.drag(cx));
            }
            Drag::BoxSelect { start_local, cur_local } => {
                *cur_local = e.position;
                let x = start_local[0].min(cur_local[0]);
                let y = start_local[1].min(cur_local[1]);
                self.marquee.set(Some([x, y, (start_local[0] - cur_local[0]).abs(), (start_local[1] - cur_local[1]).abs()]));
            }
            Drag::Orbit { last_win, moved_sq, .. } => {
                let [dx, dy] = window_delta(last_win, e.window_position);
                *moved_sq += dx * dx + dy * dy;
                if self.interactive && *moved_sq >= ORBIT_START_SQ && (dx.abs() > 1e-4 || dy.abs() > 1e-4) {
                    self.camera.orbit(-dx * 0.0075, dy * 0.0075);
                    self.wake_camera();
                }
            }
            Drag::Pan { last_win } => {
                let [dx, dy] = window_delta(last_win, e.window_position);
                if dx.abs() > 1e-4 || dy.abs() > 1e-4 {
                    self.camera.pan(dx, dy);
                    self.wake_camera();
                }
            }
            Drag::FlyLook { last_win } => {
                let [dx, dy] = window_delta(last_win, e.window_position);
                if dx.abs() > 1e-4 || dy.abs() > 1e-4 {
                    self.camera.fly_look(-dx * 0.0052, dy * 0.0052);
                    self.wake_camera();
                }
            }
        }
        self.drag.set(drag);
    }

    /// 没按住时移动：工具优先，再看是不是停在某块 2D 界面上
    fn hover(&self, e: &PointerEvent) {
        let over_tool = self
            .with_tool_cx(e.position, e.modifiers, |cx| {
                self.tools.iter().find_map(|t| match t.hover(cx) {
                    Hover::Over(cursor) => Some(cursor),
                    Hover::Pass => None,
                })
            })
            .flatten();
        if let Some(cursor) = over_tool {
            if self.surfaces.leave() {
                self.handle.request_redraw();
            }
            self.cursor.set_if_changed(cursor);
            return;
        }
        if !self.surfaces.is_empty() {
            if let Some((idx, uv)) = self.ray_at(e.position).and_then(|ray| self.surfaces.hit(&self.scene, ray)) {
                if self.surfaces.hover(idx, uv) {
                    self.handle.request_redraw();
                }
                self.cursor.set_if_changed(self.surfaces.cursor(idx));
                return;
            }
            if self.surfaces.leave() {
                self.handle.request_redraw();
            }
        }
        self.cursor.set_if_changed(Cursor::Grab);
    }

    pub(crate) fn pointer_up(&self, e: &PointerEvent) {
        let prev = self.drag.replace(Drag::None);
        self.cursor.set_if_changed(Cursor::Grab);
        match prev {
            Drag::Surface { idx, button, last_uv } => {
                let uv = self.ray_at(e.position).and_then(|ray| self.surfaces.uv_on(&self.scene, ray, idx)).unwrap_or(last_uv);
                self.surfaces.release(idx, uv, button);
                self.cursor.set_if_changed(self.surfaces.cursor(idx));
                self.handle.request_redraw();
            }
            Drag::Tool(i) => {
                let tool = Rc::clone(&self.tools[i]);
                self.with_tool_cx(e.position, e.modifiers, |cx| tool.release(cx));
            }
            Drag::BoxSelect { start_local, cur_local } => {
                self.marquee.set(None);
                let [dx, dy] = [cur_local[0] - start_local[0], cur_local[1] - start_local[1]];
                if dx * dx + dy * dy >= CLICK_SLOP_SQ
                    && let Some(cb) = &self.on_box_select
                    && let Some(size) = self.size()
                {
                    cb(self.scene.pick_box(&self.camera.snapshot(), size, start_local, cur_local));
                }
            }
            Drag::Orbit { start_local, moved_sq, clicks, .. } if moved_sq < CLICK_SLOP_SQ => {
                if self.interactive && clicks >= 2 {
                    self.focus();
                } else {
                    self.click(start_local, e.modifiers);
                }
            }
            _ => {}
        }
    }

    /// 双击：聚焦工具给的范围（比如选中的物体），没有就看整个场景
    fn focus(&self) {
        let bounds = self.tools.iter().find_map(|t| t.focus_bounds(&self.scene)).unwrap_or_else(|| self.scene.world_bounds());
        if bounds != Aabb::EMPTY && !bounds.is_empty() {
            self.camera.focus_bounds(bounds);
            self.wake_camera();
        }
    }

    /// 单击：拾取一次，交给各个工具和拾取回调
    fn click(&self, position: [f32; 2], modifiers: Modifiers) {
        let hit = self.with_tool_cx(position, modifiers, |cx| {
            let hit = self.scene.pick_ray(cx.ray);
            for tool in &self.tools {
                tool.click(cx, hit);
            }
            hit
        });
        if let (Some(hit), Some(cb)) = (hit, &self.on_pick) {
            cb(hit);
        }
    }

    pub(crate) fn pointer_cancel(&self) {
        let prev = self.drag.replace(Drag::None);
        self.marquee.set(None);
        self.cursor.set_if_changed(Cursor::Grab);
        match prev {
            Drag::Surface { idx, button, last_uv } => {
                self.surfaces.cancel(idx, last_uv, button);
                self.handle.request_redraw();
            }
            Drag::Tool(i) => {
                self.tools[i].cancel();
                self.handle.request_redraw();
            }
            _ => {}
        }
    }

    pub(crate) fn pointer_leave(&self) {
        if self.surfaces.leave() {
            self.handle.request_redraw();
        }
    }

    /// 贴在表面上的界面都失去键盘焦点（点到界面以外、视口失去焦点时）
    pub(crate) fn blur_surfaces(&self) {
        if self.surfaces.focus(None) {
            self.handle.request_redraw();
        }
    }

    pub(crate) fn key_down(&self, e: &KeyEvent) {
        // 有键盘焦点的界面先收：里面处理了就到此为止（外面的 Tab、回车激活这些内置行为也不做）；
        // 没处理的 Esc 让界面交出焦点，别的没处理的键照常给相机、工具（界面上点了按钮以后 WASD 照样飞）
        if let Some(ui) = self.surfaces.focused() {
            if e.composing {
                // 输入法正在组字：这个键是给输入法的
                return;
            }
            let handled = ui.key_down(e);
            self.handle.request_redraw();
            if handled {
                e.stop_propagation();
                e.prevent_builtin(Builtin::ALL);
                return;
            }
            if matches!(e.key, Key::Named(NamedKey::Escape)) {
                self.blur_surfaces();
                e.stop_propagation();
                e.prevent_builtin(Builtin::DISMISS);
                return;
            }
        }
        if matches!(e.key, Key::Named(NamedKey::Escape)) {
            // 先放开锁住的指针，再让工具取消（比如取消选中）
            if let Some(win) = current_window()
                && win.is_cursor_locked()
            {
                win.set_cursor_locked(false);
                return;
            }
            if self.tools.iter().any(|t| t.escape()) {
                self.handle.request_redraw();
            }
            return;
        }
        self.fly_key(e, true);
    }

    pub(crate) fn key_up(&self, e: &KeyEvent) {
        if let Some(ui) = self.surfaces.focused() {
            let _ = ui.key_up(e);
            self.handle.request_redraw();
        }
        self.fly_key(e, false);
    }

    fn fly_key(&self, e: &KeyEvent, down: bool) {
        if !self.interactive || self.camera.mode() != CameraMode::Fly {
            return;
        }
        let mut keys = self.fly_keys.borrow_mut();
        if keys.set_key(e, down) {
            let (forward, right, up, boost) = keys.axes();
            self.camera.set_fly_input(forward, right, up, boost);
            self.wake_camera();
        }
    }

    /// 滚轮：停在 2D 界面上时滚界面里的列表，否则缩放相机；都不让事件漏到外层页面
    pub(crate) fn wheel(&self, e: &WheelEvent) {
        if let Some((idx, uv)) = self.ray_at(e.position).and_then(|ray| self.surfaces.hit(&self.scene, ray)) {
            e.stop_propagation();
            e.prevent_builtin(Builtin::SCROLL);
            let [dx, dy] = match e.delta {
                WheelDelta::Lines([x, y]) => [x * 36.0, y * 36.0],
                WheelDelta::Pixels([x, y]) => [x, y],
            };
            self.surfaces.wheel(idx, uv, dx, dy);
            self.handle.request_redraw();
            return;
        }
        if !self.interactive {
            return;
        }
        e.stop_propagation();
        e.prevent_builtin(Builtin::SCROLL);
        let dy = match e.delta {
            WheelDelta::Lines([_, y]) => y * 1.1,
            WheelDelta::Pixels([_, y]) => y * 0.025,
        };
        if dy.abs() > 1e-4 {
            if self.camera.mode() == CameraMode::Fly {
                self.camera.fly_move(-dy * 0.9, 0.0, 0.0);
            } else {
                self.camera.zoom(dy);
            }
            self.wake_camera();
        }
    }

    pub(crate) fn pinch(&self, e: &PinchEvent) {
        match e.phase {
            GesturePhase::Start => e.claim_gesture(),
            GesturePhase::Move if e.delta.is_finite() && e.delta > 0.0 => {
                let zoom = (1.0 - e.delta) * 7.5;
                if zoom.abs() > 1e-4 {
                    self.camera.zoom(zoom);
                    self.wake_camera();
                }
            }
            _ => {}
        }
    }
}

/// 这次移动相对上次的窗口坐标差，顺便记下这次的位置
fn window_delta(last: &mut [f32; 2], now: [f32; 2]) -> [f32; 2] {
    let delta = [now[0] - last[0], now[1] - last[1]];
    *last = now;
    delta
}
