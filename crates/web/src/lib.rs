//! Aureole 的单窗口 WebAssembly 宿主。浏览器负责事件和定时唤醒，Rust 负责输入、布局、动画与绘制。
//! 使用示例见 examples/browser.rs 和 static/host.js。
mod bands;
pub use bands::BandRenderer;
mod dom;
mod gpu;
mod schedule;
#[cfg(feature = "playground")]
mod playground;
#[cfg(feature = "playground")]
pub use playground::preview_font;
use aureole_core::{host::*, testing::Source, *};
use cpu::{Region, Snapshot};
use scene::Viewport;
use schedule::{Path, Schedule};
use std::cell::{Cell, RefCell};
#[cfg(target_arch = "wasm32")]
use wasm_bindgen::prelude::*;

#[cfg(target_arch = "wasm32")]
#[wasm_bindgen]
extern "C" {
    /// 同步接收软件渲染结果的画布。像素切片只在 putPatch 调用期间有效。
    #[wasm_bindgen(typescript_type = "object")]
    pub type PatchSink;

    #[wasm_bindgen(method, catch, js_name = copyBands)]
    fn copy_bands(this: &PatchSink, pixels: &mut [u8]) -> Result<(), JsValue>;

    #[wasm_bindgen(method, catch, js_name = putPatch)]
    fn put_patch(
        this: &PatchSink,
        pixels: &[u8],
        x: u32,
        y: u32,
        width: u32,
        height: u32,
    ) -> Result<(), JsValue>;
}

/// Web 应用常用的核心视图、状态和基础控件。
pub mod prelude {
    pub use crate::WebWindow;
    pub use aureole_core::*;
    pub use controls::prelude::*;
}

struct Browser {
    bridge: dom::Bridge,
    scale: Cell<f32>,
    cursor: Cell<Cursor>,
    compositor: RefCell<Compositor>,
    renderer: RefCell<cpu::Renderer>,
    atlas: RefCell<Vec<scene::AtlasUpdate>>,
    dirty: Cell<bool>,
}
impl HostWindow for Browser {
    fn scale_factor(&self) -> f32 {
        self.scale.get()
    }
    fn set_cursor(&self, c: Cursor) {
        self.cursor.set(c)
    }
    fn set_ime(&self, ime: Option<ImeRequest>) {
        if self.bridge.ime.replace(ime) != ime {
            self.bridge.dirty.set(true);
        }
    }
    fn reset_ime(&self) {
        self.bridge.reset.set(true);
    }
    fn wants_text_input_state(&self) -> bool {
        self.bridge.active.get()
    }
    fn set_text_input_state(&self, state: Option<&TextInputState>, _client_changed: bool) {
        self.bridge.selection(state);
    }
    fn accessibility(&self, update: TreeUpdate) {
        self.bridge.updates.borrow_mut().push(update);
    }
    fn begin_drag_out(&self, r: DragOutRequest) {
        r.result.set(Some(false))
    }
    fn focus_changed(&self, _: bool) {}
    fn submit(&self, now: f64, frame: Option<RenderFrame>) {
        let mut compositor = self.compositor.borrow_mut();
        if let Some(frame) = frame {
            self.atlas.borrow_mut().extend(frame.atlas);
            compositor.advance_scrolls(frame.layers.time);
            if let Some(scene) = frame.scene.filter(|s| s.patch.is_none()) {
                compositor.set_layers(scene.layers);
            }
            compositor.apply(*frame.layers);
            self.dirty.set(true);
        } else if compositor.advance_scrolls(now) {
            self.dirty.set(true);
        }
        if compositor.advance(now) {
            self.dirty.set(true)
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Backend {
    Cpu,
    Gpu,
    Bands,
    Auto,
}

/// 一个 Canvas 对应的窗口。在同一个 wasm 模块中使用单一宿主。
#[cfg_attr(target_arch = "wasm32", wasm_bindgen)]
pub struct WebWindow {
    #[cfg(feature = "playground")]
    preview: Option<playground::Preview>,
    host: WindowHost<Browser>,
    source: Source,
    scope: Scope,
    viewport: Viewport,
    next: f64,
    previous: Option<Snapshot>,
    retained: Option<Vec<u8>>,
    backend: Option<Backend>,
    schedule: Schedule,
    bands_current: bool,
    patch_area: Region,
    profile: Option<(FrameStats, f64)>,
}

fn viewport(width: f32, height: f32, scale: f32) -> Result<Viewport, String> {
    if !(0.25..=8.).contains(&scale)
        || !width.is_finite()
        || !height.is_finite()
        || width <= 0.
        || height <= 0.
    {
        return Err("无效窗口尺寸".into());
    }
    let width = ((width * scale).round() as u32).max(1);
    let height = ((height * scale).round() as u32).max(1);
    if width.saturating_mul(height) > 16 * 1024 * 1024 {
        return Err("窗口超过 16M 像素".into());
    }
    Ok(Viewport {
        width,
        height,
        scale_factor: scale,
    })
}

impl WebWindow {
    /// 以逻辑像素为单位挂载根视图。在调用前用 font::load 注册应用字体。
    pub fn mount(
        width: f32,
        height: f32,
        scale: f32,
        build: impl FnOnce() -> Element,
    ) -> Result<Self, String> {
        dom::install_clipboard_backend();
        let viewport = viewport(width, height, scale)?;
        let scope = Scope::new();
        let tree = WindowTree::new([width, height]);
        tree.set_scale(scale);
        scope.run(|| {
            tree.attach_metrics(None);
            tree.mount(build());
        });
        let browser = Browser {
            bridge: dom::Bridge::default(),
            scale: Cell::new(scale),
            cursor: Cell::default(),
            compositor: RefCell::new(Compositor::new(Some(tree.handback()))),
            renderer: RefCell::default(),
            atlas: RefCell::default(),
            dirty: Cell::new(true),
        };
        Ok(Self {
            #[cfg(feature = "playground")]
            preview: None,
            host: WindowHost::new(tree, browser),
            source: Source::default(),
            scope,
            viewport,
            next: 0.,
            previous: None,
            retained: None,
            backend: None,
            schedule: Schedule::default(),
            bands_current: false,
            patch_area: Region::default(),
            profile: None,
        })
    }
    fn input(&self, kind: InputKind) -> bool {
        self.host
            .input(InputEvent::new(clock::now_duration(), kind))
    }
}
impl Drop for WebWindow {
    fn drop(&mut self) {
        self.scope.dispose()
    }
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen)]
impl WebWindow {
    /// 按浏览器的 CSS 尺寸和 devicePixelRatio 更新窗口。
    pub fn resize(&mut self, width: f32, height: f32, scale: f32) -> Result<(), String> {
        self.viewport = viewport(width, height, scale)?;
        self.retained = None;
        self.previous = None;
        self.schedule = Schedule::default();
        self.host.window().scale.set(scale);
        self.host.window().dirty.set(true);
        self.input(InputKind::Resize {
            size: [width, height],
            scale_factor: scale,
        });
        Ok(())
    }
    /// 物理像素宽。
    pub fn width(&self) -> u32 {
        self.viewport.width
    }
    /// 物理像素高。
    pub fn height(&self) -> u32 {
        self.viewport.height
    }
    /// 页面隐藏时丢弃可重建内容。保留窗口、图集和交互状态，恢复后补画完整画面。
    pub fn release_caches(&mut self) {
        self.retained = None;
        self.previous = None;
        self.schedule = Schedule::default();
        self.bands_current = false;
        let window = self.host.window();
        window.renderer.borrow_mut().release_caches();
        window.dirty.set(true);
        aureole_core::host::clear_image_cache();
    }

    /// 下一次唤醒的毫秒数，0 为下一帧，负数为空闲。
    pub fn delay(&self) -> f64 {
        self.next
    }
    /// 当前 CSS 指针。
    pub fn cursor(&self) -> String {
        match self.host.window().cursor.get() {
            Cursor::Pointer => "pointer",
            Cursor::Text => "text",
            Cursor::Grab => "grab",
            Cursor::Grabbing => "grabbing",
            Cursor::Crosshair => "crosshair",
            _ => "default",
        }
        .into()
    }
    /// 推进一帧，返回给 ImageData 的 RGBA8。画面没变时返回空数组。
    pub fn frame(&mut self) -> Result<Vec<u8>, String> {
        self.draw(false, Backend::Cpu)
    }

    /// 返回相对上一次绘制发生变化的矩形像素。首次、调整尺寸或无法局部更新时返回整帧。
    pub fn patch(&mut self) -> Result<Vec<u8>, String> {
        self.draw(true, Backend::Cpu)
    }

    /// 在当前调用内借用像素，省去返回 Vec 时 wasm-bindgen 的整块复制。
    /// 接收方只能同步读取，不得保留切片或从回调中再次进入 WASM。
    #[cfg(target_arch = "wasm32")]
    pub fn present_patch(&mut self, sink: &PatchSink) -> Result<usize, JsValue> {
        let pixels = self.patch()?;
        if !pixels.is_empty() {
            let area = self.patch_area;
            sink.put_patch(&pixels, area.left, area.top, area.width(), area.height())?;
        }
        let len = pixels.len();
        if self.patch_area == Region::full(self.viewport)
            && self
                .previous
                .as_ref()
                .is_some_and(|s| s.layers.len() > 1 && !s.list.clips.is_empty())
        {
            self.retained = Some(pixels);
        }
        Ok(len)
    }

    /// 自动调度仅推进一次窗口。局部或串行帧同步交给 sink，分块帧返回指令包。
    #[cfg(target_arch = "wasm32")]
    pub fn present_auto(
        &mut self,
        sink: &PatchSink,
        limit: u32,
        pool: u32,
    ) -> Result<Vec<u8>, JsValue> {
        self.schedule.limit = limit;
        self.schedule.pool = pool;
        let output = self.draw(true, Backend::Auto)?;
        if self.schedule.path == Path::Bands {
            return Ok(output);
        }
        for (r, bytes) in self.schedule.parts.drain(..) {
            sink.put_patch(&bytes, r.left, r.top, r.width(), r.height())?;
        }
        if !output.is_empty() {
            let area = self.patch_area;
            sink.put_patch(&output, area.left, area.top, area.width(), area.height())?;
            if area == Region::full(self.viewport) && self.can_retain() {
                self.retained = Some(output);
            }
        }
        Ok(Vec::new())
    }

    /// 分块完成后接收可滚动画面的底图，下帧可直接复用，避免重新推进和全屏重画。
    #[cfg(target_arch = "wasm32")]
    pub fn retain_bands(&mut self, sink: &PatchSink) -> Result<(), JsValue> {
        if self.schedule.path == Path::Bands && self.can_retain() {
            let mut pixels = self.retained.take().unwrap_or_default();
            pixels.resize(
                self.viewport.width as usize * self.viewport.height as usize * 4,
                0,
            );
            sink.copy_bands(&mut pixels)?;
            self.retained = Some(pixels);
        }
        Ok(())
    }

    /// 实际调度方式。0 静止，1 本地整帧，2 局部，3 滚动复用，4 并行。
    pub fn cpu_path(&self) -> u32 {
        self.schedule.path as u32
    }
    /// 本帧需要的分块线程数。
    pub fn band_count(&self) -> u32 {
        self.schedule.count
    }
    /// 提交后反馈真实耗时，包括线程间传输和写入画布的时间。
    pub fn report_cpu(&mut self, ms: f64, hit: bool) {
        self.schedule.feedback(ms, hit);
    }

    /// 最新一次更新的左边界，物理像素。
    pub fn patch_x(&self) -> u32 {
        self.patch_area.left
    }
    /// 最新一次更新的上边界，物理像素。
    pub fn patch_y(&self) -> u32 {
        self.patch_area.top
    }
    /// 最新一次更新的宽度，物理像素。
    pub fn patch_width(&self) -> u32 {
        self.patch_area.width()
    }
    /// 最新一次更新的高度，物理像素。
    pub fn patch_height(&self) -> u32 {
        self.patch_area.height()
    }

    /// 为 WebGPU 生成一帧二进制绘制命令。静止时为空；和 patch、frame 每帧三选一。
    pub fn gpu_frame(&mut self) -> Result<Vec<u8>, String> {
        self.draw(false, Backend::Gpu)
    }

    /// 按需记录最近一帧。关闭后不额外读时钟，也不保留历史。
    pub fn set_profiling(&mut self, enabled: bool) {
        self.profile = enabled.then(Default::default);
    }

    /// 最近一次推进的宿主、布局和生成显示列表的毫秒数，及各项工作计数。
    /// 与 static/frames.js 的读出顺序保持一致。仅在分析时跨 WASM 边界复制。
    pub fn frame_metrics(&self) -> Vec<f64> {
        let Some((stats, host_ms)) = self.profile else {
            return Vec::new();
        };
        vec![
            host_ms,
            stats.layout_time.as_secs_f64() * 1000.,
            stats.paint_time.as_secs_f64() * 1000.,
            f64::from(stats.laid_out),
            f64::from(stats.repainted),
            stats.quads as f64,
            stats.patched_quads as f64,
            stats.layers as f64,
            stats.animations as f64,
            stats.canvas_draws as f64,
        ]
    }

    /// 最近一次 CPU 绘制命中、未命中和当前缓存字节数。GPU 不使用该缓存。
    pub fn raster_stats(&self) -> Vec<u32> {
        let stats = self
            .schedule
            .totals
            .unwrap_or_else(|| self.host.window().renderer.borrow().cache_stats());
        vec![
            stats.hits as u32,
            stats.misses as u32,
            stats.bytes as u32,
            stats.repairs as u32,
        ]
    }

    /// 在主实例推进一帧，给所有分块发送同一份场景和图集增量。
    pub fn band_frame(&mut self) -> Result<Vec<u8>, String> {
        self.draw(false, Backend::Bands)
    }

    /// 用已编译的模块启动分块线程，不在每个线程中重新下载和编译。
    #[cfg(target_arch = "wasm32")]
    pub fn compiled_module(&self) -> JsValue {
        wasm_bindgen::module()
    }

    #[cfg(target_arch = "wasm32")]
    fn can_retain(&self) -> bool {
        self.previous.as_ref().is_some_and(|s| {
            s.layers.len() > 1 && !s.list.clips.is_empty() && s.list.groups.is_empty()
        })
    }

    fn draw(&mut self, partial: bool, backend: Backend) -> Result<Vec<u8>, String> {
        self.schedule.begin();
        self.patch_area = Region::default();
        run_ready_tasks();
        let (_, timer) = run_due_timers();
        let now = clock::now();
        let report = self.host.frame(now);
        if let Some(profile) = &mut self.profile {
            *profile = (report.stats, (clock::now() - now).max(0.) * 1000.);
        }
        let window = self.host.window();
        let comp = window.compositor.borrow();
        let mut wait = timer.map(|d| d.as_secs_f64());
        if let kinds::NextFrame::At(t) = report.next {
            let due = (t.as_secs_f64() - now).max(0.);
            wait = Some(wait.map_or(due, |s| s.min(due)));
        }
        self.next = if report.busy || comp.is_animating() {
            0.
        } else {
            wait.map_or(-1., |s| s * 1000.)
        };
        let initial = self.backend.is_none();
        let switched = self
            .backend
            .replace(backend)
            .is_some_and(|old| old != backend);
        if !window.dirty.replace(false) && !switched {
            return Ok(Vec::new());
        }
        let current = Snapshot {
            list: comp.with_group_changes(self.host.tree().display_list()),
            layers: comp.transforms(),
            background: theme::palette().background,
        };
        let mut updates = window.atlas.take();
        if switched {
            self.schedule.synced = false;
            // 设备丢失或切换后端时沿用当前视图和信号，仅重建新后端的纹理。
            self.previous = None;
            updates = self.host.tree().atlas_snapshot();
        }
        let old = self.previous.take();
        // 任意本地绘制都会改变 previous 的含义，下一次分块必须发完整几何。
        let was_banded = std::mem::take(&mut self.bands_current);
        let mut retained = self.retained.take();
        if backend == Backend::Bands {
            return bands::packet(&current, None, self.viewport, &updates);
        }
        if backend == Backend::Gpu {
            let (bytes, snapshot) = gpu::packet(
                current,
                old.as_ref(),
                self.viewport,
                comp.animation_time() as f32,
                &updates,
            )?;
            self.previous = Some(snapshot);
            return Ok(bytes);
        }
        let atlas = !updates.is_empty();
        window
            .renderer
            .borrow_mut()
            .apply_atlas(&updates)
            .map_err(|e| e.to_string())?;
        if partial
            && !atlas
            && let Some(previous) = &old
            && let Some(pixels) = current
                .reuse_scroll(
                    previous,
                    self.viewport,
                    &mut window.renderer.borrow_mut(),
                    &mut retained,
                )
                .map_err(|e| e.to_string())?
        {
            self.schedule.path = Path::Scroll;
            self.previous = Some(current);
            self.patch_area = Region::full(self.viewport);
            return Ok(pixels);
        }
        let full = Region::full(self.viewport);
        let mut pieces = Vec::new();
        let region = match (partial, &old) {
            (true, Some(previous)) if backend == Backend::Auto => {
                pieces = current.regions(previous, self.viewport, atlas);
                pieces.first().copied().unwrap_or_default()
            }
            (true, Some(previous)) => current.changes(previous, self.viewport, atlas),
            _ => full,
        };
        if backend == Backend::Auto {
            let multi = pieces.len() > 1;
            let stable_group = !atlas
                && !current.list.groups.is_empty()
                && old.as_ref().is_some_and(|s| {
                    current.list.gradients == s.list.gradients
                        && current.list.quads == s.list.quads
                        && current.list.groups == s.list.groups
                });
            if !multi
                && !region.is_empty()
                && self
                    .schedule
                    .choose(&current, self.viewport, region, stable_group)
            {
                // 线程组重建，或本地绘制期间图集有过更新时，补发一份完整图集。
                if !initial
                    && !switched
                    && (!self.schedule.synced || self.schedule.pool != self.schedule.count)
                {
                    updates = self.host.tree().atlas_snapshot();
                }
                let prior = old.as_ref().filter(|_| {
                    was_banded && self.schedule.synced && self.schedule.pool == self.schedule.count
                });
                let packet = bands::packet(&current, prior, self.viewport, &updates)?;
                self.bands_current = true;
                self.schedule.synced = true;
                if current.list.groups.is_empty() && !current.list.clips.is_empty() {
                    self.retained = retained;
                }
                self.previous = Some(current);
                return Ok(packet);
            }
            if atlas {
                self.schedule.synced = false;
            }
            if multi {
                self.schedule.path = Path::Patch;
                let mut totals = cpu::CacheStats::default();
                for r in pieces {
                    let pixels = window
                        .renderer
                        .borrow_mut()
                        .render_region(
                            &current.list,
                            &current.layers,
                            self.viewport,
                            current.background,
                            r,
                        )
                        .map_err(|e| e.to_string())?;
                    if let Some(frame) = &mut retained {
                        cpu::patch_rgba(frame, self.viewport, r, &pixels);
                    }
                    let stats = window.renderer.borrow().cache_stats();
                    totals.hits += stats.hits;
                    totals.misses += stats.misses;
                    totals.repairs += stats.repairs;
                    totals.bytes = stats.bytes;
                    self.schedule.parts.push((r, pixels));
                }
                self.schedule.totals = Some(totals);
                self.retained = retained;
                self.previous = Some(current);
                return Ok(Vec::new());
            }
        }
        if !region.is_empty() {
            self.schedule.path = if region == full {
                Path::Single
            } else {
                Path::Patch
            };
        }
        let pixels = if region.is_empty() {
            Vec::new()
        } else {
            window
                .renderer
                .borrow_mut()
                .render_region(
                    &current.list,
                    &current.layers,
                    self.viewport,
                    current.background,
                    region,
                )
                .map_err(|e| e.to_string())?
        };
        if partial {
            // 例如滚动条单独淡出，更新已有底图，下一次滚动仍能使用。
            if let Some(mut frame) = retained
                && region != Region::full(self.viewport)
            {
                if !region.is_empty() {
                    cpu::patch_rgba(&mut frame, self.viewport, region, &pixels);
                }
                self.retained = Some(frame);
            }
            self.previous = Some(current);
        }
        if !pixels.is_empty() {
            self.patch_area = region;
        }
        Ok(pixels)
    }
    /// 转发 move、down、up、leave、cancel。坐标相对于 Canvas 左上角。
    pub fn pointer(&mut self, kind: &str, x: f32, y: f32, button: i16) {
        if kind == "cancel" {
            let ev = self.source.cancel_pointer();
            self.input(ev);
            return;
        }
        if kind == "leave" {
            let ev = self.source.moved(None);
            self.input(ev);
            return;
        }
        let ev = self.source.moved(Some([x, y]));
        self.input(ev);
        if matches!(kind, "down" | "up") {
            let b = match button {
                2 => MouseButton::Right,
                1 => MouseButton::Middle,
                _ => MouseButton::Left,
            };
            let ev = self.source.button(b, kind == "down");
            self.input(ev);
        }
    }
    /// 每个触点有独立编号。抬手时使用事件本身的位置，取消时不合成点击。
    pub fn touch(&mut self, kind: &str, id: u32, x: f32, y: f32) {
        let finger = PointerId(u64::from(id));
        let event = match kind {
            "down" => self.source.touch_down(finger, [x, y]),
            "move" => self.source.touch_move(finger, [x, y]),
            "up" => {
                self.source.touch_move(finger, [x, y]);
                self.source.touch_up(finger)
            }
            "cancel" => self.source.touch_cancel(finger),
            _ => return,
        };
        self.input(event);
    }

    /// 像素滚动。
    pub fn wheel(&self, x: f32, y: f32) -> bool {
        self.input(
            self.source
                .wheel(WheelDelta::Pixels([x, y]), GesturePhase::Move),
        )
    }
    /// 浏览器焦点变化。
    pub fn focus(&mut self, focused: bool) {
        if !focused {
            self.source = Source::default();
        }
        self.input(InputKind::WindowFocus(focused));
    }
    /// 键盘事件。修饰键低四位依次对应 Shift、Control、Alt 和 Meta。
    pub fn key(&mut self, key: &str, down: bool, bits: u8) -> bool {
        let mods = Modifiers::from_bits_truncate(bits);
        let change = self.source.modifiers(mods);
        self.input(change);
        let mut input = if let Some(named) = NamedKey::from_name(key) {
            KeyInput::new(Key::Named(named), mods)
        } else if key.chars().count() == 1 {
            let mut event = KeyInput::new(Key::Character(key.into()), mods);
            if down && !mods.intersects(Modifiers::CONTROL | Modifiers::SUPER) {
                event.text = Some(key.into())
            }
            event
        } else {
            return false;
        };
        if key == " " && down {
            input.text = Some(" ".into())
        }
        self.input(if down {
            InputKind::KeyDown(input)
        } else {
            InputKind::KeyUp(input)
        })
    }
    /// 提交浏览器已组合好的文字。
    pub fn commit(&self, text: String) {
        self.input(InputKind::Ime(Ime::Commit(text)));
    }
}
