//! 视口里的交互工具：变换手柄、测量、吸附、画线……指针事件先按顺序问工具，没有工具要时才交给相机。
//!
//! 官方的变换手柄（[`crate::GizmoState`]）就是一个工具；应用要做测量、吸附这类交互时实现 [`ViewportTool`]，
//! 用 [`crate::Viewport3D::tool`] 挂上去即可，不用改视口的代码。

use std::cell::Cell;

use aureole::{Cursor, KeyEvent, Modifiers};

use crate::camera::Camera3D;
use crate::math::{Aabb, Ray, Vec2};
use crate::scene::{PickHit, Scene3D};

/// 传给工具的一次指针事件
pub struct ToolContext<'a> {
    /// 视口看着的场景
    pub scene: &'a Scene3D,
    /// 这一刻的相机
    pub camera: &'a Camera3D,
    /// 从相机穿过指针的世界空间射线
    pub ray: Ray,
    /// 指针在视口里的逻辑坐标（左上角为原点）
    pub position: Vec2,
    /// 视口的逻辑尺寸
    pub viewport_size: [f32; 2],
    /// 按着的修饰键
    pub modifiers: Modifiers,
    redraw: &'a Cell<bool>,
}

impl<'a> ToolContext<'a> {
    pub(crate) fn new(
        scene: &'a Scene3D,
        camera: &'a Camera3D,
        position: Vec2,
        viewport_size: [f32; 2],
        modifiers: Modifiers,
        redraw: &'a Cell<bool>,
    ) -> Self {
        let ray = camera.screen_to_ray(position, viewport_size);
        Self { scene, camera, ray, position, viewport_size, modifiers, redraw }
    }

    /// 工具画的东西变了（手柄高亮、辅助线），视口要再画一帧
    pub fn request_redraw(&self) {
        self.redraw.set(true);
    }
}

/// 指针悬停时工具的回答
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hover {
    /// 不在这个工具上：问下一个工具，最后交给相机
    Pass,
    /// 在这个工具上：用这个光标，后面的工具和相机不再处理这次悬停
    Over(Cursor),
}

/// 视口里的一个交互工具。方法都有什么都不做的默认实现，只写要用的
pub trait ViewportTool: 'static {
    /// 可选的外部通知源。挂到视口时自动登记，卸载时解除。
    fn wake_source(&self) -> Option<&crate::ViewportWake> {
        None
    }

    /// 指针移动（没按住拖动时）
    fn hover(&self, cx: &ToolContext<'_>) -> Hover {
        let _ = cx;
        Hover::Pass
    }

    /// 按下左键：返回 `true` 表示接手这次拖拽（之后的移动、松开都交给它，相机不动）
    fn press(&self, cx: &ToolContext<'_>) -> bool {
        let _ = cx;
        false
    }

    /// 接手的拖拽里指针移动
    fn drag(&self, cx: &ToolContext<'_>) {
        let _ = cx;
    }

    /// 接手的拖拽松开
    fn release(&self, cx: &ToolContext<'_>) {
        let _ = cx;
    }

    /// 接手的拖拽被打断（窗口失焦、指针被别处抢走）
    fn cancel(&self) {}

    /// 单击（按下到松开没怎么动）：`hit` 是点到的物体，点空了是 `None`
    fn click(&self, cx: &ToolContext<'_>, hit: Option<PickHit>) {
        let _ = (cx, hit);
    }

    /// 按了 `Esc`：返回 `true` 表示用掉了（比如取消选中）
    fn escape(&self) -> bool {
        false
    }

    /// 视口聚焦时收到键盘按下事件：返回 `true` 表示用掉了（阻止后续工具与相机继续处理）
    fn key_down(&self, scene: &Scene3D, event: &KeyEvent) -> bool {
        let _ = (scene, event);
        false
    }

    /// 工具正在框选时返回当前屏幕选框 `[x, y, width, height]`（供视口复用选框外观显示）
    fn marquee(&self) -> Option<[f32; 4]> {
        None
    }

    /// 双击聚焦时想让相机看的范围（比如选中的物体）；`None` 时看整个场景
    fn focus_bounds(&self, scene: &Scene3D) -> Option<Aabb> {
        let _ = scene;
        None
    }
}
