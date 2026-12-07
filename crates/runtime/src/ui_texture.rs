//! 离屏可交互 2D 界面纹理宿主（[`UiTexture`]）：
//! 把任意完整的响应式 Aureole 2D 视图（按钮、开关、滑块、文本、滚动列表、主题样式与过渡动画）
//! 挂载在独立主线程宿主中，按需向 [`render::UiTextureTarget`] 提交显示列表与图集更新，
//! 供 3D 表面（或自定义 `gpu_surface`）零拷贝渲染并在 3D 射线命中 UV 时反向透传真实指针与滚轮交互；
//! 宿主再把键盘焦点、按键和输入法转进来（[`UiTexture::set_focused`]、[`UiTexture::key_down`]、[`UiTexture::ime_commit`]），
//! 里面的输入框就能打字、用输入法。

use std::cell::{Cell, RefCell};
use std::ops::Range;
use std::rc::Rc;

use aureole_core::host::{
    self, Compositor, DragOutRequest, HostWindow, RenderFrame, TreeUpdate, WindowHost, WindowTree,
};
use aureole_core::kinds::NextFrame;
use aureole_core::{
    Buttons, Color, Cursor, Ime, ImeRequest, InputEvent, InputKind, KeyEvent, KeyInput, MouseButton, PointerInput, Scope, View,
    WheelDelta, WheelInput,
};
use render::{LayerTransform, UiTextureTarget, Viewport};

struct OffscreenUiWindow {
    scale: f32,
    target: UiTextureTarget,
    compositor: RefCell<Compositor>,
    last_layers: RefCell<Vec<LayerTransform>>,
    cursor: Cell<Cursor>,
    committed: Cell<bool>,
    /// 里面有焦点的输入框要文字输入时：插入点区域（界面坐标）和用途
    ime: Cell<Option<ImeRequest>>,
}

impl HostWindow for OffscreenUiWindow {
    fn scale_factor(&self) -> f32 {
        self.scale
    }

    fn submit(&self, now: f64, frame: Option<RenderFrame>) {
        let mut compositor = self.compositor.borrow_mut();
        match frame {
            Some(RenderFrame { scene, layers, atlas, .. }) => {
                compositor.advance_scrolls(layers.time);
                let dl = if let Some(sc) = scene {
                    if sc.patch.is_none() {
                        compositor.set_layers(sc.layers);
                    }
                    Some(sc.list)
                } else {
                    None
                };
                compositor.apply(*layers);
                compositor.advance(now);
                let transforms = compositor.transforms();
                *self.last_layers.borrow_mut() = transforms.clone();
                self.target.commit_frame(dl, transforms, atlas);
                self.committed.set(true);
            }
            None => {
                compositor.advance_scrolls(now);
                compositor.advance(now);
                let transforms = compositor.transforms();
                let mut prev = self.last_layers.borrow_mut();
                if *prev != transforms {
                    *prev = transforms.clone();
                    self.target.commit_frame(None, transforms, Vec::new());
                    self.committed.set(true);
                }
            }
        }
    }

    fn set_ime(&self, request: Option<ImeRequest>) {
        self.ime.set(request);
    }

    fn set_cursor(&self, cursor: Cursor) {
        self.cursor.set(cursor);
    }

    fn accessibility(&self, _: TreeUpdate) {}

    fn begin_drag_out(&self, request: DragOutRequest) {
        request.result.set(Some(false));
    }

    fn focus_changed(&self, _: bool) {}
}

struct UiTextureInner {
    host: WindowHost<OffscreenUiWindow>,
    scope: Scope,
    target: UiTextureTarget,
    logical_size: Cell<[f32; 2]>,
    scale_factor: f32,
    buttons: Cell<Buttons>,
    hovered: Cell<bool>,
    focused: Cell<bool>,
    animating: Cell<bool>,
}

impl Drop for UiTextureInner {
    fn drop(&mut self) {
        self.scope.dispose();
    }
}

/// 可嵌入 3D 表面或自定义 GPU 着色器的真实可交互 2D 界面纹理（主线程句柄，可廉价 `Clone`）：
/// - 通过 [`Self::target`] 取出线程安全的 [`UiTextureTarget`] 绑定为 3D 材质贴图（零 CPU 像素拷贝）；
/// - 通过 [`Self::pointer_move`] / [`Self::pointer_down`] / [`Self::pointer_up`] / [`Self::wheel`]
///   把 3D 射线命中的归一化 UV 坐标直接透传给内部 2D 视图，原生支持悬停、点击、滑块拖动与滚轮滚动。
#[derive(Clone)]
pub struct UiTexture {
    inner: Rc<UiTextureInner>,
}

impl std::fmt::Debug for UiTexture {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("UiTexture")
            .field("logical_size", &self.logical_size())
            .field("revision", &self.revision())
            .finish()
    }
}

impl UiTexture {
    /// 挂载任意 Aureole 2D 视图为可交互 GPU 界面纹理：
    /// `logical_size` 为界面逻辑像素宽高，`scale_factor` 为渲染倍率（推荐 `2.0` 保证 3D 表面文字锐利），`clear` 为背景清屏色。
    pub fn new(logical_size: [f32; 2], scale_factor: f32, clear: Color, view: impl View) -> Self {
        let size = [logical_size[0].max(1.0), logical_size[1].max(1.0)];
        let scale = if scale_factor.is_finite() && scale_factor > 0.0 {
            scale_factor.clamp(0.5, 4.0)
        } else {
            1.0
        };
        let viewport = Viewport {
            width: ((size[0] * scale).round() as u32).max(1),
            height: ((size[1] * scale).round() as u32).max(1),
            scale_factor: scale,
        };
        let target = UiTextureTarget::new(viewport, clear);
        let tree = WindowTree::new(size);
        tree.set_scale(scale);
        let scope = Scope::new();
        scope.run(|| {
            tree.attach_metrics(None);
            tree.mount(view.into_element());
        });
        let win = OffscreenUiWindow {
            scale,
            target: target.clone(),
            compositor: RefCell::new(Compositor::new(Some(tree.handback()))),
            last_layers: RefCell::new(Vec::new()),
            cursor: Cell::new(Cursor::Default),
            committed: Cell::new(false),
            ime: Cell::new(None),
        };
        let host = WindowHost::new(tree, win);
        let this = Self {
            inner: Rc::new(UiTextureInner {
                host,
                scope,
                target,
                logical_size: Cell::new(size),
                scale_factor: scale,
                buttons: Cell::new(Buttons::empty()),
                hovered: Cell::new(false),
                focused: Cell::new(false),
                animating: Cell::new(false),
            }),
        };
        // 挂载后立即推进首帧，确保第一帧 3D 渲染立即可见完整 2D 界面
        this.sync();
        this
    }

    /// 获取可跨线程发送给渲染线程的 [`UiTextureTarget`] 句柄
    pub fn target(&self) -> UiTextureTarget {
        self.inner.target.clone()
    }

    /// 当前 2D 界面的逻辑像素尺寸 `[width, height]`
    pub fn logical_size(&self) -> [f32; 2] {
        self.inner.logical_size.get()
    }

    /// 当前内部界面建议的光标形状（悬停按钮/滑块时自动变为手型等）
    pub fn cursor(&self) -> Cursor {
        self.inner.host.window().cursor.get()
    }

    /// 已提交给 GPU 目标的单调版本号
    pub fn revision(&self) -> u64 {
        self.inner.target.revision()
    }

    /// 修改背景清屏色
    pub fn set_clear(&self, clear: Color) {
        self.inner.target.set_clear(clear);
    }

    /// 调整逻辑尺寸并重新布局
    pub fn resize(&self, logical_size: [f32; 2]) {
        let size = [logical_size[0].max(1.0), logical_size[1].max(1.0)];
        if (size[0] - self.inner.logical_size.get()[0]).abs() < 0.5
            && (size[1] - self.inner.logical_size.get()[1]).abs() < 0.5
        {
            return;
        }
        self.inner.logical_size.set(size);
        let scale = self.inner.scale_factor;
        self.inner.target.set_viewport(Viewport {
            width: ((size[0] * scale).round() as u32).max(1),
            height: ((size[1] * scale).round() as u32).max(1),
            scale_factor: scale,
        });
        let _ = self.input(InputEvent::new(
            host::clock::now_duration(),
            InputKind::Resize { size, scale_factor: scale },
        ));
    }

    /// 当前内部界面是否仍有进行中的过渡动画或滚动惯性（供宿主按刷新率继续驱动直至停稳）
    pub fn is_animating(&self) -> bool {
        self.inner.animating.get()
    }

    /// 推进一帧主线程布局与绘制；若本帧产出了新画面提交给 GPU，返回 `true`
    pub fn sync(&self) -> bool {
        self.inner.host.window().committed.set(false);
        let report = self.inner.host.frame(host::clock::now());
        self.inner.animating.set(report.next != NextFrame::Idle);
        self.inner.host.window().committed.get()
    }

    /// 投递原始 [`InputEvent`] 并立即同步界面帧
    pub fn input(&self, event: InputEvent) -> bool {
        let handled = self.inner.host.input(event);
        self.sync();
        handled
    }

    fn uv_to_logical(&self, uv: [f32; 2]) -> [f32; 2] {
        let [w, h] = self.inner.logical_size.get();
        [uv[0].clamp(0.0, 1.0) * w, uv[1].clamp(0.0, 1.0) * h]
    }

    /// 将 3D 表面命中的归一化 UV（左上 `[0, 0]` → 右下 `[1, 1]`）作为指针移动投递给内部 2D 界面
    pub fn pointer_move(&self, uv: [f32; 2]) -> bool {
        let pos = self.uv_to_logical(uv);
        let now = host::clock::now_duration();
        let btns = self.inner.buttons.get();
        if !self.inner.hovered.replace(true) {
            let enter = PointerInput::mouse(Some(pos)).buttons(btns);
            let _ = self.inner.host.input(InputEvent::new(now, InputKind::PointerEnter(enter)));
        }
        let mv = PointerInput::mouse(Some(pos)).buttons(btns);
        let _ = self.inner.host.input(InputEvent::new(now, InputKind::PointerMove(mv)));
        self.sync()
    }

    /// 在 3D 表面 UV 处按下鼠标键
    pub fn pointer_down(&self, uv: [f32; 2], button: MouseButton) -> bool {
        let pos = self.uv_to_logical(uv);
        let now = host::clock::now_duration();
        let mut btns = self.inner.buttons.get();
        if !self.inner.hovered.replace(true) {
            let _ = self
                .inner
                .host
                .input(InputEvent::new(now, InputKind::PointerEnter(PointerInput::mouse(Some(pos)).buttons(btns))));
        }
        let _ = self
            .inner
            .host
            .input(InputEvent::new(now, InputKind::PointerMove(PointerInput::mouse(Some(pos)).buttons(btns))));
        btns.insert(Buttons::from_button(button));
        self.inner.buttons.set(btns);
        let down = PointerInput::mouse(Some(pos)).button(button).buttons(btns);
        let _ = self.inner.host.input(InputEvent::new(now, InputKind::PointerDown(down)));
        self.sync()
    }

    /// 在 3D 表面 UV 处松开鼠标键
    pub fn pointer_up(&self, uv: [f32; 2], button: MouseButton) -> bool {
        let pos = self.uv_to_logical(uv);
        let now = host::clock::now_duration();
        let mut btns = self.inner.buttons.get();
        btns.remove(Buttons::from_button(button));
        self.inner.buttons.set(btns);
        let up = PointerInput::mouse(Some(pos)).button(button).buttons(btns);
        let _ = self.inner.host.input(InputEvent::new(now, InputKind::PointerUp(up)));
        self.sync()
    }

    /// 指针离开 3D 界面表面，自动清除悬停高亮状态
    pub fn pointer_leave(&self) -> bool {
        if !self.inner.hovered.replace(false) {
            return false;
        }
        let now = host::clock::now_duration();
        let leave = PointerInput::mouse(None).buttons(self.inner.buttons.get());
        let _ = self.inner.host.input(InputEvent::new(now, InputKind::PointerLeave(leave)));
        self.sync()
    }

    /// 在 3D 表面 UV 处转发滚轮/触控板滚动（逻辑像素位移）
    pub fn wheel(&self, uv: [f32; 2], dx: f32, dy: f32) -> bool {
        let pos = self.uv_to_logical(uv);
        let now = host::clock::now_duration();
        let wheel = WheelInput::new(WheelDelta::Pixels([dx, dy]), Some(pos));
        let _ = self.inner.host.input(InputEvent::new(now, InputKind::Wheel(wheel)));
        self.sync()
    }

    /// 界面得到（`true`）、失去键盘焦点。贴在三维表面上时：点到这块界面时得到，点到别处、外面的视口失去焦点时失去；
    /// 失去时里面正在组的字放弃、按着的键松开。一开始没有焦点。返回界面要不要重画
    pub fn set_focused(&self, focused: bool) -> bool {
        if self.inner.focused.replace(focused) == focused {
            return false;
        }
        let _ = self.inner.host.input(InputEvent::new(host::clock::now_duration(), InputKind::WindowFocus(focused)));
        self.sync()
    }

    /// 界面有没有键盘焦点（[`Self::set_focused`]）
    pub fn is_focused(&self) -> bool {
        self.inner.focused.get()
    }

    /// 按下一个键（外面的元素收到的按键原样转进来）。返回里面有没有处理：没处理的（比如应用的快捷键）留给外面。
    /// 输入法正在组字时的按键（[`KeyEvent::composing`]）是给输入法的，不用转
    pub fn key_down(&self, event: &KeyEvent) -> bool {
        let handled = self.inner.host.input(InputEvent::new(host::clock::now_duration(), InputKind::KeyDown(key_input(event))));
        self.sync();
        handled
    }

    /// 松开一个键。返回里面有没有处理
    pub fn key_up(&self, event: &KeyEvent) -> bool {
        let handled = self.inner.host.input(InputEvent::new(host::clock::now_duration(), InputKind::KeyUp(key_input(event))));
        self.sync();
        handled
    }

    /// 输入法的预编辑文字（例如拼音 "ni"）和其中的插入点（字节范围）；空文字是清掉预编辑（放弃组字）。返回界面要不要重画
    pub fn ime_preedit(&self, text: &str, cursor: Option<Range<usize>>) -> bool {
        let ime = Ime::Preedit(text.to_owned(), cursor.map(|r| (r.start, r.end)));
        let _ = self.inner.host.input(InputEvent::new(host::clock::now_duration(), InputKind::Ime(ime)));
        self.sync()
    }

    /// 输入法提交的文字（插入到里面有焦点的输入框）。返回界面要不要重画
    pub fn ime_commit(&self, text: &str) -> bool {
        let ime = Ime::Commit(text.to_owned());
        let _ = self.inner.host.input(InputEvent::new(host::clock::now_duration(), InputKind::Ime(ime)));
        self.sync()
    }

    /// 里面有焦点的输入框要文字输入时：插入点（组字时是预编辑文字）的区域（界面的逻辑坐标）和用途。
    /// 宿主据此打开系统的输入法、把候选框放到插入点旁边；没有要文字输入的时是 `None`
    pub fn ime_request(&self) -> Option<ImeRequest> {
        if !self.inner.focused.get() {
            return None;
        }
        self.inner.host.window().ime.get()
    }
}

/// 外面元素收到的按键换成给里面界面的输入
fn key_input(event: &KeyEvent) -> KeyInput {
    let mut input = KeyInput::new(event.key.clone(), event.modifiers).base(event.base.clone()).repeated(event.repeated);
    if let Some(physical) = event.physical.clone() {
        input = input.physical(physical);
    }
    if let Some(text) = event.text.as_deref() {
        input = input.text(text);
    }
    input
}
